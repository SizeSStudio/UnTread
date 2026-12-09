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
        Ok(false) => return,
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

/// Follows every run's deltas; runs that do not answer an owner DM are dropped after one lookup.
pub fn spawn(
    api: Api,
    store: Store,
    kit: Arc<dyn CardKitApi>,
    cfg: StreamConfig,
) -> tokio::task::JoinHandle<()> {
    let mut deltas = api.subscribe_deltas();
    tokio::spawn(async move {
        // `None` = looked at, not ours.
        let mut runs: HashMap<String, Option<mpsc::UnboundedSender<Delta>>> = HashMap::new();
        loop {
            let d = match deltas.recv().await {
                Ok(d) => d,
                // A lagged stream only loses intermediate text; the final comes from `run_items`.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            let key = d.run.0.clone();
            let entry = runs.entry(key.clone()).or_insert_with(|| {
                let (tx, rx) = mpsc::unbounded_channel();
                tokio::spawn(follow_run(
                    store.clone(),
                    kit.clone(),
                    cfg.clone(),
                    d.run.clone(),
                    rx,
                ));
                Some(tx)
            });
            if let Some(tx) = entry
                && tx.send(d).is_err()
            {
                *entry = None;
            }
            // Bounded memory: forget finished runs once there are many.
            if runs.len() > 512 {
                runs.retain(|_, v| v.as_ref().is_some_and(|tx| !tx.is_closed()));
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
}
