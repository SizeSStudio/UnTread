//! §4.2 Fallback handoff (`agy` → `claude-agent-acp`), recovery probe, and read-only `base..head` review.
//!
//! Enforces `seat-state-machine.md` Invariants S6, S7, S8 and Q2:
//! - Recovery is determined exclusively by a real minimal probe session against `agy`, never by
//!   elapsed time alone. Banned accounts pause probing until owner confirms.
//! - When `agy` recovers, opens a read-only `review` task over `base..head` (no auto-revert of
//!   pushed or merged commits) and produces a structured review card verdict (`Ok` vs `Issues`).
//! - **Invariant S7**: If `agy` hits `NoCapacity` / transient failure *during* the review itself,
//!   the review pauses (`ReviewRunOutcome::Paused`) and NEVER triggers another fallback handoff.

use std::path::Path;
use std::time::Duration;

use ut_protocol::api::types::{CommitRange, HandoffId, LaneId};
use ut_protocol::api::views::{ReviewStatus, ReviewVerdict};
use ut_protocol::node::{DiffRequest, SessionMode};

use crate::acp::ErrorClass;
use crate::acp::patch::AgentPatch;
use crate::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use crate::git_ops::{compute_git_diff, inspect_head_state};
use crate::redact::Redactor;
use crate::version::probe_acp_agent;

/// Record captured at the moment the seat hands off from `primary` (`agy`) to `fallback` (`claude`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackSegment {
    pub handoff_id: HandoffId,
    pub lane: LaneId,
    pub repo_path: String,
    pub base_commit: String,
    /// Commit captured at fallback handback time (via [`Self::record_handback`]); when `Some`,
    /// review inspects `base_commit..head_commit` instead of whatever `HEAD` moved to later.
    pub head_commit: Option<String>,
    pub branch: Option<String>,
    pub producer_agent: String,
    /// `true` if primary was banned (Q2: probe paused until owner confirmation).
    pub primary_banned: bool,
}

impl FallbackSegment {
    /// Capture the handoff base commit from `repo` when entering fallback.
    pub fn start(
        handoff_id: HandoffId,
        lane: LaneId,
        repo: &Path,
        producer_agent: impl Into<String>,
        primary_banned: bool,
    ) -> Result<Self, String> {
        let head = inspect_head_state(repo)
            .ok_or_else(|| format!("{} is not a git repo with HEAD", repo.display()))?;
        Ok(Self {
            handoff_id,
            lane,
            repo_path: repo.display().to_string(),
            base_commit: head.commit,
            head_commit: None,
            branch: head.branch,
            producer_agent: producer_agent.into(),
            primary_banned,
        })
    }

    /// Capture the exact `HEAD` commit at the moment fallback hands the seat back.
    pub fn record_handback(&mut self, repo: &Path) -> Result<String, String> {
        let head = inspect_head_state(repo)
            .ok_or_else(|| format!("{} is not a git repo with HEAD", repo.display()))?;
        self.head_commit = Some(head.commit.clone());
        Ok(head.commit)
    }
}

/// Result of a §4.2 recovery probe against the primary agent (`agy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryProbeResult {
    /// Primary agent answered the minimal probe cleanly; ready to return seat and start review.
    Recovered { version: Option<String> },
    /// Primary agent is still unavailable.
    StillDown { reason: String },
    /// Account was banned (Q2): probing is paused until the owner confirms on the card.
    PausedBanned,
}

/// Probe `primary_patch` to verify recovery (12 §4.2: never guess by timer).
pub async fn run_recovery_probe(
    segment: &FallbackSegment,
    primary_patch: &AgentPatch,
    cwd: &Path,
    timeout: Duration,
) -> RecoveryProbeResult {
    if segment.primary_banned {
        return RecoveryProbeResult::PausedBanned;
    }
    let probe = probe_acp_agent("agy", primary_patch, cwd, true, timeout).await;
    if probe.ready {
        RecoveryProbeResult::Recovered {
            version: probe.version,
        }
    } else {
        RecoveryProbeResult::StillDown {
            reason: probe
                .reason
                .unwrap_or_else(|| "probe failed without detail".into()),
        }
    }
}

/// Structured review card payload produced after reviewing fallback changes `base..head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewCard {
    pub handoff_id: HandoffId,
    pub lane: LaneId,
    pub range: CommitRange,
    pub status: ReviewStatus,
    pub verdict: ReviewVerdict,
    /// Markdown findings and file locations when `verdict == ReviewVerdict::Issues`, or summary.
    pub findings: String,
    pub producer_agent: String,
}

/// Outcome of running a post-fallback read-only review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewRunOutcome {
    /// Review finished and produced a card (never auto-reverts pushed/merged commits).
    Completed(ReviewCard),
    /// Invariant S7: reviewer hit capacity/network/quota during review → pause review, NO fallback!
    Paused {
        handoff_id: HandoffId,
        lane: LaneId,
        range: CommitRange,
        class: ErrorClass,
        reason: String,
    },
    /// No commits AND no uncommitted workspace changes occurred during fallback; trivially `Ok`.
    NoChanges(ReviewCard),
}

/// Run an enforced read-only reviewer over `segment.base_commit..head` after recovery (12 §4.2).
///
/// - Refuses agents that cannot genuinely enforce read-only mode (`for_read_only()`).
/// - Fails loudly if `session/set_mode(ReadOnly)` fails.
/// - Inspects `segment.head_commit` (captured at handback) when set, falling back to `HEAD`.
/// - Checks uncommitted workspace changes even when `base == head`.
/// - Does NOT auto-revert any pushed or merged commits.
/// - Enforces Invariant S7: capacity/quota/network failures pause the review without triggering
///   a fallback handoff.
pub async fn run_post_fallback_review(
    segment: &FallbackSegment,
    reviewer_patch: &AgentPatch,
    timeout: Duration,
    redactor: &Redactor,
) -> Result<ReviewRunOutcome, String> {
    let ro_patch = reviewer_patch.for_read_only().map_err(|e| e.message)?;

    let repo = Path::new(&segment.repo_path);
    let head_state = inspect_head_state(repo)
        .ok_or_else(|| format!("cannot inspect HEAD at {}", repo.display()))?;
    let head_commit = segment
        .head_commit
        .clone()
        .unwrap_or_else(|| head_state.commit.clone());

    let range = CommitRange {
        repo: head_state.repo,
        branch: head_state.branch.or_else(|| segment.branch.clone()),
        base: Some(segment.base_commit.clone()),
        head: Some(head_commit.clone()),
    };

    let has_commits = segment.base_commit != head_commit;
    let has_dirty = !head_state.dirty.is_empty();
    if !has_commits && !has_dirty {
        return Ok(ReviewRunOutcome::NoChanges(ReviewCard {
            handoff_id: segment.handoff_id.clone(),
            lane: segment.lane.clone(),
            range,
            status: ReviewStatus::Done,
            verdict: ReviewVerdict::Ok,
            findings: "No commits or workspace changes were made during the fallback window."
                .to_string(),
            producer_agent: segment.producer_agent.clone(),
        }));
    }

    let diff = compute_git_diff(&DiffRequest {
        path: segment.repo_path.clone(),
        base: Some(segment.base_commit.clone()),
        head: if has_commits {
            Some(head_commit.clone())
        } else {
            None
        },
        max_inline_bytes: Some(64 * 1024),
    })
    .map_err(|e| format!("compute review diff: {e}"))?;

    let mut lane = match Lane::connect(ro_patch, repo).await {
        Ok(l) => l,
        Err(e) => {
            return Ok(ReviewRunOutcome::Paused {
                handoff_id: segment.handoff_id.clone(),
                lane: segment.lane.clone(),
                range,
                class: e.class,
                reason: e.message,
            });
        }
    };

    let spec = SessionSpec {
        cwd: repo.to_path_buf(),
        mcp_servers: vec![],
        persona: Some(
            "You are UnTread's read-only post-fallback reviewer. \
             Inspect the fallback agent's changes strictly read-only. \
             Do NOT edit files, do NOT revert or push commits. \
             Start your reply with either `VERDICT: OK` or `VERDICT: ISSUES`, \
             followed by concise findings with file paths and line numbers."
                .to_string(),
        ),
    };
    if let Err(e) = lane.new_session(&spec).await {
        lane.shutdown().await;
        return Ok(ReviewRunOutcome::Paused {
            handoff_id: segment.handoff_id.clone(),
            lane: segment.lane.clone(),
            range,
            class: e.class,
            reason: e.message,
        });
    }
    if let Err(e) = lane.apply_session_mode(SessionMode::ReadOnly).await {
        lane.shutdown().await;
        return Err(format!("reviewer failed to enter read-only mode: {e}"));
    }

    let files_list = diff
        .files
        .iter()
        .map(|f| format!("- {} (+{}, -{})", f.path, f.added, f.removed))
        .collect::<Vec<_>>()
        .join("\n");
    let dirty_note = if has_dirty {
        format!(
            "\nUncommitted / untracked workspace files:\n{}",
            head_state
                .dirty
                .iter()
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    } else {
        String::new()
    };
    let diff_body = diff
        .unified
        .as_deref()
        .unwrap_or("(diff exceeded inline limit; inspect files read-only)");
    let prompt = format!(
        "Review fallback changes made by `{}` over `{}..{}`.\n\
         Changed files:\n{}{}\n\n\
         Unified diff:\n```diff\n{}\n```\n\
         Remember: read-only review only; do NOT modify or revert git commits.",
        segment.producer_agent, segment.base_commit, head_commit, files_list, dirty_note, diff_body
    );

    let policy = SharedPermissionPolicy::new(PermissionPolicy::ReadOnly);
    let outcome = lane
        .prompt_streamed(
            vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                agent_client_protocol::v1::schema::TextContent::new(prompt),
            )],
            &policy,
            timeout,
            None,
            redactor,
        )
        .await;
    lane.shutdown().await;

    if let Some(err) = outcome.error {
        // Invariant S7: pause review on capacity/quota/network/server errors without re-triggering fallback.
        return Ok(ReviewRunOutcome::Paused {
            handoff_id: segment.handoff_id.clone(),
            lane: segment.lane.clone(),
            range,
            class: err.class,
            reason: redactor.redact(&err.message),
        });
    }

    let safe_text = redactor.redact(outcome.text.trim());
    // Incomplete turns (`cancelled`, `max_tokens`) or empty replies must NEVER pass as `Ok`.
    let verdict = if outcome.stop_reason.as_deref() != Some("end_turn") {
        ReviewVerdict::Issues
    } else {
        parse_review_verdict(&safe_text)
    };
    Ok(ReviewRunOutcome::Completed(ReviewCard {
        handoff_id: segment.handoff_id.clone(),
        lane: segment.lane.clone(),
        range,
        status: ReviewStatus::Done,
        verdict,
        findings: safe_text,
        producer_agent: segment.producer_agent.clone(),
    }))
}

/// Parse `VERDICT: OK` vs `VERDICT: ISSUES` from the reviewer's reply.
///
/// Strictly requires an explicit `VERDICT: OK` line to pass; empty replies, refusals, or
/// ambiguous output always surface as [`ReviewVerdict::Issues`].
pub fn parse_review_verdict(text: &str) -> ReviewVerdict {
    let mut saw_explicit_ok = false;
    for line in text.lines() {
        let upper = line.trim().to_ascii_uppercase();
        if upper.is_empty() {
            continue;
        }
        if upper.contains("VERDICT: ISSUES") || upper.starts_with("VERDICT:ISSUES") {
            return ReviewVerdict::Issues;
        }
        if upper.starts_with("VERDICT: OK") || upper.starts_with("VERDICT:OK") {
            saw_explicit_ok = true;
        }
    }
    if saw_explicit_ok {
        ReviewVerdict::Ok
    } else {
        ReviewVerdict::Issues
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strict_ok_and_treats_empty_or_ambiguous_as_issues() {
        assert_eq!(
            parse_review_verdict("VERDICT: OK\nAll changes look clean."),
            ReviewVerdict::Ok
        );
        assert_eq!(
            parse_review_verdict("VERDICT: ISSUES\n- src/lib.rs:42 missing null check"),
            ReviewVerdict::Issues
        );
        assert_eq!(
            parse_review_verdict("发现 1 处问题：src/main.rs:10"),
            ReviewVerdict::Issues
        );
        assert_eq!(parse_review_verdict(""), ReviewVerdict::Issues);
        assert_eq!(
            parse_review_verdict("I cannot review this right now."),
            ReviewVerdict::Issues
        );
    }
}
