//! Wave 3 Five-Rings Rear-Three-Rings (参 / 觉 / 改) & Life Depth coordinator
//! (`docs/design/03-cross.md`, `04-aware.md`, `05-change.md`, `06-measure.md`, `09-base.md`).
//!
//! Privacy boundary (DESIGN §读5.1 / §读5.2):
//! - Every table managed here (`readings`, `crosschecks`, `outlooks`, `life_revisits`,
//!   `personal_reviews`, `self_items`, `noticings`, `life_notes`, `body_entries`) is strictly
//!   owner-only.
//! - Nothing here is ever indexed into `ut-kb`, pushed into `events`, persisted to client
//!   `cache.json`, duplicated in `client_ops.result_json`, or exposed to work/group lanes,
//!   other people, or non-owner runs.

pub mod liuyao;

use std::path::Path;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ut_protocol::api::views::{
    BodyEntryKindView, BodyEntryView, CrosscheckSourcesView, CrosscheckView, LearningDomainView,
    LifeNoteView, LifeWorkbenchView, LiuyaoCastView, NoticingView, OutlookHorizonView,
    OutlookItemView, OutlookView, PersonalReviewKindView, PersonalReviewStatusView,
    PersonalReviewView, PersonalTimelineItemView, ReadingView, RevisitEntryView,
    RevisitFeelingView, SelfItemKindView, SelfItemPolarityView, SelfItemStatusView, SelfItemView,
    WeeklyWorkCheckupView,
};

use crate::push::PushConfig;
use crate::store::{StoreError, WriteTx, ids};

pub const DEFAULT_FADE_DAYS: i64 = 180;
pub const DEFAULT_SEE_OFF_AFTER: usize = 3;
pub const DEFAULT_RESTORE_AFTER: usize = 2;
pub const DEFAULT_EASE_FLIP: usize = 2;
pub const DEFAULT_INFER_MIN_CONVS: usize = 2;

pub const KV_BODY_REST_HINT_EPISODE: &str = "life.body_rest_hint_episode";
pub const KV_BODY_REST_HINT_PENDING: &str = "life.body_rest_hint_pending";
pub const KV_REST_NOURISH_PENDING: &str = "life.rest_nourish_pending";

/// Owner-configured thresholds from `self.yaml` `measure` (DESIGN §寸8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasureThresholds {
    pub fade_days: i64,
    pub see_off_after: usize,
    pub restore_after: usize,
    pub ease_flip: usize,
    pub infer_min_convs: usize,
}

impl Default for MeasureThresholds {
    fn default() -> Self {
        Self {
            fade_days: DEFAULT_FADE_DAYS,
            see_off_after: DEFAULT_SEE_OFF_AFTER,
            restore_after: DEFAULT_RESTORE_AFTER,
            ease_flip: DEFAULT_EASE_FLIP,
            infer_min_convs: DEFAULT_INFER_MIN_CONVS,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct SelfYamlMeasureFile {
    #[serde(default)]
    measure: Option<SelfYamlMeasure>,
    #[serde(default)]
    fade_days: Option<i64>,
    #[serde(default)]
    see_off_after: Option<usize>,
    #[serde(default)]
    restore_after: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct SelfYamlMeasure {
    #[serde(default)]
    fade_days: Option<i64>,
    #[serde(default)]
    see_off_after: Option<usize>,
    #[serde(default)]
    restore_after: Option<usize>,
    #[serde(default)]
    ease_flip: Option<usize>,
    #[serde(default)]
    infer_min_convs: Option<usize>,
}

/// Loads `measure` thresholds from `self.yaml` (honoring legacy top-level keys per §寸8).
pub fn load_measure_thresholds(agent_home: Option<&Path>) -> MeasureThresholds {
    let mut t = MeasureThresholds::default();
    let Some(home) = agent_home else {
        return t;
    };
    let path = home.join("self.yaml");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return t;
    };
    let Ok(parsed) = serde_yaml_ng::from_str::<SelfYamlMeasureFile>(&raw) else {
        return t;
    };
    if let Some(v) = parsed.fade_days.filter(|&n| n >= 1) {
        t.fade_days = v;
    }
    if let Some(v) = parsed.see_off_after.filter(|&n| n >= 1) {
        t.see_off_after = v;
    }
    if let Some(v) = parsed.restore_after.filter(|&n| n >= 1) {
        t.restore_after = v;
    }
    if let Some(m) = parsed.measure {
        if let Some(v) = m.fade_days.filter(|&n| n >= 1) {
            t.fade_days = v;
        }
        if let Some(v) = m.see_off_after.filter(|&n| n >= 1) {
            t.see_off_after = v;
        }
        if let Some(v) = m.restore_after.filter(|&n| n >= 1) {
            t.restore_after = v;
        }
        if let Some(v) = m.ease_flip.filter(|&n| n >= 1) {
            t.ease_flip = v;
        }
        if let Some(v) = m.infer_min_convs.filter(|&n| n >= 1) {
            t.infer_min_convs = v;
        }
    }
    t
}

/// Length-prefixed SHA-256 framing so field boundaries can never collide.
fn sha256_hex(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    hex::encode(h.finalize())
}

fn db_err(op: &'static str, err: impl std::fmt::Display) -> String {
    tracing::warn!(op, error = %err, "life ledger db operation failed");
    "本地账本读写失败，请稍后重试".to_owned()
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

fn parse_iso_date(raw: &str) -> Result<Date, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 10 {
        return Err("日期格式须为 YYYY-MM-DD（例如 2026-12-15）".into());
    }
    trimmed
        .parse::<Date>()
        .map_err(|_| "日期格式须为有效的 YYYY-MM-DD（例如 2026-12-15）".into())
}

fn kv_get_string(conn: &Connection, key: &str) -> Option<String> {
    conn.prepare_cached("SELECT value_json FROM kv WHERE key = ?1")
        .ok()
        .and_then(|mut st| st.query_row([key], |r| r.get::<_, String>(0)).ok())
        .and_then(|raw| serde_json::from_str::<String>(&raw).ok())
}

fn kv_set_string(tx: &WriteTx<'_>, key: &str, value: &str) -> rusqlite::Result<()> {
    let json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
    tx.prepare_cached(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
    )?
    .execute(params![key, json, tx.now()])?;
    Ok(())
}

fn kv_delete(tx: &WriteTx<'_>, key: &str) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM kv WHERE key = ?1")?
        .execute([key])?;
    Ok(())
}

/// Clears the pending one-shot body decline hint after it has been surfaced once (DESIGN §寸6).
pub fn consume_body_decline_hint_in_tx(tx: &WriteTx<'_>) -> Result<(), StoreError> {
    kv_delete(tx, KV_BODY_REST_HINT_PENDING)?;
    Ok(())
}

/// Stores up to `ease_flip` confirmed `nourish` titles when transitioning `Normal -> Rest` so they
/// flip exactly once ("只翻这一次", DESIGN §寸6).
pub fn stage_rest_nourish_flip_in_tx(
    tx: &WriteTx<'_>,
    ease_flip: usize,
) -> Result<Vec<String>, StoreError> {
    let titles: Vec<String> = pick_rest_nourish_items(tx, ease_flip.max(1))?
        .into_iter()
        .map(|i| i.title)
        .collect();
    if titles.is_empty() {
        kv_delete(tx, KV_REST_NOURISH_PENDING)?;
    } else {
        let val = serde_json::to_string(&titles)?;
        tx.prepare_cached(
            "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        )?
        .execute(params![KV_REST_NOURISH_PENDING, val, tx.now()])?;
    }
    // Switching to Rest also clears any pending "要不要切省心" body decline hint.
    kv_delete(tx, KV_BODY_REST_HINT_PENDING)?;
    Ok(titles)
}

/// Clears any staged Rest-entry nourish flip (called on `Rest -> Normal` or after surfacing once).
pub fn consume_rest_nourish_flip_in_tx(tx: &WriteTx<'_>) -> Result<(), StoreError> {
    kv_delete(tx, KV_REST_NOURISH_PENDING)?;
    Ok(())
}

/// Reads the staged one-shot Rest-entry nourish titles (without mutating the read connection).
pub fn peek_rest_nourish_flip(conn: &Connection) -> Vec<String> {
    conn.prepare_cached("SELECT value_json FROM kv WHERE key = ?1")
        .ok()
        .and_then(|mut st| {
            st.query_row([KV_REST_NOURISH_PENDING], |r| r.get::<_, String>(0))
                .ok()
        })
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

// ---------------------------------------------------------------- Append-Only Revisits

fn insert_revisit_in_tx(
    tx: &WriteTx<'_>,
    target_kind: &str,
    target_id: &str,
    item_index: i64,
    feeling: RevisitFeelingView,
    owner_words: &str,
    revisited_at: i64,
) -> Result<RevisitEntryView, String> {
    let id = ids::new_id("rv");
    tx.prepare_cached(
        "INSERT INTO life_revisits
           (id, target_kind, target_id, item_index, feeling, owner_words, revisited_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .map_err(|e| db_err("life_revisits.prepare", e))?
    .execute(params![
        id,
        target_kind,
        target_id,
        item_index,
        feeling_str(feeling),
        owner_words,
        revisited_at,
    ])
    .map_err(|e| db_err("life_revisits.insert", e))?;
    Ok(RevisitEntryView {
        id,
        feeling,
        owner_words: owner_words.to_owned(),
        revisited_at,
    })
}

fn list_revisits(
    conn: &Connection,
    target_kind: &str,
    target_id: &str,
    item_index: i64,
) -> rusqlite::Result<Vec<RevisitEntryView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, feeling, owner_words, revisited_at
         FROM life_revisits
         WHERE target_kind = ?1 AND target_id = ?2 AND item_index = ?3
         ORDER BY revisited_at ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![target_kind, target_id, item_index], |r| {
        let feeling = parse_feeling(r.get(1)?).unwrap_or(RevisitFeelingView::Neutral);
        Ok(RevisitEntryView {
            id: r.get(0)?,
            feeling,
            owner_words: r.get(2)?,
            revisited_at: r.get(3)?,
        })
    })?;
    rows.collect()
}

fn list_outlook_revisits(
    conn: &Connection,
    outlook_id: &str,
) -> rusqlite::Result<Vec<(i64, RevisitEntryView)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT item_index, id, feeling, owner_words, revisited_at
         FROM life_revisits
         WHERE target_kind = 'outlook_item' AND target_id = ?1
         ORDER BY revisited_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([outlook_id], |r| {
        let feeling = parse_feeling(r.get(2)?).unwrap_or(RevisitFeelingView::Neutral);
        Ok((
            r.get(0)?,
            RevisitEntryView {
                id: r.get(1)?,
                feeling,
                owner_words: r.get(3)?,
                revisited_at: r.get(4)?,
            },
        ))
    })?;
    rows.collect()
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
    numbers: Option<&[u32]>,
    coins: Option<&[u8]>,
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
    .map_err(|e| db_err("readings.prepare", e))?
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
    .map_err(|e| db_err("readings.insert", e))?;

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
        revisits: Vec::new(),
    };
    Ok((view, cast))
}

/// Append-only revisit on a frozen `readings` row: verifies `frozen_hash` integrity, appends to
/// `life_revisits` (preserving all prior revisits), and updates only the latest-revisit summary
/// columns (DB trigger enforces core immutability).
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
        .map_err(|e| db_err("readings.get", e))?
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
    insert_revisit_in_tx(tx, "reading", id, -1, feeling, words, now)?;
    tx.prepare_cached(
        "UPDATE readings SET status = 'revisited', feeling = ?2, owner_words = ?3, revisited_at = ?4
         WHERE id = ?1",
    )
    .map_err(|e| db_err("readings.revisit.prepare", e))?
    .execute(params![id, feeling_str(feeling), words, now])
    .map_err(|e| db_err("readings.revisit.update", e))?;
    get_reading(tx, id)
        .map_err(|e| db_err("readings.reload", e))?
        .ok_or_else(|| format!("找不到解读记录 `{id}`"))
}

pub fn get_reading(conn: &Connection, id: &str) -> rusqlite::Result<Option<ReadingView>> {
    let mut row = conn
        .prepare_cached(
            "SELECT id, ts, lens, method, question, reading_ref, claim, look_for, frozen_hash,
                    status, feeling, owner_words, revisit_at, revisited_at
             FROM readings WHERE id = ?1",
        )?
        .query_row([id], reading_from_row)
        .optional()?;
    if let Some(ref mut r) = row {
        r.revisits = list_revisits(conn, "reading", &r.id, -1)?;
    }
    Ok(row)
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
        revisits: Vec::new(),
    })
}

pub fn list_readings(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<ReadingView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, lens, method, question, reading_ref, claim, look_for, frozen_hash,
                status, feeling, owner_words, revisit_at, revisited_at
         FROM readings ORDER BY ts DESC, id DESC LIMIT ?1",
    )?;
    let mut out: Vec<ReadingView> = stmt
        .query_map([limit as i64], reading_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    for r in &mut out {
        r.revisits = list_revisits(conn, "reading", &r.id, -1)?;
    }
    Ok(out)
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
    let sources_json =
        serde_json::to_string(sources).map_err(|e| db_err("crosscheck.sources", e))?;
    let reading_ids_json =
        serde_json::to_string(&sources.reading_ids).map_err(|e| db_err("crosscheck.rids", e))?;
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
    .map_err(|e| db_err("crosschecks.prepare", e))?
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
    .map_err(|e| db_err("crosschecks.insert", e))?;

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
        revisits: Vec::new(),
    })
}

/// Append-only revisit on a frozen `crosschecks` row: verifies `frozen_hash` directly against the
/// stored raw `sources_json` column (immune to future struct field additions) and appends to
/// `life_revisits`.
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
    type RawXcRow = (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    );
    let raw: Option<RawXcRow> = tx
        .prepare_cached(
            "SELECT kind, question, sources_json, agreements, divergences, blind_spots, suggestion,
                    frozen_hash
             FROM crosschecks WHERE id = ?1",
        )
        .map_err(|e| db_err("crosschecks.get_raw", e))?
        .query_row([id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })
        .optional()
        .map_err(|e| db_err("crosschecks.get_raw", e))?;
    let Some((kind, question, sources_json, agreements, divergences, blind_spots, suggestion, fh)) =
        raw
    else {
        return Err(format!("找不到互参记录 `{id}`"));
    };
    let expected = crosscheck_frozen_hash(
        &kind,
        &question,
        &sources_json,
        &agreements,
        &divergences,
        &blind_spots,
        &suggestion,
    );
    if fh != expected {
        return Err("该条互参的冻结摘要校验失败，已拒绝修改".into());
    }
    let now = tx.now();
    insert_revisit_in_tx(tx, "crosscheck", id, -1, feeling, words, now)?;
    tx.prepare_cached(
        "UPDATE crosschecks SET status = 'revisited', feeling = ?2, owner_words = ?3, revisited_at = ?4
         WHERE id = ?1",
    )
    .map_err(|e| db_err("crosschecks.revisit.prepare", e))?
    .execute(params![id, feeling_str(feeling), words, now])
    .map_err(|e| db_err("crosschecks.revisit.update", e))?;
    get_crosscheck(tx, id)
        .map_err(|e| db_err("crosschecks.reload", e))?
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
        revisits: Vec::new(),
    })
}

pub fn get_crosscheck(conn: &Connection, id: &str) -> rusqlite::Result<Option<CrosscheckView>> {
    let mut row = conn
        .prepare_cached(
            "SELECT id, ts, kind, question, sources_json, agreements, divergences, blind_spots,
                    suggestion, frozen_hash, status, feeling, owner_words, revisited_at
             FROM crosschecks WHERE id = ?1",
        )?
        .query_row([id], crosscheck_from_row)
        .optional()?;
    if let Some(ref mut xc) = row {
        xc.revisits = list_revisits(conn, "crosscheck", &xc.id, -1)?;
    }
    Ok(row)
}

pub fn list_crosschecks(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<CrosscheckView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, kind, question, sources_json, agreements, divergences, blind_spots,
                suggestion, frozen_hash, status, feeling, owner_words, revisited_at
         FROM crosschecks ORDER BY ts DESC, id DESC LIMIT ?1",
    )?;
    let mut out: Vec<CrosscheckView> = stmt
        .query_map([limit as i64], crosscheck_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    for xc in &mut out {
        xc.revisits = list_revisits(conn, "crosscheck", &xc.id, -1)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------- Outlooks & Reviews (§觉2 / §觉4)

fn outlook_frozen_hash(
    horizon: &str,
    period: &str,
    intention_words: &str,
    items_json: &str,
) -> String {
    sha256_hex(&[horizon, period, intention_words, items_json])
}

/// Creates a frozen month/week/day outlook enforcing §寸1 item caps across the entire
/// `(horizon, period)` bucket (month/week ≤ 3, day ≤ 1 total across all rows for that period).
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
    let h_str = horizon_str(horizon);
    // Enforce the §寸1 cap per `(horizon, period)`, not merely per individual row.
    let existing_count: usize = {
        let mut st = tx
            .prepare_cached("SELECT items_json FROM outlooks WHERE horizon = ?1 AND period = ?2")
            .map_err(|e| db_err("outlooks.count_period", e))?;
        let raw_jsons: Vec<String> = st
            .query_map(params![h_str, period], |r| r.get(0))
            .map_err(|e| db_err("outlooks.count_period", e))?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| db_err("outlooks.count_period", e))?;
        raw_jsons
            .iter()
            .map(|j| {
                serde_json::from_str::<Vec<serde_json::Value>>(j)
                    .map(|v| v.len())
                    .unwrap_or(0)
            })
            .sum()
    };
    if existing_count + items.len() > max_items {
        return Err(format!(
            "按分寸约束，周期 `{period}` 的{}前瞻最多 {max_items} 条建议（已有 {existing_count} 条，本次新增 {} 条）",
            match horizon {
                OutlookHorizonView::Month => "月",
                OutlookHorizonView::Week => "周",
                OutlookHorizonView::Day => "日",
            },
            items.len()
        ));
    }
    // Strip any pre-filled revisit fields on creation so `items_json` remains strictly frozen.
    let frozen_items: Vec<OutlookItemView> = items
        .iter()
        .map(|it| OutlookItemView {
            text: it.text.trim().to_owned(),
            why_refs: it.why_refs.clone(),
            look_for: it.look_for.trim().to_owned(),
            revisit_at: it.revisit_at,
            owner_words: None,
            feeling: None,
            revisits: Vec::new(),
        })
        .collect();
    if frozen_items.iter().any(|i| i.text.is_empty()) {
        return Err("前瞻条目正文不能为空".into());
    }
    let items_json =
        serde_json::to_string(&frozen_items).map_err(|e| db_err("outlooks.items_json", e))?;
    let reading_ids_json =
        serde_json::to_string(reading_ids).map_err(|e| db_err("outlooks.reading_ids", e))?;
    let intention = intention_words.trim();
    let frozen_hash = outlook_frozen_hash(h_str, period, intention, &items_json);
    let id = ids::new_id("ol");
    let now = tx.now();
    tx.prepare_cached(
        "INSERT INTO outlooks
           (id, horizon, period, lane, intention_words, items_json, reading_ids, frozen_hash,
            status, created_at)
         VALUES (?1, ?2, ?3, 'console:main', ?4, ?5, ?6, ?7, 'drafted', ?8)",
    )
    .map_err(|e| db_err("outlooks.prepare", e))?
    .execute(params![
        id,
        h_str,
        period,
        intention,
        items_json,
        reading_ids_json,
        frozen_hash,
        now,
    ])
    .map_err(|e| db_err("outlooks.insert", e))?;

    Ok(OutlookView {
        id,
        horizon,
        period: period.to_owned(),
        intention_words: intention.to_owned(),
        items: frozen_items,
        reading_ids: reading_ids.to_vec(),
        frozen_hash,
        status: "drafted".to_owned(),
        created_at: now,
        revisited_at: None,
    })
}

/// Append-only revisit on a frozen outlook item (§觉2): verifies `frozen_hash` directly over
/// stored `items_json`, appends a new `life_revisits` row without mutating `items_json`, and
/// updates only `status` / `revisited_at`.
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
    type RawOutlookRow = (String, String, String, String, String);
    let raw: Option<RawOutlookRow> = tx
        .prepare_cached(
            "SELECT horizon, period, intention_words, items_json, frozen_hash
             FROM outlooks WHERE id = ?1",
        )
        .map_err(|e| db_err("outlooks.get_raw", e))?
        .query_row([id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()
        .map_err(|e| db_err("outlooks.get_raw", e))?;
    let Some((horizon_s, period, intention, raw_items_json, fh)) = raw else {
        return Err(format!("找不到前瞻 `{id}`"));
    };
    let expected = outlook_frozen_hash(&horizon_s, &period, &intention, &raw_items_json);
    if fh != expected {
        return Err("该条前瞻的冻结摘要校验失败，已拒绝修改".into());
    }
    let items: Vec<OutlookItemView> = serde_json::from_str(&raw_items_json).unwrap_or_default();
    let idx = item_index.unwrap_or(0) as usize;
    if idx >= items.len() {
        return Err(format!("前瞻条目索引 {idx} 超出范围"));
    }
    let now = tx.now();
    insert_revisit_in_tx(tx, "outlook_item", id, idx as i64, feeling, words, now)?;
    tx.prepare_cached("UPDATE outlooks SET status = 'revisited', revisited_at = ?2 WHERE id = ?1")
        .map_err(|e| db_err("outlooks.revisit.prepare", e))?
        .execute(params![id, now])
        .map_err(|e| db_err("outlooks.revisit.update", e))?;
    get_outlook(tx, id)
        .map_err(|e| db_err("outlooks.reload", e))?
        .ok_or_else(|| format!("找不到前瞻 `{id}`"))
}

fn attach_outlook_revisits(conn: &Connection, outlook: &mut OutlookView) -> rusqlite::Result<()> {
    let entries = list_outlook_revisits(conn, &outlook.id)?;
    for (idx, rv) in entries {
        if idx >= 0 && (idx as usize) < outlook.items.len() {
            let item = &mut outlook.items[idx as usize];
            item.feeling = Some(rv.feeling);
            item.owner_words = Some(rv.owner_words.clone());
            item.revisits.push(rv);
        }
    }
    Ok(())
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
    let mut row = conn
        .prepare_cached(
            "SELECT id, horizon, period, intention_words, items_json, reading_ids, frozen_hash,
                    status, created_at, revisited_at
             FROM outlooks WHERE id = ?1",
        )?
        .query_row([id], outlook_from_row)
        .optional()?;
    if let Some(ref mut ol) = row {
        attach_outlook_revisits(conn, ol)?;
    }
    Ok(row)
}

pub fn list_outlooks(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<OutlookView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, horizon, period, intention_words, items_json, reading_ids, frozen_hash,
                status, created_at, revisited_at
         FROM outlooks ORDER BY created_at DESC, id DESC LIMIT ?1",
    )?;
    let mut out: Vec<OutlookView> = stmt
        .query_map([limit as i64], outlook_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    for ol in &mut out {
        attach_outlook_revisits(conn, ol)?;
    }
    Ok(out)
}

fn review_deadline_for(
    kind: PersonalReviewKindView,
    status: PersonalReviewStatusView,
    now: i64,
) -> Option<i64> {
    // DESIGN §觉4: 事收（matter）不设截止；仅日/周/月复盘在未落档状态有截止时间。
    if kind == PersonalReviewKindView::Matter {
        return None;
    }
    matches!(
        status,
        PersonalReviewStatusView::Drafted | PersonalReviewStatusView::InDialogue
    )
    .then_some(now + 24 * 3600 * 1000)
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
        let Some(prev) =
            get_personal_review(tx, existing_id).map_err(|e| db_err("reviews.get", e))?
        else {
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
        let delivery = if next_refl.is_some() || next_status == PersonalReviewStatusView::InDialogue
        {
            Some("replied")
        } else {
            prev.delivery.as_deref()
        };
        // Re-opening an overdue or `not_discussed` review resets its deadline so the 30s wake
        // loop does not immediately sweep it again; `matter` never gets a deadline (§觉4).
        let next_deadline = match (prev.kind, next_status) {
            (PersonalReviewKindView::Matter, _) => None,
            (_, PersonalReviewStatusView::Drafted | PersonalReviewStatusView::InDialogue) => {
                if prev.deadline_at.is_some_and(|d| d > now) {
                    prev.deadline_at
                } else {
                    Some(now + 24 * 3600 * 1000)
                }
            }
            (_, PersonalReviewStatusView::Done | PersonalReviewStatusView::NotDiscussed) => None,
        };
        let ended_at = matches!(
            next_status,
            PersonalReviewStatusView::Done | PersonalReviewStatusView::NotDiscussed
        )
        .then_some(now);
        tx.prepare_cached(
            "UPDATE personal_reviews
             SET draft_facts = ?2, owner_reflection = ?3, status = ?4, delivery = ?5,
                 deadline_at = ?6, ended_at = ?7
             WHERE id = ?1",
        )
        .map_err(|e| db_err("reviews.update.prepare", e))?
        .execute(params![
            existing_id,
            next_facts,
            next_refl,
            review_status_str(next_status),
            delivery,
            next_deadline,
            ended_at,
        ])
        .map_err(|e| db_err("reviews.update", e))?;
        return get_personal_review(tx, existing_id)
            .map_err(|e| db_err("reviews.reload", e))?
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
    let delivery = if refl.is_some() || st == PersonalReviewStatusView::InDialogue {
        Some("replied")
    } else {
        Some("sent")
    };
    let deadline_at = review_deadline_for(kind, st, now);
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
    .map_err(|e| db_err("reviews.insert.prepare", e))?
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
    .map_err(|e| db_err("reviews.insert", e))?;
    get_personal_review(tx, &new_id)
        .map_err(|e| db_err("reviews.reload", e))?
        .ok_or_else(|| "写入复盘失败".into())
}

/// Code-driven closure for overdue unanswered personal reviews (DESIGN §觉4 / §寸6):
/// - Never lets the AI ghostwrite an owner's reflection, and never hard-deletes rows.
/// - `matter` reviews never expire or get swept (§觉4: 事收不设截止).
/// - In `Rest` mode, overdue `daily` rows have their deadline cleared quietly without being marked
///   `not_discussed` and without deleting `draft_facts` or `in_dialogue` state.
/// - All other overdue daily/weekly/monthly rows become `status = 'not_discussed'` while preserving
///   accurate `delivery` (`in_dialogue` → `replied`, `sent` → `sent`, unsent → `not_sent`).
pub fn sweep_overdue_reviews_in_tx(tx: &WriteTx<'_>) -> Result<usize, StoreError> {
    let now = tx.now();
    let is_rest = crate::soul::get_water_level(tx).is_rest();
    let mut swept = 0usize;
    if is_rest {
        // DESIGN §寸6: during 省心 mode, daily reviews are treated as quiet days (not marked 未聊)
        // and never hard-deleted so any draft_facts / in_dialogue record remains intact for later.
        let quiet = tx
            .prepare_cached(
                "UPDATE personal_reviews
                 SET deadline_at = NULL, ended_at = COALESCE(ended_at, ?1)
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
             SET status = 'not_discussed',
                 delivery = CASE
                   WHEN status = 'in_dialogue' THEN 'replied'
                   WHEN delivery = 'replied' THEN 'replied'
                   WHEN delivery = 'sent' THEN 'sent'
                   ELSE 'not_sent'
                 END,
                 deadline_at = NULL,
                 ended_at = ?1
             WHERE kind <> 'matter'
               AND status IN ('drafted', 'in_dialogue')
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
         FROM personal_reviews ORDER BY started_at DESC, id DESC LIMIT ?1",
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
        let Some(prev) = get_self_item(tx, existing_id).map_err(|e| db_err("self_items.get", e))?
        else {
            return Err(format!("找不到自我觉察条目 `{existing_id}`"));
        };
        let next_status = status.unwrap_or(prev.status);
        let new_words = owner_words.map(str::trim).filter(|s| !s.is_empty());
        let words_changed = new_words.is_some_and(|w| prev.owner_words.as_deref() != Some(w));
        let next_words = new_words.map(str::to_owned).or(prev.owner_words);
        // Only bump `last_evidence_at` when the owner supplies new words or explicitly revives a
        // faded/dropped item; routine title/detail edits must not reset the 180d fade clock (§寸4).
        let revived = matches!(
            prev.status,
            SelfItemStatusView::Faded | SelfItemStatusView::Dropped
        ) && matches!(
            next_status,
            SelfItemStatusView::Confirmed | SelfItemStatusView::Candidate
        );
        let next_last_evidence = if words_changed || revived {
            now
        } else {
            prev.last_evidence_at
        };
        // Restoring from `see_off` back to `confirmed`/`candidate` records `restored_at` so old
        // owner-first noticings do not immediately re-promote on the very next single noticing.
        let restored_from_see_off = prev.status == SelfItemStatusView::SeeOff
            && matches!(
                next_status,
                SelfItemStatusView::Confirmed | SelfItemStatusView::Candidate
            );
        if restored_from_see_off {
            tx.prepare_cached(
                "UPDATE self_items
                 SET kind = ?2, polarity = ?3, title = ?4, detail = ?5, status = ?6,
                     owner_words = ?7, last_evidence_at = ?8, restored_at = ?9, updated_at = ?9
                 WHERE id = ?1",
            )
            .map_err(|e| db_err("self_items.update_restore.prepare", e))?
            .execute(params![
                existing_id,
                self_kind_str(kind),
                polarity_str(polarity),
                title,
                detail.trim(),
                self_status_str(next_status),
                next_words,
                next_last_evidence,
                now,
            ])
            .map_err(|e| db_err("self_items.update_restore", e))?;
        } else {
            tx.prepare_cached(
                "UPDATE self_items
                 SET kind = ?2, polarity = ?3, title = ?4, detail = ?5, status = ?6,
                     owner_words = ?7, last_evidence_at = ?8, updated_at = ?9
                 WHERE id = ?1",
            )
            .map_err(|e| db_err("self_items.update.prepare", e))?
            .execute(params![
                existing_id,
                self_kind_str(kind),
                polarity_str(polarity),
                title,
                detail.trim(),
                self_status_str(next_status),
                next_words,
                next_last_evidence,
                now,
            ])
            .map_err(|e| db_err("self_items.update", e))?;
        }
        return get_self_item(tx, existing_id)
            .map_err(|e| db_err("self_items.reload", e))?
            .ok_or_else(|| format!("找不到自我觉察条目 `{existing_id}`"));
    }

    let new_id = ids::new_id("si");
    // Owner-created items are confirmed directly; candidate is reserved for agent-inferred items.
    let initial_status = status.unwrap_or(SelfItemStatusView::Confirmed);
    let runs_json =
        serde_json::to_string(&vec!["owner:direct"]).map_err(|e| db_err("self_items.runs", e))?;
    tx.prepare_cached(
        "INSERT INTO self_items
           (id, kind, polarity, title, detail, status, evidence_runs_json, owner_words,
            last_evidence_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9)",
    )
    .map_err(|e| db_err("self_items.insert.prepare", e))?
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
    .map_err(|e| db_err("self_items.insert", e))?;

    get_self_item(tx, &new_id)
        .map_err(|e| db_err("self_items.reload", e))?
        .ok_or_else(|| "保存习气/节律失败".into())
}

/// Records an agent-inferred candidate only when backed by at least `infer_min_convs` (default 2)
/// distinct `run_id`s (§改1). Deduplicates against active items with the same `(kind, title)`.
pub fn propose_inferred_self_item_in_tx(
    tx: &WriteTx<'_>,
    kind: SelfItemKindView,
    polarity: SelfItemPolarityView,
    title: &str,
    detail: &str,
    run_ids: &[String],
) -> Result<Option<SelfItemView>, String> {
    propose_inferred_self_item_with_thresholds_in_tx(
        tx,
        kind,
        polarity,
        title,
        detail,
        run_ids,
        MeasureThresholds::default(),
    )
}

pub fn propose_inferred_self_item_with_thresholds_in_tx(
    tx: &WriteTx<'_>,
    kind: SelfItemKindView,
    polarity: SelfItemPolarityView,
    title: &str,
    detail: &str,
    run_ids: &[String],
    thresholds: MeasureThresholds,
) -> Result<Option<SelfItemView>, String> {
    let mut distinct: Vec<String> = Vec::new();
    for r in run_ids {
        let t = r.trim();
        if !t.is_empty() && !distinct.iter().any(|x| x == t) {
            distinct.push(t.to_owned());
        }
    }
    if distinct.len() < thresholds.infer_min_convs.max(2) {
        return Ok(None);
    }
    let title = title.trim();
    if title.is_empty() {
        return Err("候选条目描述不能为空".into());
    }
    // Deduplicate against an existing non-dropped item with the same kind & title.
    let existing_id: Option<String> = tx
        .prepare_cached(
            "SELECT id FROM self_items
             WHERE kind = ?1 AND title = ?2 AND status <> 'dropped' LIMIT 1",
        )
        .map_err(|e| db_err("self_items.dedupe", e))?
        .query_row(params![self_kind_str(kind), title], |r| r.get(0))
        .optional()
        .map_err(|e| db_err("self_items.dedupe", e))?;
    if let Some(eid) = existing_id {
        return get_self_item(tx, &eid).map_err(|e| db_err("self_items.reload", e));
    }
    let id = ids::new_id("si");
    let now = tx.now();
    let runs_json = serde_json::to_string(&distinct).map_err(|e| db_err("self_items.runs", e))?;
    tx.prepare_cached(
        "INSERT INTO self_items
           (id, kind, polarity, title, detail, status, evidence_runs_json,
            last_evidence_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'candidate', ?6, ?7, ?7, ?7)",
    )
    .map_err(|e| db_err("self_items.propose.prepare", e))?
    .execute(params![
        id,
        self_kind_str(kind),
        polarity_str(polarity),
        title,
        detail.trim(),
        runs_json,
        now,
    ])
    .map_err(|e| db_err("self_items.propose", e))?;
    get_self_item(tx, &id).map_err(|e| db_err("self_items.reload", e))
}

/// Records a "谁先看见" (`noticings`) event (DESIGN §寸3 / §寸4):
/// - `confirmed` → `see_off` once the latest `see_off_after` (default 3) noticings since
///   `restored_at` are all `owner`-first.
/// - `see_off` → `confirmed` once the latest `restore_after` (default 2) noticings since
///   entering `see_off` are all `agent`-first (recording `restored_at = now`).
/// - `faded` → `candidate` when new evidence arrives (`first_by_owner || has_new_facts`).
/// - `agent`-first with passive echo (`!first_by_owner && !has_new_facts`) does NOT reset
///   `last_evidence_at` (§寸4).
#[allow(clippy::too_many_arguments)]
pub fn record_noticing_in_tx(
    tx: &WriteTx<'_>,
    self_item_id: &str,
    first_by_owner: bool,
    prompted: bool,
    has_new_facts: bool,
    owner_words: Option<&str>,
    ref_note: Option<&str>,
    thresholds: MeasureThresholds,
) -> Result<(NoticingView, SelfItemStatusView), String> {
    let Some(item) = get_self_item(tx, self_item_id).map_err(|e| db_err("self_items.get", e))?
    else {
        return Err(format!("找不到对应的习气或节律 `{self_item_id}`"));
    };
    let restored_at: i64 = tx
        .prepare_cached("SELECT COALESCE(restored_at, 0) FROM self_items WHERE id = ?1")
        .map_err(|e| db_err("self_items.restored_at", e))?
        .query_row([self_item_id], |r| r.get(0))
        .unwrap_or(0);
    let id = ids::new_id("nt");
    let now = tx.now();
    let first_by = if first_by_owner { "owner" } else { "agent" };
    let words_clean = owner_words.map(str::trim).filter(|s| !s.is_empty());
    let ref_clean = ref_note.map(str::trim).filter(|s| !s.is_empty());
    tx.prepare_cached(
        "INSERT INTO noticings
           (id, ts, self_item_id, kind, first_by, prompted, owner_words, ref_note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .map_err(|e| db_err("noticings.prepare", e))?
    .execute(params![
        id,
        now,
        self_item_id,
        self_kind_str(item.kind),
        first_by,
        i64::from(prompted),
        words_clean,
        ref_clean,
    ])
    .map_err(|e| db_err("noticings.insert", e))?;

    let counts_as_new_evidence = first_by_owner || has_new_facts;
    if counts_as_new_evidence {
        tx.prepare_cached(
            "UPDATE self_items SET last_evidence_at = ?2, updated_at = ?2 WHERE id = ?1",
        )
        .map_err(|e| db_err("self_items.touch_evidence", e))?
        .execute(params![self_item_id, now])
        .map_err(|e| db_err("self_items.touch_evidence", e))?;
    }

    let mut next_status = item.status;
    if item.status == SelfItemStatusView::Faded && counts_as_new_evidence {
        // DESIGN §寸4: a faded item with fresh evidence returns to `candidate`, never silently confirmed.
        tx.prepare_cached(
            "UPDATE self_items SET status = 'candidate', updated_at = ?2 WHERE id = ?1",
        )
        .map_err(|e| db_err("self_items.revive_candidate", e))?
        .execute(params![self_item_id, now])
        .map_err(|e| db_err("self_items.revive_candidate", e))?;
        next_status = SelfItemStatusView::Candidate;
    } else if item.kind == SelfItemKindView::Habit && item.status == SelfItemStatusView::Confirmed {
        let see_off_n = thresholds.see_off_after.max(1);
        let mut stmt = tx
            .prepare_cached(
                "SELECT first_by FROM noticings
                 WHERE self_item_id = ?1 AND ts >= ?2
                 ORDER BY ts DESC, id DESC LIMIT ?3",
            )
            .map_err(|e| db_err("noticings.recent_see_off", e))?;
        // Only count noticings strictly after `restored_at` (when restored_at > 0) so restoring
        // from `see_off` starts a clean streak.
        let since = if restored_at > 0 {
            restored_at.saturating_add(1)
        } else {
            0
        };
        let recent: Vec<String> = stmt
            .query_map(params![self_item_id, since, see_off_n as i64], |r| r.get(0))
            .map_err(|e| db_err("noticings.recent_see_off", e))?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| db_err("noticings.recent_see_off", e))?;
        if recent.len() == see_off_n && recent.iter().all(|b| b == "owner") {
            tx.prepare_cached(
                "UPDATE self_items SET status = 'see_off', updated_at = ?2 WHERE id = ?1",
            )
            .map_err(|e| db_err("self_items.promote_see_off", e))?
            .execute(params![self_item_id, now])
            .map_err(|e| db_err("self_items.promote_see_off", e))?;
            next_status = SelfItemStatusView::SeeOff;
        }
    } else if item.kind == SelfItemKindView::Habit && item.status == SelfItemStatusView::SeeOff {
        // DESIGN §寸3: consecutive `restore_after` (default 2) missed (`agent`-first) noticings
        // restore `see_off` back to `confirmed` and record `restored_at = now`.
        let restore_n = thresholds.restore_after.max(1);
        let mut stmt = tx
            .prepare_cached(
                "SELECT first_by FROM noticings
                 WHERE self_item_id = ?1 AND ts >= ?2
                 ORDER BY ts DESC, id DESC LIMIT ?3",
            )
            .map_err(|e| db_err("noticings.recent_restore", e))?;
        let recent: Vec<String> = stmt
            .query_map(
                params![self_item_id, item.updated_at, restore_n as i64],
                |r| r.get(0),
            )
            .map_err(|e| db_err("noticings.recent_restore", e))?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| db_err("noticings.recent_restore", e))?;
        if recent.len() == restore_n && recent.iter().all(|b| b == "agent") {
            tx.prepare_cached(
                "UPDATE self_items
                 SET status = 'confirmed', restored_at = ?2, updated_at = ?2
                 WHERE id = ?1",
            )
            .map_err(|e| db_err("self_items.restore_from_see_off", e))?
            .execute(params![self_item_id, now])
            .map_err(|e| db_err("self_items.restore_from_see_off", e))?;
            next_status = SelfItemStatusView::Confirmed;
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
        owner_words: words_clean.map(str::to_owned),
        ref_note: ref_clean.map(str::to_owned),
    };
    Ok((view, next_status))
}

pub fn get_noticing(conn: &Connection, id: &str) -> rusqlite::Result<Option<NoticingView>> {
    conn.prepare_cached(
        "SELECT id, ts, self_item_id, kind, first_by, prompted, review_id, owner_words, ref_note
         FROM noticings WHERE id = ?1",
    )?
    .query_row([id], |r| {
        Ok(NoticingView {
            id: r.get(0)?,
            ts: r.get(1)?,
            self_item_id: r.get(2)?,
            kind: parse_self_kind(&r.get::<_, String>(3)?),
            first_by: r.get(4)?,
            prompted: r.get::<_, i64>(5)? != 0,
            review_id: r.get(6)?,
            owner_words: r.get(7)?,
            ref_note: r.get(8)?,
        })
    })
    .optional()
}

/// Fades `confirmed` and `see_off` items untouched for `fade_days` (default 180d, DESIGN §寸4).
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
             WHERE status IN ('confirmed', 'see_off') AND last_evidence_at < ?2",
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
         ORDER BY updated_at DESC, id DESC LIMIT ?1",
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
    let mut stmt = conn
        .prepare_cached("SELECT id FROM self_items ORDER BY updated_at DESC, id DESC LIMIT ?1")?;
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
    .map_err(|e| db_err("life_notes.prepare", e))?
    .execute(params![id, now, surf, trimmed, domain_s, matter_id])
    .map_err(|e| db_err("life_notes.insert", e))?;
    Ok(LifeNoteView {
        id,
        ts: now,
        surface: surf.to_owned(),
        text: trimmed.to_owned(),
        domain,
        matter_id: matter_id.map(str::to_owned),
    })
}

pub fn get_life_note(conn: &Connection, id: &str) -> rusqlite::Result<Option<LifeNoteView>> {
    conn.prepare_cached(
        "SELECT id, ts, surface, text, domain, matter_id FROM life_notes WHERE id = ?1",
    )?
    .query_row([id], |r| {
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
    })
    .optional()
}

pub fn list_life_notes(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<LifeNoteView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, surface, text, domain, matter_id
         FROM life_notes ORDER BY ts DESC, id DESC LIMIT ?1",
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
    let date_str = match date.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_iso_date(raw)?.to_string(),
        None => local_date_str(now, tz),
    };
    let metrics = BodyMetrics {
        sleep_minutes,
        energy_level,
        steps,
    };
    let metrics_json = if sleep_minutes.is_some() || energy_level.is_some() || steps.is_some() {
        Some(serde_json::to_string(&metrics).map_err(|e| db_err("body.metrics", e))?)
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
    .map_err(|e| db_err("body.insert.prepare", e))?
    .execute(params![
        id,
        now,
        date_str,
        body_kind_str(kind),
        summary,
        metrics_json,
        note_clean,
    ])
    .map_err(|e| db_err("body.insert", e))?;

    // Update the ask-once 3-consecutive-day decline latch (§寸6).
    if let Ok(recent) = list_body_entries(tx, 14) {
        let is_rest = crate::soul::get_water_level(tx).is_rest();
        if is_rest {
            let _ = kv_delete(tx, KV_BODY_REST_HINT_PENDING);
        } else if let Some(episode_end) = consecutive_body_decline_episode(&recent) {
            let prev_episode =
                kv_get_string(tx, KV_BODY_REST_HINT_EPISODE).and_then(|s| s.parse::<Date>().ok());
            let is_new_episode = match prev_episode {
                None => true,
                Some(prev) => {
                    // Only re-prompt when a brand-new decline episode forms (not the same or
                    // immediately continuing streak where the owner already chose not to switch).
                    let delta = (episode_end - prev).get_days();
                    delta > 1
                }
            };
            if is_new_episode {
                let end_s = episode_end.to_string();
                let _ = kv_set_string(tx, KV_BODY_REST_HINT_EPISODE, &end_s);
                let _ = kv_set_string(tx, KV_BODY_REST_HINT_PENDING, &end_s);
            } else {
                // Continuing the same declined streak without switching: advance episode anchor
                // so a 4th consecutive bad day does not re-nag, while leaving pending untouched.
                let end_s = episode_end.to_string();
                let _ = kv_set_string(tx, KV_BODY_REST_HINT_EPISODE, &end_s);
            }
        } else {
            // Healthy or non-consecutive entry clears any pending prompt.
            let _ = kv_delete(tx, KV_BODY_REST_HINT_PENDING);
        }
    }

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

pub fn get_body_entry(conn: &Connection, id: &str) -> rusqlite::Result<Option<BodyEntryView>> {
    conn.prepare_cached(
        "SELECT id, ts, date, kind, summary, metrics_json, source, confirmed, note
         FROM body_entries WHERE id = ?1",
    )?
    .query_row([id], body_entry_from_row)
    .optional()
}

fn body_entry_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<BodyEntryView> {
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
}

pub fn list_body_entries(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<BodyEntryView>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, ts, date, kind, summary, metrics_json, source, confirmed, note
         FROM body_entries ORDER BY date DESC, ts DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], body_entry_from_row)?;
    rows.collect()
}

/// Checks whether the latest 3 **strictly consecutive civil dates** in `entries` show consecutive
/// decline or persistently low energy/sleep, returning the episode's latest date (DESIGN §寸6).
pub fn consecutive_body_decline_episode(entries: &[BodyEntryView]) -> Option<Date> {
    // Parse valid ISO dates, deduplicate by date keeping newest (entries are sorted date DESC, ts DESC).
    let mut dated: Vec<(Date, &BodyEntryView)> = Vec::new();
    for e in entries {
        let Ok(d) = e.date.parse::<Date>() else {
            continue;
        };
        if e.energy_level.is_none() && e.sleep_minutes.is_none() {
            continue;
        }
        if dated.iter().any(|(prev_d, _)| *prev_d == d) {
            continue;
        }
        dated.push((d, e));
    }
    dated.sort_by_key(|(d, _)| std::cmp::Reverse(*d));
    if dated.len() < 3 {
        return None;
    }
    let (d0, e0) = dated[0];
    let (d1, e1) = dated[1];
    let (d2, e2) = dated[2];
    // Require 3 strictly consecutive calendar days: d0 == d1 + 1 day && d1 == d2 + 1 day.
    if (d0 - d1).get_days() != 1 || (d1 - d2).get_days() != 1 {
        return None;
    }
    let energy_declining = match (e2.energy_level, e1.energy_level, e0.energy_level) {
        (Some(v2), Some(v1), Some(v0)) => (v0 < v1 && v1 < v2) || (v0 <= 2 && v1 <= 2 && v2 <= 2),
        _ => false,
    };
    let sleep_low = [e0, e1, e2]
        .iter()
        .all(|e| e.sleep_minutes.is_some_and(|m| m < 360));
    (energy_declining || sleep_low).then_some(d0)
}

/// Returns the gentle Rest-mode prompt ONLY when not already in Rest and an unacknowledged
/// 3-consecutive-day decline episode is pending (DESIGN §寸6).
pub fn pending_body_decline_hint(conn: &Connection, entries: &[BodyEntryView]) -> Option<String> {
    if crate::soul::get_water_level(conn).is_rest() {
        return None;
    }
    let pending_date = kv_get_string(conn, KV_BODY_REST_HINT_PENDING)?;
    let episode_end = consecutive_body_decline_episode(entries)?;
    if episode_end.to_string() != pending_date {
        return None;
    }
    Some(
        "最近连续 3 天精力或睡眠偏低，这几天要不要先切到「省心」模式？不回复就保持原样。"
            .to_owned(),
    )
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
pub fn weekly_work_checkup(conn: &Connection, now_ms: i64, tz: &TimeZone) -> WeeklyWorkCheckupView {
    let week_ago = now_ms.saturating_sub(7 * 24 * 3600 * 1000);
    let q_u32 = |label: &'static str, sql: &str, arg: Option<i64>| -> u32 {
        let res: rusqlite::Result<i64> = match arg {
            Some(v) => conn
                .prepare_cached(sql)
                .and_then(|mut s| s.query_row([v], |r| r.get(0))),
            None => conn
                .prepare_cached(sql)
                .and_then(|mut s| s.query_row([], |r| r.get(0))),
        };
        match res {
            Ok(v) => v.max(0) as u32,
            Err(e) => {
                tracing::warn!(metric = label, error = %e, "weekly_work_checkup query failed");
                0
            }
        }
    };
    let tasks_done = q_u32(
        "tasks_done",
        "SELECT COUNT(*) FROM tasks WHERE status = 'done' AND COALESCE(ended_at, created_at) >= ?1",
        Some(week_ago),
    );
    let outbox_approved = q_u32(
        "outbox_approved",
        "SELECT COUNT(*) FROM outbox WHERE status IN ('approved', 'sending', 'sent') AND updated_at >= ?1",
        Some(week_ago),
    );
    let outbox_edited = q_u32(
        "outbox_edited",
        "SELECT COUNT(DISTINCT outbox_id) FROM outbox_revisions
         WHERE by_kind = 'owner' AND ts >= ?1",
        Some(week_ago),
    );
    let outbox_rejected = q_u32(
        "outbox_rejected",
        "SELECT COUNT(*) FROM outbox WHERE status = 'rejected' AND updated_at >= ?1",
        Some(week_ago),
    );
    let open_risks = q_u32(
        "open_risks",
        "SELECT COUNT(*) FROM events WHERE state = 'open' AND kind IN ('risk', 'deadline')",
        None,
    );
    let waiting_pending = q_u32(
        "waiting_pending",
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
    let body_decline_hint = pending_body_decline_hint(conn, &body_entries);
    // DESIGN §寸6: only surface Rest-mode nourish flip cards while actually in Rest mode.
    let rest_nourish_cards = if crate::soul::get_water_level(conn).is_rest() {
        pick_rest_nourish_items(conn, DEFAULT_EASE_FLIP)?
    } else {
        Vec::new()
    };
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
