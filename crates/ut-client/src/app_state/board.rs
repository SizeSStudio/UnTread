//! Cross-project Kanban Board projection (S3, 12 §9.1).
//!
//! Pure projection over live `DesktopAppState` (`self.session.store` projects, threads, runs,
//! waiting items, outbox drafts, reviews) — zero extra network round-trips and instant real-time
//! updates.

use std::collections::{HashMap, HashSet};

use ut_protocol::api::types::{ApprovalId, LaneId, OutboxId, ProjectId, TsMs};
use ut_protocol::api::views::{
    ApprovalStatus, EntityKind, OutboxStatus, ReviewStatus, RunStatus, RunView, ThreadKind,
    ThreadStatus, WaitingKind,
};

use super::{DesktopAppState, format_review_verdict};

/// The five canonical workflow columns of the cross-project board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoardColumnKind {
    /// 待定夺：审批卡、待批外发、需本人回复/确认的等待项。
    Decide,
    /// 进行中：正在运行的线程或排队执行的任务。
    Running,
    /// 等待中：挂起、中断等待继续、或需关注项目。
    Waiting,
    /// 待复核：待审复核或等待核对改动的线程。
    Review,
    /// 近期完成：最近活跃结束的线程。
    Done,
}

impl BoardColumnKind {
    pub const ALL: [Self; 5] = [
        Self::Decide,
        Self::Running,
        Self::Waiting,
        Self::Review,
        Self::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Decide => "待定夺",
            Self::Running => "进行中",
            Self::Waiting => "等待中",
            Self::Review => "待复核",
            Self::Done => "近期完成",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Decide => "审批 · 外发 · 等你拍板",
            Self::Running => "正在执行的线程",
            Self::Waiting => "等待 · 中断 · 需关注",
            Self::Review => "待你核对改动或结论",
            Self::Done => "最近完成的会话",
        }
    }
}

/// Destination opened when clicking a card on the cross-project board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardCardTarget {
    Thread(LaneId),
    Project(ProjectId),
    Outbox(OutboxId),
    Approval(ApprovalId),
    /// Exact waiting item reference. The item may disappear before the click is handled.
    WaitingItem(String),
    Waiting,
}

/// One card on the cross-project board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardCard {
    pub id: String,
    pub column: BoardColumnKind,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub project_id: Option<ProjectId>,
    pub project_name: Option<String>,
    pub updated_at: TsMs,
    pub target: BoardCardTarget,
}

/// One column of the cross-project board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardColumn {
    pub kind: BoardColumnKind,
    pub cards: Vec<BoardCard>,
}

pub(super) fn actionable_outbox(status: OutboxStatus) -> bool {
    matches!(
        status,
        OutboxStatus::QueuedUnsent
            | OutboxStatus::AwaitingAuth
            | OutboxStatus::Failed
            | OutboxStatus::Unknown
    )
}

impl DesktopAppState {
    /// Projects live state into the 5-column cross-project board, optionally filtered by
    /// `project_filter` and case-insensitive substring `query`.
    pub fn board_columns(
        &self,
        project_filter: Option<&ProjectId>,
        query: &str,
    ) -> Vec<BoardColumn> {
        let store = &self.session.store;
        let q = query.trim().to_lowercase();
        let mut buckets: [Vec<BoardCard>; 5] = Default::default();

        let matches_filters =
            |pid: Option<&ProjectId>, title: &str, sub: &str, pname: Option<&str>| -> bool {
                if let Some(filter) = project_filter
                    && pid != Some(filter)
                {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                title.to_lowercase().contains(&q)
                    || sub.to_lowercase().contains(&q)
                    || pname.is_some_and(|n| n.to_lowercase().contains(&q))
            };

        let project_name_of = |pid: Option<&ProjectId>| -> Option<String> {
            pid.and_then(|p| store.projects.get(p).map(|proj| proj.name.clone()))
        };

        // Track lanes claimed by higher-priority columns BEFORE applying search/project filters so
        // filtering never causes a claimed lane to reappear in a lower-priority column.
        let mut claimed_lanes: HashSet<LaneId> = HashSet::new();

        // Deduplicate by entity, not by kind or lane. A verdict may arrive before ReviewView.
        let mut review_targets = HashMap::new();
        let mut claimed_approvals = HashSet::new();
        for rev in store.reviews.values() {
            let pending = rev
                .approval_id
                .as_ref()
                .and_then(|id| store.approvals.get(id))
                .filter(|a| a.status == ApprovalStatus::Pending)
                .or_else(|| {
                    store.approvals.values().find(|a| {
                        a.status == ApprovalStatus::Pending && a.review_id.as_ref() == Some(&rev.id)
                    })
                });
            if let Some(a) = pending
                && claimed_approvals.insert(a.id.clone())
            {
                let target = store
                    .waiting
                    .values()
                    .find(|w| w.target.entity == EntityKind::Approval && w.target.id == a.id.0)
                    .map(|w| BoardCardTarget::WaitingItem(w.id.clone()))
                    .unwrap_or_else(|| BoardCardTarget::Approval(a.id.clone()));
                review_targets.insert(&rev.id, target);
            }
        }

        // 1. Decide: pending outbox drafts
        for ob in store.outbox.values() {
            if !actionable_outbox(ob.status) {
                continue;
            }
            let pname = project_name_of(ob.project_id.as_ref());
            let title = format!("外发草稿 → {}", ob.target.display);
            let subtitle: String = ob
                .text
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(72)
                .collect();
            if !matches_filters(ob.project_id.as_ref(), &title, &subtitle, pname.as_deref()) {
                continue;
            }
            let badge = match ob.status {
                OutboxStatus::AwaitingAuth => "待授权",
                OutboxStatus::Failed => "发送失败",
                OutboxStatus::Unknown => "结果不明·请核实",
                _ => "待确认外发",
            };
            buckets[0].push(BoardCard {
                id: format!("outbox:{}", ob.id.0),
                column: BoardColumnKind::Decide,
                title,
                subtitle,
                badge: badge.into(),
                project_id: ob.project_id.clone(),
                project_name: pname,
                updated_at: ob.updated_at,
                target: BoardCardTarget::Outbox(ob.id.clone()),
            });
        }

        // 2. Keep unmatched verdicts even when a review snapshot is missing.
        for w in store.waiting.values() {
            if self.waiting_outbox_id(w).is_some_and(|id| {
                store
                    .outbox
                    .get(&id)
                    .is_some_and(|o| actionable_outbox(o.status))
            }) || (w.target.entity == EntityKind::Approval
                && claimed_approvals.contains(&ApprovalId(w.target.id.clone())))
            {
                continue;
            }
            if let Some(lane) = &w.lane {
                claimed_lanes.insert(lane.clone());
            }
            let pid = w.project_id.clone().or_else(|| {
                w.lane
                    .as_ref()
                    .and_then(|l| store.threads.get(l))
                    .and_then(|t| t.project_id.clone())
            });
            let pname = project_name_of(pid.as_ref());
            let title = w.title.clone();
            let subtitle = pname.clone().unwrap_or_else(|| "全局待定夺事项".to_owned());
            if !matches_filters(pid.as_ref(), &title, &subtitle, pname.as_deref()) {
                continue;
            }
            let target = BoardCardTarget::WaitingItem(w.id.clone());
            let (index, column, badge) = if w.kind == WaitingKind::ReviewVerdict {
                (3, BoardColumnKind::Review, "复核结论")
            } else {
                (0, BoardColumnKind::Decide, "等你定夺")
            };
            buckets[index].push(BoardCard {
                id: format!("waiting:{}", w.id),
                column,
                title,
                subtitle,
                badge: badge.into(),
                project_id: pid,
                project_name: pname,
                updated_at: w.since,
                target,
            });
        }

        // 3. Review: active / pending reviews, including verdict approvals whose ReviewView has
        // already reached Done. A review approval remains one card and owns the exact target.
        for rev in store.reviews.values() {
            let waiting_target = review_targets.remove(&rev.id);
            if waiting_target.is_none()
                && !matches!(
                    rev.status,
                    ReviewStatus::Pending | ReviewStatus::Running | ReviewStatus::Paused
                )
            {
                continue;
            }
            claimed_lanes.insert(rev.lane.clone());
            let pid = store
                .threads
                .get(&rev.lane)
                .and_then(|t| t.project_id.clone());
            let pname = project_name_of(pid.as_ref());
            let title = store
                .threads
                .get(&rev.lane)
                .and_then(|t| t.title.clone())
                .unwrap_or_else(|| "待复核改动".into());
            let verdict = format_review_verdict(rev.verdict);
            let subtitle = rev
                .findings
                .as_deref()
                .and_then(|f| f.lines().next())
                .map(|s| s.trim().chars().take(60).collect::<String>())
                .filter(|s| !s.is_empty())
                .map(|finding| format!("{verdict} · {finding}"))
                .unwrap_or_else(|| verdict.to_owned());
            if !matches_filters(pid.as_ref(), &title, &subtitle, pname.as_deref()) {
                continue;
            }
            buckets[3].push(BoardCard {
                id: format!("review:{}", rev.id.0),
                column: BoardColumnKind::Review,
                title,
                subtitle,
                badge: if waiting_target.is_some() {
                    "复核结论"
                } else {
                    "待复核"
                }
                .into(),
                project_id: pid,
                project_name: pname,
                updated_at: rev.created_at,
                target: waiting_target.unwrap_or_else(|| BoardCardTarget::Thread(rev.lane.clone())),
            });
        }

        // 4. Threads across Running / Waiting / Done
        // Index once: a stopped run remains resumable even if the thread is already Idle.
        let mut latest: HashMap<&LaneId, &RunView> = HashMap::new();
        let mut active = HashMap::new();
        for run in store.runs.values() {
            if latest
                .get(&run.lane)
                .is_none_or(|prev| prev.started_at <= run.started_at)
            {
                latest.insert(&run.lane, run);
            }
            if matches!(run.status, RunStatus::Starting | RunStatus::Running) {
                active.insert(&run.lane, run);
            }
        }
        for th in store.threads.values() {
            if th.status == ThreadStatus::Archived
                || matches!(th.kind, ThreadKind::Main | ThreadKind::Feishu)
            {
                continue;
            }
            if claimed_lanes.contains(&th.id) {
                continue;
            }
            let active_run = active.get(&th.id);
            let running = active_run.is_some()
                || matches!(th.status, ThreadStatus::Running | ThreadStatus::Queued)
                || (th.current_run.is_some() && th.status == ThreadStatus::Idle);
            let last_status = latest.get(&th.id).map(|run| run.status);
            let resumable = th.status == ThreadStatus::Interrupted
                || (th.current_run.is_none()
                    && matches!(
                        last_status,
                        Some(RunStatus::Stopped | RunStatus::Interrupted)
                    ));
            if !running
                && !resumable
                && th.status == ThreadStatus::Idle
                && th.last_item_at.is_none()
            {
                continue;
            }
            let pname = project_name_of(th.project_id.as_ref());
            let title = th
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("未命名线程")
                .to_owned();
            let subtitle = if let Some(run) = active_run {
                format!("{} 执行中", run.agent.agent.0)
            } else if let Some(prog) = store.progress_by_lane.get(&th.id)
                && !prog.goal.trim().is_empty()
            {
                prog.goal.trim().chars().take(72).collect()
            } else {
                th.workdir
                    .as_ref()
                    .and_then(|w| w.branch.as_deref())
                    .map(|b| format!("分支 {b}"))
                    .unwrap_or_else(|| "线程空闲".into())
            };
            if !matches_filters(th.project_id.as_ref(), &title, &subtitle, pname.as_deref()) {
                continue;
            }

            let (col_idx, col_kind, badge) = if running {
                (1, BoardColumnKind::Running, "运行中")
            } else if resumable {
                (2, BoardColumnKind::Waiting, "可继续")
            } else if th.status == ThreadStatus::Waiting {
                (2, BoardColumnKind::Waiting, "等待中")
            } else if matches!(last_status, Some(RunStatus::Failed | RunStatus::Fenced)) {
                (2, BoardColumnKind::Waiting, "需关注")
            } else {
                (4, BoardColumnKind::Done, "已完成")
            };
            let ts = th.last_item_at.unwrap_or(th.created_at);
            buckets[col_idx].push(BoardCard {
                id: format!("thread:{}", th.id.0),
                column: col_kind,
                title,
                subtitle,
                badge: badge.into(),
                project_id: th.project_id.clone(),
                project_name: pname,
                updated_at: ts,
                target: BoardCardTarget::Thread(th.id.clone()),
            });
        }

        // 5. Projects needing attention surface in Waiting
        for proj in store.projects.values() {
            if proj.archived || !self.project_needs_attention(proj) {
                continue;
            }
            let title = proj.name.clone();
            let subtitle = proj
                .summary
                .clone()
                .unwrap_or_else(|| "项目存在需关注信号或待处理项".into());
            if !matches_filters(Some(&proj.id), &title, &subtitle, Some(&proj.name)) {
                continue;
            }
            let ts = self
                .session
                .store
                .threads_for_project(&proj.id)
                .into_iter()
                .filter_map(|thread| thread.last_item_at.or(Some(thread.created_at)))
                .max()
                .or_else(|| {
                    self.session
                        .store
                        .waiting_for_project(&proj.id)
                        .into_iter()
                        .map(|card| card.since)
                        .max()
                })
                .unwrap_or(0);
            buckets[2].push(BoardCard {
                id: format!("project:{}", proj.id.0),
                column: BoardColumnKind::Waiting,
                title,
                subtitle,
                badge: "需关注".into(),
                project_id: Some(proj.id.clone()),
                project_name: Some(proj.name.clone()),
                updated_at: ts,
                target: BoardCardTarget::Project(proj.id.clone()),
            });
        }

        // Sort newest-first within each column and cap Done to keep board scannable.
        for (i, bucket) in buckets.iter_mut().enumerate() {
            bucket.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            if i == 4 && bucket.len() > 24 {
                bucket.truncate(24);
            }
        }

        BoardColumnKind::ALL
            .into_iter()
            .zip(buckets)
            .map(|(kind, cards)| BoardColumn { kind, cards })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::InspectorState;
    use ut_protocol::api::types::{Origin, OriginKind, RunId};

    #[test]
    fn verdict_uses_exact_pending_approval_even_without_reverse_link_or_review() {
        let mut app = DesktopAppState::new_connected_demo();
        let aid = ApprovalId::from("ap_review_fallback");
        let target = BoardCardTarget::WaitingItem("approval:ap_review_fallback".into());
        let cols = app.board_columns(None, "");
        assert_eq!(cols[3].cards.len(), 1);
        assert_eq!(cols[3].cards[0].target, target);
        assert!(cols[3].cards[0].subtitle.contains("发现问题"));
        assert!(!cols[4].cards.iter().any(|c| c.id == "thread:th_harbor_api"));
        app.open_board_target(cols[3].cards[0].target.clone());
        assert_eq!(app.inspector, Some(InspectorState::Approval(aid.clone())));
        let store = &mut app.session.store;
        let review_id = store
            .approvals
            .get_mut(&aid)
            .unwrap()
            .review_id
            .take()
            .unwrap();
        store.reviews.get_mut(&review_id).unwrap().approval_id = Some(aid.clone());
        assert_eq!(app.board_columns(None, "")[3].cards[0].target, target);
        app.session
            .store
            .waiting
            .remove("approval:ap_review_fallback");
        assert_eq!(
            app.board_columns(None, "")[3].cards[0].target,
            BoardCardTarget::Approval(aid)
        );

        let mut app = DesktopAppState::new_connected_demo();
        app.session.store.reviews.clear();
        let cols = app.board_columns(None, "");
        assert_eq!(cols[3].cards.len(), 1);
        assert_eq!(cols[3].cards[0].target, target);
    }

    #[test]
    fn linked_outbox_is_not_repeated_under_another_waiting_kind() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session
            .store
            .waiting
            .get_mut("approval:ap_send_vendor")
            .unwrap()
            .kind = WaitingKind::NeedsYou;
        let cols = app.board_columns(None, "");
        assert!(
            cols[0]
                .cards
                .iter()
                .any(|c| c.id == "outbox:ob_harbor_vendor_2")
        );
        assert!(
            !cols[0]
                .cards
                .iter()
                .any(|c| c.id == "waiting:approval:ap_send_vendor")
        );
    }

    #[test]
    fn stopped_empty_idle_lane_is_resumable_until_a_newer_run_finishes() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = LaneId::from("th_handbook_sync");
        app.session
            .store
            .threads
            .get_mut(&lane)
            .unwrap()
            .last_item_at = None;
        let mut run = RunView {
            id: RunId::from("stopped"),
            lane: lane.clone(),
            status: RunStatus::Stopped,
            origin: Origin {
                kind: OriginKind::Owner,
                label: "demo".into(),
            },
            agent: app.session.store.seat.as_ref().unwrap().agent.clone(),
            requested_agent: None,
            effective_agent: None,
            effective_agent_status: None,
            effective_agent_source: None,
            node: None,
            epoch: None,
            attempt: 1,
            started_at: 1,
            ended_at: Some(2),
            stop_reason: None,
            native_tools_unrestricted: false,
            snapshot_ref: None,
            snapshot_commit: None,
        };
        app.session.store.runs.insert(run.id.clone(), run.clone());
        let cols = app.board_columns(None, "");
        assert!(
            cols[2]
                .cards
                .iter()
                .any(|c| c.id == "thread:th_handbook_sync" && c.badge == "可继续")
        );
        run.id = RunId::from("done");
        run.started_at = 3;
        run.ended_at = Some(4);
        run.status = RunStatus::Done;
        app.session.store.runs.insert(run.id.clone(), run);
        app.session
            .store
            .threads
            .get_mut(&lane)
            .unwrap()
            .last_item_at = Some(4);
        assert!(
            app.board_columns(None, "")[4]
                .cards
                .iter()
                .any(|c| c.id == "thread:th_handbook_sync")
        );
    }
}
