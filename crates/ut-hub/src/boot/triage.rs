//! Triage wiring: [`NodeTriageAgent`] makes the `triage` role's call as a node one-shot
//! ([`NodeHub::one_shot`]), and [`spawn_loop`] runs [`Triage::run_once`] whenever messages are pending
//! (batching is the triage module's: up to `batch` messages per call).
//!
//! The batch is other people's messages, i.e. untrusted text (D22, 12 §2.3): the call is a fresh one-shot
//! each time (no session carried from batch to batch), with no MCP bridge and no bridge token, in an empty
//! temporary directory; on `claude-agent-acp` native tools are really off (`tools: []`,
//! `strictMcpConfig: true`, `settingSources: []`). If the owner points `triage` at agy or pi in
//! `roles.yaml`, those can't switch their tools off: the call runs with them on, and the audit run says
//! so (`runs.native_tools_open`). Nothing of `self/` is in the prompt, and with no bridge no tool can
//! fetch it.
//!
//! Each call leaves one finished run on [`TRIAGE_LANE`] for the record (who ran it, on which node, the
//! answer, the tools mark). It is written after the answer, never `running`, so the dispatcher and the
//! seat ticker never see it.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use ut_protocol::api::types::{AgentSpec, Domain, RoleName};
use ut_protocol::api::views::ThreadKind;

use crate::config::roles::{ResolvedRole, RolesHandle};
use crate::feishu::openapi::BoxFut;
use crate::lane::{LaneSpec, Lanes};
use crate::node::{NodeHub, OneShotReply};
use crate::store::{Store, StoreError, ids, now_ms};
use crate::triage::{Triage, TriageAgent, TriageConfig, TriageError};
use ut_protocol::api::roles::AgentChoice;

/// The lane the triage audit runs are recorded on. Work domain: the batch is other people's messages.
pub const TRIAGE_LANE: &str = "task:triage";
/// `origin_label` of the audit runs.
const LABEL: &str = "分拣";

/// Where a one-shot goes (the node link in the hub; a fake in tests).
pub trait OneShotPort: Send + Sync {
    fn one_shot(
        &self,
        agent: AgentSpec,
        prompt: String,
        timeout: Duration,
    ) -> BoxFut<'_, Result<OneShotReply, String>>;
}

impl OneShotPort for NodeHub {
    fn one_shot(
        &self,
        agent: AgentSpec,
        prompt: String,
        timeout: Duration,
    ) -> BoxFut<'_, Result<OneShotReply, String>> {
        Box::pin(async move {
            NodeHub::one_shot(self, RoleName::Triage, agent, prompt, None, timeout)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

pub struct NodeTriageAgent {
    lanes: Lanes,
    port: Arc<dyn OneShotPort>,
    timeout: Duration,
}

/// Resolve a role while keeping `other_than_producer` away from the producer.
fn agent_of(role: &ResolvedRole) -> AgentSpec {
    AgentSpec {
        agent: match &role.agent {
            AgentChoice::Fixed(a) => a.clone(),
            AgentChoice::OtherThanProducer(o) => o
                .other_than_producer
                .iter()
                .find(|candidate| candidate.0 != "agy")
                .cloned()
                .or_else(|| o.other_than_producer.first().cloned())
                .unwrap_or_else(|| "agy".into()),
        },
        model: role.model.clone(),
        thinking: None,
    }
}

impl NodeTriageAgent {
    pub fn new(lanes: Lanes, port: Arc<dyn OneShotPort>, timeout: Duration) -> Self {
        Self {
            lanes,
            port,
            timeout,
        }
    }

    async fn ensure_lane(&self) -> Result<(), TriageError> {
        let mut spec = LaneSpec::new(
            TRIAGE_LANE,
            ThreadKind::Task,
            Domain::Work,
            RoleName::Triage,
        );
        spec.title = Some(LABEL.to_owned());
        self.lanes
            .ensure(spec)
            .await
            .map(|_| ())
            .map_err(|e| TriageError::Agent(e.to_string()))
    }

    /// One finished run on [`TRIAGE_LANE`]: the record of this call.
    async fn record(
        &self,
        agent: &AgentSpec,
        started_at: i64,
        result: &Result<OneShotReply, String>,
    ) -> Result<(), TriageError> {
        let agent_json =
            serde_json::to_string(agent).map_err(|e| TriageError::Agent(e.to_string()))?;
        let (status, node, text, open, why) = match result {
            Ok(r) => (
                "done",
                Some(r.node.0.clone()),
                Some(r.output.clone()),
                r.native_tools_open,
                None,
            ),
            Err(e) => ("failed", None, None, false, Some(e.clone())),
        };
        if open {
            tracing::info!(agent = %agent.agent.0, "triage ran with the agent's native tools on (D22)");
        }
        let run = ids::new_run_id();
        self.lanes
            .store()
            .write(move |tx| {
                let now = tx.now();
                // `origin_kind = system`: started by the hub. No bridge token exists for it, so the
                // scope that kind would get (`SelfScope::Item`) grants nothing here.
                tx.execute(
                    "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, node_id,
                                      status, stop_reason, started_at, ended_at, native_tools_open)
                     VALUES (?1, ?2, 1, 'system', ?3, 'triage', ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![run, TRIAGE_LANE, LABEL, agent_json, node, status, why, started_at, now, open],
                )?;
                if let Some(text) = text {
                    tx.execute(
                        "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, author_json, text)
                         VALUES (?1, ?2, 'oneshot', 'assistant', 'done', ?3, ?4, ?5, ?6)",
                        params![TRIAGE_LANE, run, started_at, now, agent_json, text],
                    )?;
                }
                Ok::<_, StoreError>(())
            })
            .await
            .map_err(|e| TriageError::Agent(e.to_string()))
    }
}

impl TriageAgent for NodeTriageAgent {
    fn run<'a>(
        &'a self,
        role: &'a ResolvedRole,
        prompt: &'a str,
    ) -> BoxFut<'a, Result<String, TriageError>> {
        Box::pin(async move {
            self.ensure_lane().await?;
            let agent = agent_of(role);
            let started_at = now_ms();
            let result = self
                .port
                .one_shot(agent.clone(), prompt.to_owned(), self.timeout)
                .await;
            if let Err(e) = self.record(&agent, started_at, &result).await {
                tracing::warn!(error = %e, "recording the triage run failed");
            }
            let reply = result.map_err(TriageError::Agent)?;
            Some(reply.output)
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| TriageError::Agent("triage call said nothing".into()))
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
    port: Arc<dyn OneShotPort>,
    roles: RolesHandle,
    cfg: TriageConfig,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    let agent = Arc::new(NodeTriageAgent::new(lanes, port, cfg.agent_timeout));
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

/// Hot-reloading triage loop driven by [`crate::boot::runtime_settings::RuntimeSettings`].
pub fn spawn_loop_with_settings(
    store: Store,
    lanes: Lanes,
    port: Arc<dyn OneShotPort>,
    roles: RolesHandle,
    cfg: TriageConfig,
    mut rt_rx: tokio::sync::watch::Receiver<crate::boot::runtime_settings::RuntimeSettings>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let agent = Arc::new(NodeTriageAgent::new(lanes, port, cfg.agent_timeout));
    let triage = Triage::new(store.clone(), agent, roles, cfg);
    tokio::spawn(async move {
        let mut last = tokio::time::Instant::now();
        loop {
            if *shutdown.borrow() {
                return;
            }
            let rt = rt_rx.borrow_and_update().clone();
            if !rt.triage_enabled {
                tokio::select! {
                    res = rt_rx.changed() => {
                        if res.is_err() {
                            return;
                        }
                    }
                    _ = shutdown.changed() => return,
                }
                continue;
            }
            let interval = rt.triage_interval.max(Duration::from_secs(10));
            let check_every = interval.min(Duration::from_secs(5));
            tokio::select! {
                () = tokio::time::sleep(check_every) => {}
                res = rt_rx.changed() => {
                    if res.is_err() {
                        return;
                    }
                    continue;
                }
                _ = shutdown.changed() => return,
            }
            let rt = rt_rx.borrow().clone();
            if !rt.triage_enabled {
                continue;
            }
            let due = last.elapsed() >= rt.triage_interval.max(Duration::from_secs(10));
            let waiting = store.read(pending).await.unwrap_or(0) > 0;
            if !due && !waiting {
                continue;
            }
            last = tokio::time::Instant::now();
            match triage
                .run_once_with_overrides(rt.triage_batch, rt.effective_tz_offset_min())
                .await
            {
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
    use std::sync::Mutex;

    use super::*;
    use crate::store::StoreOptions;
    use ut_protocol::api::types::DeviceId;

    /// Records what was asked; answers with a fixed reply.
    struct FakePort {
        reply: Result<OneShotReply, String>,
        asked: Mutex<Vec<(AgentSpec, String)>>,
    }

    impl OneShotPort for FakePort {
        fn one_shot(
            &self,
            agent: AgentSpec,
            prompt: String,
            _timeout: Duration,
        ) -> BoxFut<'_, Result<OneShotReply, String>> {
            self.asked.lock().unwrap().push((agent, prompt));
            let r = self.reply.clone();
            Box::pin(async move { r })
        }
    }

    fn reply(output: &str, open: bool) -> Result<OneShotReply, String> {
        Ok(OneShotReply {
            output: output.to_owned(),
            node: DeviceId::from("node-fake-1"),
            native_tools_open: open,
            cost_usd: None,
        })
    }

    fn setup(
        reply: Result<OneShotReply, String>,
    ) -> (tempfile::TempDir, Store, Arc<FakePort>, NodeTriageAgent) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let port = Arc::new(FakePort {
            reply,
            asked: Mutex::new(Vec::new()),
        });
        let agent = NodeTriageAgent::new(
            Lanes::new(store.clone()),
            port.clone(),
            Duration::from_secs(5),
        );
        (dir, store, port, agent)
    }

    fn role() -> ResolvedRole {
        crate::config::roles::RoleTable::defaults().resolve(RoleName::Triage)
    }

    async fn runs(store: &Store) -> Vec<(String, String, Option<String>, bool, i64)> {
        store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT r.status, r.origin_kind, r.node_id, r.native_tools_open,
                            (SELECT count(*) FROM run_items i WHERE i.run_id = r.id)
                     FROM runs r WHERE r.lane = ?1",
                )?;
                let v = st
                    .query_map([TRIAGE_LANE], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, StoreError>(v)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn one_shot_answer_is_the_output_and_leaves_a_finished_run() {
        let (_d, store, port, agent) = setup(reply("{\"events\":[]}", false));
        let out = agent.run(&role(), "batch prompt").await.unwrap();
        assert_eq!(out, "{\"events\":[]}");
        let asked = port.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, agent_of(&role()), "the triage role's agent");
        assert_eq!(asked[0].1, "batch prompt");
        let r = runs(&store).await;
        assert_eq!(
            r,
            vec![(
                "done".into(),
                "system".into(),
                Some("node-fake-1".into()),
                false,
                1
            )]
        );
        // Never a live run on the lane: no input for the dispatcher, no bridge token for MCP.
        let (inputs, tokens): (i64, i64) = store
            .read(|c| {
                Ok::<_, StoreError>((
                    c.query_row("SELECT count(*) FROM inputs", [], |r| r.get(0))?,
                    c.query_row("SELECT count(*) FROM bridge_tokens", [], |r| r.get(0))?,
                ))
            })
            .await
            .unwrap();
        assert_eq!((inputs, tokens), (0, 0));
        // Triage digests belong in `runs`/`run_items` and `events`, never in `deliveries`
        // (which backs `WaitingKind::NotInstalled` for pending code builds).
        let deliveries_count: i64 = store
            .read(|c| {
                c.query_row("SELECT count(*) FROM deliveries", [], |r| r.get(0))
                    .map_err(StoreError::from)
            })
            .await
            .unwrap();
        assert_eq!(deliveries_count, 0);
    }

    #[tokio::test]
    async fn agents_that_keep_their_tools_are_run_and_marked() {
        let (_d, store, _port, agent) = setup(reply("{\"events\":[]}", true));
        agent.run(&role(), "p").await.unwrap();
        assert!(runs(&store).await[0].3, "native_tools_open recorded");
    }

    #[tokio::test]
    async fn a_failed_call_is_an_agent_error_and_recorded() {
        let (_d, store, _port, agent) = setup(Err("no online node has a ready claude".into()));
        assert!(matches!(
            agent.run(&role(), "p").await,
            Err(TriageError::Agent(_))
        ));
        let r = runs(&store).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "failed");
        let (_d, _s, _p, agent) = setup(reply("  ", false));
        assert!(agent.run(&role(), "p").await.is_err(), "empty answer");
    }
}
