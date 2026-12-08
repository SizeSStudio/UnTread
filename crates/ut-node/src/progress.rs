//! §4.7 Progress tracking & context-exhaustion session rollover.
//!
//! S0 P2 measured that `agy 1.5.25` returns `-32601` for `session/compact` and `/compact` does NOT
//! reduce `usage_update.used`. Therefore §4.7 cannot rely on in-place compaction for `agy`:
//! when context usage reaches the rollover threshold (or `StopReason::MaxTokens`), the node
//! preserves the lane's [`ProgressRecord`] (goal, done, next, constraints) + long-term rules,
//! opens a **fresh ACP session**, re-injects rules + progress at session level, and continues
//! seamlessly without losing the goal.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use ut_protocol::api::types::{LaneId, TsMs};
use ut_protocol::api::views::ProgressView;
use ut_protocol::node::{Injection, SessionMode};

use crate::acp::AcpError;
use crate::acp::patch::AgentPatch;
use crate::acp::session::{Lane, PermissionPolicy, SessionSpec};
use crate::rules::build_session_persona;

/// Default context fill ratio (85%) at which a lane rolls over to a fresh session.
pub const DEFAULT_ROLLOVER_THRESHOLD: f64 = 0.85;

/// Node-side mirror of a lane's §4.7 progress record (canonical copy lives on hub; updated via
/// `untread.progress_update` MCP calls or hub `Injection`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressRecord {
    pub lane: LaneId,
    pub version: u32,
    pub goal: String,
    pub done: String,
    pub next: String,
    pub constraints: String,
    pub updated_at: TsMs,
}

impl ProgressRecord {
    pub fn new(
        lane: LaneId,
        goal: impl Into<String>,
        done: impl Into<String>,
        next: impl Into<String>,
        constraints: impl Into<String>,
    ) -> Self {
        Self {
            lane,
            version: 1,
            goal: goal.into(),
            done: done.into(),
            next: next.into(),
            constraints: constraints.into(),
            updated_at: now_ms(),
        }
    }

    pub fn from_view(v: &ProgressView) -> Self {
        Self {
            lane: v.lane.clone(),
            version: v.version,
            goal: v.goal.clone(),
            done: v.done.clone(),
            next: v.next.clone(),
            constraints: v.constraints.clone(),
            updated_at: v.updated_at,
        }
    }

    /// Apply an update payload from `untread.progress_update` MCP tool arguments.
    pub fn apply_mcp_args(&mut self, args: &serde_json::Value) {
        if let Some(g) = args.get("goal").and_then(|v| v.as_str()) {
            self.goal = g.to_string();
        }
        if let Some(d) = args.get("done").and_then(|v| v.as_str()) {
            self.done = d.to_string();
        }
        if let Some(n) = args.get("next").and_then(|v| v.as_str()) {
            self.next = n.to_string();
        }
        if let Some(c) = args.get("constraints").and_then(|v| v.as_str()) {
            self.constraints = c.to_string();
        }
        self.version = self.version.saturating_add(1);
        self.updated_at = now_ms();
    }

    /// Render a deterministic Markdown progress block for session-level injection.
    pub fn render_block(&self) -> String {
        format!(
            "## Task Progress (v{})\n\
             - Goal: {}\n\
             - Done: {}\n\
             - Next: {}\n\
             - Constraints: {}",
            self.version, self.goal, self.done, self.next, self.constraints
        )
    }
}

/// Configuration for context usage monitoring and rollover.
#[derive(Debug, Clone, Copy)]
pub struct RolloverConfig {
    /// Context fill ratio (`used / size`) above which rollover is triggered.
    pub threshold_ratio: f64,
    /// Minimum absolute token count before ratio-based rollover triggers (avoids tiny test windows
    /// when `size` is unset).
    pub min_used_tokens: u64,
}

impl Default for RolloverConfig {
    fn default() -> Self {
        Self {
            threshold_ratio: DEFAULT_ROLLOVER_THRESHOLD,
            min_used_tokens: 1,
        }
    }
}

impl RolloverConfig {
    /// Return `true` when the lane should roll over (or compact) before the next turn.
    pub fn needs_rollover(
        &self,
        context_used: Option<u64>,
        context_size: Option<u64>,
        stop_reason: Option<&str>,
    ) -> bool {
        if matches!(stop_reason, Some("max_tokens")) {
            return true;
        }
        if let (Some(used), Some(size)) = (context_used, context_size)
            && size > 0
            && used >= self.min_used_tokens
        {
            return (used as f64 / size as f64) >= self.threshold_ratio;
        }
        false
    }
}

/// Outcome of [`rollover_or_compact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RolloverOutcome {
    /// Context still well within budget; no action needed.
    NotNeeded,
    /// Agent supports real `session/compact` and `context_used` dropped; re-injected rules & progress.
    CompactedAndReinjected {
        session_id: String,
        used_before: Option<u64>,
        used_after: Option<u64>,
    },
    /// Opened a brand-new ACP session with re-injected rules, persona, goal & progress (always used
    /// for `agy` since `session/compact` returns `-32601` and `/compact` does not lower usage).
    RolledOverToNewSession {
        old_session_id: String,
        new_session_id: String,
        injected_persona: String,
    },
}

/// Keep a lane's context healthy without losing goal or rules (12 §4.3, §4.7, S0 finding #3).
///
/// - When `force` is false, checks [`RolloverConfig::needs_rollover`] first.
/// - If the agent advertises real compaction (`capabilities.compact == true`), attempts
///   `session/compact` and verifies `context_used` actually decreased; if so, sends a light
///   re-injection turn with rules + progress.
/// - Otherwise (including `agy`, where `capabilities.compact == false`), starts a brand-new ACP
///   session (`session/new`) with full session-level injection of persona + long-term rules +
///   goal + progress (`ProgressRecord`), replacing `lane` in-place.
#[allow(clippy::too_many_arguments)]
pub async fn rollover_or_compact<F>(
    lane: &mut Lane,
    base_injection: &Injection,
    base_spec: &SessionSpec,
    mode: SessionMode,
    model: Option<&str>,
    rules_text: Option<&str>,
    progress: Option<&ProgressRecord>,
    config: RolloverConfig,
    last_stop_reason: Option<&str>,
    force: bool,
    mut make_patch: F,
) -> Result<RolloverOutcome, AcpError>
where
    F: FnMut() -> AgentPatch,
{
    if !force && !config.needs_rollover(lane.context_used, lane.context_size, last_stop_reason) {
        return Ok(RolloverOutcome::NotNeeded);
    }

    let caps = lane.capabilities(true);
    let injected_persona = build_session_persona(base_injection, rules_text, progress);

    // Path A: agent supports real compaction (NOT agy).
    if caps.compact && !matches!(last_stop_reason, Some("max_tokens")) {
        let used_before = lane.context_used;
        if let Ok(res) = lane.compact(None).await {
            let via_rpc = res.get("via").and_then(|v| v.as_str()) == Some("session/compact");
            let used_after = lane.context_used;
            let actually_shrank = match (used_before, used_after) {
                (Some(b), Some(a)) => a < b,
                _ => via_rpc,
            };
            if via_rpc && actually_shrank {
                // Re-inject rules + goal + progress right after compaction (12 §4.3, §4.7).
                let reinject_prompt = format!(
                    "Context was compacted. Re-attaching active rules and task progress:\n\n{injected_persona}\n\nAcknowledge briefly and stay aligned with Next."
                );
                let _ = lane
                    .prompt_blocks(
                        vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                            agent_client_protocol::v1::schema::TextContent::new(reinject_prompt),
                        )],
                        PermissionPolicy::Reject,
                        Duration::from_secs(30),
                    )
                    .await;
                return Ok(RolloverOutcome::CompactedAndReinjected {
                    session_id: lane.session_id.clone(),
                    used_before,
                    used_after,
                });
            }
        }
    }

    // Path B: new-session continuation (always taken for agy, or when compaction did not reduce usage).
    let old_session_id = lane.session_id.clone();
    let new_spec = SessionSpec {
        cwd: base_spec.cwd.clone(),
        mcp_servers: base_spec.mcp_servers.clone(),
        persona: Some(injected_persona.clone()),
    };

    // Start a fresh session in a clean agent process so old context memory is completely reset.
    let mut fresh = Lane::connect(make_patch(), &new_spec.cwd).await?;
    fresh.new_session(&new_spec).await?;
    let _ = fresh.apply_session_mode(mode).await;
    let _ = fresh.apply_model(model).await;
    let new_session_id = fresh.session_id.clone();

    let old_lane = std::mem::replace(lane, fresh);
    old_lane.shutdown().await;

    Ok(RolloverOutcome::RolledOverToNewSession {
        old_session_id,
        new_session_id,
        injected_persona,
    })
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as TsMs)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn progress_record_updates_from_mcp_args_and_renders() {
        let mut p = ProgressRecord::new(
            LaneId("console:main".into()),
            "Ship v0.30 S1",
            "PR 1-3 done",
            "Implement §4.7 rollover",
            "No unsafe code",
        );
        assert_eq!(p.version, 1);
        p.apply_mcp_args(&json!({
            "done": "PR 1-4 done",
            "next": "Implement PR 5 relay link"
        }));
        assert_eq!(p.version, 2);
        let block = p.render_block();
        assert!(block.contains("Ship v0.30 S1"));
        assert!(block.contains("PR 1-4 done"));
        assert!(block.contains("Implement PR 5 relay link"));
        assert!(block.contains("No unsafe code"));
    }

    #[test]
    fn rollover_config_detects_threshold_and_max_tokens() {
        let cfg = RolloverConfig::default();
        assert!(!cfg.needs_rollover(Some(500), Some(1000), Some("end_turn")));
        assert!(cfg.needs_rollover(Some(850), Some(1000), Some("end_turn")));
        assert!(cfg.needs_rollover(Some(100), Some(1000), Some("max_tokens")));
        assert!(!cfg.needs_rollover(None, None, Some("end_turn")));
    }
}
