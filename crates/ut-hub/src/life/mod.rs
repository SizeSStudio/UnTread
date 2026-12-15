//! Wave 3 Five-Rings Rear-Three-Rings (参 / 觉 / 改) & Life Depth coordinator
//! (`docs/design/03-cross.md`, `04-aware.md`, `05-change.md`, `06-measure.md`, `09-base.md`).
//!
//! Privacy boundary (DESIGN §读5.1 / §读5.2):
//! - Every table managed here (`readings`, `crosschecks`, `outlooks`, `personal_reviews`,
//!   `self_items`, `noticings`, `life_notes`, `body_entries`) is strictly owner-only.
//! - Nothing here is ever indexed into `ut-kb`, pushed into `events`, or exposed to work/group
//!   lanes, other people, or non-owner runs.

pub mod liuyao;

use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ut_protocol::api::views::{
    BodyEntryKindView, BodyEntryView, CrosscheckSourcesView, CrosscheckView, LearningDomainView,
    LifeNoteView, LifeWorkbenchView, LiuyaoCastView, NoticingView, OutlookHorizonView,
    OutlookItemView, OutlookView, PersonalReviewKindView, PersonalReviewStatusView,
    PersonalReviewView, PersonalTimelineItemView, ReadingView, RevisitFeelingView, SelfItemKindView,
    SelfItemPolarityView, SelfItemStatusView, SelfItemView, WeeklyWorkCheckupView,
};

use crate::push::PushConfig;
use crate::store::{StoreError, WriteTx, ids};

const DEFAULT_FADE_DAYS: i64 = 180;
const SEE_OFF_OWNER_STREAK: usize = 3;

fn sha256_hex(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update(b"\x1f");
    }
    hex::encode(h.finalize())
}

fn feeling_str(f: RevisitFeelingView) -> &'static str {
    match f {
        RevisitFeelingView::Resonant => "resonant",
        RevisitFeelingView::Neutral => "neutral",
        RevisitFeelingView::NotYet => "not_yet",
    }
}

fn parse_feeling(s: Option<String>) -> Option<RevisitFeelingView> {
    match s.as_deref() {
        Some("resonant") => Some(RevisitFeelingView::Resonant),
        Some("neutral") => Some(RevisitFeelingView::Neutral),
        Some("not_yet") => Some(RevisitFeelingView::NotYet),
        _ => None,
    }
}

fn horizon_str(h: OutlookHorizonView) -> &'static str {
    match h {
        OutlookHorizonView::Month => "month",
        OutlookHorizonView::Week => "week",
        OutlookHorizonView::Day => "day",
    }
}

fn parse_horizon(s: &str) -> OutlookHorizonView {
    match s {
        "month" => OutlookHorizonView::Month,
        "week" => OutlookHorizonView::Week,
        _ => OutlookHorizonView::Day,
    }
}

fn review_kind_str(k: PersonalReviewKindView) -> &'static str {
    match k {
        PersonalReviewKindView::Matter => "matter",
        PersonalReviewKindView::Daily => "daily",
        PersonalReviewKindView::Weekly => "weekly",
        PersonalReviewKindView::Monthly => "monthly",
    }
}

fn parse_review_kind(s: &str) -> PersonalReviewKindView {
    match s {
        "matter" => PersonalReviewKindView::Matter,
        "weekly" => PersonalReviewKindView::Weekly,
        "monthly" => PersonalReviewKindView::Monthly,
        _ => PersonalReviewKindView::Daily,
    }
}

fn review_status_str(s: PersonalReviewStatusView) -> &'static str {
    match s {
        PersonalReviewStatusView::Drafted => "drafted",
        PersonalReviewStatusView::InDialogue => "in_dialogue",
        PersonalReviewStatusView::Done => "done",
        PersonalReviewStatusView::NotDiscussed => "not_discussed",
    }
}

fn parse_review_status(s: &str) -> PersonalReviewStatusView {
    match s {
        "in_dialogue" => PersonalReviewStatusView::InDialogue,
        "done" => PersonalReviewStatusView::Done,
        "not_discussed" => PersonalReviewStatusView::NotDiscussed,
        _ => PersonalReviewStatusView::Drafted,
    }
}

fn self_kind_str(k: SelfItemKindView) -> &'static str {
    match k {
        SelfItemKindView::Habit => "habit",
        SelfItemKindView::Rhythm => "rhythm",
    }
}

fn parse_self_kind(s: &str) -> SelfItemKindView {
    if s == "rhythm" {
        SelfItemKindView::Rhythm
    } else {
        SelfItemKindView::Habit
    }
}

fn polarity_str(p: SelfItemPolarityView) -> &'static str {
    match p {
        SelfItemPolarityView::Drain => "drain",
        SelfItemPolarityView::Nourish => "nourish",
        SelfItemPolarityView::Neutral => "neutral",
    }
}

fn parse_polarity(s: &str) -> SelfItemPolarityView {
    match s {
        "drain" => SelfItemPolarityView::Drain,
        "nourish" => SelfItemPolarityView::Nourish,
        _ => SelfItemPolarityView::Neutral,
    }
}

fn self_status_str(s: SelfItemStatusView) -> &'static str {
    match s {
        SelfItemStatusView::Candidate => "candidate",
        SelfItemStatusView::Confirmed => "confirmed",
        SelfItemStatusView::SeeOff => "see_off",
        SelfItemStatusView::Conflicted => "conflicted",
        SelfItemStatusView::Faded => "faded",
        SelfItemStatusView::Dropped => "dropped",
    }
}

fn parse_self_status(s: &str) -> SelfItemStatusView {
    match s {
        "confirmed" => SelfItemStatusView::Confirmed,
        "see_off" => SelfItemStatusView::SeeOff,
        "conflicted" => SelfItemStatusView::Conflicted,
        "faded" => SelfItemStatusView::Faded,
        "dropped" => SelfItemStatusView::Dropped,
        _ => SelfItemStatusView::Candidate,
    }
}

fn body_kind_str(k: BodyEntryKindView) -> &'static str {
    match k {
        BodyEntryKindView::DailySummary => "daily_summary",
        BodyEntryKindView::Checkup => "checkup",
        BodyEntryKindView::Symptom => "symptom",
        BodyEntryKindView::Note => "note",
    }
}

fn parse_body_kind(s: &str) -> BodyEntryKindView {
    match s {
        "checkup" => BodyEntryKindView::Checkup,
        "symptom" => BodyEntryKindView::Symptom,
        "note" => BodyEntryKindView::Note,
        _ => BodyEntryKindView::DailySummary,
    }
}

fn local_date_str(ts_ms: i64, tz: &TimeZone) -> String {
    jiff::Timestamp::from_millisecond(ts_ms)
        .ok()
        .map(|ts| ts.to_zoned_datetime(tz.clone()).date().to_string())
        .unwrap_or_else(|| "1970-01-01".to_owned())
}

// ---------------------------------------------------------------- Readings (§参1)

fn reading_frozen_hash(
    lens: &str,
    method: &str,
    question: &str,
    reading_ref: Option<&str>,
    claim: &str,
    look_for: &str,
) -> String {
    sha256_hex(&[
        lens,
        method,
        question,
        reading_ref.unwrap_or(""),
        claim,
        look_for,
    ])
}

/// Casts a deterministic offline `liuyao` hexagram and records it into the frozen `readings` ledger.
#[allow(clippy::too_many_arguments)]
pub fn cast_liuyao_and_record_in_tx(
    tx: &WriteTx<'_>,
    question: &str,
    method: &str,
    numbers: Option<[u32; 3]>,
    coins: Option<[u8; 6]>,
    matter_id: Option<&str>,
    tz: &TimeZone,
) -> Result<(ReadingView, LiuyaoCastView), String> {
    let q = question.trim();
    if q.is_empty() {
        return Err("请先写清楚这次想看的问题".into());
    }
    let now = tx.now();
    let cast = liuyao::cast_liuyao(q, method, numbers, coins, now, tz)?;
    let normalized_method = match method.trim().to_ascii_lowercase().as_str() {
        "coins" => "coins",
        "numbers" => "numbers",
        _ => "time",
    };
    let reading_ref = match &cast.transformed_name {
        Some(t) => format!("{}→{} ({})", cast.primary_name, t, cast.day_stem_branch),
        None => format!("{} ({})", cast.primary_name, cast.day_stem_branch),
    };
    let look_for = format!(
        "留意{}日后的实际变化与体感对照（旬空{}）",
        cast.day_stem_branch, cast.void_branches
    );
    let frozen_hash = reading_frozen_hash(
        "liuyao",
        normalized_method,
        q,
        Some(&reading_ref),
        &cast.summary,
        &look_for,
    );
    let id = ids::new_id("rd");
    let revisit_at = now + 7 * 24 * 3600 * 1000;
    tx.prepare_cached(
        "INSERT INTO readings
           (id, ts, matter_id, source, lens, method, question, reading_ref, claim, revisit_at,
            look_for, frozen_hash, status)
         VALUES (?1, ?2, ?3, 'lens', 'liuyao', ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'frozen')",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        id,
        now,
        matter_id,
        normalized_method,
        q,
        reading_ref,
        cast.summary,
        revisit_at,
        look_for,
        frozen_hash,
    ])
    .map_err(|e| e.to_string())?;

    let view = ReadingView {
        id,
        ts: now,
        lens: "liuyao".to_owned(),
        method: normalized_method.to_owned(),
        question: q.to_owned(),
        reading_ref: Some(reading_ref),
        claim: cast.summary.clone(),
        look_for,
        frozen_hash,
        status: "frozen".to_owned(),
        feeling: None,
        owner_words: None,
        revisit_at: Some(revisit_at),
        revisited_at: None,
    };
    Ok((view, cast))
}

/// Append-only revisit on a frozen `readings` row: verifies `frozen_hash` integrity and never
/// mutates `claim`, `look_for`, or `reading_ref`.
pub fn revisit_reading_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    feeling: RevisitFeelingView,
    owner_words: &str,
) -> Result<ReadingView, String> {
    let words = owner_words.trim();
    if words.is_empty() {
        return Err("回看请写一句你自己的真实感受或事实对照".into());
    }
    let existing = get_reading(tx, id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("找不到解读记录 `{id}`"))?;
    let expected = reading_frozen_hash(
        &existing.lens,
        &existing.method,
        &existing.question,
        existing.reading_ref.as_deref(),
        &existing.claim,
        &existing.look_for,
    );
    if existing.frozen_hash != expected {
        return Err("该条解读的冻结摘要校验失败，已拒绝修改".into());
    }
    let now = tx.now();
    tx.prepare_cached(
        "UPDATE readings SET status = 'revisited', feeling = ?2, owner_words = ?3, revisited_at = ?4
         WHERE id = ?1",
    )
    .map_err(|e| e.to_string())?
    .execute(params![id, feeling_str(feeling), words, now])
    .map_err(|e| e.to_string())?;
    get_reading(tx, id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("找不到解读记录 `{id}`"))
}

pub fn get_reading(conn: &Connection, id: &str) -> rusqlite::Result<Option<ReadingView>> {
    conn.prepare_cached(
        "SELECT id, ts, lens, method, question, reading_ref, claim, look_for, frozen_hash,
                status, feeling, owner_words, revisit_at, revisited_at
         FROM readings WHERE id = ?1",
    )?
    .query_row([id], reading_from_row)
    .optional()
}

fn reading_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReadingView> {
    Ok(ReadingView {
        id: r.get(0)?,
        ts: r.get(1)?,
        lens: r.get(2)?,
        method: r.get(3)?,
        question: r.get(4)?,
        reading_ref: r.get(5)?,
        claim: r.get(6)?,
        look_for: r.get(7)?,
        frozen_hash: r.get(8)?,
        status: r.get(9)?,
        feeling: parse_feeling(r.get(10)?),
        owner_words: r.get(11)?,
        revisit_at: r.get(12)?,
        revisited_at: r.get(13)?,
    })
}

pub fn list_readings(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<ReadingView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, lens, method, question, reading_ref, claim, look_for, frozen_hash,
                status, feeling, owner_words, revisit_at, revisited_at
         FROM readings ORDER BY ts DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], reading_from_row)?;
    rows.collect()
}

// ---------------------------------------------------------------- Crosschecks (§参2)

fn crosscheck_frozen_hash(
    kind: &str,
    question: &str,
    sources_json: &str,
    agreements: &str,
    divergences: &str,
    blind_spots: &str,
    suggestion: &str,
) -> String {
    sha256_hex(&[
        kind,
        question,
        sources_json,
        agreements,
        divergences,
        blind_spots,
        suggestion,
    ])
}

#[allow(clippy::too_many_arguments)]
pub fn create_crosscheck_in_tx(
    tx: &WriteTx<'_>,
    kind: &str,
    question: &str,
    sources: &CrosscheckSourcesView,
    agreements: &str,
    divergences: &str,
    blind_spots: &str,
    suggestion: &str,
) -> Result<CrosscheckView, String> {
    let q = question.trim();
    if q.is_empty() {
        return Err("互参问题不能为空".into());
    }
    let kind_norm = match kind.trim() {
        "matter" | "outlook" | "review" | "habit" | "relation" | "body" | "ad_hoc" => kind.trim(),
        _ => "ad_hoc",
    };
    let sources_json = serde_json::to_string(sources).map_err(|e| e.to_string())?;
    let reading_ids_json =
        serde_json::to_string(&sources.reading_ids).map_err(|e| e.to_string())?;
    let frozen_hash = crosscheck_frozen_hash(
        kind_norm,
        q,
        &sources_json,
        agreements.trim(),
        divergences.trim(),
        blind_spots.trim(),
        suggestion.trim(),
    );
    let id = ids::new_id("xc");
    let now = tx.now();
    tx.prepare_cached(
        "INSERT INTO crosschecks
           (id, ts, kind, question, prompt_version, sources_json, reading_ids, agreements,
            divergences, blind_spots, suggestion, frozen_hash, status)
         VALUES (?1, ?2, ?3, ?4, 'v1', ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'frozen')",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        id,
        now,
        kind_norm,
        q,
        sources_json,
        reading_ids_json,
        agreements.trim(),
        divergences.trim(),
        blind_spots.trim(),
        suggestion.trim(),
        frozen_hash,
    ])
    .map_err(|e| e.to_string())?;

    Ok(CrosscheckView {
        id,
        ts: now,
        kind: kind_norm.to_owned(),
        question: q.to_owned(),
        sources: sources.clone(),
        agreements: agreements.trim().to_owned(),
        divergences: divergences.trim().to_owned(),
        blind_spots: blind_spots.trim().to_owned(),
        suggestion: suggestion.trim().to_owned(),
        frozen_hash,
        status: "frozen".to_owned(),
        feeling: None,
        owner_words: None,
        revisited_at: None,
    })
}

pub fn revisit_crosscheck_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    feeling: RevisitFeelingView,
    owner_words: &str,
) -> Result<CrosscheckView, String> {
    let words = owner_words.trim();
    if words.is_empty() {
        return Err("回看请写一句你自己的判断或事实".into());
    }
    let existing = get_crosscheck(tx, id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("找不到互参记录 `{id}`"))?;
    let sources_json = serde_json::to_string(&existing.sources).map_err(|e| e.to_string())?;
    let expected = crosscheck_frozen_hash(
        &existing.kind,
        &existing.question,
        &sources_json,
        &existing.agreements,
        &existing.divergences,
        &existing.blind_spots,
        &existing.suggestion,
    );
    if existing.frozen_hash != expected {
        return Err("该条互参的冻结摘要校验失败，已拒绝修改".into());
    }
    let now = tx.now();
    tx.prepare_cached(
        "UPDATE crosschecks SET status = 'revisited', feeling = ?2, owner_words = ?3, revisited_at = ?4
         WHERE id = ?1",
    )
    .map_err(|e| e.to_string())?
    .execute(params![id, feeling_str(feeling), words, now])
    .map_err(|e| e.to_string())?;
    get_crosscheck(tx, id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("找不到互参记录 `{id}`"))
}

fn crosscheck_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CrosscheckView> {
    let sources_raw: String = r.get(4)?;
    let sources = serde_json::from_str::<CrosscheckSourcesView>(&sources_raw).unwrap_or_default();
    Ok(CrosscheckView {
        id: r.get(0)?,
        ts: r.get(1)?,
        kind: r.get(2)?,
        question: r.get(3)?,
        sources,
        agreements: r.get(5)?,
        divergences: r.get(6)?,
        blind_spots: r.get(7)?,
        suggestion: r.get(8)?,
        frozen_hash: r.get(9)?,
        status: r.get(10)?,
        feeling: parse_feeling(r.get(11)?),
        owner_words: r.get(12)?,
        revisited_at: r.get(13)?,
    })
}

pub fn get_crosscheck(conn: &Connection, id: &str) -> rusqlite::Result<Option<CrosscheckView>> {
    conn.prepare_cached(
        "SELECT id, ts, kind, question, sources_json, agreements, divergences, blind_spots,
                suggestion, frozen_hash, status, feeling, owner_words, revisited_at
         FROM crosschecks WHERE id = ?1",
    )?
    .query_row([id], crosscheck_from_row)
    .optional()
}

pub fn list_crosschecks(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<CrosscheckView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, kind, question, sources_json, agreements, divergences, blind_spots,
                suggestion, frozen_hash, status, feeling, owner_words, revisited_at
         FROM crosschecks ORDER BY ts DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], crosscheck_from_row)?;
    rows.collect()
}

// ---------------------------------------------------------------- Outlooks & Reviews (§觉2 / §觉4)

/// Creates a frozen month/week/day outlook enforcing §寸1 item caps (month/week ≤ 3, day ≤ 1).
pub fn create_outlook_in_tx(
    tx: &WriteTx<'_>,
    horizon: OutlookHorizonView,
    period: &str,
    intention_words: &str,
    items: &[OutlookItemView],
    reading_ids: &[String],
) -> Result<OutlookView, String> {
    let period = period.trim();
    if period.is_empty() {
        return Err("前瞻周期不能为空（如 2026-12 / 2026-W50 / 2026-12-15）".into());
    }
    if items.is_empty() {
        return Err("前瞻至少包含 1 条留意建议".into());
    }
    let max_items = match horizon {
        OutlookHorizonView::Month | OutlookHorizonView::Week => 3,
        OutlookHorizonView::Day => 1,
    };
    if items.len() > max_items {
        return Err(format!(
            "按分寸约束，{}前瞻最多 {max_items} 条建议（当前 {} 条）",
            match horizon {
                OutlookHorizonView::Month => "月",
                OutlookHorizonView::Week => "周",
                OutlookHorizonView::Day => "日",
            },
            items.len()
        ));
    }
    // Strip any pre-filled revisit fields on creation so core items freeze cleanly.
    let frozen_items: Vec<OutlookItemView> = items
        .iter()
        .map(|it| OutlookItemView {
            text: it.text.trim().to_owned(),
            why_refs: it.why_refs.clone(),
            look_for: it.look_for.trim().to_owned(),
            revisit_at: it.revisit_at,
            owner_words: None,
            feeling: None,
        })
        .collect();
    if frozen_items.iter().any(|i| i.text.is_empty()) {
        return Err("前瞻条目正文不能为空".into());
    }
    let items_json = serde_json::to_string(&frozen_items).map_err(|e| e.to_string())?;
    let reading_ids_json = serde_json::to_string(reading_ids).map_err(|e| e.to_string())?;
    let core_for_hash = serde_json::to_string(
        &frozen_items
            .iter()
            .map(|i| (&i.text, &i.why_refs, &i.look_for))
            .collect::<Vec<_>>(),
    )
    .map_err(|e| e.to_string())?;
    let frozen_hash = sha256_hex(&[
        horizon_str(horizon),
        period,
        intention_words.trim(),
        &core_for_hash,
    ]);
    let id = ids::new_id("ol");
    let now = tx.now();
    tx.prepare_cached(
        "INSERT INTO outlooks
           (id, horizon, period, lane, intention_words, items_json, reading_ids, frozen_hash,
            status, created_at)
         VALUES (?1, ?2, ?3, 'console:main', ?4, ?5, ?6, ?7, 'drafted', ?8)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        id,
        horizon_str(horizon),
        period,
        intention_words.trim(),
        items_json,
        reading_ids_json,
        frozen_hash,
        now,
    ])
    .map_err(|e| e.to_string())?;

    Ok(OutlookView {
        id,
        horizon,
        period: period.to_owned(),
        intention_words: intention_words.trim().to_owned(),
        items: frozen_items,
        reading_ids: reading_ids.to_vec(),
        frozen_hash,
        status: "drafted".to_owned(),
        created_at: now,
        revisited_at: None,
    })
}

/// Append-only revisit on a frozen outlook item (never mutates frozen `text`/`why_refs`/`look_for`).
pub fn revisit_outlook_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    item_index: Option<u32>,
    feeling: RevisitFeelingView,
    owner_words: &str,
) -> Result<OutlookView, String> {
    let words = owner_words.trim();
    if words.is_empty() {
        return Err("回看内容不能为空".into());
    }
    let mut existing = get_outlook(tx, id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("找不到前瞻 `{id}`"))?;
    let idx = item_index.unwrap_or(0) as usize;
    if idx >= existing.items.len() {
        return Err(format!("前瞻条目索引 {idx} 超出范围"));
    }
    existing.items[idx].feeling = Some(feeling);
    existing.items[idx].owner_words = Some(words.to_owned());
    let now = tx.now();
    let updated_json = serde_json::to_string(&existing.items).map_err(|e| e.to_string())?;
    tx.prepare_cached(
        "UPDATE outlooks SET items_json = ?2, status = 'revisited', revisited_at = ?3 WHERE id = ?1",
    )
    .map_err(|e| e.to_string())?
    .execute(params![id, updated_json, now])
    .map_err(|e| e.to_string())?;
    existing.status = "revisited".to_owned();
    existing.revisited_at = Some(now);
    Ok(existing)
}

fn outlook_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<OutlookView> {
    let items_raw: String = r.get(4)?;
    let rids_raw: String = r.get(5)?;
    Ok(OutlookView {
        id: r.get(0)?,
        horizon: parse_horizon(&r.get::<_, String>(1)?),
        period: r.get(2)?,
        intention_words: r.get(3)?,
        items: serde_json::from_str(&items_raw).unwrap_or_default(),
        reading_ids: serde_json::from_str(&rids_raw).unwrap_or_default(),
        frozen_hash: r.get(6)?,
        status: r.get(7)?,
        created_at: r.get(8)?,
        revisited_at: r.get(9)?,
    })
}

pub fn get_outlook(conn: &Connection, id: &str) -> rusqlite::Result<Option<OutlookView>> {
    conn.prepare_cached(
        "SELECT id, horizon, period, intention_words, items_json, reading_ids, frozen_hash,
                status, created_at, revisited_at
         FROM outlooks WHERE id = ?1",
    )?
    .query_row([id], outlook_from_row)
    .optional()
}

pub fn list_outlooks(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<OutlookView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, horizon, period, intention_words, items_json, reading_ids, frozen_hash,
                status, created_at, revisited_at
         FROM outlooks ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], outlook_from_row)?;
    rows.collect()
}

/// Creates or updates an owner personal review (DESIGN §觉4).
pub fn submit_personal_review_in_tx(
    tx: &WriteTx<'_>,
    id: Option<&str>,
    kind: PersonalReviewKindView,
    period: &str,
    draft_facts: Option<&str>,
    owner_reflection: Option<&str>,
    status: Option<PersonalReviewStatusView>,
) -> Result<PersonalReviewView, String> {
    let period = period.trim();
    if period.is_empty() {
        return Err("复盘周期不能为空".into());
    }
    let now = tx.now();
    if let Some(existing_id) = id.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(prev) = get_personal_review(tx, existing_id).map_err(|e| e.to_string())? else {
            return Err(format!("找不到复盘记录 `{existing_id}`"));
        };
        let next_facts = draft_facts
            .map(|s| s.trim().to_owned())
            .unwrap_or(prev.draft_facts);
        let next_refl = owner_reflection
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or(prev.owner_reflection);
        let next_status = status.unwrap_or_else(|| {
            if next_refl.is_some() {
                PersonalReviewStatusView::Done
            } else {
                PersonalReviewStatusView::InDialogue
            }
        });
        let delivery = if next_refl.is_some() {
            Some("replied")
        } else {
            prev.delivery.as_deref()
        };
        let ended_at = matches!(
            next_status,
            PersonalReviewStatusView::Done | PersonalReviewStatusView::NotDiscussed
        )
        .then_some(now);
        tx.prepare_cached(
            "UPDATE personal_reviews
             SET draft_facts = ?2, owner_reflection = ?3, status = ?4, delivery = ?5, ended_at = ?6
             WHERE id = ?1",
        )
        .map_err(|e| e.to_string())?
        .execute(params![
            existing_id,
            next_facts,
            next_refl,
            review_status_str(next_status),
            delivery,
            ended_at,
        ])
        .map_err(|e| e.to_string())?;
        return get_personal_review(tx, existing_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("找不到复盘记录 `{existing_id}`"));
    }

    let new_id = ids::new_id("pr");
    let refl = owner_reflection
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let st = status.unwrap_or_else(|| {
        if refl.is_some() {
            PersonalReviewStatusView::Done
        } else {
            PersonalReviewStatusView::Drafted
        }
    });
    let delivery = if refl.is_some() {
        Some("replied")
    } else {
        Some("sent")
    };
    let deadline_at = matches!(
        st,
        PersonalReviewStatusView::Drafted | PersonalReviewStatusView::InDialogue
    )
    .then_some(now + 24 * 3600 * 1000);
    let ended_at = matches!(
        st,
        PersonalReviewStatusView::Done | PersonalReviewStatusView::NotDiscussed
    )
    .then_some(now);
    tx.prepare_cached(
        "INSERT INTO personal_reviews
           (id, kind, period, draft_facts, owner_reflection, status, delivery, deadline_at,
            started_at, ended_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        new_id,
        review_kind_str(kind),
        period,
        draft_facts.unwrap_or("").trim(),
        refl,
        review_status_str(st),
        delivery,
        deadline_at,
        now,
        ended_at,
    ])
    .map_err(|e| e.to_string())?;
    get_personal_review(tx, &new_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "写入复盘失败".into())
}

/// Code-driven closure for overdue unanswered personal reviews (DESIGN §觉4 / §寸6):
/// - Never lets the AI ghostwrite an owner's reflection.
/// - In `Rest` mode, overdue `daily` drafts are quietly closed without marking `not_discussed`.
/// - Otherwise overdue `drafted` / `in_dialogue` reviews become `status = 'not_discussed'`.
pub fn sweep_overdue_reviews_in_tx(tx: &WriteTx<'_>) -> Result<usize, StoreError> {
    let now = tx.now();
    let is_rest = crate::soul::get_water_level(tx).is_rest();
    let mut swept = 0usize;
    if is_rest {
        // DESIGN §寸6: during 省心 mode, daily reviews stay quiet and are NOT marked `未聊`.
        let quiet = tx
            .prepare_cached(
                "DELETE FROM personal_reviews
                 WHERE kind = 'daily'
                   AND status IN ('drafted', 'in_dialogue')
                   AND owner_reflection IS NULL
                   AND deadline_at IS NOT NULL AND deadline_at <= ?1",
            )?
            .execute([now])?;
        swept += quiet;
    }
    let marked = tx
        .prepare_cached(
            "UPDATE personal_reviews
             SET status = 'not_discussed', delivery = 'not_sent', ended_at = ?1
             WHERE status IN ('drafted', 'in_dialogue')
               AND owner_reflection IS NULL
               AND deadline_at IS NOT NULL AND deadline_at <= ?1",
        )?
        .execute([now])?;
    swept += marked;
    Ok(swept)
}

fn personal_review_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PersonalReviewView> {
    Ok(PersonalReviewView {
        id: r.get(0)?,
        kind: parse_review_kind(&r.get::<_, String>(1)?),
        period: r.get(2)?,
        matter_id: r.get(3)?,
        outlook_id: r.get(4)?,
        draft_facts: r.get(5)?,
        owner_reflection: r.get(6)?,
        status: parse_review_status(&r.get::<_, String>(7)?),
        delivery: r.get(8)?,
        deadline_at: r.get(9)?,
        started_at: r.get(10)?,
        ended_at: r.get(11)?,
    })
}

pub fn get_personal_review(
    conn: &Connection,
    id: &str,
) -> rusqlite::Result<Option<PersonalReviewView>> {
    conn.prepare_cached(
        "SELECT id, kind, period, matter_id, outlook_id, draft_facts, owner_reflection,
                status, delivery, deadline_at, started_at, ended_at
         FROM personal_reviews WHERE id = ?1",
    )?
    .query_row([id], personal_review_from_row)
    .optional()
}

pub fn list_personal_reviews(
    conn: &Connection,
    limit: usize,
) -> rusqlite::Result<Vec<PersonalReviewView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, kind, period, matter_id, outlook_id, draft_facts, owner_reflection,
                status, delivery, deadline_at, started_at, ended_at
         FROM personal_reviews ORDER BY started_at DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], personal_review_from_row)?;
    rows.collect()
}

// ---------------------------------------------------------------- Self Items & Noticings (§改1 / §寸3 / §寸4)

/// Saves or updates an owner `self_items` entry (habit or rhythm, drain 耗 / nourish 养).
#[allow(clippy::too_many_arguments)]
pub fn save_self_item_in_tx(
    tx: &WriteTx<'_>,
    id: Option<&str>,
    kind: SelfItemKindView,
    polarity: SelfItemPolarityView,
    title: &str,
    detail: &str,
    status: Option<SelfItemStatusView>,
    owner_words: Option<&str>,
) -> Result<SelfItemView, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("习气或节律描述不能为空（请描述具体行为与时间）".into());
    }
    let now = tx.now();
    if let Some(existing_id) = id.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(prev) = get_self_item(tx, existing_id).map_err(|e| e.to_string())? else {
            return Err(format!("找不到自我觉察条目 `{existing_id}`"));
        };
        let next_status = status.unwrap_or(prev.status);
        let next_words = owner_words
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or(prev.owner_words);
        tx.prepare_cached(
            "UPDATE self_items
             SET kind = ?2, polarity = ?3, title = ?4, detail = ?5, status = ?6,
                 owner_words = ?7, last_evidence_at = ?8, updated_at = ?8
             WHERE id = ?1",
        )
        .map_err(|e| e.to_string())?
        .execute(params![
            existing_id,
            self_kind_str(kind),
            polarity_str(polarity),
            title,
            detail.trim(),
            self_status_str(next_status),
            next_words,
            now,
        ])
        .map_err(|e| e.to_string())?;
        return get_self_item(tx, existing_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("找不到自我觉察条目 `{existing_id}`"));
    }

    let new_id = ids::new_id("si");
    // Owner-created items are confirmed directly; candidate is reserved for agent-inferred items.
    let initial_status = status.unwrap_or(SelfItemStatusView::Confirmed);
    let runs_json = serde_json::to_string(&vec!["owner:direct"]).map_err(|e| e.to_string())?;
    tx.prepare_cached(
        "INSERT INTO self_items
           (id, kind, polarity, title, detail, status, evidence_runs_json, owner_words,
            last_evidence_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        new_id,
        self_kind_str(kind),
        polarity_str(polarity),
        title,
        detail.trim(),
        self_status_str(initial_status),
        runs_json,
        owner_words.map(str::trim).filter(|s| !s.is_empty()),
        now,
    ])
    .map_err(|e| e.to_string())?;

    get_self_item(tx, &new_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "保存习气/节律失败".into())
}

/// Records an agent-inferred candidate only when backed by at least 2 distinct `run_id`s (§改1).
pub fn propose_inferred_self_item_in_tx(
    tx: &WriteTx<'_>,
    kind: SelfItemKindView,
    polarity: SelfItemPolarityView,
    title: &str,
    detail: &str,
    run_ids: &[String],
) -> Result<Option<SelfItemView>, String> {
    let mut distinct: Vec<String> = Vec::new();
    for r in run_ids {
        let t = r.trim();
        if !t.is_empty() && !distinct.iter().any(|x| x == t) {
            distinct.push(t.to_owned());
        }
    }
    if distinct.len() < 2 {
        return Ok(None);
    }
    let title = title.trim();
    if title.is_empty() {
        return Err("候选条目描述不能为空".into());
    }
    let id = ids::new_id("si");
    let now = tx.now();
    let runs_json = serde_json::to_string(&distinct).map_err(|e| e.to_string())?;
    tx.prepare_cached(
        "INSERT INTO self_items
           (id, kind, polarity, title, detail, status, evidence_runs_json,
            last_evidence_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'candidate', ?6, ?7, ?7, ?7)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        id,
        self_kind_str(kind),
        polarity_str(polarity),
        title,
        detail.trim(),
        runs_json,
        now,
    ])
    .map_err(|e| e.to_string())?;
    get_self_item(tx, &id).map_err(|e| e.to_string())
}

/// Records a "谁先看见" (`noticings`) event (DESIGN §寸3).
/// Automatically transitions a `confirmed` habit to `see_off` (送一程) once its latest 3
/// noticings are all owner-first (`first_by = 'owner'`).
pub fn record_noticing_in_tx(
    tx: &WriteTx<'_>,
    self_item_id: &str,
    first_by_owner: bool,
    prompted: bool,
    owner_words: Option<&str>,
    ref_note: Option<&str>,
) -> Result<(NoticingView, SelfItemStatusView), String> {
    let Some(item) = get_self_item(tx, self_item_id).map_err(|e| e.to_string())? else {
        return Err(format!("找不到对应的习气或节律 `{self_item_id}`"));
    };
    let id = ids::new_id("nt");
    let now = tx.now();
    let first_by = if first_by_owner { "owner" } else { "agent" };
    tx.prepare_cached(
        "INSERT INTO noticings
           (id, ts, self_item_id, kind, first_by, prompted, owner_words, ref_note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        id,
        now,
        self_item_id,
        self_kind_str(item.kind),
        first_by,
        i64::from(prompted),
        owner_words.map(str::trim).filter(|s| !s.is_empty()),
        ref_note.map(str::trim).filter(|s| !s.is_empty()),
    ])
    .map_err(|e| e.to_string())?;

    // Only real new evidence resets `last_evidence_at` (owner-seen or substantive words).
    if first_by_owner || owner_words.is_some_and(|w| !w.trim().is_empty()) {
        tx.prepare_cached(
            "UPDATE self_items SET last_evidence_at = ?2, updated_at = ?2 WHERE id = ?1",
        )
        .map_err(|e| e.to_string())?
        .execute(params![self_item_id, now])
        .map_err(|e| e.to_string())?;
    }

    let mut next_status = item.status;
    if item.kind == SelfItemKindView::Habit && item.status == SelfItemStatusView::Confirmed {
        let mut stmt = tx
            .prepare_cached(
                "SELECT first_by FROM noticings
                 WHERE self_item_id = ?1 ORDER BY ts DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let recent: Vec<String> = stmt
            .query_map(params![self_item_id, SEE_OFF_OWNER_STREAK as i64], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| e.to_string())?;
        if recent.len() == SEE_OFF_OWNER_STREAK && recent.iter().all(|b| b == "owner") {
            tx.prepare_cached(
                "UPDATE self_items SET status = 'see_off', updated_at = ?2 WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?
            .execute(params![self_item_id, now])
            .map_err(|e| e.to_string())?;
            next_status = SelfItemStatusView::SeeOff;
        }
    }

    let view = NoticingView {
        id,
        ts: now,
        self_item_id: self_item_id.to_owned(),
        kind: item.kind,
        first_by: first_by.to_owned(),
        prompted,
        review_id: None,
        owner_words: owner_words
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        ref_note: ref_note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    Ok((view, next_status))
}

/// Fades `confirmed` items untouched for `fade_days` (default 180d, DESIGN §寸4).
pub fn fade_stale_self_items_in_tx(
    tx: &WriteTx<'_>,
    fade_days: Option<i64>,
) -> Result<usize, StoreError> {
    let days = fade_days.unwrap_or(DEFAULT_FADE_DAYS).max(1);
    let now = tx.now();
    let cutoff = now.saturating_sub(days * 24 * 3600 * 1000);
    let n = tx
        .prepare_cached(
            "UPDATE self_items SET status = 'faded', updated_at = ?1
             WHERE status = 'confirmed' AND last_evidence_at < ?2",
        )?
        .execute(params![now, cutoff])?;
    Ok(n)
}

/// Picks up to `limit` (1–2) confirmed `nourish` (养) items to flip when entering Rest (§寸6).
pub fn pick_rest_nourish_items(
    conn: &Connection,
    limit: usize,
) -> rusqlite::Result<Vec<SelfItemView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM self_items
         WHERE status = 'confirmed' AND polarity = 'nourish'
         ORDER BY updated_at DESC LIMIT ?1",
    )?;
    let ids: Vec<String> = stmt
        .query_map([limit as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(item) = get_self_item(conn, &id)? {
            out.push(item);
        }
    }
    Ok(out)
}

pub fn get_self_item(conn: &Connection, id: &str) -> rusqlite::Result<Option<SelfItemView>> {
    let row = conn
        .prepare_cached(
            "SELECT id, kind, polarity, title, detail, status, evidence_runs_json, owner_words,
                    last_evidence_at, updated_at
             FROM self_items WHERE id = ?1",
        )?
        .query_row([id], |r| {
            let runs_raw: String = r.get(6)?;
            let runs: Vec<String> = serde_json::from_str(&runs_raw).unwrap_or_default();
            Ok(SelfItemView {
                id: r.get(0)?,
                kind: parse_self_kind(&r.get::<_, String>(1)?),
                polarity: parse_polarity(&r.get::<_, String>(2)?),
                title: r.get(3)?,
                detail: r.get(4)?,
                status: parse_self_status(&r.get::<_, String>(5)?),
                evidence_count: runs.len() as u32,
                owner_words: r.get(7)?,
                owner_first_count: 0,
                agent_first_count: 0,
                last_evidence_at: r.get(8)?,
                updated_at: r.get(9)?,
            })
        })
        .optional()?;
    let Some(mut item) = row else {
        return Ok(None);
    };
    let (owner_first, agent_first): (i64, i64) = conn
        .prepare_cached(
            "SELECT
               COALESCE(SUM(CASE WHEN first_by = 'owner' THEN 1 ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN first_by = 'agent' THEN 1 ELSE 0 END), 0)
             FROM noticings WHERE self_item_id = ?1",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap_or((0, 0));
    item.owner_first_count = owner_first.max(0) as u32;
    item.agent_first_count = agent_first.max(0) as u32;
    Ok(Some(item))
}

pub fn list_self_items(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<SelfItemView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM self_items ORDER BY updated_at DESC LIMIT ?1",
    )?;
    let ids: Vec<String> = stmt
        .query_map([limit as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(item) = get_self_item(conn, &id)? {
            out.push(item);
        }
    }
    Ok(out)
}

pub fn monthly_noticing_mirror(conn: &Connection, now_ms: i64) -> (u32, u32) {
    let since = now_ms.saturating_sub(30 * 24 * 3600 * 1000);
    conn.prepare_cached(
        "SELECT
           COALESCE(SUM(CASE WHEN first_by = 'owner' THEN 1 ELSE 0 END), 0),
           COUNT(*)
         FROM noticings WHERE ts >= ?1",
    )
    .ok()
    .and_then(|mut st| {
        st.query_row([since], |r| {
            Ok((
                r.get::<_, i64>(0)?.max(0) as u32,
                r.get::<_, i64>(1)?.max(0) as u32,
            ))
        })
        .ok()
    })
    .unwrap_or((0, 0))
}

// ---------------------------------------------------------------- 随手记 & Body Entries (§读5.2-5.3)

pub fn add_life_note_in_tx(
    tx: &WriteTx<'_>,
    text: &str,
    domain: LearningDomainView,
    surface: Option<&str>,
    matter_id: Option<&str>,
) -> Result<LifeNoteView, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("随手记内容不能为空".into());
    }
    let id = ids::new_id("lnote");
    let now = tx.now();
    let surf = surface
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop");
    let domain_s = match domain {
        LearningDomainView::Work => "work",
        LearningDomainView::Personal => "personal",
    };
    tx.prepare_cached(
        "INSERT INTO life_notes(id, ts, surface, text, domain, matter_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![id, now, surf, trimmed, domain_s, matter_id])
    .map_err(|e| e.to_string())?;
    Ok(LifeNoteView {
        id,
        ts: now,
        surface: surf.to_owned(),
        text: trimmed.to_owned(),
        domain,
        matter_id: matter_id.map(str::to_owned),
    })
}

pub fn list_life_notes(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<LifeNoteView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, surface, text, domain, matter_id
         FROM life_notes ORDER BY ts DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], |r| {
        let dom = if r.get::<_, String>(4)? == "work" {
            LearningDomainView::Work
        } else {
            LearningDomainView::Personal
        };
        Ok(LifeNoteView {
            id: r.get(0)?,
            ts: r.get(1)?,
            surface: r.get(2)?,
            text: r.get(3)?,
            domain: dom,
            matter_id: r.get(5)?,
        })
    })?;
    rows.collect()
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct BodyMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sleep_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    energy_level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    steps: Option<u32>,
}

#[allow(clippy::too_many_arguments)]
pub fn add_body_entry_in_tx(
    tx: &WriteTx<'_>,
    date: Option<&str>,
    kind: BodyEntryKindView,
    summary: &str,
    sleep_minutes: Option<u32>,
    energy_level: Option<u8>,
    steps: Option<u32>,
    note: Option<&str>,
    tz: &TimeZone,
) -> Result<BodyEntryView, String> {
    let summary = summary.trim();
    if summary.is_empty() {
        return Err("身体记录摘要不能为空".into());
    }
    if let Some(level) = energy_level
        && !(1..=5).contains(&level)
    {
        return Err("精力体感需在 1–5 之间".into());
    }
    let now = tx.now();
    let date_str = date
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| local_date_str(now, tz));
    let metrics = BodyMetrics {
        sleep_minutes,
        energy_level,
        steps,
    };
    let metrics_json = if sleep_minutes.is_some() || energy_level.is_some() || steps.is_some() {
        Some(serde_json::to_string(&metrics).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let id = ids::new_id("body");
    let note_clean = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    tx.prepare_cached(
        "INSERT INTO body_entries
           (id, ts, date, kind, summary, metrics_json, source, confirmed, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'owner_chat', 1, ?7)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
        id,
        now,
        date_str,
        body_kind_str(kind),
        summary,
        metrics_json,
        note_clean,
    ])
    .map_err(|e| e.to_string())?;

    Ok(BodyEntryView {
        id,
        ts: now,
        date: date_str,
        kind,
        summary: summary.to_owned(),
        sleep_minutes,
        energy_level,
        steps,
        source: "owner_chat".to_owned(),
        confirmed: true,
        note: note_clean,
    })
}

pub fn list_body_entries(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<BodyEntryView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, date, kind, summary, metrics_json, source, confirmed, note
         FROM body_entries ORDER BY date DESC, ts DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], |r| {
        let m_raw: Option<String> = r.get(5)?;
        let m = m_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<BodyMetrics>(s).ok())
            .unwrap_or_default();
        Ok(BodyEntryView {
            id: r.get(0)?,
            ts: r.get(1)?,
            date: r.get(2)?,
            kind: parse_body_kind(&r.get::<_, String>(3)?),
            summary: r.get(4)?,
            sleep_minutes: m.sleep_minutes,
            energy_level: m.energy_level,
            steps: m.steps,
            source: r.get(6)?,
            confirmed: r.get::<_, i64>(7)? != 0,
            note: r.get(8)?,
        })
    })?;
    rows.collect()
}

/// Checks whether the latest 3 distinct days of `body_entries` show consecutive decline or low
/// energy/sleep, returning a single gentle Rest-mode prompt (DESIGN §寸6).
pub fn consecutive_body_decline_hint(entries: &[BodyEntryView]) -> Option<String> {
    let mut by_day: Vec<&BodyEntryView> = Vec::new();
    for e in entries {
        if by_day.iter().any(|x| x.date == e.date) {
            continue;
        }
        if e.energy_level.is_some() || e.sleep_minutes.is_some() {
            by_day.push(e);
        }
        if by_day.len() == 3 {
            break;
        }
    }
    if by_day.len() < 3 {
        return None;
    }
    // `by_day[0]` is newest, `by_day[2]` is oldest.
    let energy_declining = match (
        by_day[2].energy_level,
        by_day[1].energy_level,
        by_day[0].energy_level,
    ) {
        (Some(d2), Some(d1), Some(d0)) => (d0 < d1 && d1 < d2) || (d0 <= 2 && d1 <= 2 && d2 <= 2),
        _ => false,
    };
    let sleep_low = by_day
        .iter()
        .all(|e| e.sleep_minutes.is_some_and(|m| m < 360));
    if energy_declining || sleep_low {
        Some("最近连续 3 天精力或睡眠偏低，这几天要不要先切到「省心」模式？不回复就保持原样。".to_owned())
    } else {
        None
    }
}

// ---------------------------------------------------------------- Timeline & Weekly Checkup

pub fn personal_timeline(
    readings: &[ReadingView],
    crosschecks: &[CrosscheckView],
    outlooks: &[OutlookView],
    reviews: &[PersonalReviewView],
    life_notes: &[LifeNoteView],
    body_entries: &[BodyEntryView],
    limit: usize,
) -> Vec<PersonalTimelineItemView> {
    let mut out: Vec<PersonalTimelineItemView> = Vec::new();
    for n in life_notes {
        out.push(PersonalTimelineItemView {
            ts: n.ts,
            kind: "随手记".to_owned(),
            title: n.text.clone(),
            detail: Some(n.surface.clone()),
            ref_id: n.id.clone(),
        });
    }
    for b in body_entries {
        out.push(PersonalTimelineItemView {
            ts: b.ts,
            kind: "身体".to_owned(),
            title: format!("{} · {}", b.date, b.summary),
            detail: b.note.clone(),
            ref_id: b.id.clone(),
        });
    }
    for r in readings {
        out.push(PersonalTimelineItemView {
            ts: r.ts,
            kind: "单门解读".to_owned(),
            title: r.question.clone(),
            detail: Some(r.claim.clone()),
            ref_id: r.id.clone(),
        });
    }
    for x in crosschecks {
        out.push(PersonalTimelineItemView {
            ts: x.ts,
            kind: "多视角互参".to_owned(),
            title: x.question.clone(),
            detail: (!x.divergences.is_empty()).then(|| format!("分歧：{}", x.divergences)),
            ref_id: x.id.clone(),
        });
    }
    for o in outlooks {
        out.push(PersonalTimelineItemView {
            ts: o.created_at,
            kind: "前瞻".to_owned(),
            title: format!("{} · {}", o.period, o.intention_words),
            detail: o.items.first().map(|i| i.text.clone()),
            ref_id: o.id.clone(),
        });
    }
    for p in reviews {
        out.push(PersonalTimelineItemView {
            ts: p.started_at,
            kind: "复盘".to_owned(),
            title: format!("{} 复盘", p.period),
            detail: p.owner_reflection.clone().or_else(|| {
                (p.status == PersonalReviewStatusView::NotDiscussed).then(|| "未聊".to_owned())
            }),
            ref_id: p.id.clone(),
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.ts));
    out.truncate(limit);
    out
}

/// Pure 7-day operational health checkup card (metrics only, no auto-proposals, DESIGN §进2.4).
pub fn weekly_work_checkup(
    conn: &Connection,
    now_ms: i64,
    tz: &TimeZone,
) -> WeeklyWorkCheckupView {
    let week_ago = now_ms.saturating_sub(7 * 24 * 3600 * 1000);
    let q_u32 = |sql: &str, arg: Option<i64>| -> u32 {
        match arg {
            Some(v) => conn
                .prepare_cached(sql)
                .ok()
                .and_then(|mut s| s.query_row([v], |r| r.get::<_, i64>(0)).ok())
                .unwrap_or(0)
                .max(0) as u32,
            None => conn
                .prepare_cached(sql)
                .ok()
                .and_then(|mut s| s.query_row([], |r| r.get::<_, i64>(0)).ok())
                .unwrap_or(0)
                .max(0) as u32,
        }
    };
    let tasks_done = q_u32(
        "SELECT COUNT(*) FROM tasks WHERE status = 'done' AND updated_at >= ?1",
        Some(week_ago),
    );
    let outbox_approved = q_u32(
        "SELECT COUNT(*) FROM outbox WHERE status IN ('approved', 'sent') AND updated_at >= ?1",
        Some(week_ago),
    );
    let outbox_edited = q_u32(
        "SELECT COUNT(DISTINCT outbox_id) FROM outbox_revisions
         WHERE by_kind = 'owner' AND ts >= ?1",
        Some(week_ago),
    );
    let outbox_rejected = q_u32(
        "SELECT COUNT(*) FROM outbox WHERE status = 'rejected' AND updated_at >= ?1",
        Some(week_ago),
    );
    let open_risks = q_u32(
        "SELECT COUNT(*) FROM events WHERE state = 'open' AND kind IN ('risk', 'deadline')",
        None,
    );
    let waiting_pending = q_u32(
        "SELECT COUNT(*) FROM approvals WHERE status = 'pending'",
        None,
    );
    let proactive_sent_today = crate::soul::proactive_sent_today(conn, now_ms, tz);
    let daily_cap = PushConfig::default().daily_cap;
    let end_date = local_date_str(now_ms, tz);
    let start_date = local_date_str(week_ago, tz);
    let period_label = format!("{start_date} – {end_date}");
    let summary_line = format!(
        "近 7 天完成任务 {tasks_done} 项；外发批准 {outbox_approved}（本人改稿 {outbox_edited}、拒绝 {outbox_rejected}）；未结风险 {open_risks} 项；待处理 {waiting_pending} 项。"
    );
    WeeklyWorkCheckupView {
        period_label,
        generated_at: now_ms,
        tasks_done,
        outbox_approved,
        outbox_edited,
        outbox_rejected,
        open_risks,
        waiting_pending,
        proactive_sent_today,
        daily_cap,
        summary_line,
    }
}

/// Builds the full owner-only `LifeWorkbenchView` bundle for `Query::LifeWorkbench`.
pub fn life_workbench_view(
    conn: &Connection,
    now_ms: i64,
    tz: &TimeZone,
    limit: usize,
) -> rusqlite::Result<LifeWorkbenchView> {
    let cap = limit.clamp(5, 100);
    let readings = list_readings(conn, cap)?;
    let crosschecks = list_crosschecks(conn, cap)?;
    let outlooks = list_outlooks(conn, cap)?;
    let personal_reviews = list_personal_reviews(conn, cap)?;
    let self_items = list_self_items(conn, cap)?;
    let (noticings_month_owner_first, noticings_month_total) =
        monthly_noticing_mirror(conn, now_ms);
    let life_notes = list_life_notes(conn, cap)?;
    let body_entries = list_body_entries(conn, cap)?;
    let body_decline_hint = consecutive_body_decline_hint(&body_entries);
    let rest_nourish_cards = pick_rest_nourish_items(conn, 2)?;
    let timeline = personal_timeline(
        &readings,
        &crosschecks,
        &outlooks,
        &personal_reviews,
        &life_notes,
        &body_entries,
        cap,
    );
    let weekly_checkup = weekly_work_checkup(conn, now_ms, tz);
    Ok(LifeWorkbenchView {
        readings,
        crosschecks,
        outlooks,
        personal_reviews,
        self_items,
        noticings_month_owner_first,
        noticings_month_total,
        life_notes,
        body_entries,
        body_decline_hint,
        rest_nourish_cards,
        timeline,
        weekly_checkup,
    })
}
