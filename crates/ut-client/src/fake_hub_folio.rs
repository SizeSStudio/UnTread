//! Fictional Direction A v8 folio fixtures for [`crate::fake_hub::FakeHub`]: project event
//! timelines, unassigned events, the `今日` briefing, and a small read-only `ut-kb` corpus.
//! Every name, address and quote here is made up.

use ut_protocol::api::types::{LaneId, OutboxId, ProjectId, TsMs};
use ut_protocol::api::views::{
    BriefingView, KbHitView, KbOverviewView, KbSearchReply, ProjectEventCategory, ProjectEventView,
    ProjectStatusSnapshot,
};

const HOUR_MS: TsMs = 3_600_000;

/// Demo KB provenance label.
pub(crate) const DEMO_KB_SOURCE: &str = "ut-kb · 演示数据";
const DEMO_KB_ENGINE: &str = "native_ut_kb";
const DEMO_KB_UPDATED_AT: &str = "2025-12-06T05:30:00Z";

#[allow(clippy::too_many_arguments)]
fn event(
    id: &str,
    project: Option<&ProjectId>,
    category: ProjectEventCategory,
    title: &str,
    summary: &str,
    source: &str,
    occurred_at: TsMs,
    thread: Option<&str>,
    outbox: Option<&str>,
    quote: Option<&str>,
) -> ProjectEventView {
    ProjectEventView {
        can_reassign: source.starts_with("飞书") && outbox.is_none(),
        id: id.to_owned(),
        project_id: project.cloned(),
        category,
        title: title.to_owned(),
        summary: summary.to_owned(),
        source: source.to_owned(),
        occurred_at,
        thread_id: thread.map(LaneId::from),
        outbox_id: outbox.map(OutboxId::from),
        quote: quote.map(str::to_owned),
        source_path: None,
        source_url: None,
    }
}

pub(crate) fn demo_project_status_snapshots(
    base_ts: TsMs,
    harbor: &ProjectId,
) -> std::collections::BTreeMap<ProjectId, Vec<ProjectStatusSnapshot>> {
    let mut map = std::collections::BTreeMap::new();
    map.insert(
        harbor.clone(),
        vec![ProjectStatusSnapshot {
            id: "snap_harbor_ops".to_owned(),
            label: "Harbor Roster · 工程与现场".to_owned(),
            summary: "现场 联调验收 · Jira 稳定 (4未关) · 提交 38 · 分支 未并2/僵尸0".to_owned(),
            source: "sdlc_item".to_owned(),
            updated_at: base_ts - 2 * HOUR_MS,
            source_path: None,
            source_url: Some("https://board.example.test/harbor".to_owned()),
        }],
    );
    map
}

/// Day-spread timelines for both demo projects plus two unassigned events. With the demo clock at
/// `base_ts` (13:46 at UTC+8) the hour offsets land on `今天`, `昨天` and earlier days.
pub(crate) fn demo_project_events(
    base_ts: TsMs,
    harbor: &ProjectId,
    handbook: &ProjectId,
) -> Vec<ProjectEventView> {
    use ProjectEventCategory as C;
    let h = Some(harbor);
    let d = Some(handbook);
    vec![
        event(
            "ev_harbor_blk_vendor",
            h,
            C::Blocker,
            "排班接口字段变更待供应商确认",
            "供应商还没给下周切换窗口，v2 字段适配先暂停。",
            "邮件 · Projects/Roster",
            base_ts - HOUR_MS,
            Some("th_harbor_api"),
            Some("ob_harbor_vendor_2"),
            Some("我们这边下周三前给切换时间，字段以 v2 文档为准。"),
        ),
        event(
            "ev_harbor_prog_tests",
            h,
            C::Progress,
            "班次冲突检测补齐边界单测",
            "跨日夜班重叠的 6 个边界用例全部通过。",
            "GitHub · example-org/harbor-roster",
            base_ts - 3 * HOUR_MS,
            Some("th_harbor_sched"),
            None,
            None,
        ),
        event(
            "ev_harbor_patrol",
            h,
            C::Patrol,
            "巡检：2 个卡点，1 份外发待批",
            "读了 3 个来源；供应商确认邮件仍在发件箱。",
            "巡检",
            base_ts - 5 * HOUR_MS,
            None,
            None,
            None,
        ),
        event(
            "ev_harbor_dec_allowance",
            h,
            C::Decision,
            "夜班津贴按起算日归属",
            "项目群对齐：跨日夜班津贴按起算日计。",
            "飞书 · 排班助手项目群",
            base_ts - 20 * HOUR_MS,
            None,
            None,
            Some("就按起算日算吧，财务那边好对账。"),
        ),
        event(
            "ev_harbor_outbox_vendor",
            h,
            C::Outbox,
            "供应商确认邮件已起草",
            "以我名义发给供应商联系人，等你核对。",
            "发件箱",
            base_ts - 26 * HOUR_MS,
            Some("th_harbor_api"),
            Some("ob_harbor_vendor_2"),
            None,
        ),
        event(
            "ev_harbor_note_review",
            h,
            C::Note,
            "排班评审改到周四上午",
            "周四上午评审新版排班规则，提前一天发材料。",
            "手记",
            base_ts - 50 * HOUR_MS,
            None,
            None,
            None,
        ),
        event(
            "ev_handbook_prog_index",
            d,
            C::Progress,
            "巡检索引已更新",
            "新增 4 篇手册条目，目录重建完成。",
            "GitHub · example-org/ops-handbook",
            base_ts - 2 * HOUR_MS,
            Some("th_handbook_sync"),
            None,
            None,
        ),
        event(
            "ev_handbook_dec_weekly",
            d,
            C::Decision,
            "发布说明改为按周汇总",
            "不再逐次发布说明，每周五汇总一次。",
            "飞书 · 运维值班群",
            base_ts - 52 * HOUR_MS,
            None,
            None,
            None,
        ),
        event(
            "ev_misc_supplier_call",
            None,
            C::External,
            "供应商来电：询问月底对账口径",
            "对方想确认月底对账是否沿用旧口径，巡检没能判断归属项目。",
            "邮件 · 收件箱",
            base_ts - 2 * HOUR_MS,
            None,
            None,
            Some("月底对账还按原来的口径走吗？麻烦回个准话。"),
        ),
        event(
            "ev_misc_badge_renewal",
            None,
            C::Other,
            "门禁卡批量续期通知",
            "行政通知本周五前统一续期门禁卡。",
            "飞书 · 行政通知",
            base_ts - 22 * HOUR_MS,
            None,
            None,
            None,
        ),
    ]
}

/// The demo `今日` briefing, generated at 07:46 demo time.
pub(crate) fn demo_briefing(base_ts: TsMs) -> BriefingView {
    BriefingView {
        date_label: "12月6日 周六".to_owned(),
        generated_at: base_ts - 6 * HOUR_MS,
        verdict: "排班接口字段变更仍卡在供应商确认，今天先把确认邮件发出；夜班津贴口径昨日已定，按起算日归属。"
            .to_owned(),
        must_reply_count: 2,
        source_label: "巡检 · 邮件 · 飞书群".to_owned(),
        whisper: Some("今日宜先回信，后推进。".to_owned()),
        water_level: Some(ut_protocol::api::views::WaterLevelView {
            mode: ut_protocol::api::views::WaterLevelMode::Normal,
            since_ms: None,
            days_in_rest: 0,
        }),
        dream_diff: Some(ut_protocol::api::views::DreamRunView {
            run_id: "dream_demo_1".to_owned(),
            ts_ms: base_ts - 5 * HOUR_MS,
            summary_line: "昨晚记忆改了 1 处：USER.md +1".to_owned(),
            files: vec![ut_protocol::api::views::DreamFileDiffSummary {
                path: "USER.md".to_owned(),
                added_count: 1,
                removed_count: 0,
                added_lines: vec!["- 2026-12-06 给外部供应商发邮件倾向先给结论再列要点".to_owned()],
                removed_lines: vec![],
            }],
            archive_paths: vec![],
            rolled_back_at: None,
        }),
        buffered_night_count: 1,
        learned_recent: vec![ut_protocol::api::views::LearnedItemView {
            id: "ln_demo_style_1".to_owned(),
            kind: ut_protocol::api::views::LearnedKindView::StyleNote,
            domain: ut_protocol::api::views::LearningDomainView::Work,
            recipient_key: Some("供应商接口人".to_owned()),
            summary: "对外邮件先亮结论，少用客套铺垫".to_owned(),
            content: "对外邮件先亮结论，少用客套铺垫".to_owned(),
            provenance: "ob_harbor_vendor_2".to_owned(),
            created_at: base_ts - 2 * HOUR_MS,
            status: ut_protocol::api::views::LearnedStatusView::Active,
        }],
    }
}

/// Regenerated briefing after `BriefingRefresh`, reflecting the hub's current counts.
pub(crate) fn refreshed_briefing(
    now: TsMs,
    date_label: String,
    waiting: usize,
    open_blockers: usize,
    must_reply: u32,
) -> BriefingView {
    BriefingView {
        date_label,
        generated_at: now,
        verdict: format!(
            "{waiting} 件事等你定夺，{open_blockers} 个卡点未消解；先处理待批外发，再推进排班接口适配。"
        ),
        must_reply_count: must_reply,
        source_label: "巡检 · 邮件 · 飞书群".to_owned(),
        whisper: Some("今日宜先回信，后推进。".to_owned()),
        water_level: None,
        dream_diff: None,
        buffered_night_count: 0,
        learned_recent: vec![],
    }
}

/// Read-only KB overview of the demo corpus.
pub(crate) fn demo_kb_overview(documents: usize) -> KbOverviewView {
    KbOverviewView {
        engine: DEMO_KB_ENGINE.to_owned(),
        freshness: "fresh".to_owned(),
        last_updated_at: Some(DEMO_KB_UPDATED_AT.to_owned()),
        entities: 42,
        documents: documents as u64,
        chunks: 128,
        events: 87,
        claims: 64,
        capture_pending: 3,
        source: DEMO_KB_SOURCE.to_owned(),
    }
}

fn doc(
    id: &str,
    title: &str,
    domain: &str,
    heading: &str,
    snippet: &str,
    updated: &str,
) -> KbHitView {
    KbHitView {
        artifact_id: id.to_owned(),
        title: title.to_owned(),
        kind: "doc".to_owned(),
        domain: domain.to_owned(),
        heading: heading.to_owned(),
        snippet: snippet.to_owned(),
        updated_at: updated.to_owned(),
    }
}

/// Small fictional KB corpus searched by `Query::KbSearch`.
pub(crate) fn demo_kb_docs() -> Vec<KbHitView> {
    vec![
        doc(
            "kb_doc_shift_rules",
            "排班规则手册 v3",
            "work",
            "跨日夜班的归属规则",
            "跨日夜班以起算日为准，计入当日工时与津贴；交接班重叠不超过 30 分钟。",
            "2025-12-05",
        ),
        doc(
            "kb_doc_vendor_api",
            "供应商排班接口 v2 字段说明",
            "work",
            "字段变更清单",
            "shift_start / shift_end 改为带时区的 ISO 8601；旧字段保留一个版本周期。",
            "2025-12-04",
        ),
        doc(
            "kb_doc_release_notes",
            "发布说明模板",
            "work",
            "按周汇总格式",
            "每周五汇总本周变更：新增、修复、待观察三段，每段不超过五条。",
            "2025-12-03",
        ),
        doc(
            "kb_doc_oncall_handover",
            "值班交接清单",
            "ops",
            "夜班交接要点",
            "交接时确认未关闭告警、待批外发与当班排班冲突，逐项口头复述。",
            "2025-12-01",
        ),
    ]
}

/// Case-insensitive all-tokens match over title, heading, snippet and domain.
pub(crate) fn search_kb_docs(
    docs: &[KbHitView],
    query: &str,
    domain: Option<&str>,
    limit: Option<u32>,
) -> KbSearchReply {
    let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let limit = limit.map_or(10, |l| l as usize);
    let hits = docs
        .iter()
        .filter(|d| domain.is_none_or(|dom| d.domain == dom))
        .filter(|d| {
            let hay =
                format!("{} {} {} {}", d.title, d.heading, d.snippet, d.domain).to_lowercase();
            !tokens.is_empty() && tokens.iter().all(|t| hay.contains(t))
        })
        .take(limit)
        .cloned()
        .collect();
    KbSearchReply {
        hits,
        source: DEMO_KB_SOURCE.to_owned(),
        freshness: "fresh".to_owned(),
        last_updated_at: Some(DEMO_KB_UPDATED_AT.to_owned()),
    }
}
