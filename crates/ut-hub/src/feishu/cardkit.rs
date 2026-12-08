//! CardKit streaming cards (12 §6, P3): a card entity in streaming mode whose markdown element is replaced
//! with the full text as it grows, then streaming is closed.
//!
//! Updates are throttled: callers push the latest full text as often as they like; a writer task sends at
//! most one update per `min_interval`, always the newest text (intermediate texts are dropped, never
//! queued). P3 measured 40 updates at 300 ms and 100 ms gaps with 0 rate-limit errors, so the default is
//! 100 ms ※; on a rate-limit answer the interval doubles (up to `max_interval`) and the same text is
//! retried. Every request carries a strictly increasing `sequence`, as CardKit requires.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::feishu::openapi::{ApiCallError, BoxFut, OpenApi};

/// Throttle settings. All are defaults ※; the hub config can override them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamConfig {
    /// At most one content update per this interval.
    pub min_interval: Duration,
    /// Ceiling for the interval after rate-limit backoff.
    pub max_interval: Duration,
    /// Give up on one update after this many rate-limited / failed tries (the next text still goes out).
    pub max_retries: u32,
}

/// `feishu.cardkit` in the hub config (milliseconds); missing fields keep the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamConfigFile {
    pub min_interval_ms: Option<u64>,
    pub max_interval_ms: Option<u64>,
    pub max_retries: Option<u32>,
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
        }
    }
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            min_interval: Duration::from_millis(100),
            max_interval: Duration::from_secs(2),
            max_retries: 3,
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
}

/// Rate limited: back off and retry the same text. Feishu's frequency-limit code, HTTP 429, and the
/// CardKit "too frequent" family.
pub fn is_rate_limited(e: &ApiCallError) -> bool {
    matches!(e, ApiCallError::Code { http: 429, .. })
        || matches!(e, ApiCallError::Code { code, .. } if [99_991_400, 230_020, 300_317].contains(code))
}

/// The element the streamer writes into.
pub const STREAM_ELEMENT: &str = "stream_md";

/// Card JSON 2.0 in streaming mode with one markdown element.
pub fn streaming_card(title: Option<&str>, initial: &str) -> Value {
    let mut card = json!({
        "schema": "2.0",
        "config": { "streaming_mode": true, "update_multi": true },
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
    pub closed: bool,
}

/// Handle to a streaming card. Push the full text as it grows; `finish` sends the final text and closes
/// streaming. Dropping without `finish` stops the writer after its in-flight update.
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
        Ok(Self::start(api, card_id, message_id, cfg))
    }

    /// Starts the writer for an existing streaming card.
    pub fn start(
        api: Arc<dyn CardKitApi>,
        card_id: String,
        message_id: String,
        cfg: StreamConfig,
    ) -> Self {
        let (text_tx, text_rx) = watch::channel(None);
        let (fin_tx, fin_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        let pushed = Arc::new(AtomicU64::new(0));
        tokio::spawn(writer(
            api,
            card_id.clone(),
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
}

impl Cursor {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
}

/// One content update with the interval honoured and rate-limit backoff.
async fn send_one(
    api: &dyn CardKitApi,
    card_id: &str,
    cfg: &StreamConfig,
    cur: &mut Cursor,
    text: &str,
) {
    if cur.sent.as_deref() == Some(text) {
        return;
    }
    for attempt in 0..=cfg.max_retries {
        if let Some(at) = cur.last_at {
            tokio::time::sleep_until(at + cur.interval).await;
        }
        let seq = cur.next_seq();
        cur.last_at = Some(Instant::now());
        match api.update_text(card_id, STREAM_ELEMENT, text, seq).await {
            Ok(()) => {
                cur.stats.updates += 1;
                cur.sent = Some(text.to_owned());
                return;
            }
            Err(e) if is_rate_limited(&e) => {
                cur.stats.rate_limited += 1;
                cur.interval = (cur.interval * 2).min(cfg.max_interval);
                debug!(
                    interval_ms = cur.interval.as_millis() as u64,
                    "cardkit rate limited; backing off"
                );
            }
            Err(e) => {
                warn!(error = %e, attempt, "cardkit update failed");
            }
        }
    }
    cur.stats.dropped += 1;
}

async fn writer(
    api: Arc<dyn CardKitApi>,
    card_id: String,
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
    };
    let final_text = loop {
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
                    send_one(api.as_ref(), &card_id, &cfg, &mut cur, &t).await;
                }
            }
        }
    };
    if let Some(t) = final_text {
        send_one(api.as_ref(), &card_id, &cfg, &mut cur, &t).await;
        let seq = cur.next_seq();
        match api.close_streaming(&card_id, seq).await {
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
