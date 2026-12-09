//! Triage wiring: [`LaneTriageAgent`] makes the `triage` role's one-shot call through an ordinary lane,
//! and [`spawn_loop`] runs [`Triage::run_once`] whenever messages are pending (batching is the triage
//! module's: up to `batch` messages per call).
//!
//! The call goes through the dispatcher like any other run (12 §2: the hub runs no model loop), on the
//! work-domain lane [`TRIAGE_LANE`] with role `triage`, so the node starts the agent `roles.yaml` names
//! for it in the role's mode (one-shot = read-only, tools off where the agent allows, D22). The prompt is
//! a `system` input; the answer is the run's assistant text. A call abandoned by the triage timeout
//! withdraws its input if no run took it yet, so it does not run later for nobody.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::OptionalExtension;
use ut_protocol::api::types::{Domain, InputId, LaneId, Origin, OriginKind, RoleName};
use ut_protocol::api::views::ThreadKind;

use crate::config::roles::{ResolvedRole, RolesHandle};
use crate::feishu::openapi::BoxFut;
use crate::lane::{InputKind, InputPayload, LaneEvent, LaneSpec, Lanes};
use crate::store::{Store, StoreError};
use crate::triage::{Triage, TriageAgent, TriageConfig, TriageError};

/// The lane triage calls run on. Work domain: the batch is other people's messages, never `self/`.
pub const TRIAGE_LANE: &str = "task:triage";
/// Source of triage prompts in `inputs`.
const SOURCE: &str = "triage";

/// Polls this often for the run while the store is quiet (it also wakes on every commit).
const POLL: Duration = Duration::from_millis(500);

pub struct LaneTriageAgent {
    lanes: Lanes,
}

impl LaneTriageAgent {
    pub fn new(lanes: Lanes) -> Self {
        Self { lanes }
    }

    pub async fn ensure_lane(&self) -> Result<(), TriageError> {
        let mut spec = LaneSpec::new(
            TRIAGE_LANE,
            ThreadKind::Task,
            Domain::Work,
            RoleName::Triage,
        );
        spec.title = Some("分拣".to_owned());
        self.lanes
            .ensure(spec)
            .await
            .map(|_| ())
            .map_err(|e| TriageError::Agent(e.to_string()))
    }
}

/// Withdraws the input if the call is dropped before a run took it.
struct Withdraw {
    lanes: Lanes,
    input: Option<InputId>,
}

impl Drop for Withdraw {
    fn drop(&mut self) {
        if let Some(input) = self.input.take() {
            let lanes = self.lanes.clone();
            tokio::spawn(async move {
                let _ = lanes.withdraw(input).await;
            });
        }
    }
}

enum Seen {
    Waiting,
    Done(Option<String>),
    Failed(String),
}

fn check(store_conn: &rusqlite::Connection, input: i64) -> Result<Seen, StoreError> {
    let row: Option<(String, Option<String>, Option<String>)> = store_conn
        .query_row(
            "SELECT i.status, i.run_id, r.status FROM inputs i LEFT JOIN runs r ON r.id = i.run_id
             WHERE i.id = ?1",
            [input],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((input_status, run, run_status)) = row else {
        return Ok(Seen::Failed("triage input vanished".into()));
    };
    match (run, run_status.as_deref()) {
        (Some(run), Some("done")) => {
            let mut st = store_conn.prepare(
                "SELECT text FROM run_items WHERE run_id = ?1 AND kind = 'assistant' AND text IS NOT NULL
                 ORDER BY id",
            )?;
            let parts = st
                .query_map([&run], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(Seen::Done(Some(parts.join("\n"))))
        }
        (Some(_), Some("starting" | "running")) => Ok(Seen::Waiting),
        (Some(_), Some(other)) => Ok(Seen::Failed(format!("triage run ended {other}"))),
        _ => match input_status.as_str() {
            "received" | "processing" => Ok(Seen::Waiting),
            other => Ok(Seen::Failed(format!("triage input {other}"))),
        },
    }
}

impl TriageAgent for LaneTriageAgent {
    fn run<'a>(
        &'a self,
        _role: &'a ResolvedRole,
        prompt: &'a str,
    ) -> BoxFut<'a, Result<String, TriageError>> {
        Box::pin(async move {
            self.ensure_lane().await?;
            let key = format!("{}:{:08x}", crate::store::now_ms(), fastrand::u32(..));
            let posted = self
                .lanes
                .post(LaneEvent {
                    lane: LaneId(TRIAGE_LANE.to_owned()),
                    kind: InputKind::System,
                    source: SOURCE.to_owned(),
                    source_msg_id: key,
                    origin: Origin {
                        kind: OriginKind::System,
                        label: "分拣".to_owned(),
                    },
                    device: None,
                    payload: InputPayload {
                        text: prompt.to_owned(),
                        exclusive: true,
                        ..InputPayload::default()
                    },
                    not_before: None,
                })
                .await
                .map_err(|e| TriageError::Agent(e.to_string()))?;
            let id: i64 = posted
                .input
                .0
                .parse()
                .map_err(|_| TriageError::Agent("bad input id".into()))?;
            let mut guard = Withdraw {
                lanes: self.lanes.clone(),
                input: Some(posted.input),
            };
            let store = self.lanes.store().clone();
            let mut seq = store.subscribe_seq();
            loop {
                let seen = store
                    .read(move |c| check(c, id))
                    .await
                    .map_err(|e| TriageError::Agent(e.to_string()))?;
                match seen {
                    Seen::Waiting => {}
                    Seen::Done(text) => {
                        guard.input = None;
                        return text
                            .filter(|t| !t.trim().is_empty())
                            .ok_or_else(|| TriageError::Agent("triage run said nothing".into()));
                    }
                    Seen::Failed(why) => {
                        guard.input = None;
                        return Err(TriageError::Agent(why));
                    }
                }
                tokio::select! {
                    r = seq.changed() => if r.is_err() { return Err(TriageError::Agent("store closed".into())); },
                    () = tokio::time::sleep(POLL) => {}
                }
            }
        })
    }
}

fn pending(c: &rusqlite::Connection) -> Result<i64, StoreError> {
    Ok(c.query_row(
        "SELECT count(*) FROM messages WHERE triage_status = 'pending'",
        [],
        |r| r.get(0),
    )?)
}

/// Runs a pass when messages are pending (checked every few seconds and on commits), and at least
/// every `interval` (closing answered events needs no new message).
pub fn spawn_loop(
    store: Store,
    lanes: Lanes,
    roles: RolesHandle,
    cfg: TriageConfig,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    let agent = Arc::new(LaneTriageAgent::new(lanes));
    let triage = Triage::new(store.clone(), agent, roles, cfg);
    let check_every = interval.min(Duration::from_secs(5));
    tokio::spawn(async move {
        let mut last = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(check_every).await;
            let due = last.elapsed() >= interval;
            let waiting = store.read(pending).await.unwrap_or(0) > 0;
            if !due && !waiting {
                continue;
            }
            last = tokio::time::Instant::now();
            match triage.run_once().await {
                Ok(r) if r.messages > 0 || r.events_done > 0 => tracing::info!(
                    messages = r.messages,
                    open = r.events_open,
                    done = r.events_done,
                    floor = r.events_floor,
                    gave_up = r.gave_up,
                    "triage pass"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "triage pass failed; backing off"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreOptions;

    fn roles_resolved() -> ResolvedRole {
        crate::config::roles::RoleTable::defaults().resolve(RoleName::Triage)
    }

    async fn setup() -> (tempfile::TempDir, Store, LaneTriageAgent) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let agent = LaneTriageAgent::new(Lanes::new(store.clone()));
        (dir, store, agent)
    }

    /// Plays the dispatcher + node: takes the newest triage input into a run that ends `status`.
    async fn answer(store: &Store, status: &'static str, text: &'static str) {
        loop {
            let done = store
                .write(move |tx| {
                    let id: Option<i64> = tx
                        .query_row(
                            "SELECT id FROM inputs WHERE lane = ?1 AND status = 'received' ORDER BY id DESC LIMIT 1",
                            [TRIAGE_LANE],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let Some(id) = id else { return Ok::<_, StoreError>(false) };
                    let run = format!("r_test_{id}");
                    tx.execute(
                        "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                         VALUES (?1, ?2, 1, 'system', '分拣', 'triage', '{}', ?3, 0)",
                        rusqlite::params![run, TRIAGE_LANE, status],
                    )?;
                    tx.execute(
                        "UPDATE inputs SET status = 'processing', run_id = ?2 WHERE id = ?1",
                        rusqlite::params![id, run],
                    )?;
                    tx.execute(
                        "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, text)
                         VALUES (?1, ?2, 'i1', 'assistant', 'done', 0, ?3)",
                        rusqlite::params![TRIAGE_LANE, run, text],
                    )?;
                    Ok(true)
                })
                .await
                .unwrap();
            if done {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn the_answer_is_the_runs_assistant_text() {
        let (_d, store, agent) = setup().await;
        let role = roles_resolved();
        let call = agent.run(&role, "batch prompt");
        let (out, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(call, answer(&store, "done", "{\"events\":[]}"))
        })
        .await
        .unwrap();
        assert_eq!(out.unwrap(), "{\"events\":[]}");
    }

    #[tokio::test]
    async fn a_failed_run_is_an_agent_error() {
        let (_d, store, agent) = setup().await;
        let role = roles_resolved();
        let (out, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(agent.run(&role, "p"), answer(&store, "failed", ""))
        })
        .await
        .unwrap();
        assert!(matches!(out, Err(TriageError::Agent(_))));
    }

    #[tokio::test]
    async fn an_abandoned_call_withdraws_its_input() {
        let (_d, store, agent) = setup().await;
        let role = roles_resolved();
        let _ = tokio::time::timeout(Duration::from_millis(300), agent.run(&role, "p")).await;
        let status = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s: String = store
                    .read(|c| {
                        Ok::<_, StoreError>(c.query_row(
                            "SELECT status FROM inputs WHERE lane = ?1",
                            [TRIAGE_LANE],
                            |r| r.get(0),
                        )?)
                    })
                    .await
                    .unwrap();
                if s != "received" {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(status, "withdrawn");
    }
}
