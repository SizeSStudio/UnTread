//! Cross-project Kanban Board projection (S3, 12 §9.1).
//!
//! Pure projection over live `DesktopAppState` (`self.session.store` projects, threads, runs,
//! waiting items, outbox drafts, reviews) — zero extra network round-trips and instant real-time
//! updates.

use std::collections::HashSet;

use ut_protocol::api::types::{LaneId, OutboxId, ProjectId, TsMs};
use ut_protocol::api::views::{
    OutboxStatus, ReviewStatus, RunStatus, ThreadKind, ThreadStatus, WaitingKind,
};

use super::DesktopAppState;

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

impl DesktopAppState {
    /// Projects live state into the 5-column cross-project Kanban board, optionally filtered by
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

        // 1. Decide: pending outbox drafts
        for ob in store.outbox.values() {
            if !matches!(
                ob.status,
                OutboxStatus::QueuedUnsent
                    | OutboxStatus::AwaitingAuth
                    | OutboxStatus::Failed
                    | OutboxStatus::Unknown
            ) {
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

        // 2. Decide: waiting items (skip kinds already projected from `outbox` or `reviews`).
        for w in store.waiting.values() {
            if matches!(
                w.kind,
                WaitingKind::OutboxConfirm | WaitingKind::AwaitingAuth | WaitingKind::ReviewVerdict
            ) {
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
            let subtitle = pname
                .clone()
                .unwrap_or_else(|| "全局待定夺事项".to_owned());
            if !matches_filters(pid.as_ref(), &title, &subtitle, pname.as_deref()) {
                continue;
            }
            let target = w
                .lane
                .clone()
                .map(BoardCardTarget::Thread)
                .or_else(|| pid.clone().map(BoardCardTarget::Project))
                .unwrap_or(BoardCardTarget::Waiting);
            buckets[0].push(BoardCard {
                id: format!("waiting:{}", w.id),
                column: BoardColumnKind::Decide,
                title,
                subtitle,
                badge: "等你定夺".into(),
                project_id: pid,
                project_name: pname,
                updated_at: w.since,
                target,
            });
        }

        // 3. Review: active / pending reviews
        for rev in store.reviews.values() {
            if !matches!(
                rev.status,
                ReviewStatus::Pending | ReviewStatus::Running | ReviewStatus::Paused
            ) {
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
            let subtitle = rev
                .findings
                .as_deref()
                .and_then(|f| f.lines().next())
                .map(|s| s.trim().chars().take(72).collect::<String>())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "等待复核确认".into());
            if !matches_filters(pid.as_ref(), &title, &subtitle, pname.as_deref()) {
                continue;
            }
            buckets[3].push(BoardCard {
                id: format!("review:{}", rev.id.0),
                column: BoardColumnKind::Review,
                title,
                subtitle,
                badge: "待复核".into(),
                project_id: pid,
                project_name: pname,
                updated_at: rev.created_at,
                target: BoardCardTarget::Thread(rev.lane.clone()),
            });
        }

        // 4. Threads across Running / Waiting / Done
        for th in store.threads.values() {
            if th.status == ThreadStatus::Archived
                || matches!(th.kind, ThreadKind::Main | ThreadKind::Feishu)
            {
                continue;
            }
            if claimed_lanes.contains(&th.id) {
                continue;
            }
            let active_run = store.runs.values().find(|r| {
                r.lane == th.id && matches!(r.status, RunStatus::Starting | RunStatus::Running)
            });
            // Never-run empty Idle threads should not clutter "近期完成".
            if active_run.is_none()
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

            let (col_idx, col_kind, badge) = if active_run.is_some()
                || matches!(th.status, ThreadStatus::Running | ThreadStatus::Queued)
            {
                (1, BoardColumnKind::Running, "运行中")
            } else if matches!(th.status, ThreadStatus::Waiting | ThreadStatus::Interrupted) {
                (
                    2,
                    BoardColumnKind::Waiting,
                    if th.status == ThreadStatus::Interrupted {
                        "已中断"
                    } else {
                        "等待中"
                    },
                )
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
            let ts = proj.patrol.last_at.unwrap_or(0);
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
            bucket.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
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
