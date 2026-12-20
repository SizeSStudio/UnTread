//! Wave 2 Soul Layer live coordinator: binds `push`, `memory::dream`, `memory::anchors`, and
//! `learn` into SQLite v12 (`water_level`, `dismissals`, `push_queue`, `dream_runs`,
//! `learned_items`, and `approvals` 3-tier snooze).

pub mod rhythm;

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
    dismissal_probe_text, draft_style_filter, extract_learning_candidates,
    render_draft_style_context, veto_learned_item,
};
use crate::memory::MemoryRepo;
use crate::memory::dream::{
    DreamDiff, DreamError, apply_dream_batch, archive_path_for, owner_forget_entry,
    rollback_dream_diff,
};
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

/// Resolves the owner's local timezone using the hub's single precedence rule:
/// `UT_TZ` > configured `hub.yaml tz` > system timezone (via [`crate::timers::TimerClock`]).
pub fn resolve_timezone(configured_tz: Option<&str>) -> TimeZone {
    crate::timers::TimerClock::from_env_or(configured_tz).tz
}

/// Convenience fallback when no `hub.yaml tz` is available (`UT_TZ` > system timezone).
pub fn owner_timezone() -> TimeZone {
    resolve_timezone(None)
}

pub fn get_water_level(conn: &Connection) -> WaterLevel {
    conn.prepare_cached("SELECT value_json FROM kv WHERE key = ?1")
        .ok()
        .and_then(|mut st| {
            st.query_row([KV_WATER_LEVEL], |r| r.get::<_, String>(0))
                .ok()
        })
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
    // DESIGN §寸6: flip 1–2 confirmed `nourish` items ONCE when entering Rest; clear on Normal.
    if rest && !current.is_rest() {
        let _ = crate::life::stage_rest_nourish_flip_in_tx(tx, crate::life::DEFAULT_EASE_FLIP)?;
    } else if !rest && current.is_rest() {
        crate::life::consume_rest_nourish_flip_in_tx(tx)?;
    }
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
        .and_then(|mut st| {
            st.query_row([KV_CLIENT_PRESENCE], |r| r.get::<_, String>(0))
                .ok()
        })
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

/// Drains all `buffered_morning` push rows into a concise `(title, body)` list and marks them
/// `delivered` so the morning briefing can fold overnight notices in once without double-counting.
pub fn drain_buffered_morning_pushes_in_tx(
    tx: &WriteTx<'_>,
) -> Result<Vec<(String, String)>, StoreError> {
    let now = tx.now();
    let rows: Vec<(String, String, String)> = tx
        .prepare_cached(
            "SELECT id, title, body FROM push_queue
             WHERE status = 'buffered_morning'
             ORDER BY enqueued_at ASC LIMIT 30",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, title, body) in rows {
        tx.prepare_cached(
            "UPDATE push_queue SET status = 'delivered', delivered_at = ?2 WHERE id = ?1",
        )?
        .execute(params![id, now])?;
        out.push((title, body));
    }
    Ok(out)
}

/// Records an owner dismissal fingerprint into `dismissals` (DESIGN §寸1: once dismissed, code
/// blocks repeat surfacing; a second dismissal makes it permanent).
pub fn record_dismissal_in_tx(
    tx: &WriteTx<'_>,
    kind: DismissalKind,
    text: &str,
    reason: Option<&str>,
) -> Result<Option<String>, StoreError> {
    let fp = crate::push::normalize_fingerprint(text);
    if fp.is_empty() {
        return Ok(None);
    }
    let now = tx.now();
    let mut existing = load_dismissals(tx, kind)?;
    let new_id = ids::new_id("dm");
    let idx = crate::push::record_dismissal(
        &mut existing,
        kind,
        text,
        reason.map(str::to_owned),
        now,
        &new_id,
    );
    let rec = &existing[idx];
    tx.prepare_cached(
        "INSERT INTO dismissals(id, kind, fingerprint, reason, dismissed_at, retried_once, permanent)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET
           reason = COALESCE(excluded.reason, dismissals.reason),
           dismissed_at = excluded.dismissed_at,
           retried_once = excluded.retried_once,
           permanent = excluded.permanent",
    )?
    .execute(params![
        rec.id,
        dismissal_kind_str(rec.kind),
        rec.fingerprint,
        rec.reason,
        rec.dismissed_at_ms,
        i64::from(rec.retried_once),
        i64::from(rec.permanent),
    ])?;
    Ok(Some(rec.id.clone()))
}

/// Evaluates whether a candidate/suggestion/outlook item matches an existing owner dismissal.
pub fn check_dismissed_in_tx(
    conn: &Connection,
    kind: DismissalKind,
    text: &str,
    has_new_evidence: bool,
) -> Result<DismissalVerdict, StoreError> {
    let records = load_dismissals(conn, kind)?;
    Ok(crate::push::check_dismissal(
        kind,
        text,
        has_new_evidence,
        &records,
        crate::push::DEFAULT_DISMISS_THRESHOLD,
    ))
}

/// Returns `true` ONLY when `kv['runtime.fcm_enabled'] == "true"` (fail-closed on missing or
/// unreadable state) AND at least one active (non-removed) device holds a registered
/// `push_token_ref` (12 §5.2, DESIGN §底线).
pub fn has_active_fcm_token(conn: &Connection) -> bool {
    let enabled = conn
        .prepare_cached("SELECT value_json FROM kv WHERE key = 'runtime.fcm_enabled'")
        .ok()
        .and_then(|mut st| st.query_row([], |r| r.get::<_, String>(0)).ok())
        .is_some_and(|v| v.trim() == "true");
    if !enabled {
        return false;
    }
    conn.prepare_cached(
        "SELECT 1 FROM devices
         WHERE removed_at IS NULL
           AND push_token_ref IS NOT NULL
           AND TRIM(push_token_ref) <> ''
         LIMIT 1",
    )
    .ok()
    .and_then(|mut st| st.query_row([], |_| Ok(())).optional().ok())
    .flatten()
    .is_some()
}

/// Redacted Android FCM notification payload (DESIGN §触1.1, D1, D15, 07-clients.md §FCM).
///
/// Four Android channels: `wait` | `approval` | `task` | `fyi`.
/// Personal proactive notifications NEVER carry raw content or personal item refs — only
/// `title = "UnTread"` and `body = "有一条私人的"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedPushPayload {
    pub channel: &'static str,
    pub title: String,
    pub body: String,
    pub deep_link: Option<String>,
    pub redacted_personal: bool,
}

fn scrub_external_push_text(raw: &str) -> String {
    // Collapse whitespace and scrub Feishu IDs (`oc_`/`ou_`/`om_` + >=5 ASCII token chars)
    // anywhere in the string, including when adjacent to CJK characters with no space.
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let bytes = collapsed.as_bytes();
    let mut out = String::with_capacity(collapsed.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &collapsed[i..];
        let matched_prefix =
            rest.starts_with("oc_") || rest.starts_with("ou_") || rest.starts_with("om_");
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if matched_prefix && !prev_is_ident {
            let mut end = i + 3;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
            {
                end += 1;
            }
            if end - i >= 8 {
                out.push_str("[已脱敏]");
                i = end;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Builds an FCM-safe notification payload honoring channel mapping and D1/D15 personal redaction.
pub fn build_redacted_fcm_payload(
    category: PushCategory,
    title: &str,
    body: &str,
    ref_id: Option<&str>,
) -> RedactedPushPayload {
    let channel = match category {
        PushCategory::WaitReplyDue | PushCategory::OwnerFollowup | PushCategory::AgentFollowup => {
            "wait"
        }
        PushCategory::DraftApprovalDue | PushCategory::Approval => "approval",
        PushCategory::OwnerTaskTerminal | PushCategory::AlertSecurity | PushCategory::AlertOps => {
            "task"
        }
        PushCategory::MorningBriefing
        | PushCategory::TidyCard
        | PushCategory::Suggestion
        | PushCategory::Notice
        | PushCategory::ReviewOpening
        | PushCategory::PersonalProactive => "fyi",
    };

    if category == PushCategory::PersonalProactive {
        return RedactedPushPayload {
            channel,
            title: "UnTread".to_owned(),
            body: "有一条私人的".to_owned(),
            deep_link: Some("untread://item/personal".to_owned()),
            redacted_personal: true,
        };
    }

    let safe_title = {
        let s = scrub_external_push_text(title);
        if s.is_empty() {
            "UnTread".to_owned()
        } else {
            crate::push::truncate_chars(&s, 64)
        }
    };
    let safe_body = crate::push::truncate_chars(&scrub_external_push_text(body), 140);
    let deep_link = ref_id
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
        })
        .map(|s| format!("untread://item/{s}"));

    RedactedPushPayload {
        channel,
        title: safe_title,
        body: safe_body,
        deep_link,
        redacted_personal: false,
    }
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
    evaluate_and_record_push_at_in_tx(
        tx,
        tx.now(),
        category,
        entity_ref,
        title,
        body,
        lane_id,
        send_by_ms,
        snoozed,
        has_fcm_token,
        tz,
    )
}

/// Same as [`evaluate_and_record_push_in_tx`] with an explicit clock `now` for deterministic callers
/// and tests.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_and_record_push_at_in_tx(
    tx: &WriteTx<'_>,
    now: i64,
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
        .prepare_cached("SELECT MAX(ts) FROM inputs WHERE origin_kind = 'owner' AND kind = 'user'")?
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
    struct SnoozeApprovalRow {
        kind: String,
        status: String,
        title: String,
        outbox_id: Option<String>,
        expires_at: Option<i64>,
        origin_lane: String,
    }
    let row: Option<SnoozeApprovalRow> = tx
        .prepare_cached(
            "SELECT kind, status, title, outbox_id, expires_at, origin_lane FROM approvals WHERE id = ?1",
        )
        .map_err(|e| e.to_string())?
        .query_row([approval_id], |r| {
            Ok(SnoozeApprovalRow {
                kind: r.get(0)?,
                status: r.get(1)?,
                title: r.get(2)?,
                outbox_id: r.get(3)?,
                expires_at: r.get(4)?,
                origin_lane: r.get(5)?,
            })
        })
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(SnoozeApprovalRow {
        kind,
        status,
        title,
        outbox_id,
        expires_at,
        origin_lane,
    }) = row
    else {
        return Err("找不到该审批卡片".into());
    };
    if status != "pending" {
        return Err("该审批已处理，无需暂缓".into());
    }
    if matches!(kind.as_str(), "ask" | "glance") {
        return Err("实时提问/确认卡不支持暂缓".into());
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
    let effective_deadline = match (send_by, expires_at) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let now = tx.now();
    let cfg = PushConfig::default();
    let internal = preset_to_internal(preset);
    let Some(until_ms) = compute_snooze_until(internal, now, tz, &cfg) else {
        return Err("当前时间已过该暂缓档（今晚档在 20:00 后不再提供）".into());
    };
    if effective_deadline.is_some_and(|by| until_ms >= by) {
        return Err("该暂缓档晚于草稿或审批截止时间，已拒绝".into());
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

    // Settle any previous pending wakeup rows for this approval so re-snoozing never leaks rows.
    let entity_ref = format!("approval:{approval_id}");
    tx.prepare_cached(
        "UPDATE push_queue SET status = 'cancelled', delivered_at = ?2
         WHERE entity_ref = ?1 AND status IN ('pending', 'delayed', 'buffered_morning')",
    )
    .map_err(|e| e.to_string())?
    .execute(params![entity_ref, now])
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
        entity_ref,
        title,
        format!("已暂缓至 {}", preset_label(internal)),
        origin_lane,
        status_q,
        now,
        until_ms,
        effective_deadline,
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

/// Settles any pending snooze / `push_queue` wakeup rows once an approval has been decided.
pub fn settle_approval_pushes_in_tx(tx: &WriteTx<'_>, approval_id: &str) -> Result<(), StoreError> {
    let now = tx.now();
    let entity_ref = format!("approval:{approval_id}");
    tx.prepare_cached(
        "UPDATE push_queue SET status = 'cancelled', delivered_at = ?2
         WHERE entity_ref = ?1 AND status IN ('pending', 'delayed', 'buffered_morning')",
    )?
    .execute(params![entity_ref, now])?;
    Ok(())
}

/// Wakes due snoozed approvals, settles due `push_queue` items, and prunes old settled queue rows.
pub fn drain_due_soul_events_in_tx(tx: &WriteTx<'_>, tz: &TimeZone) -> Result<usize, StoreError> {
    let now = tx.now();
    let mut woke = 0usize;

    // 1. Wake pending approvals whose snooze deadline has arrived.
    let due_approvals: Vec<String> = tx
        .prepare_cached(
            "SELECT id FROM approvals
             WHERE status = 'pending' AND snoozed_until IS NOT NULL AND snoozed_until <= ?1",
        )?
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for aid in due_approvals {
        tx.prepare_cached(
            "UPDATE approvals SET snoozed_until = NULL, snooze_preset = NULL
             WHERE id = ?1 AND status = 'pending'",
        )?
        .execute([&aid])?;
        let entity_ref = format!("approval:{aid}");
        tx.prepare_cached(
            "UPDATE push_queue SET status = 'delivered', delivered_at = ?2
             WHERE entity_ref = ?1 AND status IN ('pending', 'delayed', 'buffered_morning')",
        )?
        .execute(params![entity_ref, now])?;
        tx.emit(EntityKind::Approval, &aid, ChangeOp::Upsert)?;
        tx.emit(EntityKind::Waiting, &entity_ref, ChangeOp::Upsert)?;
        woke += 1;
    }

    // 2. Drain due non-approval `push_queue` rows through `evaluate_push`.
    let due_pushes: Vec<(String, String, Option<String>, Option<i64>)> = tx
        .prepare_cached(
            "SELECT id, category, entity_ref, send_by FROM push_queue
             WHERE status IN ('delayed', 'buffered_morning')
               AND deliver_after IS NOT NULL AND deliver_after <= ?1
               AND (entity_ref IS NULL OR entity_ref NOT LIKE 'approval:%')
             ORDER BY deliver_after ASC LIMIT 50",
        )?
        .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let cfg = PushConfig::default();
    let wl = get_water_level(tx);
    let presence = read_presence(tx);
    let fcm_active = has_active_fcm_token(tx);
    let mut sent_today = proactive_sent_today(tx, now, tz);
    for (pq_id, cat_str, entity_ref, send_by) in due_pushes {
        // Fail closed on unparseable category so an unknown personal row can never leak unredacted.
        let category = serde_json::from_value::<PushCategory>(serde_json::Value::String(cat_str))
            .unwrap_or(PushCategory::PersonalProactive);
        let mut ctx = PushContext::new(now, tz.clone());
        ctx.send_by_ms = send_by;
        ctx.water_level = wl;
        ctx.has_fcm_token = fcm_active;
        ctx.proactive_sent_today = sent_today;
        if let Some(pres) = presence.as_ref() {
            ctx.foreground_last_active_ms = Some(pres.last_active_ms);
            if let (Some(e), Some(v)) = (entity_ref.as_deref(), pres.viewing_ref.as_deref()) {
                ctx.viewing_same_item = e == v;
            }
        }
        match evaluate_push(category, &ctx, &cfg) {
            PushDecision::Deliver {
                channels,
                consumes_cap,
            } => {
                if consumes_cap {
                    sent_today = sent_today.saturating_add(1);
                    let key = push_daily_key(now, tz);
                    tx.prepare_cached(
                        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
                         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                    )?
                    .execute(params![key, sent_today.to_string(), now])?;
                }
                let channels_json = serde_json::to_string(&channels)?;
                tx.prepare_cached(
                    "UPDATE push_queue
                     SET status = 'delivered', delivered_at = ?2, channels_json = ?3
                     WHERE id = ?1",
                )?
                .execute(params![pq_id, now, channels_json])?;
                woke += 1;
            }
            PushDecision::Delay { until_ms } => {
                tx.prepare_cached(
                    "UPDATE push_queue SET status = 'delayed', deliver_after = ?2 WHERE id = ?1",
                )?
                .execute(params![pq_id, until_ms])?;
            }
            PushDecision::BufferForMorning { at_ms } => {
                tx.prepare_cached(
                    "UPDATE push_queue SET status = 'buffered_morning', deliver_after = ?2 WHERE id = ?1",
                )?
                .execute(params![pq_id, at_ms])?;
            }
            PushDecision::AppCountOnly => {
                tx.prepare_cached(
                    "UPDATE push_queue SET status = 'app_count_only', delivered_at = ?2 WHERE id = ?1",
                )?
                .execute(params![pq_id, now])?;
                woke += 1;
            }
            PushDecision::Suppress => {
                tx.prepare_cached(
                    "UPDATE push_queue SET status = 'suppressed', delivered_at = ?2 WHERE id = ?1",
                )?
                .execute(params![pq_id, now])?;
                woke += 1;
            }
            PushDecision::Expired => {
                tx.prepare_cached(
                    "UPDATE push_queue SET status = 'expired', delivered_at = ?2 WHERE id = ?1",
                )?
                .execute(params![pq_id, now])?;
                woke += 1;
            }
        }
    }

    // 3. Retain at most 7 days of settled push_queue audit history so the table stays bounded.
    let retention_cutoff = now.saturating_sub(7 * 24 * 3600 * 1000);
    tx.prepare_cached(
        "DELETE FROM push_queue
         WHERE status IN ('delivered', 'cancelled', 'suppressed', 'expired', 'app_count_only')
           AND enqueued_at < ?1",
    )?
    .execute([retention_cutoff])?;

    // 4. Wave 3 life maintenance: auto-close overdue unanswered reviews as `not_discussed` (never
    //    ghostwritten by AI, §觉4) and fade stale confirmed/see_off habits untouched for 180d (§寸4).
    match crate::life::sweep_overdue_reviews_in_tx(tx) {
        Ok(n) => woke += n,
        Err(e) => tracing::warn!(error = %e, "sweep_overdue_reviews_in_tx failed"),
    }
    match crate::life::fade_stale_self_items_in_tx(tx, None) {
        Ok(n) => woke += n,
        Err(e) => tracing::warn!(error = %e, "fade_stale_self_items_in_tx failed"),
    }

    Ok(woke)
}

/// Spawns the lightweight background loop that wakes due snoozed approvals and drains `push_queue`
/// every 30 seconds using the hot-reloaded hub timezone.
pub fn spawn_soul_wake_loop(
    store: Store,
    rt_rx: tokio::sync::watch::Receiver<crate::boot::runtime_settings::RuntimeSettings>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    let tz_name = rt_rx.borrow().tz_name();
                    let tz = resolve_timezone(Some(&tz_name));
                    if let Err(e) = store
                        .write(move |tx| drain_due_soul_events_in_tx(tx, &tz))
                        .await
                    {
                        tracing::warn!(error = %e, "soul wake loop tick failed");
                    }
                }
            }
        }
    })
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

/// Derives the learning domain (`Work` vs `Personal`) for an outbox item using the canonical
/// `venue_for_lane` rule, failing closed to `Personal` when a lane cannot be resolved so personal
/// messages can never leak into work draft context.
pub fn learning_domain_for_outbox(
    conn: &Connection,
    outbox_id: &str,
    origin_lane: &str,
) -> LearningDomain {
    use ut_protocol::api::policy::{Venue, venue_for_lane};
    use ut_protocol::api::types::{Domain, LaneId, ProjectId};
    use ut_protocol::api::views::ThreadKind;

    let outbox_project: Option<String> = conn
        .prepare_cached("SELECT project_id FROM outbox WHERE id = ?1")
        .ok()
        .and_then(|mut st| st.query_row([outbox_id], |r| r.get(0)).ok())
        .flatten();
    if outbox_project.is_some() {
        return LearningDomain::Work;
    }
    let lane_row: Option<(String, String, Option<String>)> = conn
        .prepare_cached("SELECT kind, domain, project_id FROM lanes WHERE id = ?1")
        .ok()
        .and_then(|mut st| {
            st.query_row([origin_lane], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .ok()
        });
    let Some((kind_s, domain_s, lane_project)) = lane_row else {
        return LearningDomain::Personal;
    };
    let Some(kind) = serde_json::from_value::<ThreadKind>(serde_json::Value::String(kind_s)).ok()
    else {
        return LearningDomain::Personal;
    };
    let Some(domain) = serde_json::from_value::<Domain>(serde_json::Value::String(domain_s)).ok()
    else {
        return LearningDomain::Personal;
    };
    let proj = lane_project.map(ProjectId);
    let venue = venue_for_lane(&LaneId(origin_lane.to_owned()), kind, domain, proj.as_ref());
    if venue == Venue::Workbench {
        LearningDomain::Work
    } else {
        LearningDomain::Personal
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
            matcher.check(
                DismissalKind::LearnedItem,
                dismissal_probe_text(&item.content),
                false,
                &dismissals,
            ),
            DismissalVerdict::Allow
        ) {
            continue;
        }
        // Keep the stable content identity, but accumulate distinct outbox/version evidence.
        // Replaying the same approval is a no-op; a later approval adds one provenance token.
        let existing: Option<(String, String)> = tx
            .prepare_cached("SELECT status, provenance FROM learned_items WHERE id = ?1")?
            .query_row([&item.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((status, old_provenance)) = existing else {
            tx.prepare_cached(
                "INSERT INTO learned_items
                   (id, kind, domain, recipient_key, summary, content, provenance, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8)",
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
            stored += 1;
            if item.kind == LearnedKind::FewShotExample {
                cap_few_shots(tx, item.domain, item.recipient_key.as_deref())?;
            }
            continue;
        };
        if status != "active" {
            continue;
        }
        let provenance = crate::learn::append_provenance(&old_provenance, &item.provenance);
        if provenance == old_provenance {
            continue;
        }
        tx.prepare_cached(
            "UPDATE learned_items SET provenance = ?2 WHERE id = ?1 AND status = 'active'",
        )?
        .execute(params![item.id, provenance])?;
        stored += 1;
    }
    Ok(stored)
}

fn cap_few_shots(
    tx: &WriteTx<'_>,
    domain: LearningDomain,
    recipient_key: Option<&str>,
) -> Result<(), StoreError> {
    tx.prepare_cached(
        "DELETE FROM learned_items
         WHERE id IN (
           SELECT id FROM learned_items
           WHERE kind = 'few_shot_example'
             AND status = 'active'
             AND domain = ?1
             AND COALESCE(recipient_key, '') = COALESCE(?2, '')
           ORDER BY created_at DESC, id DESC
           LIMIT -1 OFFSET 50
         )",
    )?
    .execute(params![domain_str(domain), recipient_key])?;
    Ok(())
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
    // Stream each kind in priority order until its usable slots fill. A global cutoff can hide
    // older applicable rows whenever earlier candidates are unrelated, dismissed or duplicates.
    let mut stmt = conn.prepare_cached(
        "SELECT content FROM learned_items
         WHERE status = 'active' AND kind = ?1
           AND (recipient_key IS NULL OR recipient_key = ?2)
           AND (domain = 'work' OR domain = ?3)
         ORDER BY (recipient_key IS NULL), created_at DESC, id DESC",
    )?;
    let dismissals = load_dismissals(conn, DismissalKind::LearnedItem)?;
    let mut accept = draft_style_filter(&dismissals);
    let mut pick = |kind, limit| -> rusqlite::Result<Vec<String>> {
        let mut rows = stmt.query(params![
            learned_kind_str(kind),
            recipient_key,
            domain_str(target_domain)
        ])?;
        let mut picked = Vec::new();
        while picked.len() < limit
            && let Some(row) = rows.next()?
        {
            let content: String = row.get(0)?;
            if accept(&content) {
                picked.push(content);
            }
        }
        Ok(picked)
    };
    let notes = pick(LearnedKind::StyleNote, 5)?;
    let examples = pick(LearnedKind::FewShotExample, 3)?;
    Ok(render_draft_style_context(&notes, &examples))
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

/// Maximum age for a `dream_runs` entry to be surfaced as "昨晚" ("last night") in briefings and
/// owner anchors (36 hours).
const RECENT_DREAM_WINDOW_MS: i64 = 36 * 3600 * 1000;

/// Latest `DreamDiff` if the single most recent run is NOT rolled back and occurred within 36 hours.
/// Rolling back the latest run clears the "昨晚" notice rather than falling back to older runs.
pub fn latest_active_dream_diff(conn: &Connection, now_ms: i64) -> Option<DreamDiff> {
    let (raw, ts_ms, rolled_back_at): (String, i64, Option<i64>) = conn
        .prepare_cached(
            "SELECT diff_json, ts_ms, rolled_back_at FROM dream_runs
             ORDER BY ts_ms DESC LIMIT 1",
        )
        .ok()?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .ok()?;
    if rolled_back_at.is_some() {
        return None;
    }
    if now_ms.saturating_sub(ts_ms) > RECENT_DREAM_WINDOW_MS {
        return None;
    }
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

#[derive(Debug, thiserror::Error)]
pub enum DreamRollbackError {
    #[error("找不到记忆沉淀记录 `{0}`")]
    NotFound(String),
    #[error("记忆沉淀 `{0}` 已回滚过")]
    AlreadyRolledBack(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Io(String),
}

/// Rolls back a persisted `dream_runs` entry atomically:
/// 1. Claims the row first (`UPDATE ... WHERE rolled_back_at IS NULL`) so concurrent rollbacks
///    cannot race.
/// 2. Restores files via [`rollback_dream_diff`] (idempotent if already equal to `before_content`,
///    refuses with [`DreamRollbackError::Conflict`] if the owner edited any file since).
/// 3. Releases the claim (`rolled_back_at = NULL`) if file restore fails.
pub async fn rollback_dream_run(
    store: &Store,
    repo: &MemoryRepo,
    run_id: &str,
) -> Result<Vec<String>, DreamRollbackError> {
    let rid = run_id.to_owned();
    let claimed: Result<String, DreamRollbackError> = store
        .write(move |tx| -> Result<Result<String, DreamRollbackError>, StoreError> {
            let row: Option<(String, Option<i64>)> = tx
                .prepare_cached("SELECT diff_json, rolled_back_at FROM dream_runs WHERE id = ?1")?
                .query_row([&rid], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((raw, rolled_back_at)) = row else {
                return Ok(Err(DreamRollbackError::NotFound(rid)));
            };
            if rolled_back_at.is_some() {
                return Ok(Err(DreamRollbackError::AlreadyRolledBack(rid)));
            }
            let updated = tx
                .prepare_cached(
                    "UPDATE dream_runs SET rolled_back_at = ?2 WHERE id = ?1 AND rolled_back_at IS NULL",
                )?
                .execute(params![rid, tx.now()])?;
            if updated == 0 {
                return Ok(Err(DreamRollbackError::AlreadyRolledBack(rid)));
            }
            Ok(Ok(raw))
        })
        .await
        .map_err(|e| DreamRollbackError::Io(e.to_string()))?;
    let raw = claimed?;
    let diff: DreamDiff =
        serde_json::from_str(&raw).map_err(|e| DreamRollbackError::Io(e.to_string()))?;
    match rollback_dream_diff(repo, &diff).await {
        Ok(commits) => Ok(commits),
        Err(err) => {
            // Release claim so a transient I/O error or conflict doesn't leave the row stuck.
            let rid = run_id.to_owned();
            let _ = store
                .write(move |tx| -> Result<(), StoreError> {
                    tx.prepare_cached("UPDATE dream_runs SET rolled_back_at = NULL WHERE id = ?1")?
                        .execute([&rid])?;
                    Ok(())
                })
                .await;
            match err {
                DreamError::Conflict { .. } => Err(DreamRollbackError::Conflict(err.to_string())),
                other => Err(DreamRollbackError::Io(other.to_string())),
            }
        }
    }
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
    let archive_path = archive_path_for(path, &date);
    Ok((diff.path, archive_path))
}

/// Builds the full Wave 2 `SoulStatusView` for `Query::SoulStatus`.
pub fn soul_status_view(conn: &Connection, now: i64, tz: &TimeZone) -> SoulStatusView {
    let wl = get_water_level(conn);
    let latest_dream = list_dream_runs(conn, 1).ok().and_then(|mut v| v.pop());
    let rest_nourish_titles = if wl.is_rest() {
        crate::life::peek_rest_nourish_flip(conn)
    } else {
        Vec::new()
    };
    SoulStatusView {
        water_level: water_level_view(&wl, now, tz),
        latest_dream,
        active_learned_count: active_learned_count(conn),
        buffered_morning_count: buffered_morning_count(conn),
        proactive_sent_today: proactive_sent_today(conn, now, tz),
        daily_cap: PushConfig::default().daily_cap,
        rest_nourish_titles,
    }
}

#[cfg(test)]
mod fcm_tests {
    use super::*;
    use crate::store::{Store, StoreOptions};

    #[test]
    fn redacted_fcm_payload_hides_personal_content_and_maps_channels() {
        let personal = build_redacted_fcm_payload(
            PushCategory::PersonalProactive,
            "命盘与睡眠复盘",
            "连续三天凌晨三点睡，附出生信息",
            Some("self_review_2026_12"),
        );
        assert_eq!(personal.channel, "fyi");
        assert_eq!(personal.title, "UnTread");
        assert_eq!(personal.body, "有一条私人的");
        assert_eq!(
            personal.deep_link.as_deref(),
            Some("untread://item/personal")
        );
        assert!(personal.redacted_personal);

        let appr = build_redacted_fcm_payload(
            PushCategory::Approval,
            "待审批：以我名义发出",
            "发给ou_fake_contact_9999在oc_fake_chat_8888",
            Some("approval:ap_001"),
        );
        assert_eq!(appr.channel, "approval");
        assert!(!appr.redacted_personal);
        assert!(!appr.body.contains("ou_fake_contact_9999"));
        assert!(!appr.body.contains("oc_fake_chat_8888"));
        assert!(appr.body.contains("发给[已脱敏]在[已脱敏]"));
        assert_eq!(
            appr.deep_link.as_deref(),
            Some("untread://item/approval:ap_001")
        );

        let wait = build_redacted_fcm_payload(
            PushCategory::WaitReplyDue,
            "等我回",
            "排班方案待回复",
            Some("event:42"),
        );
        assert_eq!(wait.channel, "wait");
        assert_eq!(wait.deep_link.as_deref(), Some("untread://item/event:42"));

        let task = build_redacted_fcm_payload(
            PushCategory::OwnerTaskTerminal,
            "任务完成",
            "构建结束",
            Some("task:t_1"),
        );
        assert_eq!(task.channel, "task");
    }

    #[tokio::test]
    async fn has_active_fcm_token_respects_removed_devices_and_runtime_flag() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let active = store
            .read(|c| Ok::<bool, StoreError>(has_active_fcm_token(c)))
            .await
            .unwrap();
        assert!(!active);

        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO devices(id, role, name, platform, public_key, created_at, push_token_ref)
                     VALUES ('dev_android_1', 'client', 'Android', 'android', 'pk1', 1000, 'fcm_0123456789abcdef')",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        // Fail-closed when `runtime.fcm_enabled` is unset.
        assert!(
            !store
                .read(|c| Ok::<bool, StoreError>(has_active_fcm_token(c)))
                .await
                .unwrap()
        );

        // Explicit `"true"` enables FCM routing when an active device has a token.
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO kv(key, value_json, updated_at) VALUES ('runtime.fcm_enabled', 'true', 1500)",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        assert!(
            store
                .read(|c| Ok::<bool, StoreError>(has_active_fcm_token(c)))
                .await
                .unwrap()
        );

        // Hub startup setting `runtime.fcm_enabled = false` disables FCM routing even for legacy rows.
        store
            .write(|tx| {
                tx.execute(
                    "UPDATE kv SET value_json = 'false' WHERE key = 'runtime.fcm_enabled'",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        assert!(
            !store
                .read(|c| Ok::<bool, StoreError>(has_active_fcm_token(c)))
                .await
                .unwrap()
        );

        store
            .write(|tx| {
                tx.execute(
                    "UPDATE kv SET value_json = 'true' WHERE key = 'runtime.fcm_enabled'",
                    [],
                )?;
                tx.execute(
                    "UPDATE devices SET removed_at = 3000, push_token_ref = NULL WHERE id = 'dev_android_1'",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        assert!(
            !store
                .read(|c| Ok::<bool, StoreError>(has_active_fcm_token(c)))
                .await
                .unwrap()
        );
    }
}
