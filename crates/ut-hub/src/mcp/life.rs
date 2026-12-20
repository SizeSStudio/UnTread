//! Owner-only five-ring companion MCP tools and follow-up scheduler (`DESIGN §读5.1`, `§参`, `§觉`,
//! `§改`, `§寸`).
//!
//! Every life / five-rings tool here is strictly gated to `(OriginKind::Owner, SelfScope::Full)`
//! (owner DM or owner client) by [`super::policy::evaluate_tool`], double-checked at execution
//! time, and audited into `self_access` with non-sensitive target labels (never logging raw note,
//! body, or reflection text).

use std::str::FromStr;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use ut_protocol::api::types::{LaneId, ProjectId};
use ut_protocol::api::views::{
    LearningDomainView, OutlookHorizonView, OutlookItemView, OutlookView,
};
use ut_protocol::mcp::{
    BodyLogAddArgs, CrosscheckCreateArgs, CrosscheckRevisitArgs, FollowupSetArgs, LensCastArgs,
    LifeNoteAddArgs, LifeWorkbenchGetArgs, NoticingRecordArgs, OutlookRevisitArgs,
    OutlookSubmitArgs, ReadingRevisitArgs, ReviewSubmitArgs, SelfItemSaveArgs,
};

use super::policy::{ToolAccess, ToolId, audit_self_access};
use super::token::VerifiedRun;
use crate::memory::MemoryRepo;
use crate::memory::anchors::{OUTLOOK_MONTH_PATH, OUTLOOK_WEEK_PATH};
use crate::store::{Store, StoreError, ids, now_ms};
use crate::timers::{Cadence, TimerClock, TimerKind, TimerSpec, upsert_in_tx};

const MAX_FOLLOWUP_MINUTES: u64 = 365 * 24 * 60;

fn require_full(access: &ToolAccess, tool: ToolId) -> Result<(), String> {
    if *access != ToolAccess::Full {
        return Err(format!(
            "denied: {} is only available in owner DM or client (DESIGN §读5.1)",
            tool.name()
        ));
    }
    Ok(())
}

/// Renders a frozen `Month` or `Week` outlook as concise markdown for `self/outlooks/current-*.md`.
pub(crate) fn render_outlook_anchor_markdown(outlook: &OutlookView) -> String {
    let heading = match outlook.horizon {
        OutlookHorizonView::Month => format!("# 本月前瞻（{}）", outlook.period),
        OutlookHorizonView::Week => format!("# 本周前瞻（{}）", outlook.period),
        OutlookHorizonView::Day => format!("# 今日留意（{}）", outlook.period),
    };
    let mut lines = vec![heading];
    if !outlook.intention_words.trim().is_empty() {
        lines.push(format!("发心：{}", outlook.intention_words.trim()));
    }
    for item in &outlook.items {
        let mut line = format!("- {}", item.text.trim());
        if !item.look_for.trim().is_empty() {
            line.push_str(&format!("（留意：{}）", item.look_for.trim()));
        }
        lines.push(line);
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Best-effort mirror of a newly created `Month` / `Week` outlook into `agent-home` so file-based
/// owner anchors (`self/outlooks/current-{month,week}.md`) stay in sync with SQLite `outlooks`.
pub(crate) async fn mirror_outlook_to_memory(memory: &MemoryRepo, outlook: &OutlookView) {
    let path = match outlook.horizon {
        OutlookHorizonView::Month => OUTLOOK_MONTH_PATH,
        OutlookHorizonView::Week => OUTLOOK_WEEK_PATH,
        OutlookHorizonView::Day => return,
    };
    let body = render_outlook_anchor_markdown(outlook);
    let msg = format!("outlook: sync {} ({})", outlook.period, outlook.id);
    if let Err(e) = memory.write_page(path, &body, &msg).await {
        tracing::warn!(
            path,
            outlook = %outlook.id,
            error = %e,
            "mirroring outlook to agent-home anchor file failed"
        );
    }
}

fn hub_timezone() -> TimeZone {
    crate::soul::owner_timezone()
}

pub(crate) async fn exec_life_workbench_get(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: LifeWorkbenchGetArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::LifeWorkbenchGet)?;
    audit_self_access(
        store,
        run,
        ToolId::LifeWorkbenchGet.name(),
        "life:workbench",
        access.grant_label(),
        None,
    )
    .await?;
    let limit = args.limit.unwrap_or(20).clamp(1, 50) as usize;
    let tz = hub_timezone();
    let now = now_ms();
    let view = store
        .read(move |c| {
            crate::life::life_workbench_view(c, now, &tz, limit).map_err(StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(view).map_err(|e| e.to_string())
}

pub(crate) async fn exec_life_note_add(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: LifeNoteAddArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::LifeNoteAdd)?;
    audit_self_access(
        store,
        run,
        ToolId::LifeNoteAdd.name(),
        "life:note",
        access.grant_label(),
        None,
    )
    .await?;
    let surface = format!("mcp:{}", run.lane.0);
    let note = store
        .write(move |tx| {
            crate::life::add_life_note_in_tx(
                tx,
                &args.text,
                args.domain.unwrap_or(LearningDomainView::Personal),
                Some(surface.as_str()),
                args.matter_id.as_deref(),
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(note).map_err(|e| e.to_string())
}

pub(crate) async fn exec_body_log_add(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: BodyLogAddArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::BodyLogAdd)?;
    audit_self_access(
        store,
        run,
        ToolId::BodyLogAdd.name(),
        "life:body",
        access.grant_label(),
        None,
    )
    .await?;
    let tz = hub_timezone();
    let entry = store
        .write(move |tx| {
            crate::life::add_body_entry_in_tx(
                tx,
                args.date.as_deref(),
                args.kind,
                &args.summary,
                args.sleep_minutes,
                args.energy_level,
                args.steps,
                args.note.as_deref(),
                &tz,
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(entry).map_err(|e| e.to_string())
}

pub(crate) async fn exec_outlook_submit(
    store: &Store,
    memory: Option<&Arc<MemoryRepo>>,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: OutlookSubmitArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::OutlookSubmit)?;
    audit_self_access(
        store,
        run,
        ToolId::OutlookSubmit.name(),
        "life:outlook",
        access.grant_label(),
        None,
    )
    .await?;
    let items: Vec<OutlookItemView> = args
        .items
        .into_iter()
        .map(|it| OutlookItemView {
            text: it.text,
            why_refs: it.why_refs,
            look_for: it.look_for,
            revisit_at: it.revisit_at,
            owner_words: None,
            feeling: None,
            revisits: Vec::new(),
        })
        .collect();
    let outlook = store
        .write(move |tx| {
            crate::life::create_outlook_in_tx(
                tx,
                args.horizon,
                &args.period,
                &args.intention_words,
                &items,
                &args.reading_ids,
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    if let Some(mem) = memory {
        mirror_outlook_to_memory(mem, &outlook).await;
    }
    serde_json::to_value(outlook).map_err(|e| e.to_string())
}

pub(crate) async fn exec_outlook_revisit(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: OutlookRevisitArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::OutlookRevisit)?;
    audit_self_access(
        store,
        run,
        ToolId::OutlookRevisit.name(),
        "life:outlook_revisit",
        access.grant_label(),
        None,
    )
    .await?;
    let outlook = store
        .write(move |tx| {
            crate::life::revisit_outlook_in_tx(
                tx,
                &args.id,
                args.item_index,
                args.feeling,
                &args.owner_words,
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(outlook).map_err(|e| e.to_string())
}

pub(crate) async fn exec_review_submit(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: ReviewSubmitArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::ReviewSubmit)?;
    audit_self_access(
        store,
        run,
        ToolId::ReviewSubmit.name(),
        "life:review",
        access.grant_label(),
        None,
    )
    .await?;
    let review = store
        .write(move |tx| {
            crate::life::submit_personal_review_in_tx(
                tx,
                args.id.as_deref(),
                args.kind,
                &args.period,
                args.draft_facts.as_deref(),
                args.owner_reflection.as_deref(),
                args.status,
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(review).map_err(|e| e.to_string())
}

pub(crate) async fn exec_self_item_save(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: SelfItemSaveArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::SelfItemSave)?;
    audit_self_access(
        store,
        run,
        ToolId::SelfItemSave.name(),
        "life:self_item",
        access.grant_label(),
        None,
    )
    .await?;
    let item = store
        .write(move |tx| {
            crate::life::save_self_item_in_tx(
                tx,
                args.id.as_deref(),
                args.kind,
                args.polarity,
                &args.title,
                &args.detail,
                args.status,
                args.owner_words.as_deref(),
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(item).map_err(|e| e.to_string())
}

pub(crate) async fn exec_noticing_record(
    store: &Store,
    memory: Option<&Arc<MemoryRepo>>,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: NoticingRecordArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::NoticingRecord)?;
    audit_self_access(
        store,
        run,
        ToolId::NoticingRecord.name(),
        "life:noticing",
        access.grant_label(),
        None,
    )
    .await?;
    let thresholds = crate::life::load_measure_thresholds(memory.map(|m| m.root()));
    let (noticing, item_status) = store
        .write(move |tx| {
            crate::life::record_noticing_in_tx(
                tx,
                &args.self_item_id,
                args.first_by_owner,
                args.prompted,
                args.has_new_facts,
                args.owner_words.as_deref(),
                args.ref_note.as_deref(),
                thresholds,
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "noticing": noticing,
        "item_status": item_status,
    }))
}

pub(crate) async fn exec_lens_cast(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: LensCastArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::LensCast)?;
    audit_self_access(
        store,
        run,
        ToolId::LensCast.name(),
        "life:reading",
        access.grant_label(),
        None,
    )
    .await?;
    let tz = hub_timezone();
    let method = match args.method.trim().to_ascii_lowercase().as_str() {
        "number" => "numbers".to_owned(),
        "coin" => "coins".to_owned(),
        other => other.to_owned(),
    };
    let (reading, cast) = store
        .write(move |tx| {
            crate::life::cast_liuyao_and_record_in_tx(
                tx,
                &args.question,
                &method,
                args.numbers.as_deref(),
                args.coins.as_deref(),
                args.matter_id.as_deref(),
                &tz,
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "reading": reading,
        "cast": cast,
    }))
}

pub(crate) async fn exec_reading_revisit(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: ReadingRevisitArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::ReadingRevisit)?;
    audit_self_access(
        store,
        run,
        ToolId::ReadingRevisit.name(),
        "life:reading_revisit",
        access.grant_label(),
        None,
    )
    .await?;
    let reading = store
        .write(move |tx| {
            crate::life::revisit_reading_in_tx(tx, &args.id, args.feeling, &args.owner_words)
                .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(reading).map_err(|e| e.to_string())
}

pub(crate) async fn exec_crosscheck_create(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: CrosscheckCreateArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::CrosscheckCreate)?;
    audit_self_access(
        store,
        run,
        ToolId::CrosscheckCreate.name(),
        "life:crosscheck",
        access.grant_label(),
        None,
    )
    .await?;
    let xc = store
        .write(move |tx| {
            crate::life::create_crosscheck_in_tx(
                tx,
                &args.kind,
                &args.question,
                &args.sources,
                &args.agreements,
                &args.divergences,
                &args.blind_spots,
                &args.suggestion,
            )
            .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(xc).map_err(|e| e.to_string())
}

pub(crate) async fn exec_crosscheck_revisit(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: CrosscheckRevisitArgs,
) -> Result<Value, String> {
    require_full(access, ToolId::CrosscheckRevisit)?;
    audit_self_access(
        store,
        run,
        ToolId::CrosscheckRevisit.name(),
        "life:crosscheck_revisit",
        access.grant_label(),
        None,
    )
    .await?;
    let xc = store
        .write(move |tx| {
            crate::life::revisit_crosscheck_in_tx(tx, &args.id, args.feeling, &args.owner_words)
                .map_err(|msg| StoreError::Io(std::io::Error::other(msg)))
        })
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(xc).map_err(|e| e.to_string())
}

/// Parses an explicit follow-up timestamp (`RFC3339` or hub-local `YYYY-MM-DD HH:MM`).
fn parse_followup_due(
    after_minutes: Option<u64>,
    at_iso: Option<&str>,
    now: i64,
    tz: &TimeZone,
) -> Result<i64, String> {
    if let Some(raw) = at_iso.map(str::trim).filter(|s| !s.is_empty()) {
        let ts_ms = if let Ok(ts) = Timestamp::from_str(raw) {
            ts.as_millisecond()
        } else {
            let normalized = raw.replace(' ', "T");
            let civil = DateTime::from_str(&normalized).map_err(|_| {
                "at_iso must be RFC3339 (e.g. 2026-12-20T09:00:00+08:00) or hub-local YYYY-MM-DD HH:MM"
                    .to_owned()
            })?;
            tz.to_timestamp(civil)
                .map_err(|e| format!("invalid local timestamp: {e}"))?
                .as_millisecond()
        };
        if ts_ms <= now {
            return Err("follow-up timestamp must be in the future".into());
        }
        return Ok(ts_ms);
    }
    let mins = after_minutes
        .ok_or_else(|| "provide either after_minutes or at_iso for followup_set".to_owned())?;
    if mins == 0 || mins > MAX_FOLLOWUP_MINUTES {
        return Err(format!(
            "after_minutes must be between 1 and {MAX_FOLLOWUP_MINUTES}"
        ));
    }
    Ok(now.saturating_add(i64::try_from(mins).unwrap_or(i64::MAX / 60_000) * 60_000))
}

pub(crate) async fn exec_followup_set(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: FollowupSetArgs,
) -> Result<Value, String> {
    if !access.is_allowed() {
        return Err("denied: followup_set is only available in owner sessions".into());
    }
    let text = args.text.trim().to_owned();
    if text.is_empty() {
        return Err("follow-up text cannot be empty".into());
    }
    let target_lane = match (
        access,
        args.lane
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (ToolAccess::Full, Some(l)) => l.to_owned(),
        (ToolAccess::Scoped, Some(l)) if l != run.lane.0 => {
            return Err(
                "denied: scoped owner session may only schedule follow-ups on its own lane".into(),
            );
        }
        _ => run.lane.0.clone(),
    };
    let tz = hub_timezone();
    let due_ms = parse_followup_due(args.after_minutes, args.at_iso.as_deref(), now_ms(), &tz)?;
    let timer_id = format!("fu_{}", ids::new_id("t"));
    let clock = TimerClock {
        tz: tz.clone(),
        ..TimerClock::default()
    };
    let spec = TimerSpec {
        id: timer_id.clone(),
        kind: TimerKind::Followup,
        lane: Some(LaneId(target_lane.clone())),
        project_id: args.project_id.map(ProjectId),
        cadence: Cadence::Once,
        first_due: Some(due_ms),
        payload: json!({
            "text": format!("跟进提醒：{text}"),
            "label": "跟进提醒",
            "owner_scheduled": true,
            "raw_text": text,
        }),
        created_by: format!("mcp:{}", run.run_id.0),
    };
    store
        .write(move |tx| {
            upsert_in_tx(tx, &spec, &clock)
                .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
        })
        .await
        .map_err(|e| e.to_string())?;
    let due_local = Timestamp::from_millisecond(due_ms)
        .map(|ts| tz.to_datetime(ts).strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    Ok(json!({
        "timer_id": timer_id,
        "lane": target_lane,
        "due_at": due_ms,
        "due_local": due_local,
        "text": text,
    }))
}
