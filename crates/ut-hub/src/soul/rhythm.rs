//! Live companion rhythm coordinator (`DESIGN §读1.3`, `§参1`, `§觉2–4`, `§寸2/6`):
//!
//! Wires the hub's scheduled jobs (`jobs.yaml`) and on-demand `JobRunNow` into real, code-enforced
//! companion loops rather than raw text prompts:
//! 1. **Nightly Dream (`dream` / `nightly_dream`)**: gathers the last 24h provenance-tagged facts,
//!    runs hub-side `RoleName::Dream`, enforces every [`crate::memory::dream`] guardrail via
//!    [`crate::soul::run_and_persist_dream_batch`], and files inferred habit/rhythm candidates only
//!    as `status = 'candidate'` (subject to `dismissals` and `infer_min_convs`).
//! 2. **Routine Lens (`lens_day` / `lens_week` / `lens_month`)**: deterministic offline Liuyao
//!    ledger entries keyed by period (silent, idempotent, zero tokens).
//! 3. **Morning Briefing (`morning_briefing` / `morning`)**: synthesizes live waiting/approval
//!    facts, drains overnight `push_queue` (`buffered_morning`), surfaces last night's `dream_runs`
//!    diff and active week/month outlooks, persists a `briefings` row, gates through
//!    [`crate::soul::evaluate_and_record_push_in_tx`], posts the briefing to `console:main`, and
//!    (outside `WaterLevel::Rest`) posts today's `lens_day` reading as a second standalone
//!    `console:main` message (`定时·每日六爻`).
//! 4. **Dialogue-First Reviews (`evening_wrap` / `daily_review` / `weekly_review` / `monthly_review`)**:
//!    respects `WaterLevel::Rest` (daily stays silent, never marked `not_discussed`; weekly/monthly
//!    stay light), skips quiet days for daily review, opens a real `personal_reviews` row
//!    (`status = 'drafted'` with deadline so overdue unanswered reviews settle as `not_discussed`
//!    without AI ghostwriting), and posts a low-pressure opener to `console:main`.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{OptionalExtension as _, params};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;
use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::{AgentSpec, LaneId, Origin, OriginKind, RoleName};
use ut_protocol::api::views::{
    EntityKind, OutlookHorizonView, PersonalReviewKindView, PersonalReviewStatusView,
    SelfItemKindView, SelfItemPolarityView,
};

use crate::boot::runtime_settings::RuntimeSettings;
use crate::config::roles::{ResolvedRole, RolesHandle};
use crate::feishu::openapi::BoxFut;
use crate::lane::{
    InputKind, InputPayload, LaneEvent, Lanes, MAIN_LANE, ensure_main_lane, post_in_tx,
};
use crate::mcp::redact::SecretRegistry;
use crate::memory::MemoryRepo;
use crate::memory::dream::{DreamLimits, DreamOp, DreamSource};
use crate::node::{NodeHub, OneShotReply};
use crate::push::{DismissalKind, DismissalVerdict, PushCategory, PushDecision, truncate_chars};
use crate::store::{ChangeOp, Store, StoreError, WriteTx, now_ms};

const DAY_MS: i64 = 24 * 3600 * 1000;
const WEEK_MS: i64 = 7 * DAY_MS;
const MONTH_MS: i64 = 30 * DAY_MS;
const DREAM_TIMEOUT: Duration = Duration::from_secs(90);

/// Companion jobs that receive code-orchestrated hub execution rather than raw prompt forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionJobKind {
    Dream,
    LensDay,
    LensWeek,
    LensMonth,
    MorningBriefing,
    DailyReview,
    WeeklyReview,
    MonthlyReview,
}

impl CompanionJobKind {
    pub fn parse(what: &str) -> Option<Self> {
        match what.trim().to_ascii_lowercase().as_str() {
            "dream" | "nightly_dream" => Some(Self::Dream),
            "lens_day" => Some(Self::LensDay),
            "lens_week" => Some(Self::LensWeek),
            "lens_month" => Some(Self::LensMonth),
            "morning_briefing" | "morning" => Some(Self::MorningBriefing),
            "evening_wrap" | "daily_review" => Some(Self::DailyReview),
            "weekly_review" => Some(Self::WeeklyReview),
            "monthly_review" => Some(Self::MonthlyReview),
            _ => None,
        }
    }
}

/// Abstract one-shot runner for `RoleName::Dream` (production uses [`NodeHub`]; tests inject a fake).
pub trait DreamOneShotPort: Send + Sync {
    fn dream_one_shot(
        &self,
        agent: AgentSpec,
        prompt: String,
        output_schema: serde_json::Value,
        timeout: Duration,
    ) -> BoxFut<'_, Result<OneShotReply, String>>;
}

impl DreamOneShotPort for NodeHub {
    fn dream_one_shot(
        &self,
        agent: AgentSpec,
        prompt: String,
        output_schema: serde_json::Value,
        timeout: Duration,
    ) -> BoxFut<'_, Result<OneShotReply, String>> {
        Box::pin(async move {
            NodeHub::one_shot(
                self,
                RoleName::Dream,
                agent,
                prompt,
                Some(output_schema),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())
        })
    }
}

/// Shared hub dependencies used by scheduled timers and `JobRunNow` for companion loops.
#[derive(Clone)]
pub struct RhythmDeps {
    pub store: Store,
    pub lanes: Lanes,
    pub nodes: Arc<dyn DreamOneShotPort>,
    pub roles: RolesHandle,
    pub memory: Option<Arc<MemoryRepo>>,
    pub secrets: Arc<SecretRegistry>,
    pub rt_rx: watch::Receiver<RuntimeSettings>,
}

impl RhythmDeps {
    pub fn timezone(&self) -> TimeZone {
        let tz_name = self.rt_rx.borrow().tz_name();
        crate::soul::resolve_timezone(Some(&tz_name))
    }
}

/// Outcome of one synchronous DB-level companion job (`lens_*`, `morning_briefing`, `*_review`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncJobOutcome {
    LensRecorded {
        reading_id: String,
        period: String,
    },
    LensAlreadyExists {
        period: String,
    },
    BriefingPosted {
        date_label: String,
        buffered_drained: usize,
    },
    ReviewOpened {
        review_id: String,
        period: String,
    },
    SkippedRest,
    SkippedQuietDay,
    Gated(String),
}

/// Outcome of an async nightly `dream` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamJobOutcome {
    Applied {
        run_id: String,
        files_changed: usize,
        candidates_proposed: usize,
    },
    NoChanges,
    QuietDay,
    MemoryUnavailable,
}

fn agent_of(role: &ResolvedRole) -> AgentSpec {
    AgentSpec {
        agent: match &role.agent {
            AgentChoice::Fixed(a) => a.clone(),
            AgentChoice::OtherThanProducer(o) => o
                .other_than_producer
                .first()
                .cloned()
                .unwrap_or_else(|| "claude-agent-acp".into()),
        },
        model: role.model.clone(),
        thinking: None,
    }
}

fn period_key_for(horizon: OutlookHorizonView, now: i64, tz: &TimeZone) -> String {
    let Ok(ts) = Timestamp::from_millisecond(now) else {
        return "unknown".to_owned();
    };
    let z = ts.to_zoned_datetime(tz.clone());
    match horizon {
        OutlookHorizonView::Day => format!("{:04}-{:02}-{:02}", z.year(), z.month(), z.day()),
        OutlookHorizonView::Week => {
            let iw = z.date().iso_week_date();
            format!("{:04}-W{:02}", iw.year(), iw.week())
        }
        OutlookHorizonView::Month => format!("{:04}-{:02}", z.year(), z.month()),
    }
}

// ---------------------------------------------------------------- 1. Routine Lens (§参1)

/// Runs a silent, deterministic, idempotent routine Liuyao cast (`lens_day` / `lens_week` /
/// `lens_month`). Never occupies proactive push quota and never duplicates within a period.
pub fn run_routine_lens_job_in_tx(
    tx: &WriteTx<'_>,
    horizon: OutlookHorizonView,
    tz: &TimeZone,
) -> Result<SyncJobOutcome, StoreError> {
    let now = tx.now();
    let period = period_key_for(horizon, now, tz);
    let (h_tag, question) = match horizon {
        OutlookHorizonView::Day => ("day", format!("今日（{period}）节奏与留意")),
        OutlookHorizonView::Week => ("week", format!("本周（{period}）整体节奏与留意")),
        OutlookHorizonView::Month => ("month", format!("本月（{period}）整体节奏与留意")),
    };
    let routine_matter = format!("routine:{h_tag}:{period}");
    let exists: bool = tx
        .prepare_cached("SELECT 1 FROM readings WHERE matter_id = ?1 LIMIT 1")?
        .query_row([&routine_matter], |_| Ok(()))
        .optional()?
        .is_some();
    if exists {
        return Ok(SyncJobOutcome::LensAlreadyExists { period });
    }
    let (reading, _cast) = crate::life::cast_liuyao_and_record_in_tx(
        tx,
        &question,
        "time",
        None,
        None,
        Some(&routine_matter),
        tz,
    )
    .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))?;
    Ok(SyncJobOutcome::LensRecorded {
        reading_id: reading.id,
        period,
    })
}

// ---------------------------------------------------------------- 2. Morning Briefing (§触1 / §寸6)

/// Synthesizes live morning facts, drains overnight `buffered_morning` pushes, persists a
/// `briefings` row, evaluates [`PushCategory::MorningBriefing`], and posts a grounded briefing
/// request to `console:main`.
pub fn run_morning_briefing_job_in_tx(
    tx: &WriteTx<'_>,
    tz: &TimeZone,
    source_msg_id: String,
    manual: bool,
) -> Result<SyncJobOutcome, StoreError> {
    let now = tx.now();
    let date_label = period_key_for(OutlookHorizonView::Day, now, tz);
    let summary = crate::api::views::synthesize_briefing_in_tz(tx, now, tz)?;
    let buffered = crate::soul::drain_buffered_morning_pushes_in_tx(tx)?;
    let wl = crate::soul::get_water_level(tx);
    let days_in_rest = wl.days_in_rest(now, tz);
    let active_dream = crate::soul::latest_active_dream_diff(tx, now);
    let outlooks = crate::life::list_outlooks(tx, 6).unwrap_or_default();
    let week_outlook = outlooks
        .iter()
        .find(|o| o.horizon == OutlookHorizonView::Week)
        .and_then(|o| o.items.first())
        .map(|i| i.text.clone());
    let today_routine_key = format!("routine:day:{date_label}");
    let today_lens: Option<String> = tx
        .prepare_cached("SELECT claim FROM readings WHERE matter_id = ?1 ORDER BY ts DESC LIMIT 1")?
        .query_row([&today_routine_key], |r| r.get(0))
        .optional()?;

    let mut whisper_parts: Vec<String> = Vec::new();
    if wl.is_rest() {
        if days_in_rest >= 3 {
            whisper_parts.push(format!(
                "省心中 · 第 {days_in_rest} 天（若想回常态说一声即可，不回则继续省心）"
            ));
        } else {
            whisper_parts.push(format!("省心中 · 第 {days_in_rest} 天"));
        }
    }
    if !buffered.is_empty() {
        whisper_parts.push(format!("夜里暂存 {} 条已并入早报", buffered.len()));
    }
    if let Some(ref d) = active_dream
        && !d.files.is_empty()
    {
        whisper_parts.push(format!("昨晚记忆变动 {} 个文件", d.files.len()));
    }
    if let Some(ref ol) = week_outlook {
        whisper_parts.push(format!("本周留意：{}", truncate_chars(ol, 48)));
    }
    let whisper = if whisper_parts.is_empty() {
        summary.whisper.clone()
    } else {
        Some(whisper_parts.join(" · "))
    };

    tx.prepare_cached(
        "INSERT INTO briefings(date_label, generated_at, verdict, must_reply_count, source_label, whisper)
         VALUES (?1, ?2, ?3, ?4, 'rhythm:morning', ?5)",
    )?
    .execute(params![
        date_label,
        now,
        summary.verdict,
        i64::from(summary.must_reply_count),
        whisper,
    ])?;
    tx.emit(EntityKind::Waiting, "briefing:today", ChangeOp::Upsert)?;

    if !manual {
        let fcm_active = crate::soul::has_active_fcm_token(tx);
        let (_pq_id, decision) = crate::soul::evaluate_and_record_push_in_tx(
            tx,
            PushCategory::MorningBriefing,
            Some(&format!("briefing:{date_label}")),
            "早报",
            &summary.verdict,
            Some(MAIN_LANE),
            None,
            None,
            fcm_active,
            tz,
        )?;
        if matches!(decision, PushDecision::Suppress | PushDecision::Expired) {
            return Ok(SyncJobOutcome::Gated(format!("{decision:?}")));
        }
    }

    let mut prompt = vec![format!("【早报事实汇编 · {date_label}】")];
    if wl.is_rest() {
        prompt.push(format!(
            "当前处于省心水位（第 {days_in_rest} 天）：早报只留等主人处理的事项和最多 1 条留意，保持简短轻柔。"
        ));
        if days_in_rest >= 3 {
            prompt.push(
                "今天是省心第 3 天及以上，结尾可轻问一句「要不要回常态？不回就继续省心」。".into(),
            );
        }
    }
    prompt.push(format!(
        "- 总体判断：{}（待回复/待拍板 {} 条）",
        summary.verdict, summary.must_reply_count
    ));
    if !buffered.is_empty() {
        prompt.push(format!("- 夜里暂存（{} 条）：", buffered.len()));
        for (title, body) in buffered.iter().take(6) {
            prompt.push(format!(
                "  * {}：{}",
                truncate_chars(title, 40),
                truncate_chars(body, 80)
            ));
        }
    }
    if let Some(d) = active_dream
        && !d.files.is_empty()
    {
        prompt.push(format!("- 昨晚记忆变动：{}", d.summary_line));
    }
    if let Some(ol) = week_outlook {
        prompt.push(format!("- 本周前瞻落点：{ol}"));
    }
    prompt.push(
        "请用安静克制的口吻给主人整理今早简报，不堆砌清单（例行六爻会作为独立一条另发，无需并入早报）。"
            .into(),
    );

    ensure_main_lane(tx).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
    let liuyao_msg_id = format!("{source_msg_id}:liuyao");
    let ev = LaneEvent {
        lane: LaneId(MAIN_LANE.to_owned()),
        kind: InputKind::Timer,
        source: "timer".into(),
        source_msg_id,
        origin: Origin {
            kind: OriginKind::Job,
            label: "定时·早报".into(),
        },
        device: None,
        payload: InputPayload {
            text: prompt.join("\n"),
            data: json!({
                "do": "morning_briefing",
                "date": date_label,
                "rest": wl.is_rest(),
                "buffered_count": buffered.len(),
            }),
            ..InputPayload::default()
        },
        not_before: None,
    };
    post_in_tx(tx, &ev).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;

    if let Some(lens) = today_lens
        && !wl.is_rest()
    {
        let liuyao_text = format!(
            "【今日例行六爻 · {date_label}】\n\
             - 卦象记录：{lens}\n\
             请作为独立一条发给主人，按先秦观象系辞（liuyao-guanxiang）稍微展开讲清楚今日节奏与留意：保留本卦/之卦/动爻原辞，依次点出观象与变象、贞动悔与层位、互卦或大象校正，落到一句明确断语和 1–2 个今天可对照的现实迹象；不套五行/纳甲/六亲/世应，口吻克制平实。"
        );
        let liuyao_ev = LaneEvent {
            lane: LaneId(MAIN_LANE.to_owned()),
            kind: InputKind::Timer,
            source: "timer".into(),
            source_msg_id: liuyao_msg_id,
            origin: Origin {
                kind: OriginKind::Job,
                label: "定时·每日六爻".into(),
            },
            device: None,
            payload: InputPayload {
                text: liuyao_text,
                data: json!({
                    "do": "daily_liuyao",
                    "date": date_label,
                }),
                ..InputPayload::default()
            },
            not_before: None,
        };
        post_in_tx(tx, &liuyao_ev)
            .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
    }

    Ok(SyncJobOutcome::BriefingPosted {
        date_label,
        buffered_drained: buffered.len(),
    })
}

// ---------------------------------------------------------------- 3. Dialogue-First Reviews (§觉4 / §寸6)

/// Compiles period facts, checks quiet-day / rest-mode rules, opens a real `personal_reviews` row
/// (`status = 'drafted'` with deadline so unanswered reviews auto-settle as `not_discussed`), and
/// posts a calm dialogue opener onto `console:main`.
pub fn run_review_job_in_tx(
    tx: &WriteTx<'_>,
    kind: PersonalReviewKindView,
    tz: &TimeZone,
    source_msg_id: String,
    manual: bool,
) -> Result<SyncJobOutcome, StoreError> {
    let now = tx.now();
    let wl = crate::soul::get_water_level(tx);
    // DESIGN §寸6: during 省心 mode, scheduled daily review stays silent and is NOT marked 未聊.
    if !manual && kind == PersonalReviewKindView::Daily && wl.is_rest() {
        return Ok(SyncJobOutcome::SkippedRest);
    }

    let (horizon, window_ms, kind_zh) = match kind {
        PersonalReviewKindView::Daily => (OutlookHorizonView::Day, DAY_MS, "日复盘"),
        PersonalReviewKindView::Weekly => (OutlookHorizonView::Week, WEEK_MS, "周复盘"),
        PersonalReviewKindView::Monthly => (OutlookHorizonView::Month, MONTH_MS, "月复盘"),
        PersonalReviewKindView::Matter => (OutlookHorizonView::Day, DAY_MS, "事收复盘"),
    };
    let period = period_key_for(horizon, now, tz);
    let since = now.saturating_sub(window_ms);

    let event_summaries: Vec<String> = tx
        .prepare_cached(
            "SELECT summary FROM events WHERE created_at >= ?1 ORDER BY created_at DESC LIMIT 6",
        )?
        .query_map([since], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let approvals_decided: i64 = tx
        .prepare_cached("SELECT COUNT(*) FROM approvals WHERE decided_at >= ?1")?
        .query_row([since], |r| r.get(0))
        .unwrap_or(0);
    let outbox_sent: i64 = tx
        .prepare_cached("SELECT COUNT(*) FROM outbox WHERE updated_at >= ?1 AND status = 'sent'")?
        .query_row([since], |r| r.get(0))
        .unwrap_or(0);
    let notes_count: i64 = tx
        .prepare_cached("SELECT COUNT(*) FROM life_notes WHERE ts >= ?1")?
        .query_row([since], |r| r.get(0))
        .unwrap_or(0);
    let owner_turns: i64 = tx
        .prepare_cached(
            "SELECT COUNT(*) FROM inputs WHERE ts >= ?1 AND origin_kind = 'owner' AND kind = 'user'",
        )?
        .query_row([since], |r| r.get(0))
        .unwrap_or(0);

    // DESIGN §觉4: a completely quiet day skips scheduled daily review silently.
    if !manual
        && kind == PersonalReviewKindView::Daily
        && event_summaries.is_empty()
        && approvals_decided == 0
        && outbox_sent == 0
        && notes_count == 0
        && owner_turns == 0
    {
        return Ok(SyncJobOutcome::SkippedQuietDay);
    }

    if !manual {
        let fcm_active = crate::soul::has_active_fcm_token(tx);
        let (_pq_id, decision) = crate::soul::evaluate_and_record_push_in_tx(
            tx,
            PushCategory::ReviewOpening,
            Some(&format!("review:{kind_zh}:{period}")),
            kind_zh,
            &format!("{period} {kind_zh}"),
            Some(MAIN_LANE),
            None,
            None,
            fcm_active,
            tz,
        )?;
        if !matches!(
            decision,
            PushDecision::Deliver { .. } | PushDecision::AppCountOnly
        ) {
            return Ok(SyncJobOutcome::Gated(format!("{decision:?}")));
        }
    }

    let mut facts = vec![format!(
        "{period} 事实概要：处理审批 {approvals_decided} 项 · 外发 {outbox_sent} 条 · 随手记 {notes_count} 条 · 主对话 {owner_turns} 轮。"
    )];
    if !event_summaries.is_empty() {
        facts.push("主要事件：".into());
        for s in event_summaries.iter().take(5) {
            facts.push(format!("- {}", truncate_chars(s, 72)));
        }
    }
    let active_outlooks = crate::life::list_outlooks(tx, 4).unwrap_or_default();
    if let Some(ol) = active_outlooks.iter().find(|o| o.horizon == horizon) {
        let items: Vec<String> = ol
            .items
            .iter()
            .map(|i| truncate_chars(&i.text, 48))
            .collect();
        if !items.is_empty() {
            facts.push(format!("本期前瞻待回看（{}）：{}", ol.id, items.join("；")));
        }
    }
    let draft_facts = facts.join("\n");

    let review = crate::life::submit_personal_review_in_tx(
        tx,
        None,
        kind,
        &period,
        Some(&draft_facts),
        None,
        Some(PersonalReviewStatusView::Drafted),
    )
    .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))?;

    let mut opener = vec![
        format!("【{kind_zh}开场 · {period} · review_id={}】", review.id),
        draft_facts,
    ];
    if wl.is_rest() {
        opener.push("当前处于省心水位：只轻回看一句、给最多 1 条留意，问题可以不答。".into());
    } else if matches!(
        kind,
        PersonalReviewKindView::Weekly | PersonalReviewKindView::Monthly
    ) {
        opener.push(
            "复盘是一场对话，不是问卷：先给上面这段简洁事实初稿，再问 1–2 个开放问题（包含一句「这段时间哪个时刻是松的？」），顺带邀请主人聊聊下一期前瞻；等主人开口后再用 review_submit / outlook_submit / noticing_record 落档，绝不代写主人感受，不想聊就停。"
                .into(),
        );
    } else {
        opener.push(
            "日复盘保持轻盈：简短展示今日事实初稿，轻问 1 个开放问题即可；主人回复后用 review_submit 落档，没回或不想聊不追问。"
                .into(),
        );
    }

    ensure_main_lane(tx).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
    let ev = LaneEvent {
        lane: LaneId(MAIN_LANE.to_owned()),
        kind: InputKind::Timer,
        source: "timer".into(),
        source_msg_id,
        origin: Origin {
            kind: OriginKind::Job,
            label: format!("定时·{kind_zh}"),
        },
        device: None,
        payload: InputPayload {
            text: opener.join("\n\n"),
            data: json!({
                "do": format!("{kind:?}"),
                "review_id": review.id,
                "period": period,
            }),
            ..InputPayload::default()
        },
        not_before: None,
    };
    post_in_tx(tx, &ev).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
    Ok(SyncJobOutcome::ReviewOpened {
        review_id: review.id,
        period,
    })
}

/// Dispatches any synchronous DB-only companion job (`lens_*`, `morning_briefing`, `*_review`).
pub fn run_sync_companion_job_in_tx(
    tx: &WriteTx<'_>,
    kind: CompanionJobKind,
    tz: &TimeZone,
    source_msg_id: String,
    manual: bool,
) -> Result<Option<SyncJobOutcome>, StoreError> {
    let outcome = match kind {
        CompanionJobKind::Dream => return Ok(None),
        CompanionJobKind::LensDay => run_routine_lens_job_in_tx(tx, OutlookHorizonView::Day, tz)?,
        CompanionJobKind::LensWeek => run_routine_lens_job_in_tx(tx, OutlookHorizonView::Week, tz)?,
        CompanionJobKind::LensMonth => {
            run_routine_lens_job_in_tx(tx, OutlookHorizonView::Month, tz)?
        }
        CompanionJobKind::MorningBriefing => {
            run_morning_briefing_job_in_tx(tx, tz, source_msg_id, manual)?
        }
        CompanionJobKind::DailyReview => {
            run_review_job_in_tx(tx, PersonalReviewKindView::Daily, tz, source_msg_id, manual)?
        }
        CompanionJobKind::WeeklyReview => run_review_job_in_tx(
            tx,
            PersonalReviewKindView::Weekly,
            tz,
            source_msg_id,
            manual,
        )?,
        CompanionJobKind::MonthlyReview => run_review_job_in_tx(
            tx,
            PersonalReviewKindView::Monthly,
            tz,
            source_msg_id,
            manual,
        )?,
    };
    Ok(Some(outcome))
}

// ---------------------------------------------------------------- 4. Nightly Dream Runner (§读1.3)

#[derive(Debug, Deserialize)]
struct DreamModelResponse {
    #[serde(default)]
    ops: Vec<DreamOpPayload>,
    #[serde(default)]
    self_candidates: Vec<DreamSelfCandidate>,
}

#[derive(Debug, Deserialize)]
struct DreamOpPayload {
    op: String,
    path: String,
    #[serde(default)]
    line: Option<String>,
    #[serde(default)]
    old_line: Option<String>,
    #[serde(default)]
    new_line: Option<String>,
    #[serde(default)]
    provenance: Option<String>,
    #[serde(default)]
    speaker: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DreamSelfCandidate {
    kind: String,
    #[serde(default)]
    polarity: Option<String>,
    title: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    evidence_run_ids: Vec<String>,
}

fn parse_dream_source(p: &DreamOpPayload) -> DreamSource {
    match p
        .provenance
        .as_deref()
        .unwrap_or("other_person")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "owner_statement" | "owner" => DreamSource::OwnerMain,
        "confirmed_review" | "review" => DreamSource::ReviewConfirmed,
        "web" => DreamSource::Web {
            url: p.url.clone().unwrap_or_default(),
        },
        "group" => DreamSource::Group {
            name: p.speaker.clone().unwrap_or_else(|| "群聊".to_owned()),
        },
        "lens" => DreamSource::Lens,
        "crosscheck" => DreamSource::Crosscheck,
        "outlook" => DreamSource::Outlook,
        "unconfirmed_review" => DreamSource::ReviewUnconfirmed,
        _ => DreamSource::OtherPerson {
            who: p.speaker.clone().unwrap_or_else(|| "他人".to_owned()),
        },
    }
}

fn extract_json_object(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json")
        && let Some(end) = rest.rfind("```")
    {
        return rest[..end].trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```")
        && let Some(end) = rest.rfind("```")
    {
        return rest[..end].trim();
    }
    if let (Some(s), Some(e)) = (trimmed.find('{'), trimmed.rfind('}'))
        && s <= e
    {
        return &trimmed[s..=e];
    }
    trimmed
}

fn to_dream_op(p: DreamOpPayload) -> Option<DreamOp> {
    let path = p.path.trim().to_owned();
    let source = parse_dream_source(&p);
    match p.op.trim().to_ascii_lowercase().as_str() {
        "append" | "add" | "add_line" => {
            let line = p.line?.trim().to_owned();
            if line.is_empty() {
                return None;
            }
            Some(DreamOp::AddLine { path, line, source })
        }
        "replace" | "replace_line" => {
            let old_line = p.old_line?.trim().to_owned();
            let new_line = p.new_line?.trim().to_owned();
            if old_line.is_empty() || new_line.is_empty() {
                return None;
            }
            Some(DreamOp::ReplaceLine {
                path,
                old_line,
                new_line,
                source,
            })
        }
        "remove" | "delete" | "forget" | "forget_line" => {
            let old_line = p.old_line.or(p.line)?.trim().to_owned();
            if old_line.is_empty() {
                return None;
            }
            Some(DreamOp::ForgetLine {
                path,
                old_line,
                reason: p.reason.unwrap_or_else(|| "过时条目沉淀".to_owned()),
                source,
            })
        }
        _ => None,
    }
}

fn dream_output_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "ops": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "op": { "type": "string", "enum": ["append", "replace", "remove"] },
                        "path": { "type": "string" },
                        "line": { "type": "string" },
                        "old_line": { "type": "string" },
                        "new_line": { "type": "string" },
                        "provenance": {
                            "type": "string",
                            "enum": ["owner_statement", "confirmed_review", "other_person", "web"]
                        },
                        "source_ref": { "type": "string" },
                        "reason": { "type": "string" }
                    },
                    "required": ["op", "path"]
                }
            },
            "self_candidates": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["habit", "rhythm"] },
                        "polarity": { "type": "string", "enum": ["drain", "nourish", "neutral"] },
                        "title": { "type": "string" },
                        "detail": { "type": "string" },
                        "evidence_run_ids": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["kind", "title", "evidence_run_ids"]
                }
            }
        },
        "required": ["ops", "self_candidates"]
    })
}

/// Runs one nightly `dream` memory consolidation pass:
/// 1. Gathers the last 24h non-secret provenance-tagged digest (never `self.yaml` or secrets).
/// 2. Calls `RoleName::Dream` via [`DreamOneShotPort`].
/// 3. Validates & applies all memory ops through [`crate::soul::run_and_persist_dream_batch`].
/// 4. Proposes valid inferred habit/rhythm candidates (`status = 'candidate'`, gated by
///    `dismissals` and `infer_min_convs`).
pub async fn run_dream_job(deps: &RhythmDeps, force: bool) -> Result<DreamJobOutcome, String> {
    let Some(memory) = deps.memory.clone() else {
        return Ok(DreamJobOutcome::MemoryUnavailable);
    };
    let tz = deps.timezone();
    let now = now_ms();
    let since = now.saturating_sub(DAY_MS);

    let digest_lines: Vec<String> = deps
        .store
        .read(move |c| {
            let mut lines = Vec::new();
            let mut st_in = c.prepare(
                "SELECT id, payload_json FROM inputs
                 WHERE lane = 'console:main' AND origin_kind = 'owner' AND kind = 'user' AND ts >= ?1
                 ORDER BY ts ASC LIMIT 20",
            )?;
            for row in st_in.query_map([since], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
                let (id, raw_json) = row?;
                let text = serde_json::from_str::<InputPayload>(&raw_json)
                    .map(|p| p.text)
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    lines.push(format!(
                        "[src=owner_statement ref=in:{id}] {}",
                        truncate_chars(&text, 200)
                    ));
                }
            }
            let mut st_rev = c.prepare(
                "SELECT id, period, owner_reflection FROM personal_reviews
                 WHERE status = 'done' AND owner_reflection IS NOT NULL AND ended_at >= ?1
                 ORDER BY ended_at ASC LIMIT 5",
            )?;
            for row in st_rev.query_map([since], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (id, period, refl) = row?;
                lines.push(format!(
                    "[src=confirmed_review ref={id}] ({period}) {}",
                    truncate_chars(&refl, 220)
                ));
            }
            let mut st_notes = c.prepare(
                "SELECT id, text FROM life_notes WHERE ts >= ?1 ORDER BY ts ASC LIMIT 12",
            )?;
            for row in st_notes.query_map([since], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                let (id, text) = row?;
                lines.push(format!(
                    "[src=owner_statement ref={id}] {}",
                    truncate_chars(&text, 160)
                ));
            }
            let mut st_ev = c.prepare(
                "SELECT id, source, summary FROM events WHERE created_at >= ?1 ORDER BY created_at DESC LIMIT 12",
            )?;
            for row in st_ev.query_map([since], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (id, src, summary) = row?;
                lines.push(format!(
                    "[src=other_person ref=event:{id} source={src}] {}",
                    truncate_chars(&summary, 160)
                ));
            }
            Ok::<_, StoreError>(lines)
        })
        .await
        .map_err(|e| e.to_string())?;

    if digest_lines.is_empty() && !force {
        return Ok(DreamJobOutcome::QuietDay);
    }

    let user_md = memory
        .read_page("USER.md")
        .await
        .ok()
        .flatten()
        .map(|p| truncate_chars(&p.content, 1600))
        .unwrap_or_default();
    let memory_md = memory
        .read_page("MEMORY.md")
        .await
        .ok()
        .flatten()
        .map(|p| truncate_chars(&p.content, 1600))
        .unwrap_or_default();
    let today_label = period_key_for(OutlookHorizonView::Day, now, &tz);

    let raw_prompt = format!(
        "你是 UnTread 的夜间记忆沉淀角色（dream，日期 {today_label}）。\n\
         严格规则：\n\
         1. 只允许写 USER.md、MEMORY.md、people/*.md、groups/*.md、projects/*.md、topics/*.md、sources/*.md；绝不写 AGENTS.md / SOUL.md / VOICE.md / self/*。\n\
         2. 只有 src=owner_statement 或 src=confirmed_review 才能进 USER.md / MEMORY.md；他人言论只能进 people/ 或 groups/，且必须写成「某某提及：……」。\n\
         3. 新增行尽量带日期（如 `- {today_label} ...`），每次净增不超过 6 行，宁缺毋滥；没有值得沉淀的新事实就返回空的 ops 和 self_candidates。\n\
         4. 情绪当下的自我否定不提炼进 USER.md；self_candidates 只描述具体行为与时间，不下人格标签，且必须给出至少 2 个不同来源 ref。\n\n\
         【当前 USER.md】\n{user_md}\n\n\
         【当前 MEMORY.md】\n{memory_md}\n\n\
         【过去 24 小时事实摘录】\n{}\n\n\
         请只输出合法 JSON 对象 {{\"ops\": [...], \"self_candidates\": [...]}}。",
        digest_lines.join("\n")
    );
    let safe_prompt = deps.secrets.redact(&raw_prompt);
    let role = deps.roles.current().resolve(RoleName::Dream);
    let agent = agent_of(&role);

    let reply = deps
        .nodes
        .dream_one_shot(agent, safe_prompt, dream_output_schema(), DREAM_TIMEOUT)
        .await?;
    let json_slice = extract_json_object(&reply.output);
    let parsed: DreamModelResponse = serde_json::from_str(json_slice)
        .map_err(|e| format!("dream returned invalid JSON: {e}"))?;

    let ops: Vec<DreamOp> = parsed.ops.into_iter().filter_map(to_dream_op).collect();
    let mut run_id = String::new();
    let mut files_changed = 0usize;
    if !ops.is_empty() {
        let diff = crate::soul::run_and_persist_dream_batch(
            &deps.store,
            &memory,
            &ops,
            &DreamLimits::default(),
            &tz,
        )
        .await?;
        run_id = diff.run_id;
        files_changed = diff.files.len();
    }

    let thresholds = crate::life::load_measure_thresholds(Some(memory.root()));
    let candidates = parsed.self_candidates;
    let proposed = if candidates.is_empty() {
        0
    } else {
        deps.store
            .write(move |tx| {
                let mut count = 0usize;
                for cand in candidates.into_iter().take(6) {
                    let verdict = crate::soul::check_dismissed_in_tx(
                        tx,
                        DismissalKind::HabitCandidate,
                        &cand.title,
                        false,
                    )?;
                    if !matches!(verdict, DismissalVerdict::Allow) {
                        continue;
                    }
                    let kind = if cand.kind.trim().eq_ignore_ascii_case("rhythm") {
                        SelfItemKindView::Rhythm
                    } else {
                        SelfItemKindView::Habit
                    };
                    let polarity = match cand
                        .polarity
                        .as_deref()
                        .unwrap_or("drain")
                        .trim()
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "nourish" => SelfItemPolarityView::Nourish,
                        "neutral" => SelfItemPolarityView::Neutral,
                        _ => SelfItemPolarityView::Drain,
                    };
                    if let Ok(Some(_)) =
                        crate::life::propose_inferred_self_item_with_thresholds_in_tx(
                            tx,
                            kind,
                            polarity,
                            &cand.title,
                            &cand.detail,
                            &cand.evidence_run_ids,
                            thresholds,
                        )
                    {
                        count += 1;
                    }
                }
                if files_changed > 0 || count > 0 {
                    tx.emit(EntityKind::Waiting, "briefing:today", ChangeOp::Upsert)?;
                }
                Ok::<_, StoreError>(count)
            })
            .await
            .map_err(|e| e.to_string())?
    };

    if files_changed == 0 && proposed == 0 {
        return Ok(DreamJobOutcome::NoChanges);
    }
    if files_changed > 0 && proposed == 0 {
        let _ = deps
            .store
            .write(|tx| {
                tx.emit(EntityKind::Waiting, "briefing:today", ChangeOp::Upsert)?;
                Ok::<_, StoreError>(())
            })
            .await;
    }
    Ok(DreamJobOutcome::Applied {
        run_id,
        files_changed,
        candidates_proposed: proposed,
    })
}

#[cfg(test)]
mod tests {
    use jiff::tz::Offset;
    use tempfile::TempDir;
    use ut_protocol::api::types::DeviceId;

    use super::*;
    use crate::store::StoreOptions;

    struct FakeDreamPort {
        output: String,
    }

    impl DreamOneShotPort for FakeDreamPort {
        fn dream_one_shot(
            &self,
            _agent: AgentSpec,
            _prompt: String,
            _output_schema: serde_json::Value,
            _timeout: Duration,
        ) -> BoxFut<'_, Result<OneShotReply, String>> {
            let out = self.output.clone();
            Box::pin(async move {
                Ok(OneShotReply {
                    output: out,
                    node: DeviceId::from("node-local"),
                    native_tools_open: false,
                    cost_usd: None,
                })
            })
        }
    }

    /// Fixed timezone offset placing the current wall clock at `target_hour` (0..23) so
    /// daytime vs quiet-night push-gate tests are deterministic at any real hour of the day.
    fn tz_at_local_hour(target_hour: i8) -> TimeZone {
        let now_utc = Timestamp::from_millisecond(now_ms())
            .unwrap()
            .to_zoned_datetime(TimeZone::UTC);
        let mut delta = i32::from(target_hour) - i32::from(now_utc.hour());
        if delta > 12 {
            delta -= 24;
        } else if delta < -12 {
            delta += 24;
        }
        TimeZone::fixed(Offset::constant(delta as i8))
    }

    fn tz() -> TimeZone {
        tz_at_local_hour(14)
    }

    fn night_tz() -> TimeZone {
        tz_at_local_hour(2)
    }

    fn make_store() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn routine_lens_is_deterministic_offline_and_idempotent_per_period() {
        let (_dir, store) = make_store();
        let t = tz();
        let first = store
            .write(move |tx| run_routine_lens_job_in_tx(tx, OutlookHorizonView::Day, &t))
            .await
            .unwrap();
        assert!(
            matches!(first, SyncJobOutcome::LensRecorded { .. }),
            "{first:?}"
        );

        let t2 = tz();
        let second = store
            .write(move |tx| run_routine_lens_job_in_tx(tx, OutlookHorizonView::Day, &t2))
            .await
            .unwrap();
        assert!(
            matches!(second, SyncJobOutcome::LensAlreadyExists { .. }),
            "{second:?}"
        );
    }

    #[tokio::test]
    async fn morning_briefing_persists_row_drains_buffered_pushes_and_posts_to_main() {
        let (_dir, store) = make_store();
        let t = tz();
        // Seed one buffered night push and one routine day reading.
        store
            .write(move |tx| {
                let now = tx.now();
                tx.execute(
                    "INSERT INTO push_queue(id, category, title, body, status, enqueued_at, deliver_after)
                     VALUES ('pq_night_1', 'notice', '夜里来的提醒', '某条非紧急摘要', 'buffered_morning', ?1, ?1)",
                    params![now],
                )?;
                let _ = run_routine_lens_job_in_tx(tx, OutlookHorizonView::Day, &t)?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        let t2 = tz();
        let out = store
            .write(move |tx| {
                run_morning_briefing_job_in_tx(tx, &t2, "job:morning:test".into(), false)
            })
            .await
            .unwrap();
        assert!(
            matches!(
                out,
                SyncJobOutcome::BriefingPosted {
                    buffered_drained: 1,
                    ..
                }
            ),
            "{out:?}"
        );

        let (briefings, buffered_left, inputs): (i64, u32, Vec<(String, String, String)>) = store
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT source_msg_id, origin_label, payload_json
                     FROM inputs WHERE lane = 'console:main' ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, StoreError>((
                    c.query_row("SELECT count(*) FROM briefings", [], |r| r.get(0))?,
                    crate::soul::buffered_morning_count(c),
                    rows,
                ))
            })
            .await
            .unwrap();
        assert_eq!(briefings, 1);
        assert_eq!(buffered_left, 0);
        assert_eq!(
            inputs.len(),
            2,
            "expected briefing + standalone daily liuyao"
        );

        assert_eq!(inputs[0].0, "job:morning:test");
        assert_eq!(inputs[0].1, "定时·早报");
        let morning_payload: serde_json::Value = serde_json::from_str(&inputs[0].2).unwrap();
        let morning_text = morning_payload["text"].as_str().unwrap();
        assert!(
            !morning_text.contains("今日例行六爻参考"),
            "morning briefing must not inline routine liuyao: {morning_text}"
        );
        assert!(
            morning_text.contains("例行六爻会作为独立一条另发"),
            "{morning_text}"
        );

        assert_eq!(inputs[1].0, "job:morning:test:liuyao");
        assert_eq!(inputs[1].1, "定时·每日六爻");
        let liuyao_payload: serde_json::Value = serde_json::from_str(&inputs[1].2).unwrap();
        assert_eq!(liuyao_payload["data"]["do"], "daily_liuyao");
        let liuyao_text = liuyao_payload["text"].as_str().unwrap();
        assert!(liuyao_text.contains("【今日例行六爻 ·"), "{liuyao_text}");
        assert!(liuyao_text.contains("liuyao-guanxiang"), "{liuyao_text}");
        assert!(liuyao_text.contains("- 卦象记录："), "{liuyao_text}");
    }

    #[tokio::test]
    async fn morning_briefing_in_rest_mode_omits_standalone_daily_liuyao() {
        let (_dir, store) = make_store();
        let t = tz();
        store
            .write(move |tx| {
                let _ = run_routine_lens_job_in_tx(tx, OutlookHorizonView::Day, &t)?;
                crate::soul::set_water_level_in_tx(tx, true, &t)?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        let t2 = tz();
        let out = store
            .write(move |tx| {
                run_morning_briefing_job_in_tx(tx, &t2, "job:morning:rest".into(), false)
            })
            .await
            .unwrap();
        assert!(
            matches!(out, SyncJobOutcome::BriefingPosted { .. }),
            "{out:?}"
        );

        let labels: Vec<String> = store
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT origin_label FROM inputs WHERE lane = 'console:main' ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, StoreError>(rows)
            })
            .await
            .unwrap();
        assert_eq!(labels, vec!["定时·早报"]);
    }

    #[tokio::test]
    async fn daily_review_skips_quiet_day_and_rest_mode_and_opens_drafted_when_active() {
        let (_dir, store) = make_store();
        let t = tz();
        // 1. Quiet day -> skipped silently.
        let quiet = store
            .write(move |tx| {
                run_review_job_in_tx(
                    tx,
                    PersonalReviewKindView::Daily,
                    &t,
                    "job:evening:1".into(),
                    false,
                )
            })
            .await
            .unwrap();
        assert_eq!(quiet, SyncJobOutcome::SkippedQuietDay);

        // 2. Seed one life note + switch to Rest -> skipped silently during Rest (§寸6).
        let t2 = tz();
        let rest_out = store
            .write(move |tx| {
                crate::life::add_life_note_in_tx(
                    tx,
                    "今天节奏挺稳",
                    ut_protocol::api::views::LearningDomainView::Personal,
                    None,
                    None,
                )
                .unwrap();
                crate::soul::set_water_level_in_tx(tx, true, &t2)?;
                run_review_job_in_tx(
                    tx,
                    PersonalReviewKindView::Daily,
                    &t2,
                    "job:evening:2".into(),
                    false,
                )
            })
            .await
            .unwrap();
        assert_eq!(rest_out, SyncJobOutcome::SkippedRest);

        // 3. Return to Normal at 02:00 AM -> night push gate buffers cleanly into push_queue.
        let tn = night_tz();
        let gated = store
            .write(move |tx| {
                crate::soul::set_water_level_in_tx(tx, false, &tn)?;
                run_review_job_in_tx(
                    tx,
                    PersonalReviewKindView::Daily,
                    &tn,
                    "job:evening:night".into(),
                    false,
                )
            })
            .await
            .unwrap();
        assert!(matches!(gated, SyncJobOutcome::Gated(_)), "{gated:?}");
        let buffered = store
            .read(|c| Ok::<_, StoreError>(crate::soul::buffered_morning_count(c)))
            .await
            .unwrap();
        assert_eq!(buffered, 1, "night review opening buffered for morning");

        // 4. Daytime in Normal -> opens a real `drafted` personal_reviews row + posts opener.
        let t3 = tz();
        let opened = store
            .write(move |tx| {
                run_review_job_in_tx(
                    tx,
                    PersonalReviewKindView::Daily,
                    &t3,
                    "job:evening:3".into(),
                    false,
                )
            })
            .await
            .unwrap();
        assert!(
            matches!(opened, SyncJobOutcome::ReviewOpened { .. }),
            "{opened:?}"
        );
        let reviews = store
            .read(|c| crate::life::list_personal_reviews(c, 5).map_err(StoreError::from))
            .await
            .unwrap();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].status, PersonalReviewStatusView::Drafted);
        assert!(reviews[0].deadline_at.is_some());
    }

    #[tokio::test]
    async fn nightly_dream_runner_persists_dream_run_proposes_candidates_and_rolls_back_cleanly() {
        let (dir, store) = make_store();
        let secrets = Arc::new(SecretRegistry::new());
        let memory = Arc::new(
            MemoryRepo::open_or_init(
                dir.path().join("agent-home"),
                store.clone(),
                secrets.clone(),
            )
            .unwrap(),
        );
        memory
            .write_page("USER.md", "# 关于主人\n- 2026-12-10 喜欢早起散步\n", "seed")
            .await
            .unwrap();

        // Seed owner activity so dream runs.
        store
            .write(|tx| {
                crate::life::add_life_note_in_tx(
                    tx,
                    "晚十点后少开新任务，第二天头脑清楚很多",
                    ut_protocol::api::views::LearningDomainView::Personal,
                    None,
                    None,
                )
                .unwrap();
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        let fake_json = json!({
            "ops": [{
                "op": "append",
                "path": "USER.md",
                "line": "- 2026-12-16 晚十点后不再开新任务，次日状态更好",
                "provenance": "owner_statement",
                "source_ref": "in:1"
            }],
            "self_candidates": [
                {
                    "kind": "habit",
                    "polarity": "drain",
                    "title": "晚十点后容易惯性加开新线程",
                    "detail": "跨两天记录出现",
                    "evidence_run_ids": ["run_a", "run_b"]
                },
                {
                    "kind": "habit",
                    "polarity": "drain",
                    "title": "只有一条证据不应入库",
                    "detail": "单次",
                    "evidence_run_ids": ["run_only_one"]
                }
            ]
        })
        .to_string();

        let settings = crate::boot::settings::Settings::load(&crate::home::UtHome::new(
            dir.path().to_path_buf(),
        ))
        .unwrap();
        let (_tx, rt_rx) = watch::channel(RuntimeSettings::from_settings(&settings, false, 0));
        let deps = RhythmDeps {
            store: store.clone(),
            lanes: Lanes::new(store.clone()),
            nodes: Arc::new(FakeDreamPort { output: fake_json }),
            roles: RolesHandle::fixed(crate::config::roles::RoleTable::defaults()),
            memory: Some(memory.clone()),
            secrets,
            rt_rx,
        };

        let outcome = run_dream_job(&deps, false).await.unwrap();
        let run_id = match outcome {
            DreamJobOutcome::Applied {
                run_id,
                files_changed,
                candidates_proposed,
            } => {
                assert_eq!(files_changed, 1);
                assert_eq!(
                    candidates_proposed, 1,
                    "single-evidence candidate filtered by code"
                );
                run_id
            }
            other => panic!("expected Applied, got {other:?}"),
        };

        let updated = memory.read_page("USER.md").await.unwrap().unwrap();
        assert!(updated.content.contains("晚十点后不再开新任务"));

        let items = store
            .read(|c| crate::life::list_self_items(c, 10).map_err(StoreError::from))
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].status,
            ut_protocol::api::views::SelfItemStatusView::Candidate
        );

        // One-click rollback creates a revert commit and restores USER.md cleanly.
        let restored = crate::soul::rollback_dream_run(&store, &memory, &run_id)
            .await
            .unwrap();
        assert_eq!(restored.len(), 1);
        let reverted = memory.read_page("USER.md").await.unwrap().unwrap();
        assert!(!reverted.content.contains("晚十点后不再开新任务"));
    }
}
