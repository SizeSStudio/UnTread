//! Light-role one-shot calls on a node (12 §2.3, §3.1, D22): `NodeCmd::OneShot`, answered by the
//! command result. Not a run on a lane: the node starts the agent in an empty temporary directory with no
//! MCP servers and (for `claude-agent-acp`) native tools off (`tools: []`, `strictMcpConfig`,
//! `settingSources: []`); no bridge token is issued, so nothing in the call can reach `self/` or any
//! other hub tool. An agent that can't switch its tools off (agy, pi) runs with them on and the result
//! says so (`native_tools_open`), which the caller records.

use std::time::Duration;

use tokio::sync::oneshot;
use ut_protocol::api::types::{AgentSpec, DeviceId, RoleName};
use ut_protocol::api::views::DiffPayload;
use ut_protocol::node::{CommandOutcome, DiffRequest, NodeCmd, OneShot};

use super::{NodeHub, Pending, lock};
use crate::store::now_ms;

/// What the node answered.
#[derive(Debug, Clone, PartialEq)]
pub struct OneShotReply {
    pub output: String,
    pub node: DeviceId,
    /// D22: the agent ran with its native tools on (it can't switch them off).
    pub native_tools_open: bool,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OneShotError {
    #[error("no online node has a ready {0}")]
    NoNode(String),
    #[error("the node link dropped the call")]
    Unreachable,
    #[error("the node refused: {0}")]
    Refused(String),
    #[error("no answer in time")]
    Timeout,
}

/// Removes the waiter when the call ends or its future is dropped (the caller's own timeout).
struct Forget<'a> {
    hub: &'a NodeHub,
    call_id: String,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        lock(&self.hub.inner.one_shots).remove(&self.call_id);
        lock(&self.hub.inner.pending).retain(
            |_, c| !matches!(&c.what, Pending::OneShot { call_id, .. } if *call_id == self.call_id),
        );
    }
}

impl NodeHub {
    /// One prompt to `agent` for `role` on the best online node that has it ready, answered within
    /// `timeout`. `output_schema` asks the agent for JSON of that shape.
    pub async fn one_shot(
        &self,
        role: RoleName,
        agent: AgentSpec,
        prompt: String,
        output_schema: Option<serde_json::Value>,
        timeout: Duration,
    ) -> Result<OneShotReply, OneShotError> {
        let node = super::launch::pick_node_for(self, &agent)
            .await
            .ok_or_else(|| OneShotError::NoNode(agent.agent.0.clone()))?;
        let call_id = format!("os_{}_{:08x}", now_ms(), fastrand::u32(..));
        let (tx, rx) = oneshot::channel();
        lock(&self.inner.one_shots).insert(call_id.clone(), tx);
        let _forget = Forget {
            hub: self,
            call_id: call_id.clone(),
        };
        let deadline = now_ms() + i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX / 2);
        let cmd = NodeCmd::OneShot(OneShot {
            call_id: call_id.clone(),
            role,
            agent,
            prompt,
            data: Vec::new(),
            output_schema,
        });
        if !self.send_cmd(&node, cmd, Pending::OneShot { call_id, deadline }) {
            return Err(OneShotError::Unreachable);
        }
        match tokio::time::timeout(timeout, rx).await {
            Err(_) => Err(OneShotError::Timeout),
            Ok(Err(_)) => Err(OneShotError::Unreachable),
            Ok(Ok(outcome)) => match outcome {
                CommandOutcome::OneShot {
                    output,
                    cost_usd,
                    native_tools_unrestricted,
                    ..
                } => Ok(OneShotReply {
                    output,
                    node,
                    native_tools_open: native_tools_unrestricted,
                    cost_usd,
                }),
                CommandOutcome::Rejected { reason } => Err(OneShotError::Refused(reason)),
                CommandOutcome::Failed { class, message } => {
                    Err(OneShotError::Refused(format!("{class:?}: {message}")))
                }
                CommandOutcome::Unsupported { reason } => {
                    Err(OneShotError::Refused(reason.unwrap_or_else(|| {
                        "one-shot not supported by this node".into()
                    })))
                }
                other => Err(OneShotError::Refused(format!(
                    "unexpected answer {other:?}"
                ))),
            },
        }
    }

    /// The command result for a one-shot: hand it to the waiting caller (if it is still waiting).
    pub(super) fn one_shot_answered(&self, call_id: &str, outcome: CommandOutcome) {
        if let Some(tx) = lock(&self.inner.one_shots).remove(call_id) {
            let _ = tx.send(outcome);
        }
    }

    /// Sends a single request/response `NodeCmd` to `node` and awaits its `CommandOutcome`.
    pub(crate) async fn rpc_node_cmd(
        &self,
        node: &DeviceId,
        cmd: NodeCmd,
        timeout: Duration,
    ) -> Option<CommandOutcome> {
        let call_id = format!("rpc_{}_{:08x}", now_ms(), fastrand::u32(..));
        let (tx, rx) = oneshot::channel();
        lock(&self.inner.one_shots).insert(call_id.clone(), tx);
        let _forget = Forget {
            hub: self,
            call_id: call_id.clone(),
        };
        let deadline = now_ms() + i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX / 2);
        if !self.send_cmd(node, cmd, Pending::OneShot { call_id, deadline }) {
            return None;
        }
        tokio::time::timeout(timeout, rx)
            .await
            .ok()
            .and_then(Result::ok)
    }

    /// Queries a live working-directory git diff on `preferred_node` (or the seat holder / first online node).
    pub async fn git_diff(
        &self,
        preferred_node: Option<DeviceId>,
        req: DiffRequest,
        timeout: Duration,
    ) -> Option<DiffPayload> {
        let target = preferred_node
            .filter(|n| self.online(n))
            .or_else(|| lock(&self.inner.holder).clone().filter(|h| self.online(h)))
            .or_else(|| lock(&self.inner.links).keys().next().cloned())?;
        match self
            .rpc_node_cmd(&target, NodeCmd::GitDiff(req), timeout)
            .await
        {
            Some(CommandOutcome::Diff(diff)) => Some(diff),
            _ => None,
        }
    }

    /// Asks a node to restore a working directory to a local `refs/ut/snap/...` snapshot (with an
    /// automatic pre-rewind undo backup snapshot).
    pub async fn restore_snapshot(
        &self,
        preferred_node: Option<DeviceId>,
        path: String,
        lane: ut_protocol::api::types::LaneId,
        snapshot_ref: String,
        timeout: Duration,
    ) -> Result<Option<String>, String> {
        let target = preferred_node
            .filter(|n| self.online(n))
            .or_else(|| lock(&self.inner.holder).clone().filter(|h| self.online(h)))
            .or_else(|| lock(&self.inner.links).keys().next().cloned())
            .ok_or_else(|| "没有在线节点可以还原快照".to_owned())?;
        match self
            .rpc_node_cmd(
                &target,
                NodeCmd::RestoreSnapshot {
                    path,
                    lane,
                    snapshot_ref,
                },
                timeout,
            )
            .await
        {
            Some(CommandOutcome::SnapshotRestored { backup_ref }) => Ok(backup_ref),
            Some(CommandOutcome::Failed { message, .. }) => Err(message),
            Some(CommandOutcome::Rejected { reason }) => Err(reason),
            Some(CommandOutcome::Unsupported { reason }) => {
                Err(reason.unwrap_or_else(|| "当前节点版本暂不支持快照还原".to_owned()))
            }
            Some(other) => Err(format!("节点返回异常结果：{other:?}")),
            None => Err("还原快照超时或节点离线".to_owned()),
        }
    }

    /// Discovers local native CLI sessions on one connected node (or across all online nodes when
    /// `preferred_node` is `None`). Read-only and redacted on the node side.
    pub async fn list_external_sessions(
        &self,
        preferred_node: Option<DeviceId>,
        agent: Option<ut_protocol::api::types::AgentId>,
        cwd: Option<String>,
        limit: Option<u32>,
        timeout: Duration,
    ) -> Result<Vec<ut_protocol::api::views::ExternalSessionSummary>, String> {
        let targets: Vec<DeviceId> = match preferred_node {
            Some(n) => {
                if self.online(&n) {
                    vec![n]
                } else {
                    return Err("目标节点当前离线".to_owned());
                }
            }
            None => {
                let mut list: Vec<DeviceId> = lock(&self.inner.links).keys().cloned().collect();
                if let Some(holder) = lock(&self.inner.holder).clone()
                    && let Some(pos) = list.iter().position(|n| n == &holder)
                {
                    let h = list.remove(pos);
                    list.insert(0, h);
                }
                if list.is_empty() {
                    return Ok(Vec::new());
                }
                list
            }
        };
        let mut all = Vec::new();
        for target in targets {
            let cmd = NodeCmd::ListExternalSessions {
                agent: agent.clone(),
                cwd: cwd.clone(),
                limit,
            };
            if let Some(CommandOutcome::ExternalSessions { mut sessions }) =
                self.rpc_node_cmd(&target, cmd, timeout).await
            {
                for s in &mut sessions {
                    if s.node.is_none() {
                        s.node = Some(target.clone());
                    }
                }
                all.extend(sessions);
            }
        }
        all.sort_by(|a, b| {
            b.updated_at
                .unwrap_or(0)
                .cmp(&a.updated_at.unwrap_or(0))
                .then_with(|| a.session_ref.cmp(&b.session_ref))
        });
        let cap = limit.unwrap_or(30).clamp(1, 100) as usize;
        all.truncate(cap);
        Ok(all)
    }
}
