//! D23: reviewing what the fallback agent did once the primary agent is back.
//!
//! - When a fallback period ends (the handoff back to `primary` creates its `reviews` rows, S6), each
//!   review gets a task: lane `task:<id>`, role `review`, bound to the primary agent (agy), with the
//!   lane's working directory and the review's branch. The prompt names `base..head` and asks for no
//!   changes. The node runs it in agy's normal mode and compares HEAD and the working tree (untracked
//!   files included) before and after (trust model as D18; no read-only mode needed).
//! - On the review run's `TurnEnded` the hub stores the verdict, the findings and the files the node saw
//!   change (`changed_during_review`), and puts a `review` card in front of the owner. Changed files are
//!   listed on the card, never a failure and never rolled back.
//! - The review's own failures don't feed E4 (S7): an agent error pauses the review, an owner stop
//!   cancels it.

use rusqlite::{OptionalExtension, params};
use ut_protocol::api::types::{AgentSpec, Domain, LaneId, Origin, OriginKind, RoleName, TaskId};
use ut_protocol::api::views::{
    ApprovalOption, ApprovalOptionKind, ReviewVerdict, ThreadKind, WorkdirView,
};
use ut_protocol::node::{Fence, StopReason};

use crate::lane::{
    InputKind, InputPayload, LaneError, LaneEvent, LaneSpec, ensure_lane, post_in_tx, wire_str,
};
use crate::store::{WriteTx, ids};

/// Findings quoted on the card; the full text stays in `reviews.findings`.
const CARD_FINDINGS_BUDGET: usize = 8 * 1024;
/// Changed files listed on the card.
const CARD_FILES: usize = 50;

type Pending = (String, String, String, Option<String>, String, String);

/// Starts a review task for every review of fallback period `period` that has none yet. Runs in the
/// handoff's transaction, so the reviews and their tasks appear together.
pub(super) fn start_tasks(
    tx: &WriteTx<'_>,
    period: &str,
    primary: &AgentSpec,
) -> Result<(), LaneError> {
    let pending: Vec<Pending> = tx
        .prepare_cached(
            "SELECT id, lane, repo, branch, base_commit, head_commit FROM reviews
             WHERE handoff_id = ?1 AND task_id IS NULL AND status = 'pending' ORDER BY id",
        )?
        .query_map([period], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    for (review, lane, repo, branch, base, head) in pending {
        let task = ids::next_task_id(tx)?;
        let task_lane = format!("task:{task}");
        let workdir: Option<WorkdirView> = tx
            .query_row(
                "SELECT workdir_json FROM lanes WHERE id = ?1",
                [&lane],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|w| serde_json::from_str(&w).ok());
        let workdir = workdir.map(|mut w| {
            if branch.is_some() {
                w.branch = branch.clone();
            }
            w
        });
        let mut spec = LaneSpec::new(
            task_lane.clone(),
            ThreadKind::Task,
            Domain::Work,
            RoleName::Review,
        );
        spec.title = Some(
            format!(
                "复核 {} {}",
                short_repo(&repo),
                branch.as_deref().unwrap_or("")
            )
            .trim()
            .to_owned(),
        );
        spec.task_id = Some(TaskId(task.clone()));
        spec.workdir = workdir;
        ensure_lane(tx, &spec)?;
        // D23: the primary agent reviews, whatever `roles.yaml` binds `review` to.
        tx.execute(
            "UPDATE lanes SET agent_override_json = ?2 WHERE id = ?1",
            params![task_lane, serde_json::to_string(primary)?],
        )?;
        let goal = prompt(&repo, branch.as_deref(), &base, &head);
        tx.execute(
            "INSERT INTO tasks(id, lane, origin_lane, goal, status, review_id, created_at)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6)",
            params![task, task_lane, lane, goal, review, tx.now()],
        )?;
        post_in_tx(
            tx,
            &LaneEvent {
                lane: LaneId(task_lane),
                kind: InputKind::Review,
                source: "hub".into(),
                source_msg_id: format!("review:{review}"),
                origin: Origin {
                    kind: OriginKind::System,
                    label: "system@review".into(),
                },
                device: None,
                payload: InputPayload {
                    text: goal,
                    data: serde_json::json!({ "review": review }),
                    ..InputPayload::default()
                },
                not_before: None,
            },
        )?;
        tx.execute(
            "UPDATE reviews SET task_id = ?2, status = 'running' WHERE id = ?1",
            params![review, task],
        )?;
    }
    Ok(())
}

fn short_repo(repo: &str) -> &str {
    let r = repo.trim_end_matches('/').trim_end_matches(".git");
    r.rsplit(['/', ':']).next().unwrap_or(r)
}

/// The review instruction (D23: normal mode, the prompt asks for no changes).
pub(super) fn prompt(repo: &str, branch: Option<&str>, base: &str, head: &str) -> String {
    format!(
        "[UnTread review] While the primary agent was unavailable, the fallback agent worked on this \
         repository. Review what it did.\n\n\
         - repository: {repo}\n- branch: {}\n- range: {base}..{head} (`git log {base}..{head}`, \
         `git diff {base}..{head}`)\n\n\
         Do not change anything: no edits, no new files, no commits, no checkout or reset, no push. Only \
         read and report. Look for bugs, regressions, unfinished or half-applied work, and anything that \
         contradicts the task's goal or the progress record.\n\n\
         End your reply with exactly one line: `VERDICT: ok` when nothing needs attention, or \
         `VERDICT: issues` with the findings (file:line and why) above it.",
        branch.unwrap_or("(current)")
    )
}

/// Verdict from the last `VERDICT:` line; a reply without one counts as issues (the owner looks).
pub(super) fn parse_verdict(text: &str) -> (ReviewVerdict, bool) {
    for line in text.lines().rev() {
        let l = line.trim().trim_matches('`').trim();
        let Some(rest) = l
            .strip_prefix("VERDICT:")
            .or_else(|| l.strip_prefix("verdict:"))
            .or_else(|| l.strip_prefix("Verdict:"))
        else {
            continue;
        };
        let v = rest.trim().to_ascii_lowercase();
        return if v == "ok" || v.starts_with("ok ") || v.starts_with("ok.") {
            (ReviewVerdict::Ok, true)
        } else {
            (ReviewVerdict::Issues, true)
        };
    }
    (ReviewVerdict::Issues, false)
}

type ReviewRow = (
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
);

/// A run on a review task's lane ended (fence already checked by the caller, in this transaction).
pub(super) fn on_turn_ended(
    tx: &WriteTx<'_>,
    fence: &Fence,
    stop: StopReason,
    changed: &[String],
) -> Result<(), LaneError> {
    let row: Option<ReviewRow> = tx
        .query_row(
            "SELECT r.id, r.lane, r.repo, r.branch, r.base_commit, r.head_commit, t.id
             FROM tasks t JOIN reviews r ON r.id = t.review_id
             WHERE t.lane = ?1 AND r.status IN ('pending', 'running', 'paused')",
            [&fence.lane.0],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((review, lane, repo, branch, base, head, task)) = row else {
        return Ok(());
    };
    let changed_json = serde_json::to_string(changed)?;
    match stop {
        // The node lost its lease: the turn continues (carry-over); nothing to conclude yet.
        StopReason::Fenced => return Ok(()),
        // S7: the review's own failure pauses it; it never triggers a fallback.
        StopReason::Error => {
            tx.execute(
                "UPDATE reviews SET status = 'paused', changed_json = ?2 WHERE id = ?1",
                params![review, changed_json],
            )?;
            tx.execute(
                "UPDATE tasks SET status = 'needs_you' WHERE id = ?1",
                [&task],
            )?;
            return Ok(());
        }
        StopReason::Cancelled => {
            tx.execute(
                "UPDATE reviews SET status = 'cancelled', changed_json = ?2, finished_at = ?3 WHERE id = ?1",
                params![review, changed_json, tx.now()],
            )?;
            tx.execute(
                "UPDATE tasks SET status = 'cancelled', ended_at = ?2 WHERE id = ?1",
                params![task, tx.now()],
            )?;
            return Ok(());
        }
        StopReason::EndTurn | StopReason::MaxTokens | StopReason::Refusal => {}
    }
    // A structured report (the MCP `submit_report`) wins; else the agent's last message.
    let report: Option<serde_json::Value> = tx
        .query_row(
            "SELECT result_json FROM tasks WHERE id = ?1",
            [&task],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|j| serde_json::from_str(&j).ok());
    let last: String = tx
        .query_row(
            "SELECT text FROM run_items WHERE run_id = ?1 AND kind = 'assistant' AND text IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            [&fence.run.0],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let (verdict, findings) = match report.as_ref().and_then(|r| r.get("verdict")?.as_str()) {
        Some(v) => (
            if v == "ok" {
                ReviewVerdict::Ok
            } else {
                ReviewVerdict::Issues
            },
            report
                .as_ref()
                .and_then(|r| r.get("findings")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| last.clone()),
        ),
        None => {
            let (v, stated) = parse_verdict(&last);
            let mut f = last.clone();
            if !stated {
                f.push_str("\n\n(The review did not state a verdict; shown as needing a look.)");
            }
            (v, f)
        }
    };
    let now = tx.now();
    let approval = ids::new_id("ap");
    let (title, detail) = card(
        &repo,
        branch.as_deref(),
        &base,
        &head,
        verdict,
        &findings,
        changed,
    );
    let options = vec![ApprovalOption {
        id: "ack".into(),
        label: "知道了".into(),
        kind: ApprovalOptionKind::Ack,
    }];
    tx.execute(
        "INSERT INTO approvals(id, kind, status, origin_lane, task_id, review_id, title, detail,
                               options_json, created_at)
         VALUES (?1, 'review', 'pending', ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            approval,
            lane,
            task,
            review,
            title,
            detail,
            serde_json::to_string(&options)?,
            now
        ],
    )?;
    tx.execute(
        "UPDATE reviews SET status = 'done', verdict = ?2, findings = ?3, changed_json = ?4,
                            approval_id = ?5, finished_at = ?6
         WHERE id = ?1",
        params![
            review,
            wire_str(&verdict),
            findings,
            changed_json,
            approval,
            now
        ],
    )?;
    tx.execute(
        "UPDATE tasks SET status = 'done', ended_at = ?2 WHERE id = ?1",
        params![task, now],
    )?;
    Ok(())
}

fn card(
    repo: &str,
    branch: Option<&str>,
    base: &str,
    head: &str,
    verdict: ReviewVerdict,
    findings: &str,
    changed: &[String],
) -> (String, String) {
    let word = match verdict {
        ReviewVerdict::Ok => "没问题",
        ReviewVerdict::Issues => "有问题",
    };
    let mut title = format!("兜底期复核：{word} · {}", short_repo(repo));
    if !changed.is_empty() {
        title.push_str(" · 复核期间有改动");
    }
    let title: String = title.chars().take(200).collect();
    let mut detail = format!(
        "仓库 {repo}\n分支 {}\n范围 {base}..{head}\n结论 {word}\n",
        branch.unwrap_or("-")
    );
    if !changed.is_empty() {
        detail.push_str("\n复核期间改了这些文件（不判失败，未回滚）：\n");
        for f in changed.iter().take(CARD_FILES) {
            detail.push_str(&format!("- {f}\n"));
        }
        if changed.len() > CARD_FILES {
            detail.push_str(&format!("- …另外 {} 个\n", changed.len() - CARD_FILES));
        }
    }
    let mut quoted = findings.trim().to_owned();
    if quoted.len() > CARD_FINDINGS_BUDGET {
        let mut cut = CARD_FINDINGS_BUDGET;
        while !quoted.is_char_boundary(cut) {
            cut -= 1;
        }
        quoted.truncate(cut);
        quoted.push('…');
    }
    if !quoted.is_empty() {
        detail.push('\n');
        detail.push_str(&quoted);
        detail.push('\n');
    }
    (title, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_line_is_parsed_from_the_end() {
        assert_eq!(
            parse_verdict("all good\nVERDICT: ok"),
            (ReviewVerdict::Ok, true)
        );
        assert_eq!(
            parse_verdict("a.rs:3 off by one\n`VERDICT: issues`"),
            (ReviewVerdict::Issues, true)
        );
        // An earlier line quoting the format does not count; the last one does.
        assert_eq!(
            parse_verdict("say `VERDICT: ok`\nreal problem\nVERDICT: issues"),
            (ReviewVerdict::Issues, true)
        );
        assert_eq!(parse_verdict("looks fine"), (ReviewVerdict::Issues, false));
    }

    #[test]
    fn short_repo_names() {
        assert_eq!(short_repo("https://example.invalid/demo/app.git"), "app");
        assert_eq!(short_repo("/work/demo/lib/"), "lib");
    }
}
