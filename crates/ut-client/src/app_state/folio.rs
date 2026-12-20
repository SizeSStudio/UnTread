//! Direction A v8 folio state: `今日` briefing, project event timelines, unassigned events, and the
//! read-only `ut-kb` overview / `⌘K` search (PR #412 APIs). Replies to these view queries are not
//! entity-cached by [`crate::store::ClientStore`]; they arrive as [`ViewReply`]s and live here.

use ut_protocol::api::{Query, QueryResult};

use super::*;
use crate::session::ViewReply;

const DAY_MS: i64 = 86_400_000;

/// Chinese label of a timeline event category (`卡点`, `决定`, …).
pub const fn format_event_category(category: ProjectEventCategory) -> &'static str {
    match category {
        ProjectEventCategory::Blocker => "卡点",
        ProjectEventCategory::Decision => "决定",
        ProjectEventCategory::Progress => "推进",
        ProjectEventCategory::Outbox => "外发",
        ProjectEventCategory::Patrol => "巡检",
        ProjectEventCategory::Note => "备注",
        ProjectEventCategory::External => "外部",
        ProjectEventCategory::Milestone => "里程碑",
        ProjectEventCategory::Other => "动态",
    }
}

/// Wire name of a role (`main`, `commit_check`, …) for compact metadata rows.
pub const fn format_role_name(role: ut_protocol::api::types::RoleName) -> &'static str {
    use ut_protocol::api::types::RoleName as R;
    match role {
        R::Main => "main",
        R::Fallback => "fallback",
        R::Review => "review",
        R::Triage => "triage",
        R::Draft => "draft",
        R::CommitCheck => "commit_check",
        R::LensRead => "lens_read",
        R::Dream => "dream",
        R::Title => "title",
        R::Patrol => "patrol",
    }
}

/// Stable ASCII slug of a category, for element ids.
pub const fn event_category_slug(category: ProjectEventCategory) -> &'static str {
    match category {
        ProjectEventCategory::Blocker => "blocker",
        ProjectEventCategory::Decision => "decision",
        ProjectEventCategory::Progress => "progress",
        ProjectEventCategory::Outbox => "outbox",
        ProjectEventCategory::Patrol => "patrol",
        ProjectEventCategory::Note => "note",
        ProjectEventCategory::External => "external",
        ProjectEventCategory::Milestone => "milestone",
        ProjectEventCategory::Other => "other",
    }
}

/// Calendar day index (days since the Unix epoch) of `ts` at `offset_minutes` from UTC.
pub const fn local_day(ts: TsMs, offset_minutes: i32) -> i64 {
    (ts + offset_minutes as i64 * 60_000).div_euclid(DAY_MS)
}

/// One line for a `roles.yaml` binding: `agent · model · @node`, as the seat modal lists them.
pub fn format_role_binding(binding: &ut_protocol::api::roles::RoleBinding) -> String {
    use ut_protocol::api::roles::AgentChoice;
    let mut parts = vec![match &binding.agent {
        AgentChoice::Fixed(id) => id.0.clone(),
        AgentChoice::OtherThanProducer(o) => format!(
            "与产出方不同：{}",
            o.other_than_producer
                .iter()
                .map(|a| a.0.as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        ),
    }];
    if let Some(model) = binding.model.as_deref().filter(|m| !m.trim().is_empty()) {
        parts.push(model.to_owned());
    }
    if let Some(node) = &binding.node {
        let node = serde_json::to_value(node)
            .ok()
            .map(|v| match v {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            })
            .unwrap_or_default();
        if !node.is_empty() {
            parts.push(format!("@{node}"));
        }
    }
    parts.join(" · ")
}

/// `(year, month, day)` of a day index (Howard Hinnant's `civil_from_days`).
pub const fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

/// `今天` / `昨天` / `YYYY-MM-DD` for `day` relative to `today`.
pub fn format_day_label(day: i64, today: i64) -> String {
    match today - day {
        0 => "今天".to_owned(),
        1 => "昨天".to_owned(),
        _ => {
            let (y, m, d) = civil_from_days(day);
            format!("{y:04}-{m:02}-{d:02}")
        }
    }
}

/// `HH:MM` of `ts` at `offset_minutes` from UTC.
pub fn format_clock(ts: TsMs, offset_minutes: i32) -> String {
    let local = ts + i64::from(offset_minutes) * 60_000;
    let mins = local.rem_euclid(DAY_MS) / 60_000;
    format!("{:02}:{:02}", mins / 60, mins % 60)
}

/// Words for an event source slug (wire values stay as they are).
pub fn format_event_source(source: &str) -> &str {
    match source.trim() {
        "feishu" | "feishu_chat" | "lark" => "飞书",
        "feishu_mail" => "飞书邮件",
        "patrol" => "巡检",
        "outbox" => "外发",
        "owner" | "owner@desktop" | "desktop" => "我记录",
        "mail" | "email" | "email_label" => "邮件",
        "thread" | "lane" => "线程",
        "github" => "GitHub",
        "gitlab" => "GitLab",
        "git_pr" => "Git PR",
        "git_issue" => "Git Issue",
        "git_commit" | "git_activity" => "Git 提交",
        "sdlc_item" => "工程现状",
        "external_item" => "外部动态",
        "kb" | "ut_kb" => "知识库",
        other => other,
    }
}

/// `类别 · 来源` for an event row, with the source left out when it only repeats the category
/// (`巡检 · patrol` reads `巡检`).
pub fn event_kind_label(event: &ProjectEventView) -> String {
    let category = format_event_category(event.category);
    let source = format_event_source(&event.source);
    if source.is_empty() || source == category {
        category.to_owned()
    } else {
        format!("{category} · {source}")
    }
}

/// Headline of an event. Ledger events carry `title = summary[..120]`; when the title only
/// restates the summary's start, use the summary's first clause so the two never read twice.
pub fn event_headline(event: &ProjectEventView) -> String {
    const MAX: usize = 40;
    let title = event.title.trim();
    let summary = event.summary.trim();
    let restates = !title.is_empty() && summary.starts_with(title.trim_end_matches('…'));
    if !restates {
        return title.to_owned();
    }
    let clause: String = title
        .split_inclusive(['，', '。', '；', '！', '？', ',', ';', '!', '?'])
        .next()
        .unwrap_or(title)
        .trim_end_matches(['，', '。', '；', ',', ';'])
        .to_owned();
    if clause.chars().count() > MAX {
        let cut: String = clause.chars().take(MAX).collect();
        format!("{cut}…")
    } else {
        clause
    }
}

/// The summary worth showing under [`event_headline`]: `None` when it would only repeat it.
pub fn event_distinct_summary(event: &ProjectEventView) -> Option<&str> {
    let summary = event.summary.trim();
    (!summary.is_empty() && summary != event_headline(event).trim()).then_some(summary)
}

/// Words for a KB engine id (`ut_kb` → `本地知识库`).
pub fn format_kb_engine(engine: &str) -> &str {
    match engine {
        "ut_kb" | "ut-kb" | "native_ut_kb" => "本地知识库",
        "legacy_ts" | "legacy_bridge" => "历史知识库",
        other => other,
    }
}

/// Words for a KB freshness tag (`live` → `实时`).
pub fn format_kb_freshness(freshness: &str) -> &str {
    match freshness {
        "live" | "fresh" => "实时",
        "offline" => "离线",
        "stale" => "待同步",
        other => other,
    }
}

/// A KB `updated_at` (epoch ms/s or ISO-8601) as `YYYY-MM-DD HH:MM` in UTC+8; other text as is.
pub fn format_kb_updated_at(raw: &str) -> String {
    const OWNER_OFFSET_MIN: i32 = 8 * 60;
    let raw = raw.trim();
    let fmt = |ms: TsMs| {
        let (y, m, d) = civil_from_days(local_day(ms, OWNER_OFFSET_MIN));
        format!(
            "{y:04}-{m:02}-{d:02} {}",
            format_clock(ms, OWNER_OFFSET_MIN)
        )
    };
    if let Ok(n) = raw.parse::<i64>() {
        // Seconds until year 2286, milliseconds after.
        return fmt(if n < 10_000_000_000 { n * 1_000 } else { n });
    }
    // `YYYY-MM-DDTHH:MM[:SS…][Z|±HH:MM]`: show date and minute, dropping seconds and zone noise.
    let b = raw.as_bytes();
    if b.len() >= 16
        && b[4] == b'-'
        && b[7] == b'-'
        && (b[10] == b'T' || b[10] == b' ')
        && b[13] == b':'
    {
        return format!("{} {}", &raw[..10], &raw[11..16]);
    }
    if b.len() == 10 && b[4] == b'-' && b[7] == b'-' {
        return raw.to_owned();
    }
    raw.to_owned()
}

/// Opening prompt for a thread spawned from a timeline event (`开线程跟进`).
pub fn event_follow_up_prompt(event: &ProjectEventView) -> String {
    let mut prompt = format!(
        "跟进{}「{}」：{}",
        format_event_category(event.category),
        event.title,
        event.summary
    );
    if let Some(quote) = event.quote.as_deref().filter(|q| !q.trim().is_empty()) {
        prompt.push_str(&format!("\n原话：{quote}"));
    }
    prompt.push_str(&format!("\n来源：{}", format_event_source(&event.source)));
    prompt
}

impl DesktopAppState {
    /// "Now" for timeline day buckets: the demo hub's own clock in demo mode (its fixtures are a
    /// fixed fictional timeline), the host clock on a live hub.
    pub fn timeline_now_ms(&self) -> TsMs {
        if self.is_demo_mode
            && let Some(clock) = self.session.transport.fake_clock_ms()
        {
            return clock;
        }
        now_ms()
    }

    /// Today's day index in the timeline offset.
    pub fn timeline_today(&self) -> i64 {
        local_day(self.timeline_now_ms(), self.timeline_utc_offset_minutes)
    }

    fn query_view(&mut self, query: Query) {
        let _ = self.session.query(query);
    }

    fn query_briefing(&mut self) {
        self.query_view(Query::TodayBriefing);
    }

    fn query_project_events(&mut self, project: Option<ProjectId>) {
        let limit = if project.is_some() {
            PROJECT_EVENTS_LIMIT
        } else {
            UNASSIGNED_EVENTS_LIMIT
        };
        self.query_view(Query::ProjectEvents {
            project,
            limit: Some(limit),
        });
    }

    /// Loads the `今日` folio views: briefing, unassigned events, and the KB overview.
    pub fn refresh_folio_views(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.query_briefing();
        self.query_project_events(None);
        // The `今日` board's `卡点` column reads each project's timeline: fetch the ones not loaded.
        let unloaded: Vec<ProjectId> = self
            .session
            .store
            .projects
            .keys()
            .filter(|pid| !self.project_events.contains_key(*pid))
            .cloned()
            .collect();
        for pid in unloaded {
            self.query_project_events(Some(pid));
        }
        self.query_view(Query::KbOverview);
        self.ingest_view_replies();
    }

    /// Loads (or reloads) one project's dossier timeline.
    pub fn load_project_events(&mut self, project_id: ProjectId) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.query_project_events(Some(project_id));
        self.ingest_view_replies();
    }

    /// Applies view-query replies drained from the session. Returns `true` if anything landed.
    pub(crate) fn ingest_view_replies(&mut self) -> bool {
        let replies = self.session.take_view_replies();
        let landed = !replies.is_empty();
        for reply in replies {
            match reply {
                ViewReply::Ok { query, result } => self.apply_view_result(query, result),
                ViewReply::Err { query, error } => self.apply_view_error(&query, error.message),
            }
        }
        landed
    }

    fn apply_view_result(&mut self, query: Query, result: QueryResult) {
        match (query, result) {
            (Query::TodayBriefing, QueryResult::TodayBriefing(reply)) => {
                if self.briefing_refreshing {
                    self.briefing_refreshing = false;
                    self.push_toast("早报已刷新", ToastTone::Positive);
                }
                self.today_briefing = reply.briefing;
            }
            (Query::ProjectEvents { project: None, .. }, QueryResult::ProjectEvents(reply)) => {
                self.unassigned_events = reply.events;
            }
            (
                Query::ProjectEvents {
                    project: Some(pid), ..
                },
                QueryResult::ProjectEvents(reply),
            ) => {
                self.project_events.insert(pid.clone(), reply.events);
                self.project_status_snapshots
                    .insert(pid, reply.status_snapshots);
            }
            (Query::KbOverview, QueryResult::KbOverview(overview)) => {
                self.kb_overview = Some(overview);
            }
            (Query::SkillsList { project }, QueryResult::SkillsList(reply)) => {
                self.apply_skills_reply(project, reply);
            }
            (
                Query::KbSearch {
                    query,
                    domain,
                    limit,
                },
                QueryResult::KbSearch(reply),
            ) => {
                self.apply_mention_kb_reply(&query, &reply);
                // Dedicated S3 Knowledge Explorer slot (limit 25, scoped by `kb_domain_filter`).
                if limit == Some(super::settings::KB_EXPLORER_SEARCH_LIMIT)
                    && query == self.kb_explorer_query
                    && domain == self.kb_domain_filter
                {
                    self.kb_explorer_reply = Some(reply.clone());
                    self.kb_explorer_loading = false;
                    self.kb_explorer_error = None;
                }
                // `⌘K` palette slot (unscoped, independent of Knowledge Explorer).
                if limit != Some(super::settings::KB_EXPLORER_SEARCH_LIMIT)
                    && domain.is_none()
                    && query == self.kb_search_query
                {
                    self.kb_search_reply = Some(reply);
                    self.kb_search_loading = false;
                    self.kb_search_error = None;
                }
            }
            (Query::ProjectList { archived: true }, QueryResult::ProjectList(page)) => {
                self.apply_archived_projects_reply(page.projects);
            }
            (Query::SourcesStatus, QueryResult::SourcesStatus(reply)) => {
                self.apply_sources_status_reply(reply);
            }
            (Query::HubDiagnostics, QueryResult::HubDiagnostics(diag)) => {
                self.apply_hub_diagnostics_reply(diag);
            }
            (Query::OwnerChart, QueryResult::OwnerChart(view)) => {
                self.apply_owner_chart_reply(*view);
            }
            (Query::OwnerSelfPage { .. }, QueryResult::OwnerSelfPage(page)) => {
                self.apply_owner_self_page_reply(page);
            }
            (Query::FiveRingsSummary, QueryResult::FiveRingsSummary(rings)) => {
                self.apply_five_rings_reply(rings);
            }
            (Query::NodeExternalSessions { .. }, QueryResult::NodeExternalSessions(reply)) => {
                self.external_sessions_loading = false;
                self.external_sessions_error = None;
                self.external_sessions = reply.sessions;
            }
            (Query::BrowserMcpStatus, QueryResult::BrowserMcpStatus(status)) => {
                self.apply_browser_mcp_status_reply(status);
            }
            (Query::HubSettings, QueryResult::HubSettings(view)) => {
                self.apply_hub_settings_reply(*view);
            }
            (Query::ProjectViewContent { .. }, QueryResult::ProjectViewContent(view)) => {
                if matches!(
                    &self.inspector,
                    Some(InspectorState::ProjectView { project_id, view_id })
                        if *project_id == view.project_id && *view_id == view.view_id
                ) {
                    self.project_view_loading = false;
                    self.project_view_error = None;
                    self.project_view_content = Some(view);
                }
            }
            (Query::ProjectViewHealth { .. }, QueryResult::ProjectViewHealth(health)) => {
                let key = (health.project_id.clone(), health.view_id.clone());
                self.project_view_health_loading.remove(&key);
                self.project_view_health.insert(key, health);
            }
            (Query::SoulStatus, QueryResult::SoulStatus(status)) => {
                self.soul_loading = false;
                self.soul_status = Some(*status);
            }
            (Query::RuleCandidates, QueryResult::RuleCandidates(reply)) => {
                self.rule_candidates_loading = false;
                self.rule_candidates = reply.items;
            }
            (Query::LearnedList { .. }, QueryResult::LearnedList(items)) => {
                self.learned_loading = false;
                self.learned_items = items;
            }
            (Query::DreamHistory { .. }, QueryResult::DreamHistory(runs)) => {
                self.dream_loading = false;
                self.dream_history = runs;
            }
            (Query::LifeWorkbench { .. }, QueryResult::LifeWorkbench(wb)) => {
                self.life_workbench_loading = false;
                self.life_workbench = Some(*wb);
            }
            (Query::WeeklyWorkCheckup, QueryResult::WeeklyWorkCheckup(checkup)) => {
                if let Some(wb) = self.life_workbench.as_mut() {
                    wb.weekly_checkup = checkup;
                }
            }
            _ => {}
        }
    }

    fn apply_view_error(&mut self, query: &Query, message: String) {
        if let Query::KbSearch { query: q, .. } = query
            && *q == self.assist.mention_kb_query
        {
            self.assist.mention_kb_loading = false;
        }
        match query {
            Query::TodayBriefing => {
                if self.briefing_refreshing {
                    self.briefing_refreshing = false;
                    self.push_toast(format!("早报读取失败：{message}"), ToastTone::Danger);
                }
            }
            Query::KbSearch {
                query,
                domain,
                limit,
            } => {
                if *limit == Some(super::settings::KB_EXPLORER_SEARCH_LIMIT)
                    && *query == self.kb_explorer_query
                    && *domain == self.kb_domain_filter
                {
                    self.kb_explorer_loading = false;
                    self.kb_explorer_reply = None;
                    self.kb_explorer_error = Some(message.clone());
                }
                if *limit != Some(super::settings::KB_EXPLORER_SEARCH_LIMIT)
                    && domain.is_none()
                    && *query == self.kb_search_query
                {
                    self.kb_search_loading = false;
                    self.kb_search_reply = None;
                    self.kb_search_error = Some(message);
                }
            }
            Query::ProjectEvents { .. } => {
                self.push_toast(format!("事件时间线读取失败：{message}"), ToastTone::Danger);
            }
            Query::SkillsList { project } => {
                let project = project.clone();
                self.apply_skills_error(project, &message);
            }
            Query::SourcesStatus => {
                self.sources_loading = false;
                self.sources_error = Some(message);
            }
            Query::HubDiagnostics => {
                self.diagnostics_loading = false;
            }
            Query::ProjectList { archived: true } => {
                self.archived_loading = false;
            }
            Query::OwnerChart => {
                self.owner_chart_loading = false;
                self.owner_chart_error = Some(message);
            }
            Query::OwnerSelfPage { .. } => {
                self.owner_self_page_loading = false;
                self.owner_self_page_error = Some(message);
            }
            Query::FiveRingsSummary => {
                self.five_rings_loading = false;
                self.five_rings_error = Some(message);
            }
            Query::NodeExternalSessions { .. } => {
                self.external_sessions_loading = false;
                self.external_sessions_error = Some(message);
            }
            Query::BrowserMcpStatus => {
                self.browser_mcp_loading = false;
            }
            Query::HubSettings => {
                self.hub_settings_loading = false;
                self.hub_settings_error = Some(message);
            }
            Query::ProjectViewContent { project, view_id } => {
                if matches!(
                    &self.inspector,
                    Some(InspectorState::ProjectView { project_id, view_id: vid })
                        if project_id == project && vid == view_id
                ) {
                    self.project_view_loading = false;
                    self.project_view_error = Some(message);
                }
            }
            Query::ProjectViewHealth { project, view_id } => {
                self.project_view_health_loading
                    .remove(&(project.clone(), view_id.clone()));
            }
            Query::SoulStatus => {
                self.soul_loading = false;
            }
            Query::RuleCandidates => {
                self.rule_candidates_loading = false;
                self.rule_candidates.clear();
                self.push_toast(format!("读取规则候选失败：{message}"), ToastTone::Danger);
            }
            Query::LearnedList { .. } => {
                self.learned_loading = false;
            }
            Query::DreamHistory { .. } => {
                self.dream_loading = false;
            }
            Query::LifeWorkbench { .. } => {
                self.life_workbench_loading = false;
            }
            _ => {}
        }
    }

    pub(crate) fn require_paired_for_write(&mut self) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        true
    }

    fn send_folio_command(
        &mut self,
        command: Command,
        action: PendingWriteAction,
        failure: &str,
    ) -> bool {
        match self.session.send_command(command) {
            Ok(op_id) => {
                self.pending_actions.insert(op_id, action);
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(format!("{failure}：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Regenerates the briefing (`Command::BriefingRefresh`), then re-reads `TodayBriefing`.
    pub fn refresh_briefing(&mut self) -> bool {
        if self.briefing_refreshing || !self.require_paired_for_write() {
            return false;
        }
        self.briefing_refreshing = true;
        let sent = self.send_folio_command(
            Command::BriefingRefresh,
            PendingWriteAction::RefreshBriefing,
            "刷新早报失败",
        );
        if !sent {
            self.briefing_refreshing = false;
        }
        sent
    }

    /// Saves the user-maintained project definition (`Command::ProjectDefinitionSet`).
    pub fn save_project_definition(&mut self, project_id: ProjectId, summary: String) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        if !self.session.store.projects.contains_key(&project_id) {
            self.push_toast("找不到目标项目", ToastTone::Danger);
            return false;
        }
        self.send_folio_command(
            Command::ProjectDefinitionSet {
                project: project_id.clone(),
                summary: summary.trim().to_owned(),
            },
            PendingWriteAction::SaveProjectDefinition { project_id },
            "保存项目定义失败",
        )
    }

    /// Records a note on a project's timeline (`Command::ProjectNoteAdd`).
    pub fn add_project_note(
        &mut self,
        project_id: ProjectId,
        text: String,
        category: ProjectEventCategory,
    ) -> bool {
        let text = text.trim().to_owned();
        if text.is_empty() || !self.require_paired_for_write() {
            return false;
        }
        if !self.session.store.projects.contains_key(&project_id) {
            self.push_toast("找不到目标项目", ToastTone::Danger);
            return false;
        }
        self.send_folio_command(
            Command::ProjectNoteAdd {
                project: project_id.clone(),
                text,
                category,
            },
            PendingWriteAction::AddProjectNote { project_id },
            "记入时间线失败",
        )
    }

    /// Assigns an unassigned event to a project (`Command::MiscEventAssign`).
    pub fn assign_misc_event(&mut self, event_id: String, project_id: ProjectId) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        if !self.session.store.projects.contains_key(&project_id) {
            self.push_toast("找不到目标项目", ToastTone::Danger);
            return false;
        }
        self.send_folio_command(
            Command::MiscEventAssign {
                event_id: event_id.clone(),
                project: project_id.clone(),
            },
            PendingWriteAction::AssignMiscEvent {
                event_id,
                project_id,
            },
            "归入项目失败",
        )
    }

    /// Refiles an already-assigned event after the owner confirms the project is wrong.
    pub fn reassign_misc_event(
        &mut self,
        event_id: String,
        from_project_id: ProjectId,
        project_id: ProjectId,
    ) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        if !self.session.store.projects.contains_key(&project_id) {
            self.push_toast("找不到目标项目", ToastTone::Danger);
            return false;
        }
        self.send_folio_command(
            Command::MiscEventReassign {
                event_id: event_id.clone(),
                from_project: from_project_id.clone(),
                project: project_id.clone(),
            },
            PendingWriteAction::ReassignMiscEvent {
                event_id,
                from_project_id,
                project_id,
            },
            "更正归项失败",
        )
    }

    /// Dismisses an unassigned event as belonging to no project (`Command::MiscEventDismiss`).
    pub fn dismiss_misc_event(&mut self, event_id: String) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        self.send_folio_command(
            Command::MiscEventDismiss {
                event_id: event_id.clone(),
            },
            PendingWriteAction::DismissMiscEvent { event_id },
            "标记不归项失败",
        )
    }

    /// Resolves or dismisses a tracked mail/deadline event (`Command::EventResolve`).
    pub fn resolve_mail_event(&mut self, event_id: i64, state: impl Into<String>) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        let state = state.into();
        self.send_folio_command(
            Command::EventResolve {
                event_id,
                state: state.clone(),
            },
            PendingWriteAction::ResolveMailEvent { event_id, state },
            "更新待办状态失败",
        )
    }

    /// Promotes a tracked mail event into a first-class Project (`Command::EventPromoteProject`).
    pub fn promote_event_project(
        &mut self,
        event_id: i64,
        name: String,
        group: Option<String>,
    ) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        let clean = name.trim().to_owned();
        if clean.is_empty() {
            self.push_toast("项目名称不能为空", ToastTone::Danger);
            return false;
        }
        self.send_folio_command(
            Command::EventPromoteProject {
                event_id,
                name: clean.clone(),
                group,
            },
            PendingWriteAction::PromoteEventProject {
                event_id,
                name: clean,
            },
            "创建项目失败",
        )
    }

    /// Searches `ut-kb` read-only (`Query::KbSearch`) for the live `⌘K` 知识库 section. Queries
    /// shorter than [`KB_SEARCH_MIN_CHARS`] clear the section instead of hitting the hub.
    pub fn search_kb(&mut self, query: &str, domain: Option<String>, limit: Option<u32>) {
        let trimmed = query.trim().to_owned();
        if trimmed == self.kb_search_query
            && (self.kb_search_loading || self.kb_search_reply.is_some())
        {
            return;
        }
        self.kb_search_query = trimmed.clone();
        self.kb_search_reply = None;
        self.kb_search_error = None;
        if trimmed.chars().count() < KB_SEARCH_MIN_CHARS {
            self.kb_search_loading = false;
            return;
        }
        if !self.session.connection.state().is_connected() {
            self.kb_search_loading = false;
            self.kb_search_error = Some("未连接到主，知识库搜索不可用".to_owned());
            return;
        }
        self.kb_search_loading = true;
        if let Err(err) = self.session.query(Query::KbSearch {
            query: trimmed,
            domain,
            limit,
        }) {
            self.kb_search_loading = false;
            self.kb_search_error = Some(err.to_string());
            return;
        }
        self.ingest_view_replies();
    }

    pub(crate) fn clear_kb_search(&mut self) {
        self.kb_search_query.clear();
        self.kb_search_reply = None;
        self.kb_search_loading = false;
        self.kb_search_error = None;
    }

    pub fn set_timeline_filter(&mut self, filter: ProjectTimelineFilter) {
        self.timeline_filter = filter;
    }

    pub fn set_dossier_composer_mode(&mut self, mode: DossierComposerMode) {
        self.dossier_composer_mode = mode;
    }

    /// Opens a timeline / unassigned event as a read-only evidence card in the `活页`.
    pub fn open_event_inspector(&mut self, event: ProjectEventView) {
        self.inspector = Some(InspectorState::Event(event));
    }

    /// Opens a `⌘K` knowledge-base hit as a read-only quote card in the `活页`.
    pub fn open_kb_hit_inspector(&mut self, hit: KbHitView) {
        self.inspector = Some(InspectorState::KbHit(hit));
    }

    /// Looks an event up across loaded timelines and the unassigned list.
    pub fn find_event(&self, event_id: &str) -> Option<&ProjectEventView> {
        self.project_events
            .values()
            .flatten()
            .chain(self.unassigned_events.iter())
            .find(|e| e.id == event_id)
    }

    /// Loaded timeline of `project_id`, newest first.
    pub fn events_for_project(&self, project_id: &ProjectId) -> &[ProjectEventView] {
        self.project_events
            .get(project_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Calm operational/engineering status snapshots of `project_id`.
    pub fn status_snapshots_for_project(
        &self,
        project_id: &ProjectId,
    ) -> &[ut_protocol::api::views::ProjectStatusSnapshot] {
        self.project_status_snapshots
            .get(project_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// The project's timeline filtered by [`Self::timeline_filter`] and grouped by calendar day,
    /// newest day first (events keep the hub's newest-first order).
    pub fn timeline_day_groups(&self, project_id: &ProjectId) -> Vec<TimelineDayGroup> {
        let today = self.timeline_today();
        let offset = self.timeline_utc_offset_minutes;
        let mut events: Vec<ProjectEventView> = self
            .events_for_project(project_id)
            .iter()
            .filter(|e| self.timeline_filter.matches(e.category))
            .cloned()
            .collect();
        events.sort_by_key(|e| std::cmp::Reverse(e.occurred_at));
        let mut groups: Vec<TimelineDayGroup> = Vec::new();
        for event in events {
            let day = local_day(event.occurred_at, offset);
            match groups.last_mut() {
                Some(g) if g.day == day => g.events.push(event),
                _ => groups.push(TimelineDayGroup {
                    day,
                    label: format_day_label(day, today),
                    events: vec![event],
                }),
            }
        }
        groups
    }

    /// `true` when the project has had business activity today (events today, today's business
    /// activity bucket, or a running / pending-review thread).
    pub fn project_active_today(&self, project: &ProjectView) -> bool {
        if project.business_activity_7d.last().copied().unwrap_or(0) > 0 {
            return true;
        }
        let today = self.timeline_today();
        let offset = self.timeline_utc_offset_minutes;
        self.events_for_project(&project.id)
            .iter()
            .any(|e| local_day(e.occurred_at, offset) == today)
            || self.project_running_or_review_count(&project.id) > 0
    }

    /// Number of projects listed under `tab` (`None` for `按分组`, which shows every project).
    pub fn today_tab_count(&self, tab: TodayProjectTab) -> Option<usize> {
        match tab {
            TodayProjectTab::ByGroup => None,
            _ => Some(self.today_tab_projects(tab).len()),
        }
    }

    /// Projects listed under `tab` on the `今日` board, most urgent first (`按分组`: by group).
    pub fn today_tab_projects(&self, tab: TodayProjectTab) -> Vec<&ProjectView> {
        let all = self.session.store.projects_sorted();
        let mut list: Vec<&ProjectView> = match tab {
            TodayProjectTab::Attention => all
                .into_iter()
                .filter(|p| self.project_needs_attention(p))
                .collect(),
            TodayProjectTab::ActiveToday => all
                .into_iter()
                .filter(|p| self.project_active_today(p))
                .collect(),
            TodayProjectTab::All | TodayProjectTab::ByGroup => all,
        };
        let urgency = |p: &ProjectView| self.project_attention_sort_key(p);
        if tab == TodayProjectTab::ByGroup {
            list.sort_by(|a, b| {
                let ga = normalized_group_label(a.group.as_deref());
                let gb = normalized_group_label(b.group.as_deref());
                (ga == UNGROUPED_PROJECT_LABEL)
                    .cmp(&(gb == UNGROUPED_PROJECT_LABEL))
                    .then_with(|| ga.cmp(gb))
                    .then_with(|| urgency(b).cmp(&urgency(a)))
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.id.cmp(&b.id))
            });
        } else {
            list.sort_by(|a, b| {
                urgency(b)
                    .cmp(&urgency(a))
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        list
    }

    /// One-line board status: the latest patrol verdict, else the project's durable definition.
    pub fn project_status_line(&self, project: &ProjectView) -> String {
        if let Some(sum) = project
            .patrol
            .summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            return sum.to_owned();
        }
        if let Some(def) = project.summary.as_deref().filter(|s| !s.trim().is_empty()) {
            return def.to_owned();
        }
        format!("巡检{}", format_patrol_status(project.patrol.status))
    }

    /// Pending outbox cards of a project shown in the dossier's amber strip.
    pub fn pending_outbox_for_project(&self, project_id: &ProjectId) -> Vec<&OutboxView> {
        self.session
            .store
            .outbox_for_project(project_id)
            .into_iter()
            .filter(|o| {
                matches!(
                    o.status,
                    OutboxStatus::QueuedUnsent
                        | OutboxStatus::Approved
                        | OutboxStatus::AwaitingAuth
                        | OutboxStatus::Failed
                        | OutboxStatus::Unknown
                )
            })
            .collect()
    }

    /// Follow-up reloads once a folio write commits.
    pub(super) fn on_folio_write_committed(&mut self, action: PendingWriteAction) {
        match action {
            PendingWriteAction::RefreshBriefing => self.query_briefing(),
            PendingWriteAction::SaveProjectDefinition { project_id } => {
                let _ = self.session.load_project_status(project_id.clone());
                self.query_project_events(Some(project_id));
                self.push_toast("项目定义已保存", ToastTone::Positive);
            }
            PendingWriteAction::AddProjectNote { project_id } => {
                self.query_project_events(Some(project_id));
                self.push_toast("已记入时间线", ToastTone::Positive);
            }
            PendingWriteAction::AssignMiscEvent {
                event_id,
                project_id,
            } => {
                // Only a committed write moves the event: the `活页` card and the unassigned list
                // follow the hub, never an optimistic guess.
                if let Some(InspectorState::Event(ev)) = &mut self.inspector
                    && ev.id == event_id
                {
                    ev.project_id = Some(project_id.clone());
                }
                self.unassigned_events.retain(|e| e.id != event_id);
                self.query_project_events(None);
                let name = self
                    .session
                    .store
                    .projects
                    .get(&project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                self.query_project_events(Some(project_id));
                self.push_toast(format!("已归入「{name}」"), ToastTone::Positive);
            }
            PendingWriteAction::ReassignMiscEvent {
                event_id,
                from_project_id,
                project_id,
            } => {
                if let Some(InspectorState::Event(ev)) = &mut self.inspector
                    && ev.id == event_id
                {
                    ev.project_id = Some(project_id.clone());
                }
                self.unassigned_events.retain(|e| e.id != event_id);
                self.query_project_events(Some(from_project_id.clone()));
                self.query_project_events(Some(project_id.clone()));
                let moved = self
                    .project_events
                    .get_mut(&from_project_id)
                    .and_then(|events| {
                        events
                            .iter()
                            .position(|e| e.id == event_id)
                            .map(|pos| events.remove(pos))
                    });
                if let Some(mut event) = moved {
                    event.project_id = Some(project_id.clone());
                    self.project_events
                        .entry(project_id.clone())
                        .or_default()
                        .push(event);
                    if let Some(events) = self.project_events.get_mut(&project_id) {
                        events.sort_by(|a, b| {
                            b.occurred_at
                                .cmp(&a.occurred_at)
                                .then_with(|| b.id.cmp(&a.id))
                        });
                    }
                }
                let name = self
                    .session
                    .store
                    .projects
                    .get(&project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                self.query_project_events(Some(project_id));
                self.query_briefing();
                self.push_toast(format!("已更正归入「{name}」"), ToastTone::Positive);
            }
            PendingWriteAction::DismissMiscEvent { event_id } => {
                if matches!(&self.inspector, Some(InspectorState::Event(ev)) if ev.id == event_id) {
                    self.inspector = None;
                }
                self.unassigned_events.retain(|e| e.id != event_id);
                self.query_project_events(None);
                self.push_toast("已标记为不归项", ToastTone::Positive);
            }
            PendingWriteAction::ResolveMailEvent { event_id, state } => {
                let wid = format!("event:{event_id}");
                self.session.store.waiting.remove(&wid);
                self.query_project_events(None);
                self.query_briefing();
                let label = if state == "dropped" {
                    "已忽略该邮件待办"
                } else {
                    "已标记为已处理"
                };
                self.push_toast(label, ToastTone::Positive);
            }
            PendingWriteAction::PromoteEventProject { event_id, name } => {
                if let Some(w) = self
                    .session
                    .store
                    .waiting
                    .get_mut(&format!("event:{event_id}"))
                {
                    w.suggested_project = None;
                }
                self.query_project_events(None);
                self.query_briefing();
                self.push_toast(
                    format!("已创建项目「{name}」并归拢关联邮件"),
                    ToastTone::Positive,
                );
            }
            _ => {}
        }
        self.ingest_view_replies();
    }

/// Error surfacing for a failed folio write. Returns `false` when `action` is not a folio write.
    pub(super) fn on_folio_write_failed(
        &mut self,
        action: &PendingWriteAction,
        message: &str,
    ) -> bool {
        let prefix = match action {
            PendingWriteAction::RefreshBriefing => {
                self.briefing_refreshing = false;
                "刷新早报失败"
            }
            PendingWriteAction::SaveProjectDefinition { .. } => "保存项目定义失败",
            PendingWriteAction::AddProjectNote { .. } => "记入时间线失败",
            PendingWriteAction::AssignMiscEvent { .. } => "归入项目失败",
            PendingWriteAction::ReassignMiscEvent { .. } => "更正归项失败",
            PendingWriteAction::DismissMiscEvent { .. } => "标记不归项失败",
            PendingWriteAction::ResolveMailEvent { .. } => "更新待办状态失败",
            PendingWriteAction::PromoteEventProject { .. } => "创建项目失败",
            _ => return false,
        };
        self.push_toast(format!("{prefix}：{message}"), ToastTone::Danger);
        true
    }
}
