//! CardKit streaming of run output (12 §6, P3): when a run answers the owner's Feishu DM, its assistant
//! text streams into a card replying to that message, throttled by `feishu.cardkit` (`hub.yaml`).
//!
//! - Which runs: those that took a `kind = user` input from the owner's DM (`source = feishu`,
//!   `payload.data.message_row`, posted by `feishu::ingest`). Anything else (client turns, jobs) is left
//!   alone: those answers are read in the client.
//! - The card is a side effect of the run: counted with [`note_side_effect`] before it is opened, and not
//!   opened if the run is no longer active.
//! - The text comes from the node's message deltas (`Api::publish_delta`); when the run ends the final text
//!   is read from `run_items` (authoritative even if deltas were lagged or dropped) and sent as the final.
//! - A short answer can end the run before the card is opened (`note_side_effect` then refuses), and an
//!   agent may send its whole answer as one `MessageDone` with no chunk at all. Neither may lose the reply:
//!   runs that ended are also picked up from `ut.db` (on every commit), and a run that already ended with
//!   text gets one finished card. Each run is followed at most once per process.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::OptionalExtension;
use tokio::sync::{broadcast, mpsc};
use ut_protocol::api::stream::Delta;
use ut_protocol::api::types::RunId;

use crate::api::Api;
use crate::feishu::cardkit::{CardKitApi, CardTarget, StreamConfig, StreamWriter};
use crate::lane::note_side_effect;
use crate::store::{Store, StoreError};

/// How often an open stream checks whether its run ended.
const END_POLL: Duration = Duration::from_millis(300);

/// The owner DM message a run answers, if any.
fn reply_target(c: &rusqlite::Connection, run: &str) -> Result<Option<String>, StoreError> {
    Ok(c.query_row(
        "SELECT m.msg_ref FROM inputs i
           JOIN messages m ON m.id = json_extract(i.payload_json, '$.data.message_row')
         WHERE i.run_id = ?1 AND i.kind = 'user' AND i.source = 'feishu' AND i.origin_kind = 'owner'
           AND m.surface = 'feishu'
         ORDER BY i.id DESC LIMIT 1",
        [run],
        |r| r.get(0),
    )
    .optional()?)
}

/// `None` while the run is still going; else its full assistant text.
fn ended_text(c: &rusqlite::Connection, run: &str) -> Result<Option<String>, StoreError> {
    let status: Option<String> = c
        .query_row("SELECT status FROM runs WHERE id = ?1", [run], |r| r.get(0))
        .optional()?;
    if matches!(status.as_deref(), Some("starting" | "running")) {
        return Ok(None);
    }
    let mut st = c.prepare(
        "SELECT text FROM run_items WHERE run_id = ?1 AND kind = 'assistant' AND text IS NOT NULL
         ORDER BY id",
    )?;
    let parts = st
        .query_map([run], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(parts.join("\n\n")))
}

/// Assistant text so far, by item in first-seen order.
#[derive(Default)]
struct Text {
    items: Vec<(String, String)>,
}

impl Text {
    fn add(&mut self, d: &Delta) {
        match self.items.iter_mut().find(|(i, _)| *i == d.item.0) {
            Some((_, t)) => t.push_str(&d.text),
            None => self.items.push((d.item.0.clone(), d.text.clone())),
        }
    }

    fn full(&self) -> String {
        self.items
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

async fn follow_run(
    store: Store,
    kit: Arc<dyn CardKitApi>,
    cfg: StreamConfig,
    run: RunId,
    mut rx: mpsc::UnboundedReceiver<Delta>,
) {
    let id = run.0.clone();
    let target = match store.read(move |c| reply_target(c, &id)).await {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(error = %e, "card stream: looking up the run's input failed");
            return;
        }
    };
    let r = run.clone();
    match store.write(move |tx| note_side_effect(tx, &r)).await {
        Ok(true) => {}
        // Not active any more: it may simply have finished already. Deliver what it said, once.
        Ok(false) => {
            let id = run.0.clone();
            if let Ok(Some(text)) = store.read(move |c| ended_text(c, &id)).await
                && !text.trim().is_empty()
            {
                deliver_finished(kit, cfg, &run, target, text).await;
            }
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, "card stream: counting the side effect failed; not streaming");
            return;
        }
    }
    let mut text = Text::default();
    while let Ok(d) = rx.try_recv() {
        text.add(&d);
    }
    let writer = match StreamWriter::open(
        kit,
        &CardTarget::Reply { message_id: target },
        None,
        &text.full(),
        cfg,
    )
    .await
    {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, run = %run.0, "card stream: opening the card failed");
            return;
        }
    };
    loop {
        tokio::select! {
            d = rx.recv() => match d {
                Some(d) => { text.add(&d); writer.push(text.full()); }
                None => break,
            },
            () = tokio::time::sleep(END_POLL) => {}
        }
        let id = run.0.clone();
        match store.read(move |c| ended_text(c, &id)).await {
            Ok(Some(final_text)) => {
                let final_text = if final_text.trim().is_empty() {
                    text.full()
                } else {
                    final_text
                };
                let stats = writer.finish(final_text).await;
                tracing::info!(
                    run = %run.0,
                    updates = stats.updates,
                    coalesced = stats.coalesced,
                    rate_limited = stats.rate_limited,
                    final_delivered = stats.final_delivered,
                    "card stream finished"
                );
                return;
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "card stream: reading the run failed"),
        }
    }
}

/// One finished card for a run that ended before its stream could open.
async fn deliver_finished(
    kit: Arc<dyn CardKitApi>,
    cfg: StreamConfig,
    run: &RunId,
    target: String,
    text: String,
) {
    match StreamWriter::open(
        kit,
        &CardTarget::Reply { message_id: target },
        None,
        &text,
        cfg,
    )
    .await
    {
        Ok(w) => {
            let stats = w.finish(text).await;
            tracing::info!(run = %run.0, final_delivered = stats.final_delivered, "card for a finished run sent");
        }
        Err(e) => tracing::warn!(error = %e, run = %run.0, "card stream: opening the card failed"),
    }
}

/// Main-lane runs that ended after `since` (ms) and answered an owner DM, oldest first.
fn ended_dm_runs(c: &rusqlite::Connection, since: i64) -> Result<Vec<(String, i64)>, StoreError> {
    let mut st = c.prepare_cached(
        "SELECT r.id, r.ended_at FROM runs r
         WHERE r.lane = 'console:main' AND r.ended_at IS NOT NULL AND r.ended_at >= ?1
           AND r.status NOT IN ('starting', 'running')
           AND EXISTS (SELECT 1 FROM inputs i WHERE i.run_id = r.id AND i.kind = 'user'
                         AND i.source = 'feishu' AND i.origin_kind = 'owner')
         ORDER BY r.ended_at, r.id",
    )?;
    let rows = st
        .query_map([since], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Follows every run's deltas, plus owner-DM runs that ended without any (see the module docs); runs
/// that do not answer an owner DM are dropped after one lookup.
pub fn spawn(
    api: Api,
    store: Store,
    kit: Arc<dyn CardKitApi>,
    cfg: StreamConfig,
) -> tokio::task::JoinHandle<()> {
    spawn_inner(api, store, kit, cfg, None, None)
}

/// Hot-reloading variant of [`spawn`]: reads `RuntimeSettings::feishu_stream_replies` live so
/// toggling CardKit streaming on/off takes effect immediately without restarting `ut-hub`.
pub fn spawn_with_settings(
    api: Api,
    store: Store,
    kit: Arc<dyn CardKitApi>,
    cfg: StreamConfig,
    rt_rx: tokio::sync::watch::Receiver<crate::boot::runtime_settings::RuntimeSettings>,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    spawn_inner(api, store, kit, cfg, Some(rt_rx), Some(shutdown))
}

fn spawn_inner(
    api: Api,
    store: Store,
    kit: Arc<dyn CardKitApi>,
    cfg: StreamConfig,
    rt_rx: Option<tokio::sync::watch::Receiver<crate::boot::runtime_settings::RuntimeSettings>>,
    mut shutdown: Option<tokio::sync::watch::Receiver<bool>>,
) -> tokio::task::JoinHandle<()> {
    let mut deltas = api.subscribe_deltas();
    let mut seq = store.subscribe_seq();
    // Runs that ended before this process started were answered (or not) by the one before.
    let mut since = crate::store::now_ms();
    tokio::spawn(async move {
        // Runs being followed or looked at; `None` = looked at, not ours.
        let mut runs: HashMap<String, Option<mpsc::UnboundedSender<Delta>>> = HashMap::new();
        // Owner-DM runs seen ended (→ `ended_at`): never followed again, even for a late delta. Kept a
        // minute past the scan mark.
        let mut ended: HashMap<String, i64> = HashMap::new();
        let follow = |runs: &mut HashMap<String, Option<mpsc::UnboundedSender<Delta>>>,
                      run: &RunId|
         -> Option<mpsc::UnboundedSender<Delta>> {
            runs.entry(run.0.clone())
                .or_insert_with(|| {
                    let (tx, rx) = mpsc::unbounded_channel();
                    tokio::spawn(follow_run(
                        store.clone(),
                        kit.clone(),
                        cfg.clone(),
                        run.clone(),
                        rx,
                    ));
                    Some(tx)
                })
                .clone()
        };
        loop {
            if shutdown.as_ref().is_some_and(|s| *s.borrow()) {
                return;
            }
            let shutdown_fut = async {
                if let Some(s) = shutdown.as_mut() {
                    let _ = s.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                () = shutdown_fut => return,
                d = deltas.recv() => {
                    let d = match d {
                        Ok(d) => d,
                        // A lagged stream only loses intermediate text; the final comes from `run_items`,
                        // and runs whose every delta was lost are found by the ended-run scan below.
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return,
                    };
                    if ended.contains_key(&d.run.0) && !runs.contains_key(&d.run.0) {
                        continue;
                    }
                    let enabled = rt_rx.as_ref().is_none_or(|r| r.borrow().feishu_stream_replies);
                    if !enabled && !runs.contains_key(&d.run.0) {
                        runs.insert(d.run.0.clone(), None);
                        continue;
                    }
                    let run = d.run.clone();
                    if let Some(tx) = follow(&mut runs, &run)
                        && tx.send(d).is_err()
                    {
                        runs.insert(run.0.clone(), None);
                    }
                }
                changed = seq.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let from = since;
                    let found = match store.read(move |c| ended_dm_runs(c, from)).await {
                        Ok(v) => v,
                        Err(e) => {
                            tracing::warn!(error = %e, "card stream: scanning ended runs failed");
                            continue;
                        }
                    };
                    let enabled = rt_rx.as_ref().is_none_or(|r| r.borrow().feishu_stream_replies);
                    for (id, ended_at) in found {
                        since = since.max(ended_at);
                        if ended.insert(id.clone(), ended_at).is_none()
                            && !runs.contains_key(&id)
                            && enabled
                        {
                            // No delta ever came: `follow_run` finds it ended and sends one finished card.
                            drop(follow(&mut runs, &RunId(id.clone())));
                        }
                    }
                    ended.retain(|_, t| *t >= since - 60_000);
                }
            }
            // Bounded memory once there are many: forget runs that are not ours, and finished followers the
            // ended-run scan has already seen (dropping a live follower's sender would cut its card short).
            if runs.len() > 512 {
                runs.retain(|id, v| {
                    v.as_ref()
                        .is_some_and(|tx| !tx.is_closed() || !ended.contains_key(id))
                });
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use serde_json::Value;
    use ut_protocol::api::types::ItemId;

    use crate::api::{ApiOptions, HubKeys};
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::feishu::openapi::{ApiCallError, BoxFut};
    use crate::lane::Lanes;
    use crate::store::StoreOptions;

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Create,
        Send(CardTarget),
        Update(String, tokio::time::Instant),
        Close,
        Replace,
    }

    #[derive(Default)]
    struct Kit(Mutex<Vec<Call>>);

    impl Kit {
        fn calls(&self) -> Vec<Call> {
            self.0.lock().unwrap().clone()
        }
        fn push(&self, c: Call) {
            self.0.lock().unwrap().push(c);
        }
    }

    impl CardKitApi for Kit {
        fn create_card<'a>(&'a self, _: &'a Value) -> BoxFut<'a, Result<String, ApiCallError>> {
            self.push(Call::Create);
            Box::pin(async { Ok("card_fake_1".into()) })
        }
        fn send_card<'a>(
            &'a self,
            t: &'a CardTarget,
            _: &'a str,
        ) -> BoxFut<'a, Result<String, ApiCallError>> {
            self.push(Call::Send(t.clone()));
            Box::pin(async { Ok("om_fake_card_msg".into()) })
        }
        fn update_text<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            content: &'a str,
            _: u64,
        ) -> BoxFut<'a, Result<(), ApiCallError>> {
            self.push(Call::Update(
                content.to_owned(),
                tokio::time::Instant::now(),
            ));
            Box::pin(async { Ok(()) })
        }
        fn close_streaming<'a>(
            &'a self,
            _: &'a str,
            _: u64,
        ) -> BoxFut<'a, Result<(), ApiCallError>> {
            self.push(Call::Close);
            Box::pin(async { Ok(()) })
        }
        fn replace_card<'a>(
            &'a self,
            _: &'a str,
            _: &'a Value,
            _: u64,
        ) -> BoxFut<'a, Result<(), ApiCallError>> {
            self.push(Call::Replace);
            Box::pin(async { Ok(()) })
        }
    }

    async fn setup() -> (tempfile::TempDir, Store, Api) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let keys = HubKeys::load_or_create(&dir.path().join("hub.key")).unwrap();
        let api = Api::builder(
            store.clone(),
            Lanes::new(store.clone()),
            RolesHandle::fixed(RoleTable::defaults()),
            keys,
            ApiOptions::new(dir.path().join("blobs")),
        )
        .build();
        (dir, store, api)
    }

    /// A running main-lane run that took the owner's DM `om_fake_dm_1` (or a client turn).
    async fn run_for(store: &Store, run: &'static str, from_dm: bool) {
        store
            .write(move |tx| {
                crate::lane::ensure_main_lane(tx).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
                tx.execute(
                    "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, media_json, triage_status)
                     VALUES ('feishu', 'oc_fake_dm', ?1, 'ou_fake_owner', 'owner', 0, 'hi', '{}', 'skipped')",
                    [format!("om_fake_dm_{run}")],
                )?;
                let row = tx.last_insert_rowid();
                let (source, data) = if from_dm {
                    ("feishu", serde_json::json!({ "message_row": row }))
                } else {
                    ("console", serde_json::json!({}))
                };
                tx.execute(
                    "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                     VALUES (?1, 'console:main', 1, 'owner', 'x', 'main', '{}', 'running', 0)",
                    [run],
                )?;
                tx.execute(
                    "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json, status, run_id, ts)
                     VALUES ('console:main', 'user', ?1, ?2, 'owner', 'x', ?3, 'processing', ?4, 0)",
                    rusqlite::params![source, format!("m:{run}"), serde_json::json!({ "text": "hi", "data": data }).to_string(), run],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    async fn end_run(store: &Store, run: &'static str, text: &'static str) {
        store
            .write(move |tx| {
                tx.execute(
                    "UPDATE runs SET status = 'done', ended_at = 1 WHERE id = ?1",
                    [run],
                )?;
                tx.execute(
                    "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, text)
                     VALUES ('console:main', ?1, 'a1', 'assistant', 'done', 0, ?2)",
                    [run, text],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    fn delta(run: &str, text: &str, n: u32) -> Delta {
        Delta {
            run: RunId(run.into()),
            item: ItemId("1".into()),
            chunk_seq: n,
            text: text.into(),
        }
    }

    #[tokio::test]
    async fn a_dm_reply_streams_throttled_and_ends_with_the_stored_text() {
        let (_d, store, api) = setup().await;
        run_for(&store, "r_dm", true).await;
        let kit = Arc::new(Kit::default());
        let cfg = StreamConfig {
            min_interval: Duration::from_millis(200),
            ..StreamConfig::default()
        };
        let _task = spawn(api.clone(), store.clone(), kit.clone(), cfg);
        tokio::task::yield_now().await;
        for (i, w) in ["Hel", "lo ", "the", "re"].iter().enumerate() {
            api.publish_delta(delta("r_dm", w, i as u32 + 1));
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        end_run(&store, "r_dm", "Hello there!").await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while !kit.calls().contains(&Call::Close) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("stream closed");
        let calls = kit.calls();
        assert_eq!(calls[0], Call::Create);
        assert_eq!(
            calls[1],
            Call::Send(CardTarget::Reply {
                message_id: "om_fake_dm_r_dm".into()
            })
        );
        let updates: Vec<_> = calls
            .iter()
            .filter_map(|c| match c {
                Call::Update(t, at) => Some((t.clone(), *at)),
                _ => None,
            })
            .collect();
        assert_eq!(updates.last().unwrap().0, "Hello there!", "{calls:?}");
        for w in updates.windows(2) {
            assert!(
                w[1].1.duration_since(w[0].1) >= Duration::from_millis(190),
                "updates closer than the rate limit: {updates:?}"
            );
        }
        let side: i64 = store
            .read(|c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT side_effects FROM runs WHERE id = 'r_dm'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(side, 1, "the card counts as a side effect");
    }

    #[tokio::test]
    async fn runs_not_answering_a_dm_are_left_alone() {
        let (_d, store, api) = setup().await;
        run_for(&store, "r_client", false).await;
        let kit = Arc::new(Kit::default());
        let _task = spawn(
            api.clone(),
            store.clone(),
            kit.clone(),
            StreamConfig::default(),
        );
        tokio::task::yield_now().await;
        api.publish_delta(delta("r_client", "x", 1));
        api.publish_delta(delta("r_unknown", "y", 1));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(kit.calls().is_empty());
    }

    async fn end_run_now(store: &Store, run: &'static str, text: &'static str) {
        store
            .write(move |tx| {
                tx.execute(
                    "UPDATE runs SET status = 'done', ended_at = ?2 WHERE id = ?1",
                    rusqlite::params![run, tx.now()],
                )?;
                tx.execute(
                    "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, text)
                     VALUES ('console:main', ?1, 'a1', 'assistant', 'done', 0, ?2)",
                    [run, text],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    async fn wait_close(kit: &Kit) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !kit.calls().contains(&Call::Close) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("card finished");
    }

    fn sends(kit: &Kit) -> usize {
        kit.calls()
            .iter()
            .filter(|c| matches!(c, Call::Send(_)))
            .count()
    }

    /// #380 MF-4 ①: the run ended (a quick answer) before its first delta reached the stream: the reply
    /// is still delivered, once, with the stored text.
    #[tokio::test]
    async fn a_run_that_ended_before_the_stream_opened_still_gets_its_card() {
        let (_d, store, api) = setup().await;
        run_for(&store, "r_fast", true).await;
        let kit = Arc::new(Kit::default());
        let _task = spawn(
            api.clone(),
            store.clone(),
            kit.clone(),
            StreamConfig::default(),
        );
        tokio::task::yield_now().await;
        end_run_now(&store, "r_fast", "好的，收到").await;
        api.publish_delta(delta("r_fast", "好的", 1));
        wait_close(&kit).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(sends(&kit), 1, "{:?}", kit.calls());
        assert!(
            kit.calls()
                .iter()
                .any(|c| matches!(c, Call::Update(t, _) if t == "好的，收到"))
                || kit.calls().contains(&Call::Replace),
            "{:?}",
            kit.calls()
        );
    }

    /// #380 MF-4 ②: an agent that answers with one `MessageDone` and no chunk (no delta at all).
    #[tokio::test]
    async fn a_run_with_no_deltas_gets_its_card_when_it_ends() {
        let (_d, store, api) = setup().await;
        let kit = Arc::new(Kit::default());
        let _task = spawn(
            api.clone(),
            store.clone(),
            kit.clone(),
            StreamConfig::default(),
        );
        tokio::task::yield_now().await;
        // A client turn ending is not ours.
        run_for(&store, "r_client2", false).await;
        end_run_now(&store, "r_client2", "client answer").await;
        run_for(&store, "r_quiet", true).await;
        end_run_now(&store, "r_quiet", "一次说完").await;
        wait_close(&kit).await;
        // More commits must not send it again.
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_fake_x', 'x', 0)",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(sends(&kit), 1, "{:?}", kit.calls());
        assert_eq!(
            kit.calls()[1],
            Call::Send(CardTarget::Reply {
                message_id: "om_fake_dm_r_quiet".into()
            })
        );
    }
}
