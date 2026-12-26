//! Work-domain people roster baseline & read-only staffing workload layer (#538).
//!
//! Strict privacy stratification:
//! - Everything here lives in `work` domain (`work_people_roster`, `work_staffing_*`).
//! - NEVER reads, writes, or touches `$UT_HOME/agent-home/self/people.yaml` (which stays strictly
//!   isolated to `AccessScope::Owner` in `ut-hub`).
//! - Safe to expose under both `AccessScope::WorkOnly` and `AccessScope::Owner`.
//!
//! Fail-closed ingestion:
//! - Every staffing snapshot undergoes structural sanity validation before writing any rows.
//! - On validation failure, an `error` run record is appended while the previous `ok` run and
//!   all derived views remain untouched.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::store::{ReadPool, Store, StoreError};

/// Default staffing forecast horizon: current week + next 8 weeks.
pub const DEFAULT_HORIZON_WEEKS: usize = 9;
/// Overloaded threshold: > 100% allocation or >= 3 concurrent project locks.
pub const FULL_ALLOCATION_PCT: i32 = 100;
pub const MAX_CONCURRENT_LOCKS: usize = 3;

const KEEP_OK_RUNS: usize = 5;
const KEEP_ERROR_RUNS: usize = 10;

/// Optional `$UT_HOME/config/work-roster.yaml` schema for authoritative org/role/status baseline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkRosterFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub people: Vec<WorkRosterEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkRosterEntry {
    /// Optional explicit entity id (e.g. `ent:person:alice-chen`).
    #[serde(default)]
    pub entity_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub org: String,
    #[serde(default)]
    pub dept: String,
    #[serde(default)]
    pub role_title: String,
    /// `active` | `on_leave` | `offboarded` | `contractor`
    #[serde(default)]
    pub employment_status: String,
    #[serde(default)]
    pub leave_note: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub in_pool: bool,
}

/// Optional `$UT_HOME/config/staffing-project-map.yaml` for exact human-confirmed project mapping.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaffingProjectMapConfig {
    #[serde(default)]
    pub version: u32,
    /// Exact project code (e.g. `PRJ26001`) -> `ent:proj:<slug>`
    #[serde(default)]
    pub code_map: BTreeMap<String, String>,
    /// Exact staffing board project name -> `ent:proj:<slug>`
    #[serde(default)]
    pub name_map: BTreeMap<String, String>,
}

/// Normalized staffing snapshot payload emitted by a read-only collector plugin or JSON import.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaffingSnapshotPayload {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub snapshot_at: String,
    /// Monday of week 0 in `YYYY-MM-DD` format.
    pub week0: String,
    #[serde(default)]
    pub raw_snapshot_sha256: String,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub people: Vec<StaffingPersonInput>,
    #[serde(default)]
    pub bookings: Vec<StaffingBookingInput>,
    #[serde(default)]
    pub projects: Vec<StaffingProjectInput>,
    #[serde(default)]
    pub posts: Vec<StaffingPostInput>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaffingPersonInput {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub org: String,
    #[serde(default)]
    pub dept: String,
    #[serde(default)]
    pub role_title: String,
    #[serde(default)]
    pub employment_status: Option<String>,
    #[serde(default)]
    pub leave: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_true")]
    pub in_pool: bool,
    /// Optional explicit per-week lock counts from board grid (`YYYY-MM-DD` -> lock count).
    #[serde(default)]
    pub week_locks: BTreeMap<String, usize>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaffingBookingInput {
    pub person: String,
    pub project: String,
    #[serde(default)]
    pub project_code: Option<String>,
    /// `YYYY-MM-DD`
    pub start: String,
    /// `YYYY-MM-DD`
    pub end: String,
    #[serde(default)]
    pub weeks: Option<i32>,
    pub pct: i32,
    /// `confirmed` / `已确认` or `pending` / `审批中`
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub booker: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaffingProjectInput {
    pub name: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub architect: Option<String>,
    #[serde(default)]
    pub backup: Option<String>,
    #[serde(default)]
    pub people_now: Option<i32>,
    #[serde(default)]
    pub effort_now: Option<f64>,
    #[serde(default)]
    pub pw_ahead: Option<f64>,
    #[serde(default)]
    pub pw_past: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaffingPostInput {
    pub person: String,
    /// e.g. `owner` | `architect` | `backup` | `lead`
    pub kind: String,
    #[serde(default)]
    pub code: Option<String>,
    pub project: String,
}

/// Candidate duplicate person entity detected during high-confidence roster/staffing fusion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeCandidate {
    pub alias_id: String,
    pub canonical_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RosterSyncReport {
    pub source: String,
    pub people_upserted: usize,
    pub entities_created: usize,
    pub entities_enriched: usize,
    pub org_edges_written: usize,
    pub merge_candidates: Vec<MergeCandidate>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaffingImportReport {
    pub run_id: i64,
    pub status: String,
    pub source: String,
    pub snapshot_at: String,
    pub week0: String,
    pub people_upserted: usize,
    pub bookings_written: usize,
    pub projects_written: usize,
    pub mapped_projects: usize,
    pub unmapped_projects: Vec<String>,
    pub entities_created: usize,
    pub entities_enriched: usize,
    pub org_edges_written: usize,
    pub role_edges_written: usize,
    pub merge_candidates: Vec<MergeCandidate>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StaffingRunMeta {
    pub id: i64,
    pub source: String,
    pub snapshot_at: String,
    pub week0: String,
    pub status: String,
    pub error: String,
    pub people_count: usize,
    pub booking_count: usize,
    pub project_count: usize,
    pub warnings: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StaffingStatusReport {
    pub roster_count: usize,
    pub pool_count: usize,
    pub active_count: usize,
    pub on_leave_count: usize,
    pub offboarded_count: usize,
    pub idle_this_week: usize,
    pub overloaded_this_week: usize,
    pub pending_bookings: usize,
    pub latest_ok_run: Option<StaffingRunMeta>,
    pub latest_error_run: Option<StaffingRunMeta>,
}

/// Structured work-domain profile attached to `PersonSummary` and `EntityCard`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersonWorkProfile {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub org: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dept: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub role_title: String,
    pub employment_status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub leave_note: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub in_pool: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_roles: Vec<PersonProjectRole>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersonProjectRole {
    pub role: String,
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_entity_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersonProjectSlot {
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_entity_id: Option<String>,
    pub pct: i32,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WeekLoadSummary {
    pub week: String,
    pub total_pct: i32,
    pub confirmed_pct: i32,
    pub pending_pct: i32,
    pub locks: usize,
    pub overloaded: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<PersonProjectSlot>,
}

/// Structured staffing workload view attached to `PersonSummary` and `EntityCard`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PersonStaffingSummary {
    pub snapshot_at: String,
    pub week0: String,
    pub this_week_pct: i32,
    pub this_week_confirmed_pct: i32,
    pub this_week_pending_pct: i32,
    pub this_week_fte: f64,
    pub concurrent_locks: usize,
    pub idle: bool,
    pub overloaded: bool,
    pub overloaded_any_week: bool,
    pub over_weeks_count: usize,
    pub on_leave: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_projects: Vec<PersonProjectSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weeks: Vec<WeekLoadSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectStaffingMember {
    pub person: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    pub pct: i32,
    pub status: String,
    pub overloaded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectStaffingAlert {
    pub code: String,
    pub severity: String,
    pub detail: String,
}

/// Project-side staffing summary embedded into `ut_context_pack` and `kb_entity` (project cards).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProjectStaffingContext {
    pub project_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_entity_id: Option<String>,
    pub snapshot_at: String,
    pub week0: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    pub now_people: usize,
    pub now_confirmed_fte: f64,
    pub now_pending_fte: f64,
    pub now_total_fte: f64,
    pub ahead_confirmed_pw: f64,
    pub ahead_pending_pw: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members_this_week: Vec<ProjectStaffingMember>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alerts: Vec<ProjectStaffingAlert>,
}

/// Query filter for `kb_people` / `people_directory_filtered_with_policy`.
#[derive(Debug, Clone, Default)]
pub struct PeopleDirectoryFilter<'a> {
    pub query: Option<&'a str>,
    /// `idle` | `overloaded` | `on_leave` | `active` | `offboarded`
    pub status: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub project: Option<&'a str>,
    pub org: Option<&'a str>,
    pub limit: u32,
    /// Optional `YYYY-MM-DD` anchor date (defaults to current UTC date).
    pub today: Option<&'a str>,
}

// ---------------------------------------------------------------------------
// Minimal dependency-free Gregorian date arithmetic (`YYYY-MM-DD`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimpleDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl SimpleDate {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let date_part = s.get(..10)?;
        let mut parts = date_part.split('-');
        let year: i32 = parts.next()?.parse().ok()?;
        let month: u32 = parts.next()?.parse().ok()?;
        let day: u32 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || !(1970..=2200).contains(&year) || !(1..=12).contains(&month) {
            return None;
        }
        let max_d = days_in_month(year, month);
        if day < 1 || day > max_d {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn format(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// Days since civil epoch 1970-01-01 (Howard Hinnant's algorithm).
    pub fn to_days(self) -> i64 {
        let y = self.year as i64 - if self.month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64;
        let m = self.month as u64;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + self.day as u64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146097 + doe as i64 - 719468
    }

    pub fn from_days(z: i64) -> Self {
        let z = z + 719468;
        let era = if z >= 0 { z } else { z - 146096 } / 146097;
        let doe = (z - era * 146097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
        Self {
            year,
            month: m as u32,
            day: d as u32,
        }
    }

    pub fn add_days(self, delta: i64) -> Self {
        Self::from_days(self.to_days() + delta)
    }

    /// 0 = Monday .. 6 = Sunday. (1970-01-01 was Thursday = 3)
    pub fn weekday_mon0(self) -> i64 {
        (self.to_days() + 3).rem_euclid(7)
    }

    pub fn monday(self) -> Self {
        self.add_days(-self.weekday_mon0())
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

pub fn today_utc_date() -> SimpleDate {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Offset +8h for default Asia/Shanghai operational week alignment when caller passes no date.
    SimpleDate::from_days((secs + 8 * 3600).div_euclid(86_400))
}

fn now_iso_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let d = SimpleDate::from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    format!("{}T{:02}:{:02}:{:02}Z", d.format(), hh, mm, ss)
}

fn week_range(anchor: SimpleDate, horizon: usize) -> Vec<SimpleDate> {
    let w0 = anchor.monday();
    (0..horizon).map(|i| w0.add_days((i as i64) * 7)).collect()
}

fn week_covers(start: SimpleDate, end: SimpleDate, week_monday: SimpleDate) -> bool {
    let week_sunday = week_monday.add_days(6);
    start <= week_sunday && end >= week_monday
}

fn weeks_touched(start: SimpleDate, end: SimpleDate) -> f64 {
    if end < start {
        return 0.0;
    }
    let w0 = start.monday().to_days();
    let w1 = end.monday().to_days();
    (((w1 - w0) / 7) + 1).max(1) as f64
}

// ---------------------------------------------------------------------------
// Normalization helpers
// ---------------------------------------------------------------------------

fn normalize_person_key(raw: &str) -> String {
    raw.trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || (0x4E00..=0x9FFF).contains(&(*c as u32)))
        .collect()
}

fn slugify_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if (0x4E00..=0x9FFF).contains(&(c as u32)) {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        let mut h = Sha256::new();
        h.update(raw.as_bytes());
        hex::encode(&h.finalize()[..6])
    } else {
        trimmed
    }
}

fn normalize_employment_status(raw: &str, leave_note: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "offboarded" | "left" | "resigned" | "departed" | "离职" | "已离职" => {
            "offboarded".to_owned()
        }
        "on_leave" | "leave" | "休假" | "产假" | "病假" | "长假" => "on_leave".to_owned(),
        "contractor" | "external" | "外包" | "顾问" => "contractor".to_owned(),
        "active" | "在岗" | "在职" => {
            if !leave_note.trim().is_empty() {
                "on_leave".to_owned()
            } else {
                "active".to_owned()
            }
        }
        "" => {
            if !leave_note.trim().is_empty() {
                "on_leave".to_owned()
            } else {
                "active".to_owned()
            }
        }
        other => other.to_owned(),
    }
}

fn normalize_booking_status(raw: &str) -> String {
    let s = raw.trim();
    let low = s.to_ascii_lowercase();
    if low == "pending" || s.contains("审批") || s.contains("⏳") || low == "tentative" {
        "pending".to_owned()
    } else if low == "confirmed" || s.contains("确认") || s.contains("✅") || low.is_empty() {
        "confirmed".to_owned()
    } else {
        low
    }
}

fn normalize_role_kind(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "owner" | "负责人" | "项目负责人" | "pm" | "lead" => "owner".to_owned(),
        "architect" | "架构师" | "负责架构师" | "arch" => "architect".to_owned(),
        "backup" | "备份" | "后备" => "backup".to_owned(),
        other if !other.is_empty() => other.to_owned(),
        _ => "member".to_owned(),
    }
}

/// True when an entity summary is empty or an auto-extracted placeholder that safe structured data
/// should replace (never overwrites human-curated summaries from `macro-relations.yaml`).
pub fn is_placeholder_person_summary(summary: &str) -> bool {
    let s = summary.trim();
    if s.is_empty() {
        return true;
    }
    s == "协作者"
        || s.starts_with("协作者（本体骨架抽取")
        || s.starts_with("协作者（来源：")
        || s.starts_with("协作者(本体骨架抽取")
        || s.starts_with("协作者(来源:")
        || s.starts_with("collaborator (")
}

fn build_structured_person_summary(
    org: &str,
    dept: &str,
    role_title: &str,
    employment_status: &str,
    leave_note: &str,
    tags: &[String],
) -> String {
    let mut parts = Vec::new();
    let org_dept = match (org.trim(), dept.trim()) {
        ("", "") => String::new(),
        (o, "") => o.to_owned(),
        ("", d) => d.to_owned(),
        (o, d) if o.eq_ignore_ascii_case(d) => o.to_owned(),
        (o, d) => format!("{o}/{d}"),
    };
    if !org_dept.is_empty() {
        parts.push(org_dept);
    }
    if !role_title.trim().is_empty() {
        parts.push(role_title.trim().to_owned());
    }
    if !tags.is_empty() {
        let preview: Vec<&str> = tags.iter().take(4).map(String::as_str).collect();
        parts.push(format!("技能: {}", preview.join("·")));
    }
    match employment_status {
        "offboarded" => parts.push("已离职".to_owned()),
        "on_leave" => {
            if !leave_note.trim().is_empty() {
                parts.push(format!("休假({})", leave_note.trim()));
            } else {
                parts.push("休假中".to_owned());
            }
        }
        "contractor" => parts.push("外部协作者".to_owned()),
        _ => {}
    }
    if parts.is_empty() {
        "在册成员（排期池）".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn merge_aliases(existing_json: &str, name: &str, extra: &[String]) -> String {
    let mut set: BTreeSet<String> = serde_json::from_str::<Vec<String>>(existing_json)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if !name.trim().is_empty() {
        set.insert(name.trim().to_owned());
    }
    for a in extra {
        let t = a.trim();
        if !t.is_empty() {
            set.insert(t.to_owned());
        }
    }
    serde_json::to_string(&set.into_iter().collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into())
}

// ---------------------------------------------------------------------------
// Entity resolution & ontology back-feeding inside a write transaction
// ---------------------------------------------------------------------------

struct ResolveStats<'a> {
    now: &'a str,
    created: &'a mut usize,
    enriched: &'a mut usize,
    merge_candidates: &'a mut Vec<MergeCandidate>,
}

struct PersonEntityIndex {
    /// entity_id -> (name, summary, aliases_json)
    by_id: HashMap<String, (String, String, String)>,
    /// normalized name/alias -> list of entity_ids
    by_norm: HashMap<String, Vec<String>>,
}

impl PersonEntityIndex {
    fn load(tx: &rusqlite::Transaction<'_>) -> Result<Self, StoreError> {
        let mut stmt = tx.prepare(
            "SELECT id, name, summary, aliases_json FROM entities WHERE kind='person' AND domain LIKE 'work%'",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut by_id = HashMap::new();
        let mut by_norm: HashMap<String, Vec<String>> = HashMap::new();
        for (id, name, summary, aliases_json) in rows {
            let mut keys = BTreeSet::new();
            let nk = normalize_person_key(&name);
            if !nk.is_empty() {
                keys.insert(nk);
            }
            for a in serde_json::from_str::<Vec<String>>(&aliases_json).unwrap_or_default() {
                let ak = normalize_person_key(&a);
                if !ak.is_empty() {
                    keys.insert(ak);
                }
            }
            for k in keys {
                let entry = by_norm.entry(k).or_default();
                if !entry.contains(&id) {
                    entry.push(id.clone());
                }
            }
            by_id.insert(id, (name, summary, aliases_json));
        }
        Ok(Self { by_id, by_norm })
    }

    fn resolve_or_create(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        explicit_id: Option<&str>,
        name: &str,
        aliases: &[String],
        structured_summary: &str,
        stats: &mut ResolveStats<'_>,
    ) -> Result<String, StoreError> {
        let mut matched_ids: BTreeSet<String> = BTreeSet::new();
        if let Some(eid) = explicit_id.map(str::trim).filter(|s| !s.is_empty())
            && self.by_id.contains_key(eid)
        {
            matched_ids.insert(eid.to_owned());
        }
        let mut lookup_keys = Vec::new();
        let nk = normalize_person_key(name);
        if !nk.is_empty() {
            lookup_keys.push(nk);
        }
        for a in aliases {
            let ak = normalize_person_key(a);
            if !ak.is_empty() {
                lookup_keys.push(ak);
            }
        }
        for k in &lookup_keys {
            if let Some(ids) = self.by_norm.get(k) {
                for id in ids {
                    matched_ids.insert(id.clone());
                }
            }
        }

        let canonical_id = if let Some(eid) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
            eid.to_owned()
        } else if let Some(first) = matched_ids.iter().next() {
            // Prefer non-placeholder entity if multiple match.
            matched_ids
                .iter()
                .find(|id| {
                    self.by_id
                        .get(*id)
                        .is_some_and(|(_, s, _)| !is_placeholder_person_summary(s))
                })
                .cloned()
                .unwrap_or_else(|| first.clone())
        } else {
            format!("ent:person:{}", slugify_id(name))
        };

        // Record duplicate merge candidates without destructive auto-merging.
        for other_id in &matched_ids {
            if other_id != &canonical_id {
                let reason = format!("roster/staffing alias match for '{name}'");
                tx.execute(
                    "INSERT OR IGNORE INTO entity_merges(alias_id, canonical_id, reason, confidence, updated_at)
                     VALUES(?1, ?2, ?3, 'candidate', ?4)",
                    params![other_id, canonical_id, reason, stats.now],
                )?;
                stats.merge_candidates.push(MergeCandidate {
                    alias_id: other_id.clone(),
                    canonical_id: canonical_id.clone(),
                    reason,
                });
            }
        }

        if let Some((existing_name, existing_summary, existing_aliases)) =
            self.by_id.get(&canonical_id).cloned()
        {
            let merged_aliases = merge_aliases(&existing_aliases, name, aliases);
            let should_replace_summary =
                is_placeholder_person_summary(&existing_summary) && !structured_summary.is_empty();
            let new_summary = if should_replace_summary {
                structured_summary.to_owned()
            } else {
                existing_summary.clone()
            };
            if new_summary != existing_summary || merged_aliases != existing_aliases {
                tx.execute(
                    "UPDATE entities SET summary=?1, aliases_json=?2, updated_at=?3 WHERE id=?4",
                    params![new_summary, merged_aliases, stats.now, canonical_id],
                )?;
                if should_replace_summary {
                    *stats.enriched += 1;
                }
                self.by_id.insert(
                    canonical_id.clone(),
                    (existing_name, new_summary, merged_aliases),
                );
            }
        } else {
            let merged_aliases = merge_aliases("[]", name, aliases);
            tx.execute(
                "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, updated_at)
                 VALUES(?1, 'person', 'work:main', ?2, ?3, ?4, ?5)",
                params![canonical_id, name.trim(), structured_summary, merged_aliases, stats.now],
            )?;
            *stats.created += 1;
            self.by_id.insert(
                canonical_id.clone(),
                (
                    name.trim().to_owned(),
                    structured_summary.to_owned(),
                    merged_aliases,
                ),
            );
        }

        for k in lookup_keys {
            let entry = self.by_norm.entry(k).or_default();
            if !entry.contains(&canonical_id) {
                entry.push(canonical_id.clone());
            }
        }
        Ok(canonical_id)
    }
}

fn ensure_org_entity_and_edge(
    tx: &rusqlite::Transaction<'_>,
    person_entity_id: &str,
    org_name: &str,
    now: &str,
    source_tag: &str,
) -> Result<bool, StoreError> {
    let org = org_name.trim();
    if org.is_empty() {
        return Ok(false);
    }
    let existing_org_id: Option<String> = tx
        .query_row(
            "SELECT id FROM entities WHERE kind='org' AND (lower(name)=lower(?1) OR id=?2) LIMIT 1",
            params![org, format!("ent:org:{}", slugify_id(org))],
            |r| r.get(0),
        )
        .optional()?;
    let org_id = match existing_org_id {
        Some(id) => id,
        None => {
            let id = format!("ent:org:{}", slugify_id(org));
            let aliases = serde_json::to_string(&vec![org]).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT OR IGNORE INTO entities(id, kind, domain, name, summary, aliases_json, updated_at)
                 VALUES(?1, 'org', 'work:main', ?2, ?3, ?4, ?5)",
                params![id, org, format!("组织/部门（{source_tag}）"), aliases, now],
            )?;
            id
        }
    };
    let meta = serde_json::json!({
        "visibility": "standard",
        "source": source_tag,
    })
    .to_string();
    tx.execute(
        "INSERT INTO relations(src, dst, rel, weight, confidence, evidence_quote, meta_json, first_seen, last_seen)
         VALUES(?1, ?2, 'belongs_to', 1.0, 'observed', ?3, ?4, ?5, ?5)
         ON CONFLICT(src, dst, rel) DO UPDATE SET
           last_seen = excluded.last_seen,
           confidence = CASE WHEN relations.confidence='curated' THEN 'curated' ELSE excluded.confidence END",
        params![person_entity_id, org_id, format!("work roster ({source_tag})"), meta, now],
    )?;
    Ok(true)
}

fn upsert_project_role_edge(
    tx: &rusqlite::Transaction<'_>,
    person_entity_id: &str,
    project_entity_id: &str,
    role_kind: &str,
    now: &str,
    source_tag: &str,
) -> Result<bool, StoreError> {
    if person_entity_id.trim().is_empty() || project_entity_id.trim().is_empty() {
        return Ok(false);
    }
    let rel = if role_kind == "owner" {
        "owns_project"
    } else {
        "role_in"
    };
    let meta = serde_json::json!({
        "visibility": "standard",
        "role": role_kind,
        "source": source_tag,
    })
    .to_string();
    tx.execute(
        "INSERT INTO relations(src, dst, rel, weight, confidence, evidence_quote, meta_json, first_seen, last_seen)
         VALUES(?1, ?2, ?3, 1.0, 'observed', ?4, ?5, ?6, ?6)
         ON CONFLICT(src, dst, rel) DO UPDATE SET
           last_seen = excluded.last_seen,
           meta_json = CASE WHEN relations.confidence='curated' THEN relations.meta_json ELSE excluded.meta_json END",
        params![
            person_entity_id,
            project_entity_id,
            rel,
            format!("staffing role: {role_kind}"),
            meta,
            now
        ],
    )?;
    Ok(true)
}

/// Resolves a staffing project strictly by explicit map (`code_map` / `name_map`) or exact
/// `project_code` / exact entity name match. Never uses fuzzy string similarity to avoid cross-talk.
fn resolve_project_entity_exact(
    tx: &rusqlite::Transaction<'_>,
    project_name: &str,
    project_code: Option<&str>,
    map_cfg: Option<&StaffingProjectMapConfig>,
) -> Result<Option<String>, StoreError> {
    let pname = project_name.trim();
    let pcode = project_code.map(str::trim).filter(|s| !s.is_empty());

    if let Some(cfg) = map_cfg {
        if let Some(code) = pcode
            && let Some(eid) = cfg.code_map.get(code).or_else(|| {
                cfg.code_map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(code))
                    .map(|(_, v)| v)
            })
        {
            return Ok(Some(eid.clone()));
        }
        if let Some(eid) = cfg.name_map.get(pname) {
            return Ok(Some(eid.clone()));
        }
    }

    // Exact lookup against existing work project entities by code or exact name/alias.
    let mut stmt = tx.prepare(
        "SELECT id, name, aliases_json FROM entities WHERE kind='project' AND domain LIKE 'work%'",
    )?;
    let projects = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if let Some(code) = pcode {
        let code_low = code.to_ascii_lowercase();
        for (id, name, aliases_json) in &projects {
            if id.to_ascii_lowercase().ends_with(&format!(":{code_low}"))
                || name.to_ascii_lowercase().contains(&code_low)
            {
                return Ok(Some(id.clone()));
            }
            let aliases: Vec<String> = serde_json::from_str(aliases_json).unwrap_or_default();
            if aliases.iter().any(|a| a.eq_ignore_ascii_case(code)) {
                return Ok(Some(id.clone()));
            }
        }
    }

    let name_low = pname.to_lowercase();
    for (id, name, aliases_json) in &projects {
        if name.trim().to_lowercase() == name_low {
            return Ok(Some(id.clone()));
        }
        let aliases: Vec<String> = serde_json::from_str(aliases_json).unwrap_or_default();
        if aliases.iter().any(|a| a.trim().to_lowercase() == name_low) {
            return Ok(Some(id.clone()));
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Public Write APIs
// ---------------------------------------------------------------------------

/// Applies an authoritative work-domain roster baseline (`work-roster.yaml`) into
/// `work_people_roster` and back-feeds `entities` / `belongs_to` idempotently.
pub fn apply_work_roster(
    store: &Store,
    roster: &WorkRosterFile,
    source: &str,
) -> Result<RosterSyncReport, StoreError> {
    let now = now_iso_utc();
    let src = if source.trim().is_empty() {
        "work-roster"
    } else {
        source.trim()
    };
    store.transaction(|tx| {
        let mut pindex = PersonEntityIndex::load(tx)?;
        let mut report = RosterSyncReport {
            source: src.to_owned(),
            ..Default::default()
        };
        for entry in &roster.people {
            let name = entry.name.trim();
            if name.is_empty() {
                continue;
            }
            let pkey = normalize_person_key(name);
            if pkey.is_empty() {
                continue;
            }
            let status = normalize_employment_status(&entry.employment_status, &entry.leave_note);
            let tags: Vec<String> = entry
                .tags
                .iter()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
            let summary = build_structured_person_summary(
                &entry.org,
                &entry.dept,
                &entry.role_title,
                &status,
                &entry.leave_note,
                &tags,
            );
            let mut stats = ResolveStats {
                now: &now,
                created: &mut report.entities_created,
                enriched: &mut report.entities_enriched,
                merge_candidates: &mut report.merge_candidates,
            };
            let entity_id = pindex.resolve_or_create(
                tx,
                entry.entity_id.as_deref(),
                name,
                &entry.aliases,
                &summary,
                &mut stats,
            )?;

            let aliases_json = merge_aliases("[]", name, &entry.aliases);
            let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT INTO work_people_roster(
                   person_key, entity_id, name, aliases_json, org, dept, role_title,
                   employment_status, leave_note, tags_json, in_pool, source, updated_at
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
                 ON CONFLICT(person_key) DO UPDATE SET
                   entity_id = excluded.entity_id,
                   name = excluded.name,
                   aliases_json = excluded.aliases_json,
                   org = CASE WHEN excluded.org != '' THEN excluded.org ELSE work_people_roster.org END,
                   dept = CASE WHEN excluded.dept != '' THEN excluded.dept ELSE work_people_roster.dept END,
                   role_title = CASE WHEN excluded.role_title != '' THEN excluded.role_title ELSE work_people_roster.role_title END,
                   employment_status = excluded.employment_status,
                   leave_note = excluded.leave_note,
                   tags_json = CASE WHEN excluded.tags_json != '[]' THEN excluded.tags_json ELSE work_people_roster.tags_json END,
                   in_pool = MAX(work_people_roster.in_pool, excluded.in_pool),
                   source = excluded.source,
                   updated_at = excluded.updated_at",
                params![
                    pkey,
                    entity_id,
                    name,
                    aliases_json,
                    entry.org.trim(),
                    entry.dept.trim(),
                    entry.role_title.trim(),
                    status,
                    entry.leave_note.trim(),
                    tags_json,
                    i32::from(entry.in_pool),
                    src,
                    now
                ],
            )?;
            report.people_upserted += 1;

            let org_target = if !entry.dept.trim().is_empty() {
                entry.dept.trim()
            } else {
                entry.org.trim()
            };
            if ensure_org_entity_and_edge(tx, &entity_id, org_target, &now, src)? {
                report.org_edges_written += 1;
            }
        }
        Ok(report)
    })
}

/// Structural sanity check for incoming staffing snapshots (fail-closed).
pub fn validate_staffing_snapshot(payload: &StaffingSnapshotPayload) -> Result<(), String> {
    if SimpleDate::parse(&payload.week0).is_none() {
        return Err(format!(
            "invalid week0 date {:?} (expected YYYY-MM-DD)",
            payload.week0
        ));
    }
    if payload.people.is_empty() && payload.bookings.is_empty() && payload.projects.is_empty() {
        return Err("empty staffing snapshot: expected non-empty people/bookings/projects".into());
    }
    for (idx, p) in payload.people.iter().enumerate() {
        if p.name.trim().is_empty() {
            return Err(format!("people[{idx}].name is empty"));
        }
    }
    for (idx, b) in payload.bookings.iter().enumerate() {
        if b.person.trim().is_empty() || b.project.trim().is_empty() {
            return Err(format!("bookings[{idx}] missing person or project"));
        }
        let Some(start) = SimpleDate::parse(&b.start) else {
            return Err(format!("bookings[{idx}].start invalid: {:?}", b.start));
        };
        let Some(end) = SimpleDate::parse(&b.end) else {
            return Err(format!("bookings[{idx}].end invalid: {:?}", b.end));
        };
        if end < start {
            return Err(format!(
                "bookings[{idx}] end ({}) precedes start ({})",
                b.end, b.start
            ));
        }
        if !(0..=500).contains(&b.pct) {
            return Err(format!(
                "bookings[{idx}].pct out of range 0..=500: {}",
                b.pct
            ));
        }
    }
    for (idx, pr) in payload.projects.iter().enumerate() {
        if pr.name.trim().is_empty() {
            return Err(format!("projects[{idx}].name is empty"));
        }
    }
    Ok(())
}

/// Fail-closed ingestion of a normalized staffing snapshot.
///
/// If sanity validation fails, appends an `error` row in `work_staffing_runs` and returns
/// `Err(StoreError::Invalid(...))` WITHOUT touching any prior `ok` snapshot or roster data.
pub fn apply_staffing_snapshot(
    store: &Store,
    payload: &StaffingSnapshotPayload,
    map_cfg: Option<&StaffingProjectMapConfig>,
) -> Result<StaffingImportReport, StoreError> {
    let now = now_iso_utc();
    let source = if payload.source.trim().is_empty() {
        "staffing"
    } else {
        payload.source.trim()
    };
    let snapshot_at = if payload.snapshot_at.trim().is_empty() {
        now.clone()
    } else {
        payload.snapshot_at.trim().to_owned()
    };

    if let Err(reason) = validate_staffing_snapshot(payload) {
        let _ = store.transaction(|tx| {
            tx.execute(
                "INSERT INTO work_staffing_runs(
                   source, snapshot_at, week0, status, error, people_count, booking_count,
                   project_count, warnings_json, raw_snapshot_sha256, created_at
                 ) VALUES(?1,?2,?3,'error',?4,0,0,0,?5,?6,?7)",
                params![
                    source,
                    snapshot_at,
                    payload.week0.trim(),
                    reason,
                    serde_json::to_string(&payload.warnings).unwrap_or_else(|_| "[]".into()),
                    payload.raw_snapshot_sha256.trim(),
                    now
                ],
            )?;
            prune_old_runs(tx)?;
            Ok(())
        });
        return Err(StoreError::Invalid(format!(
            "staffing snapshot rejected (fail-closed): {reason}"
        )));
    }

    store.transaction(|tx| {
        let warnings_json =
            serde_json::to_string(&payload.warnings).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "INSERT INTO work_staffing_runs(
               source, snapshot_at, week0, status, error, people_count, booking_count,
               project_count, warnings_json, raw_snapshot_sha256, created_at
             ) VALUES(?1,?2,?3,'ok','',?4,?5,?6,?7,?8,?9)",
            params![
                source,
                snapshot_at,
                payload.week0.trim(),
                payload.people.len() as i64,
                payload.bookings.len() as i64,
                payload.projects.len() as i64,
                warnings_json,
                payload.raw_snapshot_sha256.trim(),
                now
            ],
        )?;
        let run_id = tx.last_insert_rowid();

        let mut report = StaffingImportReport {
            run_id,
            status: "ok".to_owned(),
            source: source.to_owned(),
            snapshot_at: snapshot_at.clone(),
            week0: payload.week0.trim().to_owned(),
            warnings: payload.warnings.clone(),
            ..Default::default()
        };

        let mut pindex = PersonEntityIndex::load(tx)?;
        let mut person_entity_by_key: HashMap<String, String> = HashMap::new();

        // 1. Upsert pool people into work_people_roster + back-feed ontology person entities.
        for p in &payload.people {
            let name = p.name.trim();
            let pkey = normalize_person_key(name);
            if pkey.is_empty() {
                continue;
            }
            let leave_note = p.leave.as_deref().unwrap_or("").trim();
            let status = normalize_employment_status(
                p.employment_status.as_deref().unwrap_or(""),
                leave_note,
            );
            let tags: Vec<String> = p
                .tags
                .iter()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
            let summary = build_structured_person_summary(
                &p.org,
                &p.dept,
                &p.role_title,
                &status,
                leave_note,
                &tags,
            );
            let mut stats = ResolveStats {
                now: &now,
                created: &mut report.entities_created,
                enriched: &mut report.entities_enriched,
                merge_candidates: &mut report.merge_candidates,
            };
            let entity_id = pindex.resolve_or_create(
                tx,
                None,
                name,
                &p.aliases,
                &summary,
                &mut stats,
            )?;
            person_entity_by_key.insert(pkey.clone(), entity_id.clone());

            let aliases_json = merge_aliases("[]", name, &p.aliases);
            let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT INTO work_people_roster(
                   person_key, entity_id, name, aliases_json, org, dept, role_title,
                   employment_status, leave_note, tags_json, in_pool, source, updated_at
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
                 ON CONFLICT(person_key) DO UPDATE SET
                   entity_id = excluded.entity_id,
                   name = excluded.name,
                   aliases_json = CASE WHEN excluded.aliases_json != '[]' THEN excluded.aliases_json ELSE work_people_roster.aliases_json END,
                   org = CASE WHEN excluded.org != '' THEN excluded.org ELSE work_people_roster.org END,
                   dept = CASE WHEN excluded.dept != '' THEN excluded.dept ELSE work_people_roster.dept END,
                   role_title = CASE WHEN excluded.role_title != '' THEN excluded.role_title ELSE work_people_roster.role_title END,
                   employment_status = CASE WHEN work_people_roster.employment_status = 'offboarded' THEN 'offboarded' ELSE excluded.employment_status END,
                   leave_note = excluded.leave_note,
                   tags_json = CASE WHEN excluded.tags_json != '[]' THEN excluded.tags_json ELSE work_people_roster.tags_json END,
                   in_pool = excluded.in_pool,
                   source = excluded.source,
                   updated_at = excluded.updated_at",
                params![
                    pkey,
                    entity_id,
                    name,
                    aliases_json,
                    p.org.trim(),
                    p.dept.trim(),
                    p.role_title.trim(),
                    status,
                    leave_note,
                    tags_json,
                    i32::from(p.in_pool),
                    source,
                    now
                ],
            )?;
            report.people_upserted += 1;

            let org_target = if !p.dept.trim().is_empty() {
                p.dept.trim()
            } else {
                p.org.trim()
            };
            if ensure_org_entity_and_edge(tx, &entity_id, org_target, &now, source)? {
                report.org_edges_written += 1;
            }
        }

        // 2. Resolve projects strictly by exact map / code / exact name & persist.
        let mut proj_entity_by_name: HashMap<String, String> = HashMap::new();
        let mut proj_code_by_name: HashMap<String, String> = HashMap::new();
        let mut unmapped_set: BTreeSet<String> = BTreeSet::new();

        // Group explicit posts by project.
        let mut posts_by_proj: HashMap<String, BTreeMap<String, Vec<String>>> = HashMap::new();
        for post in &payload.posts {
            let role = normalize_role_kind(&post.kind);
            let person = post.person.trim().to_owned();
            if person.is_empty() || post.project.trim().is_empty() {
                continue;
            }
            let entry = posts_by_proj
                .entry(post.project.trim().to_owned())
                .or_default()
                .entry(role)
                .or_default();
            if !entry.contains(&person) {
                entry.push(person);
            }
        }

        for pr in &payload.projects {
            let pname = pr.name.trim();
            let pcode = pr.code.as_deref().map(str::trim).unwrap_or("");
            if !pcode.is_empty() {
                proj_code_by_name.insert(pname.to_owned(), pcode.to_owned());
            }
            let resolved = resolve_project_entity_exact(
                tx,
                pname,
                if pcode.is_empty() { None } else { Some(pcode) },
                map_cfg,
            )?;
            let proj_eid = match resolved {
                Some(eid) => {
                    report.mapped_projects += 1;
                    proj_entity_by_name.insert(pname.to_owned(), eid.clone());
                    eid
                }
                None => {
                    unmapped_set.insert(if pcode.is_empty() {
                        pname.to_owned()
                    } else {
                        format!("{pcode} · {pname}")
                    });
                    String::new()
                }
            };
            let mut posts_map = posts_by_proj.remove(pname).unwrap_or_default();
            if let Some(own) = pr.owner.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let v = posts_map.entry("owner".to_owned()).or_default();
                if !v.iter().any(|x| x == own) {
                    v.push(own.to_owned());
                }
            }
            if let Some(arch) = pr.architect.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let v = posts_map.entry("architect".to_owned()).or_default();
                if !v.iter().any(|x| x == arch) {
                    v.push(arch.to_owned());
                }
            }
            if let Some(bkp) = pr.backup.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let v = posts_map.entry("backup".to_owned()).or_default();
                if !v.iter().any(|x| x == bkp) {
                    v.push(bkp.to_owned());
                }
            }
            let posts_json = serde_json::to_string(&posts_map).unwrap_or_else(|_| "{}".into());

            tx.execute(
                "INSERT INTO work_staffing_projects(
                   run_id, project_name, project_code, project_entity_id,
                   owner, architect, backup, people_now, effort_now, pw_ahead, pw_past, posts_json
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    run_id,
                    pname,
                    pcode,
                    proj_eid,
                    pr.owner.as_deref().unwrap_or("").trim(),
                    pr.architect.as_deref().unwrap_or("").trim(),
                    pr.backup.as_deref().unwrap_or("").trim(),
                    pr.people_now,
                    pr.effort_now,
                    pr.pw_ahead,
                    pr.pw_past,
                    posts_json
                ],
            )?;
            report.projects_written += 1;

            // Back-feed explicit project role anchors (`owns_project` / `role_in`) into ontology.
            if !proj_eid.is_empty() {
                for (role_kind, people) in &posts_map {
                    for person_name in people {
                        let pk = normalize_person_key(person_name);
                        if pk.is_empty() {
                            continue;
                        }
                        let peid = if let Some(existing) = person_entity_by_key.get(&pk) {
                            existing.clone()
                        } else {
                            let mut stats = ResolveStats {
                                now: &now,
                                created: &mut report.entities_created,
                                enriched: &mut report.entities_enriched,
                                merge_candidates: &mut report.merge_candidates,
                            };
                            let created_id = pindex.resolve_or_create(
                                tx,
                                None,
                                person_name,
                                &[],
                                &format!("项目角色: {role_kind}"),
                                &mut stats,
                            )?;
                            person_entity_by_key.insert(pk, created_id.clone());
                            created_id
                        };
                        if upsert_project_role_edge(tx, &peid, &proj_eid, role_kind, &now, source)?
                        {
                            report.role_edges_written += 1;
                        }
                    }
                }
            }
        }

        // 3. Persist bookings.
        for b in &payload.bookings {
            let pname = b.person.trim();
            let pkey = normalize_person_key(pname);
            let proj_name = b.project.trim();
            let pcode = b
                .project_code
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| proj_code_by_name.get(proj_name).cloned())
                .unwrap_or_default();
            let proj_eid = if let Some(eid) = proj_entity_by_name.get(proj_name) {
                eid.clone()
            } else if let Some(eid) = resolve_project_entity_exact(
                tx,
                proj_name,
                if pcode.is_empty() { None } else { Some(&pcode) },
                map_cfg,
            )? {
                proj_entity_by_name.insert(proj_name.to_owned(), eid.clone());
                eid
            } else {
                String::new()
            };
            let sdate = SimpleDate::parse(&b.start).expect("validated above");
            let edate = SimpleDate::parse(&b.end).expect("validated above");
            let weeks = b
                .weeks
                .unwrap_or_else(|| weeks_touched(sdate, edate) as i32)
                .max(1);
            let status = normalize_booking_status(&b.status);
            tx.execute(
                "INSERT INTO work_staffing_bookings(
                   run_id, person_key, person_name, project_name, project_code, project_entity_id,
                   start_date, end_date, weeks, pct, status, booker
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    run_id,
                    pkey,
                    pname,
                    proj_name,
                    pcode,
                    proj_eid,
                    sdate.format(),
                    edate.format(),
                    weeks,
                    b.pct,
                    status,
                    b.booker.as_deref().unwrap_or("").trim()
                ],
            )?;
            report.bookings_written += 1;
        }

        report.unmapped_projects = unmapped_set.into_iter().collect();
        prune_old_runs(tx)?;
        Ok(report)
    })
}

fn prune_old_runs(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(
        "DELETE FROM work_staffing_runs WHERE status='ok' AND id NOT IN (
           SELECT id FROM work_staffing_runs WHERE status='ok' ORDER BY id DESC LIMIT ?1
         )",
        params![KEEP_OK_RUNS as i64],
    )?;
    tx.execute(
        "DELETE FROM work_staffing_runs WHERE status='error' AND id NOT IN (
           SELECT id FROM work_staffing_runs WHERE status='error' ORDER BY id DESC LIMIT ?1
         )",
        params![KEEP_ERROR_RUNS as i64],
    )?;
    tx.execute(
        "DELETE FROM work_staffing_bookings WHERE run_id NOT IN (SELECT id FROM work_staffing_runs)",
        [],
    )?;
    tx.execute(
        "DELETE FROM work_staffing_projects WHERE run_id NOT IN (SELECT id FROM work_staffing_runs)",
        [],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Read-only query helpers (OS read-only connection safe)
// ---------------------------------------------------------------------------

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn load_latest_run(conn: &Connection, status: &str) -> Result<Option<StaffingRunMeta>, StoreError> {
    if !table_exists(conn, "work_staffing_runs") {
        return Ok(None);
    }
    conn.query_row(
        "SELECT id, source, snapshot_at, week0, status, error, people_count, booking_count,
                project_count, warnings_json, created_at
         FROM work_staffing_runs
         WHERE status=?1
         ORDER BY id DESC LIMIT 1",
        [status],
        |r| {
            let warnings_raw: String = r.get(9)?;
            Ok(StaffingRunMeta {
                id: r.get(0)?,
                source: r.get(1)?,
                snapshot_at: r.get(2)?,
                week0: r.get(3)?,
                status: r.get(4)?,
                error: r.get(5)?,
                people_count: r.get::<_, i64>(6)?.max(0) as usize,
                booking_count: r.get::<_, i64>(7)?.max(0) as usize,
                project_count: r.get::<_, i64>(8)?.max(0) as usize,
                warnings: serde_json::from_str(&warnings_raw).unwrap_or_default(),
                created_at: r.get(10)?,
            })
        },
    )
    .optional()
    .map_err(StoreError::from)
}

#[derive(Debug, Clone)]
struct RosterRow {
    person_key: String,
    entity_id: String,
    org: String,
    dept: String,
    role_title: String,
    employment_status: String,
    leave_note: String,
    tags: Vec<String>,
    in_pool: bool,
}

#[derive(Debug, Clone)]
struct BookingRow {
    person_key: String,
    person_name: String,
    project_name: String,
    project_entity_id: String,
    start: SimpleDate,
    end: SimpleDate,
    pct: i32,
    status: String,
}

#[derive(Debug, Clone)]
struct ProjectRow {
    project_name: String,
    project_code: String,
    project_entity_id: String,
    owner: String,
    architect: String,
    backup: String,
    posts: BTreeMap<String, Vec<String>>,
}

fn load_roster_rows(conn: &Connection) -> Result<Vec<RosterRow>, StoreError> {
    if !table_exists(conn, "work_people_roster") {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT person_key, entity_id, org, dept, role_title,
                employment_status, leave_note, tags_json, in_pool
         FROM work_people_roster",
    )?;
    let rows = stmt
        .query_map([], |r| {
            let tags_raw: String = r.get(7)?;
            Ok(RosterRow {
                person_key: r.get(0)?,
                entity_id: r.get(1)?,
                org: r.get(2)?,
                dept: r.get(3)?,
                role_title: r.get(4)?,
                employment_status: r.get(5)?,
                leave_note: r.get(6)?,
                tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
                in_pool: r.get::<_, i32>(8)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn load_bookings_for_run(conn: &Connection, run_id: i64) -> Result<Vec<BookingRow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT person_key, person_name, project_name, project_entity_id,
                start_date, end_date, pct, status
         FROM work_staffing_bookings
         WHERE run_id=?1",
    )?;
    let mut out = Vec::new();
    let iter = stmt.query_map([run_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, i32>(6)?,
            r.get::<_, String>(7)?,
        ))
    })?;
    for row in iter {
        let (pk, pname, proj, peid, s, e, pct, status) = row?;
        let (Some(start), Some(end)) = (SimpleDate::parse(&s), SimpleDate::parse(&e)) else {
            continue;
        };
        out.push(BookingRow {
            person_key: pk,
            person_name: pname,
            project_name: proj,
            project_entity_id: peid,
            start,
            end,
            pct,
            status,
        });
    }
    Ok(out)
}

fn load_projects_for_run(conn: &Connection, run_id: i64) -> Result<Vec<ProjectRow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT project_name, project_code, project_entity_id, owner, architect, backup, posts_json
         FROM work_staffing_projects
         WHERE run_id=?1",
    )?;
    let rows = stmt
        .query_map([run_id], |r| {
            let posts_raw: String = r.get(6)?;
            Ok(ProjectRow {
                project_name: r.get(0)?,
                project_code: r.get(1)?,
                project_entity_id: r.get(2)?,
                owner: r.get(3)?,
                architect: r.get(4)?,
                backup: r.get(5)?,
                posts: serde_json::from_str(&posts_raw).unwrap_or_default(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Preloaded per-person work profile + staffing workload index for fast directory/card enrichment.
pub struct WorkPeopleEnrichmentIndex {
    profiles_by_entity: HashMap<String, PersonWorkProfile>,
    profiles_by_key: HashMap<String, PersonWorkProfile>,
    staffing_by_entity: HashMap<String, PersonStaffingSummary>,
    staffing_by_key: HashMap<String, PersonStaffingSummary>,
}

impl WorkPeopleEnrichmentIndex {
    pub fn load(conn: &Connection, today_opt: Option<&str>) -> Result<Self, StoreError> {
        let mut idx = Self {
            profiles_by_entity: HashMap::new(),
            profiles_by_key: HashMap::new(),
            staffing_by_entity: HashMap::new(),
            staffing_by_key: HashMap::new(),
        };
        let roster = load_roster_rows(conn)?;
        let latest_ok = load_latest_run(conn, "ok")?;
        if roster.is_empty() && latest_ok.is_none() {
            return Ok(idx);
        }

        let anchor = today_opt
            .and_then(SimpleDate::parse)
            .or_else(|| latest_ok.as_ref().and_then(|r| SimpleDate::parse(&r.week0)))
            .unwrap_or_else(today_utc_date);
        let weeks = week_range(anchor, DEFAULT_HORIZON_WEEKS);

        let mut roles_by_key: HashMap<String, Vec<PersonProjectRole>> = HashMap::new();
        let mut bookings_by_key: HashMap<String, Vec<BookingRow>> = HashMap::new();
        if let Some(ref run) = latest_ok {
            for b in load_bookings_for_run(conn, run.id)? {
                bookings_by_key
                    .entry(b.person_key.clone())
                    .or_default()
                    .push(b);
            }
            for pr in load_projects_for_run(conn, run.id)? {
                let peid = if pr.project_entity_id.is_empty() {
                    None
                } else {
                    Some(pr.project_entity_id.clone())
                };
                for (role, people) in &pr.posts {
                    for pname in people {
                        let pk = normalize_person_key(pname);
                        if pk.is_empty() {
                            continue;
                        }
                        let list = roles_by_key.entry(pk).or_default();
                        let entry = PersonProjectRole {
                            role: role.clone(),
                            project: pr.project_name.clone(),
                            project_entity_id: peid.clone(),
                        };
                        if !list.contains(&entry) {
                            list.push(entry);
                        }
                    }
                }
            }
        }

        let mut roster_by_key: HashMap<String, RosterRow> = HashMap::new();
        for r in roster {
            roster_by_key.insert(r.person_key.clone(), r);
        }

        // Build work profiles for all roster members.
        for (pk, r) in &roster_by_key {
            let profile = PersonWorkProfile {
                org: r.org.clone(),
                dept: r.dept.clone(),
                role_title: r.role_title.clone(),
                employment_status: r.employment_status.clone(),
                leave_note: r.leave_note.clone(),
                tags: r.tags.clone(),
                in_pool: r.in_pool,
                project_roles: roles_by_key.get(pk).cloned().unwrap_or_default(),
            };
            if !r.entity_id.is_empty() {
                idx.profiles_by_entity
                    .insert(r.entity_id.clone(), profile.clone());
            }
            idx.profiles_by_key.insert(pk.clone(), profile);
        }

        // Build staffing summaries when a valid staffing run exists.
        if let Some(ref run) = latest_ok {
            let mut all_keys: BTreeSet<String> = bookings_by_key.keys().cloned().collect();
            for (pk, r) in &roster_by_key {
                if r.in_pool || r.employment_status == "on_leave" {
                    all_keys.insert(pk.clone());
                }
            }
            for pk in all_keys {
                let r = roster_by_key.get(&pk);
                let on_leave = r.is_some_and(|x| x.employment_status == "on_leave");
                let person_bookings = bookings_by_key.get(&pk);
                let mut week_summaries = Vec::with_capacity(weeks.len());
                for &w in &weeks {
                    let mut slots = Vec::new();
                    if let Some(bs) = person_bookings {
                        for b in bs {
                            if week_covers(b.start, b.end, w) {
                                slots.push(PersonProjectSlot {
                                    project: b.project_name.clone(),
                                    project_entity_id: if b.project_entity_id.is_empty() {
                                        None
                                    } else {
                                        Some(b.project_entity_id.clone())
                                    },
                                    pct: b.pct,
                                    status: b.status.clone(),
                                });
                            }
                        }
                    }
                    let total_pct: i32 = slots.iter().map(|s| s.pct).sum();
                    let confirmed_pct: i32 = slots
                        .iter()
                        .filter(|s| s.status == "confirmed")
                        .map(|s| s.pct)
                        .sum();
                    let pending_pct: i32 = slots
                        .iter()
                        .filter(|s| s.status == "pending")
                        .map(|s| s.pct)
                        .sum();
                    let locks = slots.len();
                    let overloaded =
                        total_pct > FULL_ALLOCATION_PCT || locks >= MAX_CONCURRENT_LOCKS;
                    week_summaries.push(WeekLoadSummary {
                        week: w.format(),
                        total_pct,
                        confirmed_pct,
                        pending_pct,
                        locks,
                        overloaded,
                        slots,
                    });
                }
                let now_w = &week_summaries[0];
                let over_weeks_count = week_summaries.iter().filter(|w| w.overloaded).count();
                let summary = PersonStaffingSummary {
                    snapshot_at: run.snapshot_at.clone(),
                    week0: weeks[0].format(),
                    this_week_pct: now_w.total_pct,
                    this_week_confirmed_pct: now_w.confirmed_pct,
                    this_week_pending_pct: now_w.pending_pct,
                    this_week_fte: (now_w.total_pct as f64) / 100.0,
                    concurrent_locks: now_w.locks,
                    idle: !on_leave && now_w.total_pct == 0 && now_w.locks == 0,
                    overloaded: now_w.overloaded,
                    overloaded_any_week: over_weeks_count > 0,
                    over_weeks_count,
                    on_leave,
                    active_projects: now_w.slots.clone(),
                    weeks: week_summaries,
                };
                if let Some(rr) = r
                    && !rr.entity_id.is_empty()
                {
                    idx.staffing_by_entity
                        .insert(rr.entity_id.clone(), summary.clone());
                }
                idx.staffing_by_key.insert(pk, summary);
            }
        }

        Ok(idx)
    }

    pub fn work_profile(
        &self,
        entity_id: &str,
        name: &str,
        aliases: &[String],
    ) -> Option<PersonWorkProfile> {
        if let Some(p) = self.profiles_by_entity.get(entity_id) {
            return Some(p.clone());
        }
        let nk = normalize_person_key(name);
        if let Some(p) = self.profiles_by_key.get(&nk) {
            return Some(p.clone());
        }
        for a in aliases {
            let ak = normalize_person_key(a);
            if let Some(p) = self.profiles_by_key.get(&ak) {
                return Some(p.clone());
            }
        }
        None
    }

    pub fn staffing(
        &self,
        entity_id: &str,
        name: &str,
        aliases: &[String],
    ) -> Option<PersonStaffingSummary> {
        if let Some(s) = self.staffing_by_entity.get(entity_id) {
            return Some(s.clone());
        }
        let nk = normalize_person_key(name);
        if let Some(s) = self.staffing_by_key.get(&nk) {
            return Some(s.clone());
        }
        for a in aliases {
            let ak = normalize_person_key(a);
            if let Some(s) = self.staffing_by_key.get(&ak) {
                return Some(s.clone());
            }
        }
        None
    }
}

/// Computes staffing summary + anomaly alerts for a single project (matched by `entity_id`,
/// `project_code`, or exact project name). Used by `ut_context_pack` and `kb_entity`.
pub fn load_project_staffing_context(
    conn: &Connection,
    entity_id: Option<&str>,
    topic_or_name: &str,
    today_opt: Option<&str>,
) -> Result<Option<ProjectStaffingContext>, StoreError> {
    let Some(run) = load_latest_run(conn, "ok")? else {
        return Ok(None);
    };
    let projects = load_projects_for_run(conn, run.id)?;
    let bookings = load_bookings_for_run(conn, run.id)?;
    let roster = load_roster_rows(conn)?;
    let roster_by_key: HashMap<String, RosterRow> = roster
        .into_iter()
        .map(|r| (r.person_key.clone(), r))
        .collect();

    let target_eid = entity_id.map(str::trim).filter(|s| !s.is_empty());
    let target_name_low = topic_or_name.trim().to_lowercase();

    // Match project record(s) strictly by entity_id first, then code, then exact/contained name.
    let matched_proj: Option<&ProjectRow> = target_eid
        .and_then(|eid| projects.iter().find(|p| p.project_entity_id == eid))
        .or_else(|| {
            if target_name_low.is_empty() {
                return None;
            }
            projects.iter().find(|p| {
                (!p.project_code.is_empty()
                    && p.project_code.to_ascii_lowercase() == target_name_low)
                    || p.project_name.to_lowercase() == target_name_low
            })
        });

    let matched_bookings: Vec<&BookingRow> = if let Some(pr) = matched_proj {
        bookings
            .iter()
            .filter(|b| {
                (!pr.project_entity_id.is_empty() && b.project_entity_id == pr.project_entity_id)
                    || b.project_name == pr.project_name
            })
            .collect()
    } else if let Some(eid) = target_eid {
        bookings
            .iter()
            .filter(|b| b.project_entity_id == eid)
            .collect()
    } else if !target_name_low.is_empty() {
        bookings
            .iter()
            .filter(|b| b.project_name.to_lowercase() == target_name_low)
            .collect()
    } else {
        Vec::new()
    };

    if matched_proj.is_none() && matched_bookings.is_empty() {
        return Ok(None);
    }

    let anchor = today_opt
        .and_then(SimpleDate::parse)
        .or_else(|| SimpleDate::parse(&run.week0))
        .unwrap_or_else(today_utc_date);
    let w0 = anchor.monday();

    // Precompute total this-week load per person across ALL projects to flag overloaded members.
    let mut person_total_pct: HashMap<String, i32> = HashMap::new();
    let mut person_total_locks: HashMap<String, usize> = HashMap::new();
    for b in &bookings {
        if week_covers(b.start, b.end, w0) {
            *person_total_pct.entry(b.person_key.clone()).or_insert(0) += b.pct;
            *person_total_locks.entry(b.person_key.clone()).or_insert(0) += 1;
        }
    }

    let mut members_this_week = Vec::new();
    let mut now_people_set = BTreeSet::new();
    let mut now_confirmed_pct = 0i32;
    let mut now_pending_pct = 0i32;
    let mut ahead_confirmed_pw = 0.0f64;
    let mut ahead_pending_pw = 0.0f64;
    let mut overloaded_names = BTreeSet::new();
    let mut pending_count = 0usize;

    for b in &matched_bookings {
        if b.end >= w0 {
            let eff_start = if b.start > w0 { b.start } else { w0 };
            let pw = weeks_touched(eff_start, b.end) * (b.pct as f64) / 100.0;
            if b.status == "pending" {
                ahead_pending_pw += pw;
                pending_count += 1;
            } else {
                ahead_confirmed_pw += pw;
            }
        }
        if week_covers(b.start, b.end, w0) {
            now_people_set.insert(b.person_key.clone());
            if b.status == "pending" {
                now_pending_pct += b.pct;
            } else {
                now_confirmed_pct += b.pct;
            }
            let tot = *person_total_pct.get(&b.person_key).unwrap_or(&0);
            let locks = *person_total_locks.get(&b.person_key).unwrap_or(&0);
            let is_over = tot > FULL_ALLOCATION_PCT || locks >= MAX_CONCURRENT_LOCKS;
            if is_over {
                overloaded_names.insert(b.person_name.clone());
            }
            let peid = roster_by_key
                .get(&b.person_key)
                .map(|r| r.entity_id.clone())
                .filter(|s| !s.is_empty());
            members_this_week.push(ProjectStaffingMember {
                person: b.person_name.clone(),
                entity_id: peid,
                pct: b.pct,
                status: b.status.clone(),
                overloaded: is_over,
            });
        }
    }
    members_this_week.sort_by(|a, b| b.pct.cmp(&a.pct).then_with(|| a.person.cmp(&b.person)));

    let mut alerts = Vec::new();
    if !overloaded_names.is_empty() {
        let names: Vec<String> = overloaded_names.into_iter().collect();
        alerts.push(ProjectStaffingAlert {
            code: "staffing_overloaded".to_owned(),
            severity: "warn".to_owned(),
            detail: format!(
                "{} overloaded this week (>100% or >=3 concurrent locks)",
                names.join(", ")
            ),
        });
    }
    if pending_count > 0 {
        alerts.push(ProjectStaffingAlert {
            code: "staffing_pending_bookings".to_owned(),
            severity: "info".to_owned(),
            detail: format!(
                "{pending_count} booking(s) still pending approval ({:.2} FTE this week / {:.1} pw ahead)",
                (now_pending_pct as f64) / 100.0,
                ahead_pending_pw
            ),
        });
    }

    // Check owner / architect against roster for offboarded or non-rostered anchor risk.
    if let Some(pr) = matched_proj
        && !roster_by_key.is_empty()
    {
        for (role_label, person_raw) in [("owner", pr.owner.as_str()), ("architect", pr.architect.as_str())] {
            let p = person_raw.trim();
            if p.is_empty() {
                continue;
            }
            let pk = normalize_person_key(p);
            match roster_by_key.get(&pk) {
                Some(r) if r.employment_status == "offboarded" => {
                    alerts.push(ProjectStaffingAlert {
                        code: "staffing_offboarded_owner".to_owned(),
                        severity: "warn".to_owned(),
                        detail: format!("project {role_label} '{p}' is marked offboarded in work roster"),
                    });
                }
                None => {
                    alerts.push(ProjectStaffingAlert {
                        code: "staffing_unrostered_owner".to_owned(),
                        severity: "info".to_owned(),
                        detail: format!("project {role_label} '{p}' is not present in work roster"),
                    });
                }
                _ => {}
            }
        }
    }

    let project_name = matched_proj
        .map(|p| p.project_name.clone())
        .or_else(|| matched_bookings.first().map(|b| b.project_name.clone()))
        .unwrap_or_else(|| topic_or_name.to_owned());
    let project_code = matched_proj
        .map(|p| p.project_code.clone())
        .filter(|s| !s.is_empty());
    let project_entity_id = matched_proj
        .map(|p| p.project_entity_id.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| target_eid.map(str::to_owned));

    Ok(Some(ProjectStaffingContext {
        project_name,
        project_code,
        project_entity_id,
        snapshot_at: run.snapshot_at,
        week0: w0.format(),
        owner: matched_proj
            .map(|p| p.owner.clone())
            .filter(|s| !s.is_empty()),
        architect: matched_proj
            .map(|p| p.architect.clone())
            .filter(|s| !s.is_empty()),
        backup: matched_proj
            .map(|p| p.backup.clone())
            .filter(|s| !s.is_empty()),
        now_people: now_people_set.len(),
        now_confirmed_fte: ((now_confirmed_pct as f64) / 100.0 * 100.0).round() / 100.0,
        now_pending_fte: ((now_pending_pct as f64) / 100.0 * 100.0).round() / 100.0,
        now_total_fte: (((now_confirmed_pct + now_pending_pct) as f64) / 100.0 * 100.0).round()
            / 100.0,
        ahead_confirmed_pw: (ahead_confirmed_pw * 10.0).round() / 10.0,
        ahead_pending_pw: (ahead_pending_pw * 10.0).round() / 10.0,
        members_this_week,
        alerts,
    }))
}

/// Lists staffing summaries for all projects in the latest successful staffing run,
/// sorted descending by this-week total FTE, ahead confirmed person-weeks, and name.
pub fn list_project_staffing_contexts(
    pool: &ReadPool,
    today_opt: Option<&str>,
) -> Result<Vec<ProjectStaffingContext>, StoreError> {
    let conn = pool.connection()?;
    let Some(run) = load_latest_run(&conn, "ok")? else {
        return Ok(Vec::new());
    };
    let projects = load_projects_for_run(&conn, run.id)?;
    let bookings = load_bookings_for_run(&conn, run.id)?;

    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    let mut targets: Vec<(Option<String>, String)> = Vec::new();
    for pr in &projects {
        if seen_names.insert(pr.project_name.clone()) {
            let eid = if pr.project_entity_id.is_empty() {
                None
            } else {
                Some(pr.project_entity_id.clone())
            };
            targets.push((eid, pr.project_name.clone()));
        }
    }
    for b in &bookings {
        if seen_names.insert(b.project_name.clone()) {
            let eid = if b.project_entity_id.is_empty() {
                None
            } else {
                Some(b.project_entity_id.clone())
            };
            targets.push((eid, b.project_name.clone()));
        }
    }

    let mut out = Vec::with_capacity(targets.len());
    for (eid, name) in targets {
        if let Some(ctx) =
            load_project_staffing_context(&conn, eid.as_deref(), &name, today_opt)?
        {
            out.push(ctx);
        }
    }
    out.sort_by(|a, b| {
        b.now_total_fte
            .partial_cmp(&a.now_total_fte)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.ahead_confirmed_pw
                    .partial_cmp(&a.ahead_confirmed_pw)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.project_name.cmp(&b.project_name))
    });
    Ok(out)
}

/// Read-only status summary of the work roster and latest staffing runs.
pub fn staffing_status(
    pool: &ReadPool,
    today_opt: Option<&str>,
) -> Result<StaffingStatusReport, StoreError> {
    let conn = pool.connection()?;
    let roster = load_roster_rows(&conn)?;
    let latest_ok = load_latest_run(&conn, "ok")?;
    let latest_err = load_latest_run(&conn, "error")?;
    let idx = WorkPeopleEnrichmentIndex::load(&conn, today_opt)?;

    let mut report = StaffingStatusReport {
        roster_count: roster.len(),
        pool_count: roster.iter().filter(|r| r.in_pool).count(),
        active_count: roster
            .iter()
            .filter(|r| r.employment_status == "active")
            .count(),
        on_leave_count: roster
            .iter()
            .filter(|r| r.employment_status == "on_leave")
            .count(),
        offboarded_count: roster
            .iter()
            .filter(|r| r.employment_status == "offboarded")
            .count(),
        latest_ok_run: latest_ok.clone(),
        latest_error_run: latest_err,
        ..Default::default()
    };

    for s in idx.staffing_by_key.values() {
        if s.idle {
            report.idle_this_week += 1;
        }
        if s.overloaded {
            report.overloaded_this_week += 1;
        }
    }
    if let Some(ref run) = latest_ok {
        report.pending_bookings = conn
            .query_row(
                "SELECT count(*) FROM work_staffing_bookings WHERE run_id=?1 AND status='pending'",
                [run.id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AccessScope;
    use crate::ontology::{entity_card, people_directory_filtered_with_policy};
    use crate::policy::ScopePolicy;

    fn sample_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:person:alice','person','work:main','Alice Chen','协作者（本体骨架抽取）','[\"Alice\"]','2026-12-01'),
                       ('ent:person:alice-dup','person','work:main','Alice','协作者（来源：feishu）','[\"Alice\"]','2026-12-01'),
                       ('ent:person:bob','person','work:main','Bob Wu','Curated Lead Architect','[\"Bob\"]','2026-12-01'),
                       ('ent:proj:harbor','project','work:project:harbor','Harbor FMS','Port fleet dispatch','[\"PRJ26001\"]','2026-12-01');",
                )?;
                Ok(())
            })
            .unwrap();
        (dir, store)
    }

    #[test]
    fn roster_and_staffing_enrich_placeholders_fail_closed_and_filter() {
        let (_dir, store) = sample_store();

        // 1. Sync work roster (includes an offboarded former owner).
        let roster = WorkRosterFile {
            version: 1,
            people: vec![
                WorkRosterEntry {
                    entity_id: Some("ent:person:alice".into()),
                    name: "Alice Chen".into(),
                    aliases: vec!["Alice".into(), "陈亚历".into()],
                    org: "Engineering".into(),
                    dept: "Dispatch Platform".into(),
                    role_title: "Staff Engineer".into(),
                    employment_status: "active".into(),
                    leave_note: String::new(),
                    tags: vec!["Rust".into(), "FMS".into()],
                    in_pool: true,
                },
                WorkRosterEntry {
                    entity_id: None,
                    name: "Carol Lin".into(),
                    aliases: vec![],
                    org: "Engineering".into(),
                    dept: "QA".into(),
                    role_title: "QA Lead".into(),
                    employment_status: "on_leave".into(),
                    leave_note: "年假".into(),
                    tags: vec!["Testing".into()],
                    in_pool: true,
                },
                WorkRosterEntry {
                    entity_id: None,
                    name: "Dave Former".into(),
                    aliases: vec![],
                    org: "Engineering".into(),
                    dept: "Legacy".into(),
                    role_title: "PM".into(),
                    employment_status: "offboarded".into(),
                    leave_note: String::new(),
                    tags: vec![],
                    in_pool: false,
                },
            ],
        };
        let rrep = apply_work_roster(&store, &roster, "test-roster").unwrap();
        assert_eq!(rrep.people_upserted, 3);
        assert!(rrep.entities_enriched >= 1);
        assert!(rrep.org_edges_written >= 3);
        // Duplicate alias `ent:person:alice-dup` detected as candidate without destructive delete.
        assert!(
            rrep.merge_candidates
                .iter()
                .any(|m| m.alias_id == "ent:person:alice-dup" && m.canonical_id == "ent:person:alice")
        );

        // 2. Apply valid staffing snapshot.
        let snap = StaffingSnapshotPayload {
            source: "test-board".into(),
            snapshot_at: "2026-12-26T10:00:00Z".into(),
            week0: "2026-12-21".into(),
            raw_snapshot_sha256: "abc123".into(),
            warnings: vec![],
            people: vec![
                StaffingPersonInput {
                    name: "Alice Chen".into(),
                    tags: vec!["Rust".into(), "FMS".into()],
                    in_pool: true,
                    ..Default::default()
                },
                StaffingPersonInput {
                    name: "Bob Wu".into(),
                    tags: vec!["Architecture".into()],
                    in_pool: true,
                    ..Default::default()
                },
                StaffingPersonInput {
                    name: "Carol Lin".into(),
                    leave: Some("年假".into()),
                    tags: vec!["Testing".into()],
                    in_pool: true,
                    ..Default::default()
                },
            ],
            bookings: vec![
                StaffingBookingInput {
                    person: "Alice Chen".into(),
                    project: "Harbor FMS".into(),
                    project_code: Some("PRJ26001".into()),
                    start: "2026-12-21".into(),
                    end: "2027-01-17".into(),
                    weeks: Some(4),
                    pct: 80,
                    status: "已确认".into(),
                    booker: Some("PM".into()),
                },
                StaffingBookingInput {
                    person: "Alice Chen".into(),
                    project: "Side Research".into(),
                    project_code: None,
                    start: "2026-12-21".into(),
                    end: "2026-12-27".into(),
                    weeks: Some(1),
                    pct: 50,
                    status: "审批中".into(),
                    booker: Some("PM".into()),
                },
            ],
            projects: vec![StaffingProjectInput {
                name: "Harbor FMS".into(),
                code: Some("PRJ26001".into()),
                owner: Some("Dave Former".into()),
                architect: Some("Bob Wu".into()),
                backup: Some("Alice Chen".into()),
                ..Default::default()
            }],
            posts: vec![],
        };
        let srep = apply_staffing_snapshot(&store, &snap, None).unwrap();
        assert_eq!(srep.status, "ok");
        assert_eq!(srep.mapped_projects, 1);
        assert_eq!(srep.bookings_written, 2);

        // 3. Corrupt snapshot must fail closed and preserve previous ok run.
        let bad = StaffingSnapshotPayload {
            source: "test-board".into(),
            week0: "not-a-date".into(),
            ..Default::default()
        };
        assert!(apply_staffing_snapshot(&store, &bad, None).is_err());

        let pool = store.read_pool().unwrap();
        let st = staffing_status(&pool, Some("2026-12-23")).unwrap();
        assert!(st.latest_ok_run.is_some());
        assert!(st.latest_error_run.is_some());
        assert_eq!(st.overloaded_this_week, 1); // Alice 80+50 = 130%
        assert_eq!(st.idle_this_week, 1); // Bob 0%
        assert_eq!(st.on_leave_count, 1); // Carol

        // 4. Curated summary on Bob was NOT clobbered; placeholder on Alice WAS replaced.
        let alice_card = entity_card(&pool, AccessScope::WorkOnly, "ent:person:alice", 20, true)
            .unwrap()
            .unwrap();
        assert!(!is_placeholder_person_summary(&alice_card.entity.summary));
        assert!(alice_card.staffing.as_ref().is_some_and(|s| s.overloaded));

        let bob_card = entity_card(&pool, AccessScope::WorkOnly, "ent:person:bob", 20, true)
            .unwrap()
            .unwrap();
        assert_eq!(bob_card.entity.summary, "Curated Lead Architect");

        // 5. Filtered kb_people queries answer idle / overloaded / on_leave / tag / project.
        let overloaded = people_directory_filtered_with_policy(
            &pool,
            AccessScope::WorkOnly,
            &ScopePolicy::default(),
            &PeopleDirectoryFilter {
                status: Some("overloaded"),
                today: Some("2026-12-23"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(overloaded.len(), 1);
        assert_eq!(overloaded[0].name, "Alice Chen");

        let idle = people_directory_filtered_with_policy(
            &pool,
            AccessScope::WorkOnly,
            &ScopePolicy::default(),
            &PeopleDirectoryFilter {
                status: Some("idle"),
                today: Some("2026-12-23"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(idle.len(), 1);
        assert_eq!(idle[0].name, "Bob Wu");

        let on_leave = people_directory_filtered_with_policy(
            &pool,
            AccessScope::WorkOnly,
            &ScopePolicy::default(),
            &PeopleDirectoryFilter {
                status: Some("on_leave"),
                today: Some("2026-12-23"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(on_leave.len(), 1);
        assert_eq!(on_leave[0].name, "Carol Lin");

        // 6. Project staffing context detects offboarded owner + overloaded member.
        let conn = pool.connection().unwrap();
        let pctx =
            load_project_staffing_context(&conn, Some("ent:proj:harbor"), "Harbor FMS", Some("2026-12-23"))
                .unwrap()
                .unwrap();
        assert_eq!(pctx.now_people, 1);
        assert!((pctx.now_confirmed_fte - 0.8).abs() < 1e-6);
        assert!(pctx.alerts.iter().any(|a| a.code == "staffing_overloaded"));
        assert!(
            pctx.alerts
                .iter()
                .any(|a| a.code == "staffing_offboarded_owner")
        );
    }
}
