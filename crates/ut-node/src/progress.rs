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
use crate::acp::patch::{AgentPatch, ToolPolicy};
use crate::acp::session::{Lane, PermissionPolicy, SessionSpec};
use crate::rules::{D23_READ_ONLY_AUDIT_SUFFIX, build_session_persona};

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

    /// Seed a [`ProgressRecord`] from a hub-provided [`Injection`].
    ///
    /// Prefers the structured `injection.progress` (`ProgressView`) field when present; falls back
    /// to parsing a `## Task Progress` / `## Progress` Markdown block in `resume_context` / `system`
    /// for backwards compatibility.
    pub fn from_injection(lane: LaneId, injection: &Injection) -> Option<Self> {
        if let Some(ref view) = injection.progress {
            let mut rec = Self::from_view(view);
            if rec.lane.0.is_empty() {
                rec.lane = lane;
            }
            return Some(rec);
        }
        for source in [
            injection.resume_context.as_deref().unwrap_or(""),
            injection.system.as_str(),
        ] {
            if let Some(rec) = Self::parse_markdown_block(&lane, source) {
                return Some(rec);
            }
        }
        None
    }

    /// Parse a structured JSON response (e.g. from `untread.progress_get` or `untread.progress_update`).
    pub fn from_json_value(lane: LaneId, v: &serde_json::Value) -> Option<Self> {
        let obj = v.get("progress").unwrap_or(v);
        let goal = obj.get("goal").and_then(|x| x.as_str()).unwrap_or("");
        let done = obj.get("done").and_then(|x| x.as_str()).unwrap_or("");
        let next = obj.get("next").and_then(|x| x.as_str()).unwrap_or("");
        let constraints = obj
            .get("constraints")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        if goal.is_empty() && done.is_empty() && next.is_empty() && constraints.is_empty() {
            return None;
        }
        let version = obj
            .get("version")
            .and_then(|x| x.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1);
        Some(Self {
            lane,
            version,
            goal: goal.to_string(),
            done: done.to_string(),
            next: next.to_string(),
            constraints: constraints.to_string(),
            updated_at: now_ms(),
        })
    }

    fn parse_markdown_block(lane: &LaneId, text: &str) -> Option<Self> {
        let mut goal = String::new();
        let mut done = String::new();
        let mut next = String::new();
        let mut constraints = String::new();
        let mut in_section = false;
        let mut version = 1u32;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed
                .strip_prefix("## Task Progress")
                .or_else(|| trimmed.strip_prefix("## Progress"))
            {
                in_section = true;
                if let Some(v_str) = rest.split("(v").nth(1).and_then(|s| s.split(')').next())
                    && let Ok(v) = v_str.parse::<u32>()
                {
                    version = v;
                }
                continue;
            }
            if in_section && trimmed.starts_with("## ") {
                break;
            }
            if !in_section {
                continue;
            }
            if let Some(v) = trimmed.strip_prefix("- Goal:") {
                goal = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("- Done:") {
                done = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("- Next:") {
                next = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("- Constraints:") {
                constraints = v.trim().to_string();
            }
        }
        if goal.is_empty() && done.is_empty() && next.is_empty() && constraints.is_empty() {
            return None;
        }
        Some(Self {
            lane: lane.clone(),
            version,
            goal,
            done,
            next,
            constraints,
            updated_at: now_ms(),
        })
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
    make_patch: F,
) -> Result<RolloverOutcome, AcpError>
where
    F: FnMut() -> AgentPatch,
{
    rollover_or_compact_with_hook(
        lane,
        base_injection,
        base_spec,
        mode,
        model,
        rules_text,
        progress,
        config,
        last_stop_reason,
        force,
        make_patch,
        |_| {},
    )
    .await
}

/// Same as [`rollover_or_compact`], plus `on_lane_replaced` invoked immediately when `lane` is
/// replaced with a fresh session so callers update live `LaneHandle` and `session_ref` right away.
#[allow(clippy::too_many_arguments)]
pub async fn rollover_or_compact_with_hook<F, H>(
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
    mut on_lane_replaced: H,
) -> Result<RolloverOutcome, AcpError>
where
    F: FnMut() -> AgentPatch,
    H: FnMut(&Lane),
{
    if !force && !config.needs_rollover(lane.context_used, lane.context_size, last_stop_reason) {
        return Ok(RolloverOutcome::NotNeeded);
    }

    let caps = lane.capabilities(true);
    let mut injected_persona = build_session_persona(base_injection, rules_text, progress);
    if mode == SessionMode::ReadOnly && lane.patch.tool_policy != ToolPolicy::ReadOnly {
        injected_persona.push_str(D23_READ_ONLY_AUDIT_SUFFIX);
    }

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
                // Note: `prompt_blocks` automatically sends `session/cancel` if the 30s timeout hits;
                // if reinjection fails/times out, fall through to Path B (fresh session) so we never
                // leave a compacted session without rules/progress or with a wedged turn.
                let reinject_prompt = format!(
                    "Context was compacted. Re-attaching active rules and task progress:\n\n{injected_persona}\n\nAcknowledge briefly and stay aligned with Next."
                );
                let out = lane
                    .prompt_blocks(
                        vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                            agent_client_protocol::v1::schema::TextContent::new(reinject_prompt),
                        )],
                        PermissionPolicy::Reject,
                        Duration::from_secs(30),
                    )
                    .await;
                if out.error.is_none() {
                    return Ok(RolloverOutcome::CompactedAndReinjected {
                        session_id: lane.session_id.clone(),
                        used_before,
                        used_after,
                    });
                }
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
    let patch = make_patch();
    let ro_enforced = patch.tool_policy == ToolPolicy::ReadOnly;
    let mut fresh = Lane::connect(patch, &new_spec.cwd).await?;
    fresh.new_session(&new_spec).await?;
    if mode == SessionMode::ReadOnly && ro_enforced {
        if let Err(e) = fresh.apply_session_mode(mode).await {
            fresh.shutdown().await;
            return Err(e);
        }
    } else {
        let _ = fresh.apply_session_mode(mode).await;
    }
    let _ = fresh.apply_model(model).await;
    let _ = fresh.apply_thinking(lane.thinking.as_deref()).await;
    let new_session_id = fresh.session_id.clone();

    let old_lane = std::mem::replace(lane, fresh);
    on_lane_replaced(lane);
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

    #[test]
    fn progress_record_seeds_from_hub_injection_and_json() {
        // 1. Structured `Injection.progress` takes precedence over Markdown text fallback.
        let structured_inj = Injection {
            system: "Main".into(),
            resume_context: Some("## Progress (v1)\n- Goal: Legacy Text Goal\n".into()),
            progress: Some(ProgressView {
                lane: LaneId("console:main".into()),
                version: 7,
                goal: "Structured Goal".into(),
                done: "Step A".into(),
                next: "Step B".into(),
                constraints: "Strict".into(),
                updated_at: 12345,
                updated_by: None,
            }),
        };
        let seeded_structured =
            ProgressRecord::from_injection(LaneId("console:main".into()), &structured_inj)
                .expect("must seed progress from structured Injection.progress");
        assert_eq!(seeded_structured.version, 7);
        assert_eq!(seeded_structured.goal, "Structured Goal");
        assert_eq!(seeded_structured.done, "Step A");
        assert_eq!(seeded_structured.next, "Step B");
        assert_eq!(seeded_structured.constraints, "Strict");

        // 2. Fallback to Markdown block when `Injection.progress` is None.
        let inj = Injection {
            system: "Main".into(),
            resume_context: Some(
                "# Seat Handoff\n\n## Progress (v4)\n- Goal: Ship v0.30\n- Done: PR 1-4\n- Next: PR 5\n- Constraints: Keep green\n"
                    .into(),
            ),
            progress: None,
        };
        let seeded = ProgressRecord::from_injection(LaneId("console:main".into()), &inj)
            .expect("must seed progress from hub resume_context");
        assert_eq!(seeded.version, 4);
        assert_eq!(seeded.goal, "Ship v0.30");
        assert_eq!(seeded.done, "PR 1-4");
        assert_eq!(seeded.next, "PR 5");
        assert_eq!(seeded.constraints, "Keep green");

        let from_json = ProgressRecord::from_json_value(
            LaneId("console:main".into()),
            &json!({"progress": {"version": 5, "goal": "G", "done": "D", "next": "N", "constraints": "C"}}),
        )
        .unwrap();
        assert_eq!(from_json.version, 5);
        assert_eq!(from_json.goal, "G");
    }
}
