//! "On it" reaction on the owner's Feishu DM (live test r1, F4): when a run picks up the owner's message
//! the bot puts an emoji reaction on it, and takes it off (optionally leaving a "done" one) when the
//! message is finished with, so the owner sees at a glance that it is being handled.
//!
//! - Which messages: `kind = user` inputs from the owner's DM (`source = feishu`, `origin_kind = owner`,
//!   `payload.data.message_row`, posted by `feishu::ingest`), the same ones CardKit streams answers to.
//! - Working = the input is `processing` (a run holds it). Finished = `done` / `failed` / `dropped` /
//!   `withdrawn` / `interrupted`. A requeued input (`received` again, waiting for a retry) keeps its
//!   reaction: it is still being handled, and taking it off and on would only flicker.
//! - Which reaction went where is kept in `kv` (`feishu_reaction:<input id>`), so one added before a
//!   restart is still taken off afterwards.
//! - Best effort: a failed call is logged (redacted by the API client) and never retried in a loop, and
//!   nothing here touches the run. It goes out through the same bot OpenAPI client as every other bot
//!   write. Shadow mode never starts this (boot only spawns it with a live Feishu app).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::feishu::openapi::{ApiCallError, BoxFut, OpenApi};
use crate::store::{Store, StoreError, now_ms};

/// Feishu emoji type put on the owner's message while it is being handled ※ (待真机: confirm it renders).
pub const DEFAULT_WORKING_EMOJI: &str = "OnIt";
/// Safety-net rescan period; the loop also runs on every store commit.
const TICK: Duration = Duration::from_secs(2);
/// Messages older than this when a run picks them up get no reaction (a long-stuck input after a
/// restart is not news to the owner).
const MAX_AGE_MS: i64 = 6 * 3600 * 1000;
const KV_PREFIX: &str = "feishu_reaction:";

/// The two calls this needs. Real impl is [`OpenApi`]; tests use a recorder.
pub trait ReactionApi: Send + Sync {
    /// Returns the reaction id (needed to take it off).
    fn add_reaction<'a>(
        &'a self,
        message_id: &'a str,
        emoji: &'a str,
    ) -> BoxFut<'a, Result<String, ApiCallError>>;
    fn delete_reaction<'a>(
        &'a self,
        message_id: &'a str,
        reaction_id: &'a str,
    ) -> BoxFut<'a, Result<(), ApiCallError>>;
}

#[derive(Deserialize)]
struct ReactionData {
    reaction_id: String,
}

impl ReactionApi for OpenApi {
    fn add_reaction<'a>(
        &'a self,
        message_id: &'a str,
        emoji: &'a str,
    ) -> BoxFut<'a, Result<String, ApiCallError>> {
        Box::pin(async move {
            let d: ReactionData = self
                .call(
                    reqwest::Method::POST,
                    &format!("/im/v1/messages/{message_id}/reactions"),
                    &[],
                    Some(&json!({ "reaction_type": { "emoji_type": emoji } })),
                )
                .await?;
            Ok(d.reaction_id)
        })
    }

    fn delete_reaction<'a>(
        &'a self,
        message_id: &'a str,
        reaction_id: &'a str,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            let _: serde_json::Value = self
                .call(
                    reqwest::Method::DELETE,
                    &format!("/im/v1/messages/{message_id}/reactions/{reaction_id}"),
                    &[],
                    None,
                )
                .await?;
            Ok(())
        })
    }
}

/// `hub.yaml` `feishu.ack_reaction` after defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionConfig {
    /// Put on while handled.
    pub working: String,
    /// Put on after the working one is taken off; `None` = just take it off.
    pub done: Option<String>,
}

impl Default for ReactionConfig {
    fn default() -> Self {
        Self {
            working: DEFAULT_WORKING_EMOJI.to_owned(),
            done: None,
        }
    }
}

/// What `kv` remembers about one reaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Placed {
    msg: String,
    reaction_id: String,
}

/// Owner-DM inputs a run holds now that carry no reaction yet: `(input id, msg_ref)`.
fn to_add(c: &rusqlite::Connection, since: i64) -> Result<Vec<(i64, String)>, StoreError> {
    let mut st = c.prepare_cached(
        "SELECT i.id, m.msg_ref FROM inputs i
           JOIN messages m ON m.id = json_extract(i.payload_json, '$.data.message_row')
         WHERE i.kind = 'user' AND i.source = 'feishu' AND i.origin_kind = 'owner'
           AND i.status = 'processing' AND i.ts >= ?1 AND m.surface = 'feishu'
           AND NOT EXISTS (SELECT 1 FROM kv WHERE kv.key = ?2 || i.id)
         ORDER BY i.id",
    )?;
    let rows = st
        .query_map(params![since, KV_PREFIX], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Reactions whose input is finished (or gone): `(kv key, placed)`.
fn to_clear(c: &rusqlite::Connection) -> Result<Vec<(String, Placed)>, StoreError> {
    let mut st = c.prepare_cached(
        "SELECT k.key, k.value_json FROM kv k
           LEFT JOIN inputs i ON i.id = CAST(substr(k.key, length(?1) + 1) AS INTEGER)
         WHERE k.key LIKE ?1 || '%'
           AND (i.id IS NULL OR i.status NOT IN ('processing', 'received'))
         ORDER BY k.key",
    )?;
    let rows = st
        .query_map([KV_PREFIX], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(k, v)| Some((k, serde_json::from_str(&v).ok()?)))
        .collect())
}

/// Adds and clears reactions; [`Reactor::pass`] is one scan, [`spawn`] runs it on every commit.
pub struct Reactor {
    store: Store,
    api: Arc<dyn ReactionApi>,
    cfg: ReactionConfig,
    /// Inputs tried once in this process (success or not): a failed add is not retried on every commit.
    tried: HashSet<i64>,
}

impl Reactor {
    pub fn new(store: Store, api: Arc<dyn ReactionApi>, cfg: ReactionConfig) -> Self {
        Self {
            store,
            api,
            cfg,
            tried: HashSet::new(),
        }
    }

    pub async fn pass(&mut self) -> Result<(), StoreError> {
        self.pass_with_enabled(true).await
    }

    pub async fn pass_with_enabled(&mut self, add_enabled: bool) -> Result<(), StoreError> {
        if add_enabled {
            let since = now_ms() - MAX_AGE_MS;
            let add = self.store.read(move |c| to_add(c, since)).await?;
            for (input, msg) in add {
                if !self.tried.insert(input) {
                    continue;
                }
                match self.api.add_reaction(&msg, &self.cfg.working).await {
                    Ok(reaction_id) => {
                        let value = serde_json::to_string(&Placed { msg, reaction_id })?;
                        self.store
                            .write(move |tx| {
                                let now = tx.now();
                                tx.execute(
                                    "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
                                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json,
                                                                    updated_at = excluded.updated_at",
                                    params![format!("{KV_PREFIX}{input}"), value, now],
                                )?;
                                Ok::<_, StoreError>(())
                            })
                            .await?;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, input, "feishu: adding the working reaction failed")
                    }
                }
            }
        }
        let clear = self.store.read(to_clear).await?;
        for (key, placed) in clear {
            match self
                .api
                .delete_reaction(&placed.msg, &placed.reaction_id)
                .await
            {
                // Gone already (the owner recalled the message, or took it off) counts as cleared.
                Ok(()) => {}
                Err(e) if e.is_gone() => {}
                Err(e) => {
                    // Not retried on every commit either: the row goes, the reaction may stay. Leaving
                    // a stale emoji is the lesser harm than hammering the API.
                    tracing::warn!(error = %e, "feishu: taking the working reaction off failed");
                }
            }
            if add_enabled
                && let Some(done) = &self.cfg.done
                && let Err(e) = self.api.add_reaction(&placed.msg, done).await
            {
                tracing::warn!(error = %e, "feishu: adding the done reaction failed");
            }
            self.store
                .write(move |tx| {
                    tx.execute("DELETE FROM kv WHERE key = ?1", [key])?;
                    Ok::<_, StoreError>(())
                })
                .await?;
        }
        Ok(())
    }
}

/// Runs [`Reactor::pass`] on every store commit and every [`TICK`].
pub fn spawn(
    store: Store,
    api: Arc<dyn ReactionApi>,
    cfg: ReactionConfig,
) -> tokio::task::JoinHandle<()> {
    let mut seq = store.subscribe_seq();
    let mut r = Reactor::new(store, api, cfg);
    tokio::spawn(async move {
        loop {
            if let Err(e) = r.pass().await {
                tracing::warn!(error = %e, "feishu: reaction pass failed");
            }
            tokio::select! {
                changed = seq.changed() => if changed.is_err() { return; },
                () = tokio::time::sleep(TICK) => {}
            }
        }
    })
}

/// Hot-reloading reaction loop driven by [`crate::boot::runtime_settings::RuntimeSettings`].
/// When disabled at runtime, stops adding new working emojis while still clearing already-placed ones.
pub fn spawn_with_settings(
    store: Store,
    api: Arc<dyn ReactionApi>,
    mut rt_rx: tokio::sync::watch::Receiver<crate::boot::runtime_settings::RuntimeSettings>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let mut seq = store.subscribe_seq();
    let initial_cfg = rt_rx
        .borrow()
        .feishu_ack_reaction
        .clone()
        .unwrap_or_default();
    let mut r = Reactor::new(store, api, initial_cfg);
    tokio::spawn(async move {
        loop {
            if *shutdown.borrow() {
                return;
            }
            let live_cfg = rt_rx.borrow_and_update().feishu_ack_reaction.clone();
            let enabled = if let Some(cfg) = live_cfg {
                r.cfg = cfg;
                true
            } else {
                false
            };
            if let Err(e) = r.pass_with_enabled(enabled).await {
                tracing::warn!(error = %e, "feishu: reaction pass failed");
            }
            tokio::select! {
                changed = seq.changed() => if changed.is_err() { return; },
                res = rt_rx.changed() => if res.is_err() { return; },
                _ = shutdown.changed() => return,
                () = tokio::time::sleep(TICK) => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::store::StoreOptions;

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Add(String, String),
        Delete(String, String),
    }

    #[derive(Default)]
    struct Rec {
        calls: Mutex<Vec<Call>>,
        fail_add: Mutex<bool>,
        n: Mutex<u32>,
    }

    impl Rec {
        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ReactionApi for Rec {
        fn add_reaction<'a>(
            &'a self,
            m: &'a str,
            e: &'a str,
        ) -> BoxFut<'a, Result<String, ApiCallError>> {
            self.calls
                .lock()
                .unwrap()
                .push(Call::Add(m.into(), e.into()));
            let fail = *self.fail_add.lock().unwrap();
            let mut n = self.n.lock().unwrap();
            *n += 1;
            let id = format!("rc_fake_{n}");
            Box::pin(async move {
                if fail {
                    Err(ApiCallError::Code {
                        http: 400,
                        code: 99_991_672,
                        msg: "no scope".into(),
                    })
                } else {
                    Ok(id)
                }
            })
        }
        fn delete_reaction<'a>(
            &'a self,
            m: &'a str,
            r: &'a str,
        ) -> BoxFut<'a, Result<(), ApiCallError>> {
            self.calls
                .lock()
                .unwrap()
                .push(Call::Delete(m.into(), r.into()));
            Box::pin(async { Ok(()) })
        }
    }

    async fn setup() -> (tempfile::TempDir, Store) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        (dir, store)
    }

    /// One owner-DM input (`msg`) in state `status`; `from_dm = false` makes it a client turn.
    async fn input(store: &Store, msg: &'static str, status: &'static str, from_dm: bool) -> i64 {
        store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, triage_status)
                     VALUES ('feishu', 'oc_fake_dm', ?1, 'ou_fake_owner', 'owner', 0, 'hi', 'skipped')",
                    [msg],
                )?;
                let row = tx.last_insert_rowid();
                let source = if from_dm { "feishu" } else { "console" };
                let now = tx.now();
                tx.execute(
                    "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json, status, ts)
                     VALUES ('console:main', 'user', ?1, ?2, 'owner', 'x', ?3, ?4, ?5)",
                    params![
                        source,
                        format!("msg:{row}"),
                        json!({ "text": "hi", "data": { "message_row": row } }).to_string(),
                        status,
                        now
                    ],
                )?;
                Ok::<_, StoreError>(tx.last_insert_rowid())
            })
            .await
            .unwrap()
    }

    async fn set_status(store: &Store, id: i64, status: &'static str) {
        store
            .write(move |tx| {
                tx.execute(
                    "UPDATE inputs SET status = ?2 WHERE id = ?1",
                    params![id, status],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    fn kv_rows(store: &Store) -> i64 {
        store
            .read_blocking(|c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT count(*) FROM kv WHERE key LIKE 'feishu_reaction:%'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn working_reaction_goes_on_when_picked_up_and_off_when_done() {
        let (_d, store) = setup().await;
        let rec = Arc::new(Rec::default());
        let mut r = Reactor::new(store.clone(), rec.clone(), ReactionConfig::default());
        let a = input(&store, "om_fake_a", "received", true).await;
        let _client = input(&store, "om_fake_client", "processing", false).await;
        r.pass().await.unwrap();
        assert!(
            rec.calls().is_empty(),
            "queued or not from the DM: nothing yet"
        );

        set_status(&store, a, "processing").await;
        r.pass().await.unwrap();
        r.pass().await.unwrap();
        assert_eq!(
            rec.calls(),
            vec![Call::Add("om_fake_a".into(), DEFAULT_WORKING_EMOJI.into())],
            "once, however many commits follow"
        );
        // Requeued for a retry: still being handled, the reaction stays.
        set_status(&store, a, "received").await;
        r.pass().await.unwrap();
        assert_eq!(rec.calls().len(), 1);
        set_status(&store, a, "processing").await;
        r.pass().await.unwrap();
        assert_eq!(rec.calls().len(), 1, "picked up again: not added twice");

        set_status(&store, a, "done").await;
        r.pass().await.unwrap();
        assert_eq!(
            rec.calls()[1],
            Call::Delete("om_fake_a".into(), "rc_fake_1".into())
        );
        assert_eq!(kv_rows(&store), 0);
        r.pass().await.unwrap();
        assert_eq!(rec.calls().len(), 2);
    }

    #[tokio::test]
    async fn a_done_emoji_replaces_it_and_a_restart_still_clears() {
        let (_d, store) = setup().await;
        let rec = Arc::new(Rec::default());
        let cfg = ReactionConfig {
            working: "OnIt".into(),
            done: Some("DONE".into()),
        };
        let a = input(&store, "om_fake_a", "processing", true).await;
        Reactor::new(store.clone(), rec.clone(), cfg.clone())
            .pass()
            .await
            .unwrap();
        // A new process (restart) finds the reaction in kv and takes it off once the run failed.
        set_status(&store, a, "failed").await;
        Reactor::new(store.clone(), rec.clone(), cfg)
            .pass()
            .await
            .unwrap();
        assert_eq!(
            rec.calls(),
            vec![
                Call::Add("om_fake_a".into(), "OnIt".into()),
                Call::Delete("om_fake_a".into(), "rc_fake_1".into()),
                Call::Add("om_fake_a".into(), "DONE".into()),
            ]
        );
        assert_eq!(kv_rows(&store), 0);
    }

    #[tokio::test]
    async fn a_failed_add_is_not_retried_and_blocks_nothing() {
        let (_d, store) = setup().await;
        let rec = Arc::new(Rec::default());
        *rec.fail_add.lock().unwrap() = true;
        let mut r = Reactor::new(store.clone(), rec.clone(), ReactionConfig::default());
        let a = input(&store, "om_fake_a", "processing", true).await;
        r.pass().await.unwrap();
        r.pass().await.unwrap();
        assert_eq!(rec.calls().len(), 1, "tried once");
        assert_eq!(kv_rows(&store), 0);
        set_status(&store, a, "done").await;
        r.pass().await.unwrap();
        assert_eq!(rec.calls().len(), 1, "nothing to take off");
    }
}
