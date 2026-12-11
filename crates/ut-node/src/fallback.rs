//! §4.2 Fallback handoff (`agy` → `claude-agent-acp`), recovery probe, and `base..head` review (D23).
//!
//! Enforces `seat-state-machine.md` Invariants S6, S7, S8, Q2, and owner decision D23:
//! - Recovery is determined exclusively by a real minimal probe session against `agy`, never by
//!   elapsed time alone. Banned accounts pause probing until owner confirms.
//! - When `agy` recovers, opens a `review` task over `base..head` in **normal mode** (D23, prompt
//!   instructs not to modify anything; no auto-revert of pushed or merged commits). The node
//!   captures HEAD + `git status --porcelain` (including untracked files) before and after review:
//!   any files modified during review are listed in `ReviewCard.changed_during_review` and noted
//!   in `findings`, without failing the review or rolling back.
//! - For `claude-agent-acp`, `for_read_only()` tool restriction is still applied in addition to
//!   the before/after workspace diff check.
//! - **Invariant S7**: If `agy` hits `NoCapacity` / transient failure *during* the review itself,
//!   the review pauses (`ReviewRunOutcome::Paused`) and NEVER triggers another fallback handoff.

use std::path::Path;
use std::time::Duration;

use ut_protocol::api::types::{CommitRange, HandoffId, LaneId};
use ut_protocol::api::views::{ReviewStatus, ReviewVerdict};
use ut_protocol::node::{DiffRequest, SessionMode};

use crate::acp::ErrorClass;
use crate::acp::patch::{AgentKind, AgentPatch};
use crate::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use crate::git_ops::{
    capture_workspace_snapshot_async, compute_git_diff_async, diff_workspace_snapshots_async,
    inspect_head_state, inspect_head_state_async,
};
use crate::redact::Redactor;
use crate::version::{ProbeBudget, probe_acp_agent};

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
    let probe = probe_acp_agent(
        "agy",
        primary_patch,
        cwd,
        true,
        ProbeBudget::uniform(timeout),
    )
    .await;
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
    /// D23: files (or HEAD change) modified during the review itself, detected via before/after
    /// `HEAD` and `git status --porcelain --untracked-files=all` comparison. Never fails or reverts.
    pub changed_during_review: Vec<String>,
}

/// Outcome of running a post-fallback review.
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

/// Run a post-fallback reviewer over `segment.base_commit..head` after recovery (12 §4.2, D23).
///
/// - Per D23, `agy` (and `pi` / `generic`) runs in **normal mode** (`SessionMode::Widest`,
///   `PermissionPolicy::AutoAllowAlways`) with prompt instructions not to modify anything;
///   `claude-agent-acp` additionally applies `for_read_only()` tool restrictions.
/// - Captures HEAD + `git status --porcelain --untracked-files=all` before and after review and
///   reports any unexpected modifications in `ReviewCard.changed_during_review` (and `findings`)
///   without failing the review or rolling back.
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
    let enforce_claude_ro = reviewer_patch.kind == AgentKind::ClaudeAgentAcp;
    let effective_patch = if enforce_claude_ro {
        reviewer_patch.for_read_only().patch
    } else {
        // D23: agy reviews in normal mode without `for_read_only()`; before/after diff catches mutations.
        reviewer_patch.clone()
    };

    let repo = Path::new(&segment.repo_path);
    let head_state = inspect_head_state_async(repo.to_path_buf())
        .await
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
            changed_during_review: vec![],
        }));
    }

    let diff = compute_git_diff_async(DiffRequest {
        path: segment.repo_path.clone(),
        base: Some(segment.base_commit.clone()),
        head: if has_commits {
            Some(head_commit.clone())
        } else {
            None
        },
        max_inline_bytes: Some(64 * 1024),
    })
    .await
    .map_err(|e| format!("compute review diff: {e}"))?;

    let before_snap = capture_workspace_snapshot_async(repo.to_path_buf()).await;

    let mut lane = match Lane::connect(effective_patch, repo).await {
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
            "You are UnTread's post-fallback reviewer (D23). \
             Inspect the fallback agent's changes without modifying anything in the workspace. \
             Do NOT edit, create, or delete files, do NOT run mutating commands, and do NOT revert or push commits. \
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
    if enforce_claude_ro {
        if let Err(e) = lane.apply_session_mode(SessionMode::ReadOnly).await {
            lane.shutdown().await;
            return Err(format!("reviewer failed to enter read-only mode: {e}"));
        }
    } else {
        let _ = lane.apply_session_mode(SessionMode::Widest).await;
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
        .unwrap_or("(diff exceeded inline limit; inspect files without modifying them)");
    let prompt = format!(
        "Review fallback changes made by `{}` over `{}..{}`.\n\
         Changed files:\n{}{}\n\n\
         Unified diff:\n```diff\n{}\n```\n\
         Remember: do NOT modify, create, or delete any files and do NOT revert or push git commits.",
        segment.producer_agent, segment.base_commit, head_commit, files_list, dirty_note, diff_body
    );

    let policy = SharedPermissionPolicy::new(if enforce_claude_ro {
        PermissionPolicy::ReadOnly
    } else {
        PermissionPolicy::AutoAllowAlways
    });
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

    let after_snap = capture_workspace_snapshot_async(repo.to_path_buf()).await;
    let changed_during_review = match (before_snap, after_snap) {
        (Some(before), Some(after)) => {
            diff_workspace_snapshots_async(repo.to_path_buf(), before, after).await
        }
        _ => vec![],
    };

    if !changed_during_review.is_empty() {
        tracing::info!(
            target: "ut_node::audit",
            handoff_id = %segment.handoff_id.0,
            lane = %segment.lane.0,
            files = ?changed_during_review,
            "audit=review_workspace_mutated handoff={} lane={} changed_during_review={:?}",
            segment.handoff_id.0,
            segment.lane.0,
            changed_during_review
        );
    }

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

    let mut safe_text = redactor.redact(outcome.text.trim());
    // Incomplete turns (`cancelled`, `max_tokens`) or empty replies must NEVER pass as `Ok`.
    let verdict = if outcome.stop_reason.as_deref() != Some("end_turn") {
        ReviewVerdict::Issues
    } else {
        parse_review_verdict(&safe_text)
    };
    if !changed_during_review.is_empty() {
        let listed = changed_during_review
            .iter()
            .map(|f| format!("- {f}"))
            .collect::<Vec<_>>()
            .join("\n");
        if !safe_text.is_empty() {
            safe_text.push_str("\n\n");
        }
        safe_text.push_str(&format!("复核期间改了这些文件：\n{listed}"));
    }
    Ok(ReviewRunOutcome::Completed(ReviewCard {
        handoff_id: segment.handoff_id.clone(),
        lane: segment.lane.clone(),
        range,
        status: ReviewStatus::Done,
        verdict,
        findings: safe_text,
        producer_agent: segment.producer_agent.clone(),
        changed_during_review,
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
