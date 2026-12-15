//! Wave 2 Soul Layer live coordinator: binds `push`, `memory::dream`, `memory::anchors`, and
//! `learn` into SQLite v12 (`water_level`, `dismissals`, `push_queue`, `dream_runs`,
//! `learned_items`, and `approvals` 3-tier snooze).

use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use ut_protocol::api::views::{
    DreamFileDiffSummary, DreamRunView, EntityKind, LearnedItemView, LearnedKindView,
    LearnedStatusView, LearningDomainView, SnoozeOptionView, SnoozePresetKind, SoulStatusView,
    WaterLevelMode, WaterLevelView,
};

use crate::learn::{
    LearnedItem, LearnedKind, LearnedStatus, LearningDomain, OutboxLearningSignal,
    extract_learning_candidates, format_draft_style_context, veto_learned_item,
};
use crate::memory::MemoryRepo;
use crate::memory::dream::{DreamDiff, apply_dream_batch, owner_forget_entry, rollback_dream_diff};
use crate::push::{
    DismissalKind, DismissalMatcher, DismissalRecord, DismissalVerdict, PushCategory, PushConfig,
    PushContext, PushDecision, SnoozePreset, WaterLevel, available_snooze_presets,
    compute_snooze_until, evaluate_push,
};
use crate::store::{ChangeOp, Store, StoreError, WriteTx, ids, now_ms};

const KV_WATER_LEVEL: &str = "water_level";
const KV_CLIENT_PRESENCE: &str = "client_presence";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PresenceRecord {
    last_active_ms: i64,
    #[serde(default)]
    viewing_ref: Option<String>,
}

/// Resolves the owner's local timezone (`UT_TZ`, else system timezone, else UTC+8).
pub fn owner_timezone() -> TimeZone {
    if let Ok(raw) = std::env::var("UT_TZ") {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && let Ok(tz) = TimeZone::get(trimmed)
        {
            return tz;
        }
    }
    TimeZone::system()
}

pub fn get_water_level(conn: &Connection) -> WaterLevel {
    conn.prepare_cached("SELECT value_json FROM kv WHERE key = ?1")
        .ok()
        .and_then(|mut st| st.query_row([KV_WATER_LEVEL], |r| r.get::<_, String>(0)).ok())
        .and_then(|raw| serde_json::from_str::<WaterLevel>(&raw).ok())
        .unwrap_or(WaterLevel::Normal)
}

pub fn water_level_view(level: &WaterLevel, now: i64, tz: &TimeZone) -> WaterLevelView {
    match *level {
        WaterLevel::Normal => WaterLevelView {
            mode: WaterLevelMode::Normal,
            since_ms: None,
            days_in_rest: 0,
        },
        WaterLevel::Rest { since_ms } => WaterLevelView {
            mode: WaterLevelMode::Rest,
            since_ms: Some(since_ms),
            days_in_rest: level.days_in_rest(now, tz),
        },
    }
}

/// Switches water level (`Normal` / `Rest`). Only called from owner-authenticated client commands
/// or the owner's own typed DM turn (DESIGN §寸6: never flipped automatically by the agent).
pub fn set_water_level_in_tx(
    tx: &WriteTx<'_>,
    rest: bool,
    tz: &TimeZone,
) -> Result<WaterLevelView, StoreError> {
    let now = tx.now();
    let current = get_water_level(tx);
    let next = if rest {
        match current {
            WaterLevel::Rest { since_ms } => WaterLevel::Rest { since_ms },
            WaterLevel::Normal => WaterLevel::Rest { since_ms: now },
        }
    } else {
        WaterLevel::Normal
    };
    let val = serde_json::to_string(&next)?;
    tx.prepare_cached(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
    )?
    .execute(params![KV_WATER_LEVEL, val, now])?;
    // Emit a lightweight change log entry so connected clients advance their cursor.
    tx.emit(EntityKind::Seat, "water_level", ChangeOp::Upsert)?;
    Ok(water_level_view(&next, now, tz))
}

/// Detects explicit owner water-level switch phrases typed directly in the owner↔bot DM.
/// Exact / short-utterance match only so incidental mentions inside a longer message never flip.
pub fn detect_owner_dm_water_level_command(text: &str) -> Option<bool> {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "/rest" | "省心" | "省心模式" | "开启省心" | "切省心" | "这几天省心点" | "进入省心"
    ) {
        return Some(true);
    }
    if matches!(
        lower.as_str(),
        "/normal" | "常态" | "回常态" | "恢复常态" | "关闭省心" | "退出省心"
    ) {
        return Some(false);
    }
    None
}

pub fn record_presence_in_tx(
    tx: &WriteTx<'_>,
    viewing_ref: Option<&str>,
) -> Result<(), StoreError> {
    let now = tx.now();
    let rec = PresenceRecord {
        last_active_ms: now,
        viewing_ref: viewing_ref
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    let val = serde_json::to_string(&rec)?;
    tx.prepare_cached(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
    )?
    .execute(params![KV_CLIENT_PRESENCE, val, now])?;
    Ok(())
}

fn read_presence(conn: &Connection) -> Option<PresenceRecord> {
    conn.prepare_cached("SELECT value_json FROM kv WHERE key = ?1")
        .ok()
        .and_then(|mut st| st.query_row([KV_CLIENT_PRESENCE], |r| r.get::<_, String>(0)).ok())
        .and_then(|raw| serde_json::from_str::<PresenceRecord>(&raw).ok())
}

fn push_daily_key(now: i64, tz: &TimeZone) -> String {
    let date = jiff::Timestamp::from_millisecond(now)
        .ok()
        .map(|ts| ts.to_zoned_datetime(tz.clone()).date().to_string())
        .unwrap_or_else(|| "1970-01-01".to_owned());
    format!("push_daily:{date}")
}

pub fn proactive_sent_today(conn: &Connection, now: i64, tz: &TimeZone) -> u32 {
    let key = push_daily_key(now, tz);
    conn.prepare_cached("SELECT value_json FROM kv WHERE key = ?1")
        .ok()
        .and_then(|mut st| st.query_row([key], |r| r.get::<_, String>(0)).ok())
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(0)
}

pub fn buffered_morning_count(conn: &Connection) -> u32 {
    conn.prepare_cached("SELECT COUNT(*) FROM push_queue WHERE status = 'buffered_morning'")
        .ok()
        .and_then(|mut st| st.query_row([], |r| r.get::<_, i64>(0)).ok())
        .unwrap_or(0)
        .max(0) as u32
}

/// Evaluates an outgoing push through the unified `push::evaluate_push` gate and persists its
/// audit/queue row into `push_queue` (and increments today's cap counter when delivered).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_and_record_push_in_tx(
    tx: &WriteTx<'_>,
    category: PushCategory,
    entity_ref: Option<&str>,
    title: &str,
    body: &str,
    lane_id: Option<&str>,
    send_by_ms: Option<i64>,
    snoozed: Option<SnoozePreset>,
    has_fcm_token: bool,
    tz: &TimeZone,
) -> Result<(String, PushDecision), StoreError> {
    let now = tx.now();
    let cfg = PushConfig::default();
    let mut ctx = PushContext::new(now, tz.clone());
    ctx.send_by_ms = send_by_ms;
    ctx.water_level = get_water_level(tx);
    ctx.has_fcm_token = has_fcm_token;
    ctx.snoozed = snoozed;
    ctx.proactive_sent_today = proactive_sent_today(tx, now, tz);

    if let Some(pres) = read_presence(tx) {
        ctx.foreground_last_active_ms = Some(pres.last_active_ms);
        if let (Some(e), Some(v)) = (entity_ref, pres.viewing_ref.as_deref()) {
            ctx.viewing_same_item = e == v;
        }
    }

    // Recent owner activity and active main-lane run for post-chat quiet / night awake rules.
    let last_owner_ts: Option<i64> = tx
        .prepare_cached(
            "SELECT MAX(ts) FROM inputs WHERE origin_kind = 'owner' AND kind = 'user'",
        )?
        .query_row([], |r| r.get(0))
        .optional()?
        .flatten();
    ctx.last_owner_message_ms = last_owner_ts;
    ctx.last_chat_activity_ms = last_owner_ts;
    let active_runs: i64 = tx
        .prepare_cached(
            "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running') AND lane = 'console:main'",
        )?
        .query_row([], |r| r.get(0))
        .unwrap_or(0);
    ctx.run_active = active_runs > 0;

    let decision = evaluate_push(category, &ctx, &cfg);
    let (status, deliver_after, delivered_at, channels_json) = match decision {
        PushDecision::Deliver {
            channels,
            consumes_cap,
        } => {
            if consumes_cap {
                let key = push_daily_key(now, tz);
                let next_count = ctx.proactive_sent_today.saturating_add(1);
                tx.prepare_cached(
                    "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                )?
                .execute(params![key, next_count.to_string(), now])?;
            }
            (
                "delivered",
                None,
                Some(now),
                Some(serde_json::to_string(&channels)?),
            )
        }
        PushDecision::Delay { until_ms } => ("delayed", Some(until_ms), None, None),
        PushDecision::BufferForMorning { at_ms } => ("buffered_morning", Some(at_ms), None, None),
        PushDecision::AppCountOnly => ("app_count_only", None, Some(now), None),
        PushDecision::Suppress => ("suppressed", None, Some(now), None),
        PushDecision::Expired => ("expired", None, Some(now), None),
    };

    let id = ids::new_id("pq");
    let cat_str = serde_json::to_value(category)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "notice".to_owned());
    let snooze_str = snoozed.and_then(|s| {
        serde_json::to_value(s)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
    });
    tx.prepare_cached(
        "INSERT INTO push_queue
           (id, category, entity_ref, title, body, lane_id, status, enqueued_at, deliver_after,
            send_by, snooze_preset, delivered_at, channels_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?
    .execute(params![
        id,
        cat_str,
        entity_ref,
        title,
        body,
        lane_id,
        status,
        now,
        deliver_after,
        send_by_ms,
        snooze_str,
        delivered_at,
        channels_json,
    ])?;
    Ok((id, decision))
}

pub fn preset_to_internal(p: SnoozePresetKind) -> SnoozePreset {
    match p {
        SnoozePresetKind::Tonight => SnoozePreset::Tonight,
        SnoozePresetKind::TomorrowMorning => SnoozePreset::TomorrowMorning,
        SnoozePresetKind::NextMonday => SnoozePreset::NextMonday,
    }
}

pub fn preset_to_wire(p: SnoozePreset) -> SnoozePresetKind {
    match p {
        SnoozePreset::Tonight => SnoozePresetKind::Tonight,
        SnoozePreset::TomorrowMorning => SnoozePresetKind::TomorrowMorning,
        SnoozePreset::NextMonday => SnoozePresetKind::NextMonday,
    }
}

pub fn preset_label(p: SnoozePreset) -> &'static str {
    match p {
        SnoozePreset::Tonight => "今晚 20:00",
        SnoozePreset::TomorrowMorning => "明早 08:30",
        SnoozePreset::NextMonday => "下周一 08:30",
    }
}

pub fn snooze_options_for(
    now: i64,
    tz: &TimeZone,
    send_by_ms: Option<i64>,
) -> Vec<SnoozeOptionView> {
    let cfg = PushConfig::default();
    available_snooze_presets(now, tz, send_by_ms, &cfg)
        .into_iter()
        .map(|(preset, until_ms)| SnoozeOptionView {
            preset: preset_to_wire(preset),
            label: preset_label(preset).to_owned(),
            until_ms,
        })
        .collect()
}

/// Applies a 3-tier snooze (`Tonight` / `TomorrowMorning` / `NextMonday`) to a pending approval.
pub fn snooze_approval_in_tx(
    tx: &WriteTx<'_>,
    approval_id: &str,
    preset: SnoozePresetKind,
    tz: &TimeZone,
) -> Result<i64, String> {
    let row: Option<(String, String, Option<String>, String)> = tx
        .prepare_cached(
            "SELECT status, title, outbox_id, origin_lane FROM approvals WHERE id = ?1",
        )
        .map_err(|e| e.to_string())?
        .query_row([approval_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((status, title, outbox_id, origin_lane)) = row else {
        return Err("找不到该审批卡片".into());
    };
    if status != "pending" {
        return Err("该审批已处理，无需暂缓".into());
    }
    let send_by: Option<i64> = if let Some(oid) = outbox_id.as_deref() {
        tx.prepare_cached("SELECT send_by FROM outbox WHERE id = ?1")
            .map_err(|e| e.to_string())?
            .query_row([oid], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?
            .flatten()
    } else {
        None
    };
    let now = tx.now();
    let cfg = PushConfig::default();
    let internal = preset_to_internal(preset);
    let Some(until_ms) = compute_snooze_until(internal, now, tz, &cfg) else {
        return Err("当前时间已过该暂缓档（今晚档在 20:00 后不再提供）".into());
    };
    if send_by.is_some_and(|by| until_ms >= by) {
        return Err("该暂缓档晚于草稿截止时间，已拒绝".into());
    }
    let preset_str = match preset {
        SnoozePresetKind::Tonight => "tonight",
        SnoozePresetKind::TomorrowMorning => "tomorrow_morning",
        SnoozePresetKind::NextMonday => "next_monday",
    };
    tx.prepare_cached(
        "UPDATE approvals SET snoozed_until = ?2, snooze_preset = ?3 WHERE id = ?1 AND status = 'pending'",
    )
    .map_err(|e| e.to_string())?
    .execute(params![approval_id, until_ms, preset_str])
    .map_err(|e| e.to_string())?;

    // Record scheduled wakeup in `push_queue`.
    let pq_id = ids::new_id("pq");
    let status_q = if matches!(preset, SnoozePresetKind::Tonight) {
        "delayed"
    } else {
        "buffered_morning"
    };
    tx.prepare_cached(
        "INSERT INTO push_queue
           (id, category, entity_ref, title, body, lane_id, status, enqueued_at, deliver_after,
            send_by, snooze_preset)
         VALUES (?1, 'approval', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        pq_id,
        format!("approval:{approval_id}"),
        title,
        format!("已暂缓至 {}", preset_label(internal)),
        origin_lane,
        status_q,
        now,
        until_ms,
        send_by,
        preset_str,
    ])
    .map_err(|e| e.to_string())?;

    tx.emit(EntityKind::Approval, approval_id, ChangeOp::Upsert)
        .map_err(|e| e.to_string())?;
    tx.emit(
        EntityKind::Waiting,
        &format!("approval:{approval_id}"),
        ChangeOp::Upsert,
    )
    .map_err(|e| e.to_string())?;
    Ok(until_ms)
}

// ---- Outbox Style Learning (`learned_items` + `dismissals`) ----

fn load_dismissals(
    conn: &Connection,
    kind: DismissalKind,
) -> rusqlite::Result<Vec<DismissalRecord>> {
    let kind_str = dismissal_kind_str(kind);
    let mut stmt = conn.prepare_cached(
        "SELECT id, fingerprint, reason, dismissed_at, retried_once, permanent
         FROM dismissals WHERE kind = ?1 ORDER BY dismissed_at DESC",
    )?;
    let rows = stmt.query_map([kind_str], |r| {
        Ok(DismissalRecord {
            id: r.get(0)?,
            kind,
            fingerprint: r.get(1)?,
            reason: r.get(2)?,
            dismissed_at_ms: r.get(3)?,
            retried_once: r.get::<_, i64>(4)? != 0,
            permanent: r.get::<_, i64>(5)? != 0,
        })
    })?;
    rows.collect()
}

fn dismissal_kind_str(k: DismissalKind) -> &'static str {
    match k {
        DismissalKind::Suggestion => "suggestion",
        DismissalKind::Proposal => "proposal",
        DismissalKind::LearnedItem => "learned_item",
        DismissalKind::Reminder => "reminder",
        DismissalKind::OutlookAdvice => "outlook_advice",
        DismissalKind::HabitCandidate => "habit_candidate",
    }
}

fn learned_kind_str(k: LearnedKind) -> &'static str {
    match k {
        LearnedKind::Memory => "memory",
        LearnedKind::StyleNote => "style_note",
        LearnedKind::FewShotExample => "few_shot_example",
        LearnedKind::Insight => "insight",
        LearnedKind::ReminderPref => "reminder_pref",
    }
}

fn parse_learned_kind(s: &str) -> LearnedKind {
    match s {
        "memory" => LearnedKind::Memory,
        "style_note" => LearnedKind::StyleNote,
        "few_shot_example" => LearnedKind::FewShotExample,
        "insight" => LearnedKind::Insight,
        "reminder_pref" => LearnedKind::ReminderPref,
        _ => LearnedKind::StyleNote,
    }
}

fn learned_kind_view(k: LearnedKind) -> LearnedKindView {
    match k {
        LearnedKind::Memory => LearnedKindView::Memory,
        LearnedKind::StyleNote => LearnedKindView::StyleNote,
        LearnedKind::FewShotExample => LearnedKindView::FewShotExample,
        LearnedKind::Insight => LearnedKindView::Insight,
        LearnedKind::ReminderPref => LearnedKindView::ReminderPref,
    }
}

fn domain_str(d: LearningDomain) -> &'static str {
    match d {
        LearningDomain::Work => "work",
        LearningDomain::Personal => "personal",
    }
}

fn parse_domain(s: &str) -> LearningDomain {
    if s == "personal" {
        LearningDomain::Personal
    } else {
        LearningDomain::Work
    }
}

fn domain_view(d: LearningDomain) -> LearningDomainView {
    match d {
        LearningDomain::Work => LearningDomainView::Work,
        LearningDomain::Personal => LearningDomainView::Personal,
    }
}

/// Extracts and persists style notes / few-shot examples from an outbox decision, skipping
/// anything suppressed by `dismissals` and never resurrecting a previously vetoed item.
pub fn record_outbox_learning_in_tx(
    tx: &WriteTx<'_>,
    signal: &OutboxLearningSignal,
    recipient_key: Option<&str>,
    domain: LearningDomain,
    provenance: &str,
) -> Result<usize, StoreError> {
    let now = tx.now();
    let candidates = extract_learning_candidates(signal, recipient_key, domain, provenance, now);
    if candidates.is_empty() {
        return Ok(0);
    }
    let dismissals = load_dismissals(tx, DismissalKind::LearnedItem)?;
    let matcher = DismissalMatcher {
        window: usize::MAX,
        ..DismissalMatcher::default()
    };
    let mut stored = 0usize;
    for item in candidates {
        if !matches!(
            matcher.check(DismissalKind::LearnedItem, &item.content, false, &dismissals),
            DismissalVerdict::Allow
        ) {
            continue;
        }
        let changed = tx.prepare_cached(
            "INSERT INTO learned_items
               (id, kind, domain, recipient_key, summary, content, provenance, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8)
             ON CONFLICT(id) DO UPDATE SET
               created_at = excluded.created_at,
               provenance = excluded.provenance
             WHERE learned_items.status = 'active'",
        )?
        .execute(params![
            item.id,
            learned_kind_str(item.kind),
            domain_str(item.domain),
            item.recipient_key,
            item.summary,
            item.content,
            item.provenance,
            item.created_at_ms,
        ])?;
        if changed > 0 {
            stored += 1;
        }
    }
    Ok(stored)
}

/// Loads `learned_items` for UI display (`Query::LearnedList`) or briefing preview.
pub fn list_learned_items(
    conn: &Connection,
    domain: Option<LearningDomainView>,
    include_vetoed: bool,
    limit: usize,
) -> rusqlite::Result<Vec<LearnedItemView>> {
    let mut sql = String::from(
        "SELECT id, kind, domain, recipient_key, summary, content, provenance, status, created_at
         FROM learned_items WHERE 1=1",
    );
    if !include_vetoed {
        sql.push_str(" AND status = 'active'");
    }
    if let Some(d) = domain {
        match d {
            LearningDomainView::Work => sql.push_str(" AND domain = 'work'"),
            LearningDomainView::Personal => sql.push_str(" AND domain = 'personal'"),
        }
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?1");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([limit as i64], |r| {
        let kind = parse_learned_kind(&r.get::<_, String>(1)?);
        let dom = parse_domain(&r.get::<_, String>(2)?);
        let status = if r.get::<_, String>(7)? == "vetoed" {
            LearnedStatusView::Vetoed
        } else {
            LearnedStatusView::Active
        };
        Ok(LearnedItemView {
            id: r.get(0)?,
            kind: learned_kind_view(kind),
            domain: domain_view(dom),
            recipient_key: r.get(3)?,
            summary: r.get(4)?,
            content: r.get(5)?,
            provenance: r.get(6)?,
            created_at: r.get(8)?,
            status,
        })
    })?;
    rows.collect()
}

pub fn active_learned_count(conn: &Connection) -> u32 {
    conn.prepare_cached("SELECT COUNT(*) FROM learned_items WHERE status = 'active'")
        .ok()
        .and_then(|mut st| st.query_row([], |r| r.get::<_, i64>(0)).ok())
        .unwrap_or(0)
        .max(0) as u32
}

/// Vetoes a learned item immediately and writes a permanent `DismissalRecord` so it is never
/// re-learned (DESIGN §进3.2 / §寸1).
pub fn veto_learned_item_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    reason: Option<String>,
) -> Result<bool, StoreError> {
    let item_opt: Option<LearnedItem> = tx
        .prepare_cached(
            "SELECT kind, domain, recipient_key, summary, content, provenance, created_at, status
             FROM learned_items WHERE id = ?1",
        )?
        .query_row([id], |r| {
            let kind_s: String = r.get(0)?;
            let dom_s: String = r.get(1)?;
            let status_s: String = r.get(7)?;
            Ok(LearnedItem {
                id: id.to_owned(),
                kind: parse_learned_kind(&kind_s),
                domain: parse_domain(&dom_s),
                recipient_key: r.get(2)?,
                summary: r.get(3)?,
                content: r.get(4)?,
                provenance: r.get(5)?,
                created_at_ms: r.get(6)?,
                status: if status_s == "vetoed" {
                    LearnedStatus::Vetoed
                } else {
                    LearnedStatus::Active
                },
            })
        })
        .optional()?;
    let Some(mut item) = item_opt else {
        return Ok(false);
    };
    let now = tx.now();
    let dismissal = veto_learned_item(&mut item, reason, now);
    tx.prepare_cached("UPDATE learned_items SET status = 'vetoed', vetoed_at = ?2 WHERE id = ?1")?
        .execute(params![id, now])?;
    tx.prepare_cached(
        "INSERT INTO dismissals(id, kind, fingerprint, reason, dismissed_at, retried_once, permanent)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, 1)
         ON CONFLICT(id) DO UPDATE SET
           reason = COALESCE(excluded.reason, dismissals.reason),
           dismissed_at = excluded.dismissed_at,
           permanent = 1",
    )?
    .execute(params![
        dismissal.id,
        dismissal_kind_str(dismissal.kind),
        dismissal.fingerprint,
        dismissal.reason,
        dismissal.dismissed_at_ms,
    ])?;
    Ok(true)
}

/// Formats active learned style notes & few-shot examples for a `draft` prompt, strictly enforcing
/// `LearningDomain::Work` isolation (personal lessons never leak into work drafts).
pub fn draft_style_context_for(
    conn: &Connection,
    recipient_key: &str,
    target_domain: LearningDomain,
) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, kind, domain, recipient_key, summary, content, provenance, created_at
         FROM learned_items WHERE status = 'active' ORDER BY created_at DESC LIMIT 200",
    )?;
    let items: Vec<LearnedItem> = stmt
        .query_map([], |r| {
            Ok(LearnedItem {
                id: r.get(0)?,
                kind: parse_learned_kind(&r.get::<_, String>(1)?),
                domain: parse_domain(&r.get::<_, String>(2)?),
                recipient_key: r.get(3)?,
                summary: r.get(4)?,
                content: r.get(5)?,
                provenance: r.get(6)?,
                created_at_ms: r.get(7)?,
                status: LearnedStatus::Active,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let dismissals = load_dismissals(conn, DismissalKind::LearnedItem)?;
    Ok(format_draft_style_context(
        &items,
        &dismissals,
        recipient_key,
        target_domain,
        5,
        3,
    ))
}

// ---- Nightly `dream` Persistence & Rollback + Owner Forget ----

pub fn dream_diff_to_view(diff: &DreamDiff, rolled_back_at: Option<i64>) -> DreamRunView {
    DreamRunView {
        run_id: diff.run_id.clone(),
        ts_ms: diff.ts_ms,
        summary_line: diff.summary_line.clone(),
        files: diff
            .files
            .iter()
            .map(|f| DreamFileDiffSummary {
                path: f.path.clone(),
                added_count: f.added_lines.len() as u32,
                removed_count: f.removed_lines.len() as u32,
                added_lines: f.added_lines.clone(),
                removed_lines: f.removed_lines.clone(),
            })
            .collect(),
        archive_paths: diff.archive_paths.clone(),
        rolled_back_at,
    }
}

pub fn persist_dream_diff_in_tx(tx: &WriteTx<'_>, diff: &DreamDiff) -> Result<(), StoreError> {
    let diff_json = serde_json::to_string(diff)?;
    let archive_json = serde_json::to_string(&diff.archive_paths)?;
    let commits_json = serde_json::to_string(&diff.commits)?;
    tx.prepare_cached(
        "INSERT INTO dream_runs
           (id, ts_ms, summary_line, diff_json, archive_paths_json, commits_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        diff.run_id,
        diff.ts_ms,
        diff.summary_line,
        diff_json,
        archive_json,
        commits_json,
        tx.now(),
    ])?;
    Ok(())
}

/// Applies a validated dream op batch to `agent-home` and persists its `dream_runs` audit record.
pub async fn run_and_persist_dream_batch(
    store: &Store,
    repo: &MemoryRepo,
    ops: &[crate::memory::dream::DreamOp],
    limits: &crate::memory::dream::DreamLimits,
    tz: &TimeZone,
) -> Result<DreamDiff, String> {
    let diff = apply_dream_batch(repo, ops, limits, now_ms(), tz)
        .await
        .map_err(|e| e.to_string())?;
    let diff_clone = diff.clone();
    store
        .write(move |tx| persist_dream_diff_in_tx(tx, &diff_clone))
        .await
        .map_err(|e| e.to_string())?;
    Ok(diff)
}

/// Latest non-rolled-back `DreamDiff` (for owner per-turn anchor notice and morning briefing).
pub fn latest_active_dream_diff(conn: &Connection) -> Option<DreamDiff> {
    let raw: String = conn
        .prepare_cached(
            "SELECT diff_json FROM dream_runs
             WHERE rolled_back_at IS NULL
             ORDER BY ts_ms DESC LIMIT 1",
        )
        .ok()?
        .query_row([], |r| r.get(0))
        .ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn list_dream_runs(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<DreamRunView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT diff_json, rolled_back_at FROM dream_runs ORDER BY ts_ms DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (raw, rolled) = row?;
        if let Ok(diff) = serde_json::from_str::<DreamDiff>(&raw) {
            out.push(dream_diff_to_view(&diff, rolled));
        }
    }
    Ok(out)
}

/// Rolls back a persisted `dream_runs` entry if none of its files were edited by the owner since.
pub async fn rollback_dream_run(
    store: &Store,
    repo: &MemoryRepo,
    run_id: &str,
) -> Result<Vec<String>, String> {
    let rid = run_id.to_owned();
    let row: Option<(String, Option<i64>)> = store
        .read(move |c| {
            c.prepare_cached("SELECT diff_json, rolled_back_at FROM dream_runs WHERE id = ?1")?
                .query_row([&rid], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())?;
    let Some((raw, rolled_back_at)) = row else {
        return Err(format!("找不到记忆沉淀记录 `{run_id}`"));
    };
    if rolled_back_at.is_some() {
        return Err(format!("记忆沉淀 `{run_id}` 已回滚过"));
    }
    let diff: DreamDiff = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let commits = rollback_dream_diff(repo, &diff)
        .await
        .map_err(|e| e.to_string())?;
    let rid = run_id.to_owned();
    store
        .write(move |tx| -> Result<(), StoreError> {
            tx.prepare_cached("UPDATE dream_runs SET rolled_back_at = ?2 WHERE id = ?1")?
                .execute(params![rid, tx.now()])?;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(commits)
}

/// Owner-initiated explicit memory forget (no 20% cap, undated allowed, archived to `.archive/`
/// or `self/.archive/`).
pub async fn owner_forget_line(
    repo: &MemoryRepo,
    path: &str,
    line: &str,
    reason: &str,
    tz: &TimeZone,
) -> Result<(String, String), String> {
    let now = now_ms();
    let diff = owner_forget_entry(repo, path, line, reason, now, tz)
        .await
        .map_err(|e| e.to_string())?;
    let date = jiff::Timestamp::from_millisecond(now)
        .ok()
        .map(|ts| ts.to_zoned_datetime(tz.clone()).date().to_string())
        .unwrap_or_else(|| "1970-01-01".to_owned());
    let archive_path = if let Some(rest) = path.strip_prefix("self/") {
        let slug = rest.trim_end_matches(".md").replace('/', "-");
        format!("self/.archive/{date}/{slug}.md")
    } else {
        let slug = path.trim_end_matches(".md").replace('/', "-");
        format!(".archive/{date}/{slug}.md")
    };
    Ok((diff.path, archive_path))
}

/// Builds the full Wave 2 `SoulStatusView` for `Query::SoulStatus`.
pub fn soul_status_view(conn: &Connection, now: i64, tz: &TimeZone) -> SoulStatusView {
    let wl = get_water_level(conn);
    let latest_dream = list_dream_runs(conn, 1).ok().and_then(|mut v| v.pop());
    SoulStatusView {
        water_level: water_level_view(&wl, now, tz),
        latest_dream,
        active_learned_count: active_learned_count(conn),
        buffered_morning_count: buffered_morning_count(conn),
        proactive_sent_today: proactive_sent_today(conn, now, tz),
        daily_cap: PushConfig::default().daily_cap,
    }
}
