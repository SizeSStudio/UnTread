//! Plain-text decision ledger (`ledger.jsonl`), read-only MCP proposal inbox (`inbox.ndjson`),
//! derived sidecar SQLite index (`ut-decisions.sqlite`), and `ut_context_pack` builder.
//!
//! Design invariants:
//! - Main `ut-kb.sqlite` stays Schema v5 untouched (zero impact on legacy `ut` or standby mirrors).
//! - `ut kb mcp` stays 100% OS-level `SQLITE_OPEN_READ_ONLY`: `ut_record_decision` only performs
//!   a bounded `O_APPEND` write to `inbox.ndjson` (tagged `trust = default_trust`, default `agent_proposed`).
//! - Single-writer `sync_decisions` drains `inbox.ndjson`, appends to `ledger.jsonl` (SoT), and
//!   updates `ut-decisions.sqlite` (standard non-contentless FTS5). Dropping `ut-decisions.sqlite`
//!   and calling `rebuild_from_ledger` restores 100% of decisions & calibrations without loss.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::model::AccessScope;
use crate::policy::{ScopePolicy, ScopeTable};
use crate::runtime_config::{CalibrationMode, DecisionTrust, UtRuntimeConfig};
use crate::search::{
    ClaimsQuery, ContextSearchOptions, cjk_tokens, claims_filtered_with_policy, estimate_tokens,
    search_for_context_pack,
};
use crate::store::{ReadPool, normalize_epoch_secs};

const MAX_INBOX_LINE_BYTES: usize = 4096;
const MAX_SNIPPET_CHARS: usize = 240;

#[derive(Debug, Error)]
pub enum DecisionError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("policy violation: {0}")]
    PolicyViolation(String),
    #[error("version conflict for decision_key {decision_key:?}: expected_version={expected_version}, current_version={current_version}")]
    VersionConflict {
        decision_key: String,
        expected_version: u64,
        current_version: u64,
    },
    #[error("rate limit exceeded: {count}/{limit} proposals in the last hour")]
    RateLimitExceeded { count: u32, limit: u32 },
    #[error("io error ({path}): {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("search error: {0}")]
    Search(String),
}

fn default_decision_version() -> u64 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DecisionInput {
    pub decision_key: Option<String>,
    pub topic: String,
    pub decision_text: String,
    pub visibility: String,
    pub domain: Option<String>,
    pub entity_id: Option<String>,
    pub kind: Option<String>,
    pub context_summary: Option<String>,
    pub rationale: Option<String>,
    pub expected_outcome: Option<String>,
    pub confidence: Option<f64>,
    pub revisit_at: Option<String>,
    pub source_agent: Option<String>,
    pub source_artifact: Option<String>,
    pub source_ref: Option<String>,
    pub supersedes_key: Option<String>,
    /// Optional optimistic-lock revision (`0` asserts create-if-absent; `N >= 1` asserts
    /// updating existing `decision_key` whose current ledger version is `N`, bumping to `N + 1`).
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecisionRecord {
    pub decision_key: String,
    pub topic: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub visibility: String,
    pub trust: String,
    pub kind: String,
    pub context_summary: String,
    pub decision_text: String,
    pub rationale: String,
    pub expected_outcome: String,
    pub confidence: f64,
    pub revisit_at: Option<String>,
    pub status: String,
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub supersedes_key: Option<String>,
    pub source_agent: String,
    pub source_artifact: Option<String>,
    pub source_ref: String,
    pub content_sha256: String,
    #[serde(default = "default_decision_version")]
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalibrationRecord {
    pub calibration_key: String,
    pub decision_key: String,
    pub calibrated_at: String,
    pub run_kind: String,
    pub verdict: String,
    pub observed_facts: String,
    pub lesson: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    pub model: String,
    pub owner_verified: bool,
    #[serde(default)]
    pub next_revisit_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "entry_type", rename_all = "snake_case")]
pub enum LedgerEntry {
    Decision(Box<DecisionRecord>),
    Calibration(Box<CalibrationRecord>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecisionConflictWarning {
    pub decision_key: String,
    pub conflicting_key: String,
    pub reason: String,
    pub conflicting_topic: String,
    pub conflicting_status: String,
    pub conflicting_text_preview: String,
    #[serde(default)]
    pub overlap_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecisionWithCalibration {
    #[serde(flatten)]
    pub decision: DecisionRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_calibration: Option<CalibrationRecord>,
    #[serde(default)]
    pub unconfirmed_proposal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_warnings: Vec<DecisionConflictWarning>,
}

#[derive(Debug, Clone, Default)]
pub struct RecallQuery<'a> {
    pub query: Option<&'a str>,
    pub entity_id: Option<&'a str>,
    pub domain: Option<&'a str>,
    pub status: Option<&'a str>,
    pub verdict: Option<&'a str>,
    pub due_before: Option<&'a str>,
    pub include_proposed: bool,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecordOutcome {
    pub status: String,
    pub decision_key: String,
    pub trust: String,
    pub content_sha256: String,
    #[serde(default = "default_decision_version")]
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued_to: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_warnings: Vec<DecisionConflictWarning>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RejectedProposal {
    pub decision_key: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<u64>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SyncReport {
    pub inbox_read: u64,
    pub accepted: u64,
    pub deduped: u64,
    pub rejected: u64,
    #[serde(default)]
    pub version_conflicts: u64,
    pub ledger_total: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected_proposals: Vec<RejectedProposal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_warnings: Vec<DecisionConflictWarning>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalibrationInput {
    pub decision_key: String,
    pub run_kind: String,
    pub verdict: String,
    pub observed_facts: String,
    #[serde(default)]
    pub lesson: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub owner_verified: bool,
    #[serde(default)]
    pub next_revisit_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ImportRevisitsReport {
    pub read: u64,
    pub imported: u64,
    pub skipped_existing: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ImportEventsReport {
    pub dry_run: bool,
    pub scanned: u64,
    pub imported: u64,
    pub skipped: u64,
    pub skipped_reasons: BTreeMap<String, u64>,
    pub by_agent: BTreeMap<String, u64>,
    pub by_visibility: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_trust: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct DropDecisionsReport {
    pub dry_run: bool,
    pub reason: String,
    pub dropped: Vec<String>,
    pub already_dropped: Vec<String>,
    pub dropped_count: u64,
    pub already_dropped_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PruneDecisionsReport {
    pub dry_run: bool,
    pub reason: String,
    pub dropped: Vec<String>,
    pub lowered_trust: Vec<String>,
    pub dropped_count: u64,
    pub lowered_trust_count: u64,
}

#[derive(Debug, Clone)]
pub struct ContextPackQuery<'a> {
    pub topic: &'a str,
    pub entity_id: Option<&'a str>,
    pub domain: Option<&'a str>,
    pub lookback_days: u64,
    pub token_budget: Option<i64>,
    pub include_decisions: bool,
    pub capture_queue_pending: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextGap {
    pub code: String,
    pub severity: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextPackResult {
    pub topic: String,
    pub entities: Vec<serde_json::Value>,
    pub claims: Vec<serde_json::Value>,
    pub recent_facts: Vec<serde_json::Value>,
    pub related_decisions: Vec<DecisionWithCalibration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_warnings: Vec<DecisionConflictWarning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staffing_summary: Option<crate::staffing::ProjectStaffingContext>,
    pub timeline: Vec<serde_json::Value>,
    pub completeness: ContextPackCompleteness,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextPackCompleteness {
    pub status: String,
    pub token_budget: i64,
    pub used_tokens: i64,
    pub half_life_days: f64,
    pub dropped_sections: Vec<String>,
    pub sentinel_redacted: u64,
    pub filtered_low_signal: usize,
    pub filtered_below_raw_threshold: usize,
    #[serde(default)]
    pub gaps: Vec<ContextGap>,
}

/// Deterministic normalized SHA-256 content hash (`sha256(lower(trim(topic))|trim(decision_text)|trim(expected_outcome))`).
pub fn decision_content_sha256(topic: &str, decision_text: &str, expected_outcome: &str) -> String {
    let payload = format!(
        "{}|{}|{}",
        topic.trim().to_lowercase(),
        decision_text.trim(),
        expected_outcome.trim()
    );
    let mut h = Sha256::new();
    h.update(payload.as_bytes());
    hex::encode(h.finalize())
}

/// High-risk credential / private-key subset guard (mirrors `scripts/leak-guard.sh` secrets ONLY;
/// intentionally does NOT block ordinary work emails or Feishu IDs).
pub fn contains_high_risk_secret(text: &str) -> bool {
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY") {
        return true;
    }
    let low = text.to_ascii_lowercase();
    if low.contains("magic-link#") || low.contains("bearer ") {
        return true;
    }
    for prefix in [
        "sk-ant-",
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "AKIA",
    ] {
        if let Some(pos) = text.find(prefix) {
            let tail = &text[pos + prefix.len()..];
            let alnum = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .count();
            if (prefix == "AKIA" && alnum >= 16)
                || (prefix == "sk-ant-" && alnum >= 10)
                || alnum >= 20
            {
                return true;
            }
        }
    }
    // Generic OpenAI-style `sk-<32+ alnum>`
    let mut rest = text;
    while let Some(idx) = rest.find("sk-") {
        let after = &rest[idx + 3..];
        let alnum = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .count();
        if alnum >= 32 {
            return true;
        }
        rest = after;
    }
    false
}

fn valid_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let Ok(y) = s[0..4].parse::<u32>() else {
        return false;
    };
    let Ok(m) = s[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(d) = s[8..10].parse::<u32>() else {
        return false;
    };
    (2000..=2199).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)
}

fn valid_decision_key(s: &str) -> bool {
    let len = s.len();
    (3..=80).contains(&len)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-' | '/' | '#'))
}

fn normalize_event_decision_key(event_id: i64, event_key: Option<&str>) -> String {
    let raw = event_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| event_id.to_string());
    let candidate = format!("evt:{raw}");
    if valid_decision_key(&candidate) {
        return candidate;
    }
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-' | '/' | '#') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let full = format!("evt:{sanitized}");
    if valid_decision_key(&full) {
        return full;
    }
    let mut h = Sha256::new();
    h.update(raw.as_bytes());
    let hash8 = &hex::encode(h.finalize())[..8];
    let prefix: String = sanitized.chars().take(67).collect();
    format!("evt:{prefix}:{hash8}")
}

fn normalize_event_ts(ts: &str) -> String {
    let s = ts.trim();
    if s.len() == 10 && valid_iso_date(s) {
        return format!("{s}T00:00:00Z");
    }
    if s.len() == 16
        && valid_iso_date(&s[..10])
        && matches!(s.as_bytes()[10], b' ' | b'T')
        && s.as_bytes()[13] == b':'
        && s[11..13].parse::<u32>().is_ok_and(|h| h <= 23)
        && s[14..16].parse::<u32>().is_ok_and(|m| m <= 59)
    {
        return format!("{}T{}:00Z", &s[..10], &s[11..16]);
    }
    if s.len() >= 19
        && valid_iso_date(&s[..10])
        && matches!(s.as_bytes()[10], b' ' | b'T')
        && parse_utc_iso_to_secs(s).is_some()
    {
        let tail = &s[11..];
        let has_tz = tail.ends_with('Z')
            || tail.ends_with('z')
            || tail.contains('+')
            || tail[8..].contains('-');
        return if has_tz {
            format!("{}T{tail}", &s[..10])
        } else {
            format!("{}T{tail}Z", &s[..10])
        };
    }
    now_utc_iso()
}

fn now_utc_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    epoch_secs_to_utc_iso(secs)
}

fn today_utc_date() -> String {
    now_utc_iso()[..10].to_owned()
}

fn add_days_to_iso_date(base_date: &str, days: u32) -> String {
    if !valid_iso_date(base_date) {
        return add_days_to_iso_date(&today_utc_date(), days);
    }
    let y: i64 = base_date[0..4].parse().unwrap_or(2026);
    let m: i64 = base_date[5..7].parse().unwrap_or(1);
    let d: i64 = base_date[8..10].parse().unwrap_or(1);
    let mut jdn = civil_to_days(y, m, d) + i64::from(days);
    if jdn < 0 {
        jdn = 0;
    }
    let (ny, nm, nd) = days_to_civil(jdn);
    format!("{ny:04}-{nm:02}-{nd:02}")
}

fn epoch_secs_to_utc_iso(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let (y, m, d) = days_to_civil(days);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn parse_utc_iso_to_secs(iso: &str) -> Option<i64> {
    let s = iso.trim();
    if s.len() < 10 || !valid_iso_date(&s[..10]) {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: i64 = s[5..7].parse().ok()?;
    let d: i64 = s[8..10].parse().ok()?;
    let days = civil_to_days(y, m, d);
    if s.len() >= 19 && (s.as_bytes()[10] == b'T' || s.as_bytes()[10] == b' ') {
        let hh: i64 = s[11..13].parse().ok()?;
        let mm: i64 = s[14..16].parse().ok()?;
        let ss: i64 = s[17..19].parse().ok()?;
        Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
    } else {
        Some(days * 86_400)
    }
}

// Howard Hinnant's civil calendar algorithms (no external chrono crate needed).
fn civil_to_days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_to_civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

fn validate_and_build_record(
    input: &DecisionInput,
    kb_pool: Option<&ReadPool>,
    policy: &ScopePolicy,
    trust: DecisionTrust,
    status_override: Option<&str>,
) -> Result<DecisionRecord, DecisionError> {
    validate_and_build_record_at(input, kb_pool, policy, trust, status_override, None)
}

fn validate_and_build_record_at(
    input: &DecisionInput,
    kb_pool: Option<&ReadPool>,
    policy: &ScopePolicy,
    trust: DecisionTrust,
    status_override: Option<&str>,
    timestamp_override: Option<&str>,
) -> Result<DecisionRecord, DecisionError> {
    let topic = input.topic.trim();
    let topic_len = topic.chars().count();
    if !(2..=120).contains(&topic_len) {
        return Err(DecisionError::InvalidInput(
            "topic length must be between 2 and 120 chars".into(),
        ));
    }
    let decision_text = input.decision_text.trim();
    let dec_len = decision_text.chars().count();
    if !(4..=800).contains(&dec_len) {
        return Err(DecisionError::InvalidInput(
            "decision_text length must be between 4 and 800 chars".into(),
        ));
    }
    let visibility = input.visibility.trim();
    if !matches!(visibility, "work" | "private") {
        return Err(DecisionError::InvalidInput(format!(
            "invalid visibility {visibility:?} (expected work or private)"
        )));
    }
    let kind = input.kind.as_deref().unwrap_or("decision").trim();
    if !matches!(kind, "decision" | "commitment" | "counsel" | "forecast") {
        return Err(DecisionError::InvalidInput(format!(
            "invalid kind {kind:?} (expected decision, commitment, counsel, or forecast)"
        )));
    }
    let domain = input
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if visibility == "private" {
            "personal:context"
        } else {
            "work"
        });
    let context_summary = input
        .context_summary
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_owned();
    if context_summary.chars().count() > 600 {
        return Err(DecisionError::InvalidInput(
            "context_summary exceeds 600 chars".into(),
        ));
    }
    let rationale = input.rationale.as_deref().unwrap_or("").trim().to_owned();
    if rationale.chars().count() > 600 {
        return Err(DecisionError::InvalidInput(
            "rationale exceeds 600 chars".into(),
        ));
    }
    let expected_outcome = input
        .expected_outcome
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_owned();
    if expected_outcome.chars().count() > 500 {
        return Err(DecisionError::InvalidInput(
            "expected_outcome exceeds 500 chars".into(),
        ));
    }
    let confidence = input.confidence.unwrap_or(0.7);
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(DecisionError::InvalidInput(
            "confidence must be in [0.0, 1.0]".into(),
        ));
    }
    let revisit_at = match input
        .revisit_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(d) => {
            if !valid_iso_date(d) {
                return Err(DecisionError::InvalidInput(format!(
                    "revisit_at must be YYYY-MM-DD, got {d:?}"
                )));
            }
            Some(d.to_owned())
        }
        None => None,
    };

    // High-risk secret check across all free-text fields.
    for (field, val) in [
        ("topic", topic),
        ("decision_text", decision_text),
        ("context_summary", &context_summary),
        ("rationale", &rationale),
        ("expected_outcome", &expected_outcome),
    ] {
        if contains_high_risk_secret(val) {
            return Err(DecisionError::PolicyViolation(format!(
                "{field} contains high-risk credential or private key material"
            )));
        }
    }

    let entity_id = input
        .entity_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let source_artifact = input
        .source_artifact
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let source_agent = input
        .source_agent
        .as_deref()
        .unwrap_or("")
        .trim()
        .chars()
        .take(64)
        .collect::<String>();
    let source_ref = input
        .source_ref
        .as_deref()
        .unwrap_or("")
        .trim()
        .chars()
        .take(200)
        .collect::<String>();
    let supersedes_key = input
        .supersedes_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Anti-cross-domain & banned-domain/sentinel check for visibility == "work".
    if visibility == "work" {
        if !policy.is_allowed_work_domain(domain) {
            return Err(DecisionError::PolicyViolation(format!(
                "domain {domain:?} is not allowed with visibility='work'"
            )));
        }
        if let Some(ref eid) = entity_id
            && !policy.is_allowed_work_entity_id(eid)
        {
            return Err(DecisionError::PolicyViolation(format!(
                "entity_id {eid:?} is banned under work_only policy"
            )));
        }
        for val in [
            topic,
            decision_text,
            &context_summary,
            &rationale,
            &expected_outcome,
            &source_ref,
        ] {
            if policy.contains_sentinel(val) {
                return Err(DecisionError::PolicyViolation(
                    "work decision contains forbidden private sentinel term".into(),
                ));
            }
        }
    }

    // Optional read-only ref existence verification against ut-kb.sqlite.
    if let Some(pool) = kb_pool {
        if let Some(ref eid) = entity_id {
            let exists = pool
                .with_connection(|c| {
                    Ok(c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM entities WHERE id = ?)",
                        [eid.as_str()],
                        |r| r.get::<_, bool>(0),
                    )?)
                })
                .map_err(|e| DecisionError::Search(e.to_string()))?;
            if !exists {
                return Err(DecisionError::InvalidInput(format!(
                    "entity_id {eid:?} does not exist in ut-kb"
                )));
            }
        }
        if let Some(ref aid) = source_artifact {
            let exists = pool
                .with_connection(|c| {
                    Ok(c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id = ?)",
                        [aid.as_str()],
                        |r| r.get::<_, bool>(0),
                    )?)
                })
                .map_err(|e| DecisionError::Search(e.to_string()))?;
            if !exists {
                return Err(DecisionError::InvalidInput(format!(
                    "source_artifact {aid:?} does not exist in ut-kb"
                )));
            }
        }
    }

    let sha = decision_content_sha256(topic, decision_text, &expected_outcome);
    let now = timestamp_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(now_utc_iso);
    let date_prefix = &now[..10];
    let decision_key = match input
        .decision_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(k) => {
            if !valid_decision_key(k) {
                return Err(DecisionError::InvalidInput(format!(
                    "invalid decision_key {k:?} (expected 3..=80 of [A-Za-z0-9:._-/#])"
                )));
            }
            k.to_owned()
        }
        None => format!("dec:{date_prefix}:{}", &sha[..8]),
    };

    let status = status_override
        .unwrap_or(match trust {
            DecisionTrust::OwnerConfirmed => "open",
            DecisionTrust::AgentProposed => "proposed",
        })
        .to_owned();

    Ok(DecisionRecord {
        decision_key,
        topic: topic.to_owned(),
        domain: domain.to_owned(),
        entity_id,
        visibility: visibility.to_owned(),
        trust: trust.as_str().to_owned(),
        kind: kind.to_owned(),
        context_summary,
        decision_text: decision_text.to_owned(),
        rationale,
        expected_outcome,
        confidence,
        revisit_at,
        status,
        superseded_by: None,
        supersedes_key,
        source_agent,
        source_artifact,
        source_ref,
        content_sha256: sha,
        version: default_decision_version(),
        expected_version: input.expected_version,
        created_at: now.clone(),
        updated_at: now,
    })
}

/// Checks whether the derived `decisions` table has the `version` column (backward-compatible
/// with pre-optimistic-lock read-only sidecar DBs).
fn decisions_table_has_version_col(conn: &Connection) -> bool {
    conn.prepare("PRAGMA table_info(decisions)")
        .and_then(|mut st| {
            let cols = st
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(cols.iter().any(|c| c == "version"))
        })
        .unwrap_or(false)
}

/// Returns the latest committed version for `decision_key` (`0` if absent) using strictly
/// read-only SQLite + `ledger.jsonl` inspection (never opens SQLite for write).
pub fn current_decision_version_readonly(
    home: &Path,
    cfg: &UtRuntimeConfig,
    decision_key: &str,
) -> Result<u64, DecisionError> {
    let key = decision_key.trim();
    if key.is_empty() {
        return Ok(0);
    }
    let mut best: u64 = 0;

    let db_path = cfg.decisions.resolve_db_path(home);
    if let Some(conn) = open_decisions_ro(&db_path)? {
        let ver_col = if decisions_table_has_version_col(&conn) {
            "version"
        } else {
            "1"
        };
        let found: Option<i64> = conn
            .query_row(
                &format!("SELECT {ver_col} FROM decisions WHERE decision_key = ?"),
                [key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(v) = found {
            best = best.max(v.max(1) as u64);
        }
    }

    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    if ledger_path.is_file()
        && let Ok(f) = File::open(&ledger_path)
    {
        let mut ledger_ver: u64 = 0;
        let mut ledger_status: Option<String> = None;
        let mut ledger_trust: Option<String> = None;
        for line in BufReader::new(f).lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(LedgerEntry::Decision(rec)) = serde_json::from_str::<LedgerEntry>(trimmed)
                && rec.decision_key == key
            {
                if ledger_ver == 0 {
                    ledger_ver = rec.version.max(1);
                } else if rec.version > ledger_ver {
                    ledger_ver = rec.version;
                } else if rec.expected_version == Some(ledger_ver)
                    || (rec.status == "dropped" && ledger_status.as_deref() != Some("dropped"))
                    || (ledger_trust.as_deref() == Some("owner_confirmed")
                        && rec.trust == "agent_proposed")
                {
                    ledger_ver = ledger_ver.saturating_add(1);
                }
                ledger_status = Some(rec.status);
                ledger_trust = Some(rec.trust);
            }
        }
        best = best.max(ledger_ver);
    }

    Ok(best)
}

/// Appends one validated proposal line to `inbox.ndjson` (`O_APPEND`, `0600`) without touching SQLite
/// write locks. Used exclusively by read-only `ut kb mcp --allow-decision-inbox`.
pub fn append_inbox_proposal(
    home: &Path,
    kb_pool: Option<&ReadPool>,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    input: &DecisionInput,
) -> Result<RecordOutcome, DecisionError> {
    let inbox_path = cfg.decisions.resolve_inbox_path(home);
    if let Some(parent) = inbox_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }

    // Persistent hourly rate limit check over inbox.ndjson (never kept in process memory).
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let recent_count = count_recent_inbox_proposals(&inbox_path, now_secs.saturating_sub(3600));
    if recent_count >= cfg.decisions.rate_limit_per_hour {
        return Err(DecisionError::RateLimitExceeded {
            count: recent_count,
            limit: cfg.decisions.rate_limit_per_hour,
        });
    }

    let mut record = validate_and_build_record(
        input,
        kb_pool,
        policy,
        cfg.decisions.default_trust,
        None,
    )?;

    // Pre-write read-only optimistic lock check (never opens SQLite for write).
    let current_version = current_decision_version_readonly(home, cfg, &record.decision_key)?;
    if let Some(exp) = input.expected_version {
        if exp != current_version {
            return Err(DecisionError::VersionConflict {
                decision_key: record.decision_key,
                expected_version: exp,
                current_version,
            });
        }
        record.expected_version = Some(exp);
        record.version = current_version.saturating_add(1);
    } else {
        record.version = if current_version == 0 {
            1
        } else {
            current_version
        };
    }

    let mut line = serde_json::to_string(&record)?;
    line.push('\n');
    if line.len() > MAX_INBOX_LINE_BYTES {
        return Err(DecisionError::InvalidInput(format!(
            "serialized proposal exceeds {} bytes ({} bytes)",
            MAX_INBOX_LINE_BYTES,
            line.len()
        )));
    }

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&inbox_path).map_err(|e| DecisionError::Io {
        path: inbox_path.clone(),
        source: e,
    })?;
    f.write_all(line.as_bytes()).map_err(|e| DecisionError::Io {
        path: inbox_path.clone(),
        source: e,
    })?;
    f.flush().map_err(|e| DecisionError::Io {
        path: inbox_path.clone(),
        source: e,
    })?;

    let conflict_warnings =
        detect_conflicts_for_record(home, AccessScope::Owner, policy, cfg, &record)?;

    Ok(RecordOutcome {
        status: "queued".to_owned(),
        decision_key: record.decision_key,
        trust: record.trust,
        content_sha256: record.content_sha256,
        version: record.version,
        expected_version: record.expected_version,
        queued_to: Some(inbox_path.display().to_string()),
        conflict_warnings,
    })
}

fn count_recent_inbox_proposals(inbox_path: &Path, cutoff_secs: i64) -> u32 {
    let Ok(f) = File::open(inbox_path) else {
        return 0;
    };
    let mut count = 0u32;
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<DecisionRecord>(trimmed)
            && parse_utc_iso_to_secs(&rec.created_at).is_some_and(|ts| ts >= cutoff_secs)
        {
            count = count.saturating_add(1);
        }
    }
    count
}

fn read_inbox_proposals(inbox_path: &Path) -> Vec<DecisionRecord> {
    let Ok(f) = File::open(inbox_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<DecisionRecord>(trimmed) {
            out.push(rec);
        }
    }
    out
}

/// Initializes derived sidecar `ut-decisions.sqlite` schema (standard FTS5, no `content=''`).
pub fn init_decisions_schema(conn: &Connection) -> Result<(), DecisionError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 15000;
         PRAGMA foreign_keys = ON;
         BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS meta (
             key   TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS decisions (
             id                INTEGER PRIMARY KEY AUTOINCREMENT,
             decision_key      TEXT NOT NULL UNIQUE,
             topic             TEXT NOT NULL,
             domain            TEXT NOT NULL DEFAULT 'work',
             entity_id         TEXT,
             visibility        TEXT NOT NULL DEFAULT 'work' CHECK (visibility IN ('work', 'private')),
             trust             TEXT NOT NULL DEFAULT 'agent_proposed' CHECK (trust IN ('owner_confirmed', 'agent_proposed')),
             kind              TEXT NOT NULL DEFAULT 'decision' CHECK (kind IN ('decision', 'commitment', 'counsel', 'forecast')),
             context_summary   TEXT NOT NULL DEFAULT '',
             decision_text     TEXT NOT NULL,
             rationale         TEXT NOT NULL DEFAULT '',
             expected_outcome  TEXT NOT NULL DEFAULT '',
             confidence        REAL NOT NULL DEFAULT 0.7 CHECK (confidence >= 0.0 AND confidence <= 1.0),
             revisit_at        TEXT,
             status            TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('proposed', 'open', 'calibrated', 'superseded', 'dropped')),
             superseded_by     TEXT,
             source_agent      TEXT NOT NULL DEFAULT '',
             source_artifact   TEXT,
             source_ref        TEXT NOT NULL DEFAULT '',
             content_sha256    TEXT NOT NULL DEFAULT '',
             version           INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1),
             created_at        TEXT NOT NULL,
             updated_at        TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_dec_status_revisit ON decisions(status, revisit_at);
         CREATE INDEX IF NOT EXISTS idx_dec_entity         ON decisions(entity_id);
         CREATE INDEX IF NOT EXISTS idx_dec_domain_vis     ON decisions(domain, visibility, trust);
         CREATE INDEX IF NOT EXISTS idx_dec_sha            ON decisions(content_sha256);
         CREATE VIRTUAL TABLE IF NOT EXISTS decisions_fts USING fts5(topic_tok, body_tok);
         CREATE TABLE IF NOT EXISTS decision_calibrations (
             id                 INTEGER PRIMARY KEY AUTOINCREMENT,
             calibration_key    TEXT NOT NULL UNIQUE,
             decision_id        INTEGER NOT NULL REFERENCES decisions(id) ON DELETE CASCADE,
             calibrated_at      TEXT NOT NULL,
             run_kind           TEXT NOT NULL CHECK (run_kind IN ('auto_digest', 'owner_manual', 'weekly_review')),
             verdict            TEXT NOT NULL CHECK (verdict IN ('pending_owner', 'hit', 'partial', 'miss', 'inconclusive')),
             observed_facts     TEXT NOT NULL,
             lesson             TEXT NOT NULL DEFAULT '',
             evidence_refs_json TEXT NOT NULL DEFAULT '[]',
             model              TEXT NOT NULL DEFAULT '',
             owner_verified     INTEGER NOT NULL DEFAULT 0 CHECK (owner_verified IN (0, 1))
         );
         CREATE INDEX IF NOT EXISTS idx_cal_decision ON decision_calibrations(decision_id, owner_verified DESC, calibrated_at DESC);
         INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', '2');
         COMMIT;",
    )?;
    // Idempotent in-place migration for pre-existing sidecar `ut-decisions.sqlite` files.
    if !decisions_table_has_version_col(conn) {
        conn.execute_batch(
            "BEGIN IMMEDIATE;
             ALTER TABLE decisions ADD COLUMN version INTEGER NOT NULL DEFAULT 1;
             INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', '2');
             COMMIT;",
        )?;
    }
    Ok(())
}

fn open_decisions_rw(db_path: &Path) -> Result<Connection, DecisionError> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let conn = Connection::open(db_path)?;
    init_decisions_schema(&conn)?;
    Ok(conn)
}

fn open_decisions_ro(db_path: &Path) -> Result<Option<Connection>, DecisionError> {
    if !db_path.is_file() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_millis(5000))?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(Some(conn))
}

fn append_ledger_entry(ledger_path: &Path, entry: &LedgerEntry) -> Result<(), DecisionError> {
    if let Some(parent) = ledger_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(ledger_path).map_err(|e| DecisionError::Io {
        path: ledger_path.to_path_buf(),
        source: e,
    })?;
    f.write_all(line.as_bytes()).map_err(|e| DecisionError::Io {
        path: ledger_path.to_path_buf(),
        source: e,
    })?;
    f.flush().map_err(|e| DecisionError::Io {
        path: ledger_path.to_path_buf(),
        source: e,
    })?;
    Ok(())
}

fn upsert_decision_tx(
    tx: &rusqlite::Transaction<'_>,
    rec: &mut DecisionRecord,
) -> Result<bool, DecisionError> {
    // Check explicit decision_key conflict / optimistic lock / dedup / lifecycle & trust transitions
    let existing: Option<(i64, String, String, String, String, i64)> = tx
        .query_row(
            "SELECT id, content_sha256, status, trust, rationale, version FROM decisions WHERE decision_key = ?",
            [rec.decision_key.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    if let Some((old_id, old_sha, old_status, old_trust, old_rationale, old_ver_i64)) = existing {
        let old_version = old_ver_i64.max(1) as u64;

        // Optimistic lock path: caller explicitly specified `expected_version`.
        if let Some(exp) = rec.expected_version {
            if exp != old_version {
                return Err(DecisionError::VersionConflict {
                    decision_key: rec.decision_key.clone(),
                    expected_version: exp,
                    current_version: old_version,
                });
            }
            // Dropped is terminal: never resurrect a dropped decision even with a matching version.
            if old_status == "dropped" {
                return Err(DecisionError::InvalidInput(format!(
                    "decision_key {:?} is dropped and cannot be modified",
                    rec.decision_key
                )));
            }
            if let Some(ref old_key) = rec.supersedes_key {
                let updated = tx.execute(
                    "UPDATE decisions SET status = 'superseded', superseded_by = ?, updated_at = ? WHERE decision_key = ?",
                    params![rec.decision_key.as_str(), rec.updated_at.as_str(), old_key.as_str()],
                )?;
                if updated == 0 {
                    return Err(DecisionError::InvalidInput(format!(
                        "supersedes_key {old_key:?} does not exist"
                    )));
                }
            }
            let new_version = old_version.saturating_add(1);
            tx.execute(
                "UPDATE decisions SET
                    topic = ?, domain = ?, entity_id = ?, visibility = ?, trust = ?, kind = ?,
                    context_summary = ?, decision_text = ?, rationale = ?, expected_outcome = ?,
                    confidence = ?, revisit_at = ?, status = ?,
                    source_agent = ?, source_artifact = ?, source_ref = ?,
                    content_sha256 = ?, version = ?, updated_at = ?
                 WHERE id = ?",
                params![
                    rec.topic,
                    rec.domain,
                    rec.entity_id,
                    rec.visibility,
                    rec.trust,
                    rec.kind,
                    rec.context_summary,
                    rec.decision_text,
                    rec.rationale,
                    rec.expected_outcome,
                    rec.confidence,
                    rec.revisit_at,
                    rec.status,
                    rec.source_agent,
                    rec.source_artifact,
                    rec.source_ref,
                    rec.content_sha256,
                    new_version as i64,
                    rec.updated_at,
                    old_id,
                ],
            )?;
            tx.execute("DELETE FROM decisions_fts WHERE rowid = ?", [old_id])?;
            let topic_tok = cjk_tokens(&rec.topic).join(" ");
            let body_src = format!(
                "{} {} {} {}",
                rec.context_summary, rec.decision_text, rec.rationale, rec.expected_outcome
            );
            let body_tok = cjk_tokens(&body_src).join(" ");
            tx.execute(
                "INSERT INTO decisions_fts(rowid, topic_tok, body_tok) VALUES(?, ?, ?)",
                params![old_id, topic_tok, body_tok],
            )?;
            rec.version = new_version;
            return Ok(true);
        }

        // Backward-compatible path (no `expected_version` supplied).
        if old_sha != rec.content_sha256 {
            return Err(DecisionError::InvalidInput(format!(
                "decision_key {:?} already exists (version {old_version}) with different content; pass expected_version={old_version} to update in place or supersedes_key with a new key",
                rec.decision_key
            )));
        }
        // Dropped is terminal: never resurrect a dropped decision on replay or re-import.
        if old_status == "dropped" {
            rec.version = old_version;
            return Ok(false);
        }
        let should_drop = rec.status == "dropped";
        let should_lower_trust =
            old_trust == "owner_confirmed" && rec.trust == "agent_proposed";
        if !should_drop && !should_lower_trust {
            rec.version = old_version;
            return Ok(false); // idempotent dedup
        }
        let new_status = if should_drop {
            "dropped"
        } else if should_lower_trust && old_status == "open" && rec.status == "proposed" {
            "proposed"
        } else {
            old_status.as_str()
        };
        let new_trust = if should_lower_trust {
            "agent_proposed"
        } else {
            old_trust.as_str()
        };
        let new_rationale = if !rec.rationale.trim().is_empty() {
            rec.rationale.as_str()
        } else {
            old_rationale.as_str()
        };
        let new_version = old_version.saturating_add(1);
        tx.execute(
            "UPDATE decisions SET status = ?, trust = ?, rationale = ?, version = ?, updated_at = ? WHERE id = ?",
            params![
                new_status,
                new_trust,
                new_rationale,
                new_version as i64,
                rec.updated_at,
                old_id
            ],
        )?;
        tx.execute("DELETE FROM decisions_fts WHERE rowid = ?", [old_id])?;
        let topic_tok = cjk_tokens(&rec.topic).join(" ");
        let body_src = format!(
            "{} {} {} {}",
            rec.context_summary, rec.decision_text, new_rationale, rec.expected_outcome
        );
        let body_tok = cjk_tokens(&body_src).join(" ");
        tx.execute(
            "INSERT INTO decisions_fts(rowid, topic_tok, body_tok) VALUES(?, ?, ?)",
            params![old_id, topic_tok, body_tok],
        )?;
        rec.version = new_version;
        return Ok(true);
    }

    // Record does not exist yet: reject non-zero `expected_version` immediately.
    if let Some(exp) = rec.expected_version
        && exp != 0
    {
        return Err(DecisionError::VersionConflict {
            decision_key: rec.decision_key.clone(),
            expected_version: exp,
            current_version: 0,
        });
    }

    // 24h semantic dedup by (entity_id, content_sha256)
    let dup_24h: bool = if let Some(ref eid) = rec.entity_id {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM decisions WHERE entity_id = ? AND content_sha256 = ? AND created_at >= ?)",
            params![
                eid.as_str(),
                rec.content_sha256.as_str(),
                epoch_secs_to_utc_iso(
                    parse_utc_iso_to_secs(&rec.created_at)
                        .unwrap_or(0)
                        .saturating_sub(86_400)
                )
            ],
            |r| r.get(0),
        )?
    } else {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM decisions WHERE entity_id IS NULL AND content_sha256 = ? AND created_at >= ?)",
            params![
                rec.content_sha256.as_str(),
                epoch_secs_to_utc_iso(
                    parse_utc_iso_to_secs(&rec.created_at)
                        .unwrap_or(0)
                        .saturating_sub(86_400)
                )
            ],
            |r| r.get(0),
        )?
    };
    if dup_24h {
        return Ok(false);
    }

    // Atomic supersedes_key validation & update
    if let Some(ref old_key) = rec.supersedes_key {
        let updated = tx.execute(
            "UPDATE decisions SET status = 'superseded', superseded_by = ?, updated_at = ? WHERE decision_key = ?",
            params![rec.decision_key.as_str(), rec.updated_at.as_str(), old_key.as_str()],
        )?;
        if updated == 0 {
            return Err(DecisionError::InvalidInput(format!(
                "supersedes_key {old_key:?} does not exist"
            )));
        }
    }

    rec.version = 1;
    tx.execute(
        "INSERT INTO decisions(
            decision_key, topic, domain, entity_id, visibility, trust, kind,
            context_summary, decision_text, rationale, expected_outcome,
            confidence, revisit_at, status, superseded_by,
            source_agent, source_artifact, source_ref, content_sha256,
            version, created_at, updated_at
        ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            rec.decision_key,
            rec.topic,
            rec.domain,
            rec.entity_id,
            rec.visibility,
            rec.trust,
            rec.kind,
            rec.context_summary,
            rec.decision_text,
            rec.rationale,
            rec.expected_outcome,
            rec.confidence,
            rec.revisit_at,
            rec.status,
            rec.superseded_by,
            rec.source_agent,
            rec.source_artifact,
            rec.source_ref,
            rec.content_sha256,
            rec.version as i64,
            rec.created_at,
            rec.updated_at,
        ],
    )?;
    let row_id = tx.last_insert_rowid();
    let topic_tok = cjk_tokens(&rec.topic).join(" ");
    let body_src = format!(
        "{} {} {} {}",
        rec.context_summary, rec.decision_text, rec.rationale, rec.expected_outcome
    );
    let body_tok = cjk_tokens(&body_src).join(" ");
    tx.execute(
        "INSERT INTO decisions_fts(rowid, topic_tok, body_tok) VALUES(?, ?, ?)",
        params![row_id, topic_tok, body_tok],
    )?;
    Ok(true)
}

fn apply_calibration_tx(
    tx: &rusqlite::Transaction<'_>,
    cal: &CalibrationRecord,
    cfg: &UtRuntimeConfig,
) -> Result<(), DecisionError> {
    let row: Option<(i64, String, Option<String>)> = tx
        .query_row(
            "SELECT id, status, revisit_at FROM decisions WHERE decision_key = ?",
            [cal.decision_key.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((decision_id, _status, existing_revisit)) = row else {
        return Err(DecisionError::InvalidInput(format!(
            "decision_key {:?} not found for calibration",
            cal.decision_key
        )));
    };

    // Never allow an unverified automatic run to override an already owner_verified=1 decision.
    if !cal.owner_verified {
        let already_verified: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM decision_calibrations WHERE decision_id = ? AND owner_verified = 1)",
            [decision_id],
            |r| r.get(0),
        )?;
        if already_verified {
            return Ok(());
        }
    }

    let refs_json = serde_json::to_string(&cal.evidence_refs)?;
    tx.execute(
        "INSERT OR IGNORE INTO decision_calibrations(
            calibration_key, decision_id, calibrated_at, run_kind, verdict,
            observed_facts, lesson, evidence_refs_json, model, owner_verified
        ) VALUES(?,?,?,?,?,?,?,?,?,?)",
        params![
            cal.calibration_key,
            decision_id,
            cal.calibrated_at,
            cal.run_kind,
            cal.verdict,
            cal.observed_facts,
            cal.lesson,
            refs_json,
            cal.model,
            i64::from(cal.owner_verified),
        ],
    )?;

    // Status & revisit_at transitions
    if cal.owner_verified {
        // Owner verifying also promotes trust -> owner_confirmed.
        match cal.verdict.as_str() {
            "hit" | "miss" => {
                tx.execute(
                    "UPDATE decisions SET status = 'calibrated', trust = 'owner_confirmed', updated_at = ? WHERE id = ?",
                    params![cal.calibrated_at, decision_id],
                )?;
            }
            "partial" | "inconclusive" => {
                let next_rev = cal.next_revisit_at.clone().unwrap_or_else(|| {
                    let base = existing_revisit
                        .as_deref()
                        .unwrap_or(&cal.calibrated_at[..10]);
                    add_days_to_iso_date(base, cfg.calibration.default_revisit_days)
                });
                tx.execute(
                    "UPDATE decisions SET status = 'open', trust = 'owner_confirmed', revisit_at = ?, updated_at = ? WHERE id = ?",
                    params![next_rev, cal.calibrated_at, decision_id],
                )?;
            }
            _ => {}
        }
    } else if matches!(cal.verdict.as_str(), "hit" | "miss")
        && matches!(
            cfg.calibration.mode,
            CalibrationMode::AutoLlm | CalibrationMode::Hybrid
        )
    {
        tx.execute(
            "UPDATE decisions SET status = 'calibrated', updated_at = ? WHERE id = ? AND status = 'open'",
            params![cal.calibrated_at, decision_id],
        )?;
    } else if cal.verdict == "inconclusive" {
        let next_rev = cal.next_revisit_at.clone().unwrap_or_else(|| {
            let base = existing_revisit
                .as_deref()
                .unwrap_or(&cal.calibrated_at[..10]);
            add_days_to_iso_date(base, cfg.calibration.default_revisit_days)
        });
        tx.execute(
            "UPDATE decisions SET revisit_at = ?, updated_at = ? WHERE id = ? AND status = 'open'",
            params![next_rev, cal.calibrated_at, decision_id],
        )?;
    }
    Ok(())
}

/// Direct CLI record (`ut kb decision record`): appends to `ledger.jsonl` and indexes into `ut-decisions.sqlite`.
pub fn record_decision_direct(
    home: &Path,
    kb_pool: Option<&ReadPool>,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    input: &DecisionInput,
    confirm: bool,
) -> Result<RecordOutcome, DecisionError> {
    let trust = if confirm {
        DecisionTrust::OwnerConfirmed
    } else {
        cfg.decisions.default_trust
    };
    let mut rec = validate_and_build_record(input, kb_pool, policy, trust, None)?;
    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    let mut conn = open_decisions_rw(&db_path)?;
    let tx = conn.transaction()?;
    let inserted = upsert_decision_tx(&tx, &mut rec)?;
    tx.commit()?;
    if inserted {
        append_ledger_entry(&ledger_path, &LedgerEntry::Decision(Box::new(rec.clone())))?;
    }
    let conflict_warnings =
        detect_conflicts_for_record(home, AccessScope::Owner, policy, cfg, &rec)?;
    let status = if !inserted {
        "deduped"
    } else if rec.version > 1 {
        "updated"
    } else {
        "recorded"
    };
    Ok(RecordOutcome {
        status: status.to_owned(),
        decision_key: rec.decision_key,
        trust: rec.trust,
        content_sha256: rec.content_sha256,
        version: rec.version,
        expected_version: rec.expected_version,
        queued_to: None,
        conflict_warnings,
    })
}

/// Drains `inbox.ndjson` into `ledger.jsonl` + `ut-decisions.sqlite` (single-writer serial path).
pub fn sync_decisions(
    home: &Path,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
) -> Result<SyncReport, DecisionError> {
    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    let inbox_path = cfg.decisions.resolve_inbox_path(home);

    // If derived DB is missing but ledger exists, rebuild it first.
    if !db_path.is_file() && ledger_path.is_file() {
        rebuild_from_ledger(home, cfg)?;
    }
    let mut conn = open_decisions_rw(&db_path)?;
    let mut report = SyncReport::default();

    if inbox_path.is_file() {
        let proposals = read_inbox_proposals(&inbox_path);
        report.inbox_read = proposals.len() as u64;
        let mut accepted_entries = Vec::new();
        {
            let tx = conn.transaction()?;
            for mut rec in proposals {
                // Re-validate visibility / policy invariants defensively
                if rec.visibility == "work" && !policy.is_allowed_work_domain(&rec.domain) {
                    report.rejected += 1;
                    report.rejected_proposals.push(RejectedProposal {
                        decision_key: rec.decision_key,
                        reason: "policy_violation".to_owned(),
                        expected_version: rec.expected_version,
                        current_version: None,
                        detail: format!("domain {:?} is not allowed with visibility='work'", rec.domain),
                    });
                    continue;
                }
                match upsert_decision_tx(&tx, &mut rec) {
                    Ok(true) => {
                        report.accepted += 1;
                        accepted_entries.push(rec);
                    }
                    Ok(false) => {
                        report.deduped += 1;
                    }
                    Err(DecisionError::VersionConflict {
                        decision_key,
                        expected_version,
                        current_version,
                    }) => {
                        report.rejected += 1;
                        report.version_conflicts += 1;
                        report.rejected_proposals.push(RejectedProposal {
                            decision_key: decision_key.clone(),
                            reason: "version_conflict".to_owned(),
                            expected_version: Some(expected_version),
                            current_version: Some(current_version),
                            detail: format!(
                                "version conflict for {decision_key:?}: expected_version={expected_version}, current_version={current_version}"
                            ),
                        });
                    }
                    Err(e) => {
                        report.rejected += 1;
                        report.rejected_proposals.push(RejectedProposal {
                            decision_key: rec.decision_key,
                            reason: "rejected".to_owned(),
                            expected_version: rec.expected_version,
                            current_version: None,
                            detail: e.to_string(),
                        });
                    }
                }
            }
            tx.commit()?;
        }
        for rec in &accepted_entries {
            append_ledger_entry(&ledger_path, &LedgerEntry::Decision(Box::new(rec.clone())))?;
        }
        // Truncate drained inbox cleanly (keep file with 0600)
        std::fs::write(&inbox_path, b"").map_err(|e| DecisionError::Io {
            path: inbox_path.clone(),
            source: e,
        })?;
        if cfg.decisions.conflict_detection.enabled && !accepted_entries.is_empty() {
            let active = load_active_decisions_for_conflict(home, AccessScope::Owner, policy, cfg)?;
            let mut seen_pairs: HashSet<(String, String)> = HashSet::new();
            for rec in &accepted_entries {
                for w in compute_conflicts_against(rec, &active, &cfg.decisions.conflict_detection) {
                    let pair = (w.decision_key.clone(), w.conflicting_key.clone());
                    if seen_pairs.insert(pair) {
                        report.conflict_warnings.push(w);
                    }
                }
            }
        }
    }

    report.ledger_total = conn.query_row("SELECT count(*) FROM decisions", [], |r| r.get::<_, i64>(0))? as u64;
    Ok(report)
}

/// Rebuilds `ut-decisions.sqlite` completely from plain-text `ledger.jsonl` (100% lossless recovery).
pub fn rebuild_from_ledger(home: &Path, cfg: &UtRuntimeConfig) -> Result<u64, DecisionError> {
    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    if db_path.is_file() {
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("sqlite-shm"));
    }
    let mut conn = open_decisions_rw(&db_path)?;
    if !ledger_path.is_file() {
        return Ok(0);
    }
    let f = File::open(&ledger_path).map_err(|e| DecisionError::Io {
        path: ledger_path.clone(),
        source: e,
    })?;
    let mut replayed = 0u64;
    let tx = conn.transaction()?;
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<LedgerEntry>(trimmed)? {
            LedgerEntry::Decision(mut rec) => {
                if upsert_decision_tx(&tx, &mut rec)? {
                    replayed += 1;
                }
            }
            LedgerEntry::Calibration(cal) => {
                apply_calibration_tx(&tx, &cal, cfg)?;
                replayed += 1;
            }
        }
    }
    tx.commit()?;
    Ok(replayed)
}

/// Applies an automated or manual calibration record (`ut kb decision apply-calibration` / `verify`).
pub fn apply_calibration(
    home: &Path,
    cfg: &UtRuntimeConfig,
    input: &CalibrationInput,
) -> Result<CalibrationRecord, DecisionError> {
    let run_kind = input.run_kind.trim();
    if !matches!(run_kind, "auto_digest" | "owner_manual" | "weekly_review") {
        return Err(DecisionError::InvalidInput(format!(
            "invalid run_kind {run_kind:?}"
        )));
    }
    let mut verdict = input.verdict.trim().to_owned();
    if !matches!(
        verdict.as_str(),
        "pending_owner" | "hit" | "partial" | "miss" | "inconclusive"
    ) {
        return Err(DecisionError::InvalidInput(format!(
            "invalid verdict {verdict:?}"
        )));
    }
    let owner_verified = input.owner_verified || run_kind == "owner_manual";
    // Enforce calibration.mode policy for automatic runs:
    if !owner_verified {
        match cfg.calibration.mode {
            CalibrationMode::OwnerCard => {
                if verdict != "inconclusive" {
                    verdict = "pending_owner".to_owned();
                }
            }
            CalibrationMode::Hybrid => {
                let conf = input.confidence.unwrap_or(0.0);
                if conf < cfg.calibration.auto_confidence_threshold && verdict != "inconclusive" {
                    verdict = "pending_owner".to_owned();
                }
            }
            CalibrationMode::AutoLlm => {}
        }
    }
    let now = now_utc_iso();
    let date_part = &now[..10];
    let cal = CalibrationRecord {
        calibration_key: format!("{}:{}:{}", input.decision_key.trim(), date_part, run_kind),
        decision_key: input.decision_key.trim().to_owned(),
        calibrated_at: now,
        run_kind: run_kind.to_owned(),
        verdict,
        observed_facts: input
            .observed_facts
            .trim()
            .chars()
            .take(400)
            .collect(),
        lesson: input.lesson.trim().chars().take(240).collect(),
        evidence_refs: input.evidence_refs.clone(),
        model: input.model.trim().to_owned(),
        owner_verified,
        next_revisit_at: input.next_revisit_at.clone(),
    };

    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    let mut conn = open_decisions_rw(&db_path)?;
    let tx = conn.transaction()?;
    apply_calibration_tx(&tx, &cal, cfg)?;
    tx.commit()?;
    append_ledger_entry(&ledger_path, &LedgerEntry::Calibration(Box::new(cal.clone())))?;
    Ok(cal)
}

/// One-shot idempotent migration from legacy `active-revisits.jsonl` with explicit field mapping.
pub fn import_revisits_jsonl(
    home: &Path,
    revisits_path: &Path,
    cfg: &UtRuntimeConfig,
) -> Result<ImportRevisitsReport, DecisionError> {
    let f = File::open(revisits_path).map_err(|e| DecisionError::Io {
        path: revisits_path.to_path_buf(),
        source: e,
    })?;
    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    let mut conn = open_decisions_rw(&db_path)?;
    let mut report = ImportRevisitsReport::default();
    let mut newly_imported = Vec::new();
    {
        let tx = conn.transaction()?;
        for line in BufReader::new(f).lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            report.read += 1;
            let raw: serde_json::Value = serde_json::from_str(trimmed)?;
            let id = raw
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            let topic = raw
                .get("topic")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            let core_verdict = raw
                .get("core_verdict")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            if id.is_empty() || topic.is_empty() || core_verdict.is_empty() {
                continue;
            }
            let raw_kind = raw
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("counsel");
            let mapped_kind = match raw_kind {
                "event_counsel" | "counsel" => "counsel",
                "event_divination" | "forecast" => "forecast",
                "commitment" => "commitment",
                _ => "decision",
            };
            let look_for = raw
                .get("look_for")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let case_ref = raw
                .get("case_ref")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let source = raw
                .get("source")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("legacy_revisit")
                .trim()
                .chars()
                .take(64)
                .collect::<String>();
            let revisit_at = raw
                .get("revisit_at")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| valid_iso_date(s))
                .map(str::to_owned);
            let created_raw = raw
                .get("created_at")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            let created_at = if created_raw.len() == 10 && valid_iso_date(created_raw) {
                format!("{created_raw}T00:00:00Z")
            } else if !created_raw.is_empty() {
                created_raw.to_owned()
            } else {
                now_utc_iso()
            };
            let raw_status = raw
                .get("status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("open");
            let status = match raw_status {
                "open" => "open",
                "closed" | "done" | "calibrated" => "calibrated",
                "dropped" => "dropped",
                _ => "open",
            };
            let sha = decision_content_sha256(topic, core_verdict, &look_for);
            let mut rec = DecisionRecord {
                decision_key: id.to_owned(),
                topic: topic.chars().take(120).collect(),
                domain: "personal:context".to_owned(),
                entity_id: None,
                visibility: "private".to_owned(),
                trust: DecisionTrust::OwnerConfirmed.as_str().to_owned(),
                kind: mapped_kind.to_owned(),
                context_summary: String::new(),
                decision_text: core_verdict.chars().take(800).collect(),
                rationale: String::new(),
                expected_outcome: look_for.chars().take(500).collect(),
                confidence: 0.75,
                revisit_at,
                status: status.to_owned(),
                superseded_by: None,
                supersedes_key: None,
                source_agent: source,
                source_artifact: None,
                source_ref: case_ref.chars().take(200).collect(),
                content_sha256: sha,
                version: default_decision_version(),
                expected_version: None,
                created_at: created_at.clone(),
                updated_at: created_at,
            };
            if upsert_decision_tx(&tx, &mut rec)? {
                report.imported += 1;
                newly_imported.push(rec);
            } else {
                report.skipped_existing += 1;
            }
        }
        tx.commit()?;
    }
    for rec in newly_imported {
        append_ledger_entry(&ledger_path, &LedgerEntry::Decision(Box::new(rec)))?;
    }
    Ok(report)
}

#[derive(Debug)]
struct KbDecisionEventRow {
    id: i64,
    event_key: Option<String>,
    domain: String,
    entity_id: Option<String>,
    ts: String,
    agent: String,
    summary: String,
    artifact_id: Option<String>,
    sensitivity: String,
    artifact_exists: bool,
    artifact_work_allowed: bool,
}

fn first_nonempty_line(s: &str) -> &str {
    s.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
}

/// Matches `^\[PR #\d+ MERGED\]` without adding a regex dependency.
fn is_pr_merged_topic(topic: &str) -> bool {
    let Some(rest) = topic.trim_start().strip_prefix("[PR #") else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && rest[digits..].starts_with(" MERGED]")
}

fn is_pr_merge_decision_event(event_key: Option<&str>, source_agent: &str, topic: &str) -> bool {
    if event_key
        .map(str::trim)
        .is_some_and(|k| k.starts_with("online:gh:pr:"))
    {
        return true;
    }
    source_agent.trim().eq_ignore_ascii_case("git-remote") && is_pr_merged_topic(topic)
}

fn is_pr_merge_decision_record(rec: &DecisionRecord) -> bool {
    let key = rec.decision_key.trim();
    if key.starts_with("evt:online:gh:pr:") || key.starts_with("online:gh:pr:") {
        return true;
    }
    rec.source_agent.trim().eq_ignore_ascii_case("git-remote") && is_pr_merged_topic(&rec.topic)
}

/// Trust rule for `import-events`:
/// - Genuine project decision events (`hub:project_events:*`) and `bot:*` keep `owner_confirmed`.
/// - Machine collectors (`source_agent` non-empty and not `bot:*`) or unknown sources get lowered
///   to `agent_proposed` so unverified collector output is never promoted blindly.
fn classify_imported_event_trust(event_key: Option<&str>, source_agent: &str) -> DecisionTrust {
    let key = event_key.map(str::trim).unwrap_or("");
    if key.starts_with("hub:project_events:") {
        return DecisionTrust::OwnerConfirmed;
    }
    if source_agent.trim().starts_with("bot:") {
        return DecisionTrust::OwnerConfirmed;
    }
    DecisionTrust::AgentProposed
}

fn append_rationale_note(existing: &str, tag: &str, note: &str) -> String {
    let note = note.trim();
    let suffix = if note.is_empty() {
        format!("[{tag}]")
    } else {
        format!("[{tag}] {note}")
    };
    let existing = existing.trim();
    let combined = if existing.is_empty() {
        suffix
    } else if existing.contains(&suffix) {
        existing.to_owned()
    } else {
        format!("{existing}\n{suffix}")
    };
    truncate_chars(&combined, 600)
}

/// Drops one or more decisions by key through the source-of-truth path (`upsert_decision_tx` +
/// `append_ledger_entry`), appending a `status="dropped"` entry to `ledger.jsonl` for traceability.
pub fn drop_decisions(
    home: &Path,
    cfg: &UtRuntimeConfig,
    keys: &[String],
    reason: Option<&str>,
    dry_run: bool,
) -> Result<DropDecisionsReport, DecisionError> {
    let mut unique_keys = Vec::new();
    let mut seen = HashSet::new();
    for raw in keys {
        let k = raw.trim();
        if !k.is_empty() && seen.insert(k.to_owned()) {
            unique_keys.push(k.to_owned());
        }
    }
    if unique_keys.is_empty() {
        return Err(DecisionError::InvalidInput(
            "at least one decision_key is required".into(),
        ));
    }

    let reason_str = reason.unwrap_or("").trim().to_owned();
    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    if !dry_run && !db_path.is_file() && ledger_path.is_file() {
        rebuild_from_ledger(home, cfg)?;
    }

    let Some(ro_conn) = open_decisions_ro(&db_path)? else {
        return Err(DecisionError::InvalidInput(format!(
            "decision_key {:?} not found (decisions database does not exist)",
            unique_keys[0]
        )));
    };

    let now = now_utc_iso();
    let ver_col = if decisions_table_has_version_col(&ro_conn) {
        "version"
    } else {
        "1"
    };
    let mut to_drop: Vec<DecisionRecord> = Vec::new();
    let mut already_dropped: Vec<String> = Vec::new();
    for key in &unique_keys {
        let row: Option<(i64, DecisionRecord)> = ro_conn
            .query_row(
                &format!(
                    "SELECT id, decision_key, topic, domain, entity_id, visibility, trust, kind,
                            context_summary, decision_text, rationale, expected_outcome, confidence,
                            revisit_at, status, superseded_by, source_agent, source_artifact,
                            source_ref, content_sha256, created_at, updated_at, {ver_col}
                     FROM decisions WHERE decision_key = ?"
                ),
                [key.as_str()],
                row_to_decision_with_id,
            )
            .optional()?;
        let Some((_, mut rec)) = row else {
            return Err(DecisionError::InvalidInput(format!(
                "decision_key {key:?} not found"
            )));
        };
        if rec.status == "dropped" {
            already_dropped.push(rec.decision_key);
            continue;
        }
        rec.status = "dropped".to_owned();
        rec.updated_at = now.clone();
        rec.rationale = append_rationale_note(&rec.rationale, "dropped", &reason_str);
        rec.expected_version = None;
        to_drop.push(rec);
    }
    drop(ro_conn);

    let mut dropped_keys = Vec::new();
    if dry_run {
        dropped_keys = to_drop.into_iter().map(|r| r.decision_key).collect();
    } else if !to_drop.is_empty() {
        let mut conn = open_decisions_rw(&db_path)?;
        let mut transitioned = Vec::new();
        {
            let tx = conn.transaction()?;
            for mut rec in to_drop {
                if upsert_decision_tx(&tx, &mut rec)? {
                    dropped_keys.push(rec.decision_key.clone());
                    transitioned.push(rec);
                } else {
                    already_dropped.push(rec.decision_key);
                }
            }
            tx.commit()?;
        }
        for rec in transitioned {
            append_ledger_entry(&ledger_path, &LedgerEntry::Decision(Box::new(rec)))?;
        }
    }

    let dropped_count = dropped_keys.len() as u64;
    let already_dropped_count = already_dropped.len() as u64;
    Ok(DropDecisionsReport {
        dry_run,
        reason: reason_str,
        dropped: dropped_keys,
        already_dropped,
        dropped_count,
        already_dropped_count,
    })
}

/// Cleans up previously imported non-decision PR merge entries (status -> `dropped`) and lowers
/// remaining machine-imported `evt:*` entries from `owner_confirmed` to `agent_proposed` through
/// the source-of-truth `upsert_decision_tx` + `append_ledger_entry` path.
pub fn prune_non_decision_entries(
    home: &Path,
    cfg: &UtRuntimeConfig,
    reason: Option<&str>,
    dry_run: bool,
) -> Result<PruneDecisionsReport, DecisionError> {
    let reason_str = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("not_a_decision:pr_merge")
        .to_owned();
    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    if !dry_run && !db_path.is_file() && ledger_path.is_file() {
        rebuild_from_ledger(home, cfg)?;
    }

    let Some(ro_conn) = open_decisions_ro(&db_path)? else {
        return Ok(PruneDecisionsReport {
            dry_run,
            reason: reason_str,
            ..Default::default()
        });
    };

    let ver_col = if decisions_table_has_version_col(&ro_conn) {
        "version"
    } else {
        "1"
    };
    let rows: Vec<DecisionRecord> = {
        let mut stmt = ro_conn.prepare(&format!(
            "SELECT id, decision_key, topic, domain, entity_id, visibility, trust, kind,
                    context_summary, decision_text, rationale, expected_outcome, confidence,
                    revisit_at, status, superseded_by, source_agent, source_artifact,
                    source_ref, content_sha256, created_at, updated_at, {ver_col}
             FROM decisions
             WHERE status != 'dropped'
             ORDER BY id ASC"
        ))?;
        stmt.query_map([], row_to_decision_with_id)?
            .map(|r| r.map(|(_, rec)| rec))
            .collect::<Result<Vec<_>, _>>()?
    };
    drop(ro_conn);

    let now = now_utc_iso();
    let mut to_drop: Vec<DecisionRecord> = Vec::new();
    let mut to_lower: Vec<DecisionRecord> = Vec::new();

    for mut rec in rows {
        if is_pr_merge_decision_record(&rec) {
            rec.status = "dropped".to_owned();
            rec.updated_at = now.clone();
            rec.rationale = append_rationale_note(&rec.rationale, "dropped", &reason_str);
            rec.expected_version = None;
            to_drop.push(rec);
            continue;
        }
        if let Some(raw_event_key) = rec.decision_key.strip_prefix("evt:")
            && rec.trust == "owner_confirmed"
            && classify_imported_event_trust(Some(raw_event_key), &rec.source_agent)
                == DecisionTrust::AgentProposed
        {
            rec.trust = DecisionTrust::AgentProposed.as_str().to_owned();
            if rec.status == "open" {
                rec.status = "proposed".to_owned();
            }
            rec.updated_at = now.clone();
            rec.rationale =
                append_rationale_note(&rec.rationale, "trust_lowered", "machine_collector_import");
            rec.expected_version = None;
            to_lower.push(rec);
        }
    }

    let mut dropped_keys = Vec::new();
    let mut lowered_keys = Vec::new();
    if dry_run {
        dropped_keys = to_drop.into_iter().map(|r| r.decision_key).collect();
        lowered_keys = to_lower.into_iter().map(|r| r.decision_key).collect();
    } else if !to_drop.is_empty() || !to_lower.is_empty() {
        let mut conn = open_decisions_rw(&db_path)?;
        let mut transitioned = Vec::new();
        {
            let tx = conn.transaction()?;
            for mut rec in to_drop {
                if upsert_decision_tx(&tx, &mut rec)? {
                    dropped_keys.push(rec.decision_key.clone());
                    transitioned.push(rec);
                }
            }
            for mut rec in to_lower {
                if upsert_decision_tx(&tx, &mut rec)? {
                    lowered_keys.push(rec.decision_key.clone());
                    transitioned.push(rec);
                }
            }
            tx.commit()?;
        }
        for rec in transitioned {
            append_ledger_entry(&ledger_path, &LedgerEntry::Decision(Box::new(rec)))?;
        }
    }

    let dropped_count = dropped_keys.len() as u64;
    let lowered_trust_count = lowered_keys.len() as u64;
    Ok(PruneDecisionsReport {
        dry_run,
        reason: reason_str,
        dropped: dropped_keys,
        lowered_trust: lowered_keys,
        dropped_count,
        lowered_trust_count,
    })
}

/// Idempotently backfills `events.kind='decision'` from read-only `ut-kb.sqlite` into
/// `ledger.jsonl` + `ut-decisions.sqlite` using the exact same validation (`validate_and_build_record_at`)
/// and write path (`upsert_decision_tx` + `append_ledger_entry`) as `record`/`sync`.
pub fn import_decision_events(
    home: &Path,
    kb_pool: &ReadPool,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    dry_run: bool,
) -> Result<ImportEventsReport, DecisionError> {
    let events: Vec<KbDecisionEventRow> = kb_pool
        .with_connection(|c| {
            let mut stmt = c.prepare(
                "SELECT ev.id, ev.event_key, ev.domain, ev.entity_id, ev.ts, ev.agent, ev.summary,
                        ev.artifact_id, ev.sensitivity,
                        a.id IS NOT NULL, a.sensitivity, a.domain, a.kind, a.mount_id
                 FROM events ev
                 LEFT JOIN artifacts a ON a.id = ev.artifact_id
                 WHERE ev.kind = 'decision'
                 ORDER BY ev.ts ASC, ev.id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let art_exists: bool = r.get(9)?;
                    let art_sens: Option<String> = r.get(10)?;
                    let art_dom: Option<String> = r.get(11)?;
                    let art_kind: Option<String> = r.get(12)?;
                    let art_mount: Option<String> = r.get(13)?;
                    let artifact_work_allowed = !art_exists
                        || (matches!(
                            art_sens.as_deref().unwrap_or(""),
                            "standard" | "public_work" | "internal"
                        ) && art_dom
                            .as_deref()
                            .is_some_and(|d| policy.is_allowed_work_domain(d))
                            && art_kind
                                .as_deref()
                                .is_some_and(|k| policy.is_allowed_work_kind(k))
                            && art_mount
                                .as_deref()
                                .is_none_or(|m| policy.is_allowed_work_mount(m)));
                    Ok(KbDecisionEventRow {
                        id: r.get(0)?,
                        event_key: r.get(1)?,
                        domain: r.get(2)?,
                        entity_id: r.get(3)?,
                        ts: r.get(4)?,
                        agent: r.get(5)?,
                        summary: r.get(6)?,
                        artifact_id: r.get(7)?,
                        sensitivity: r.get(8)?,
                        artifact_exists: art_exists,
                        artifact_work_allowed,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .map_err(|e| DecisionError::Search(e.to_string()))?;

    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    if !dry_run && !db_path.is_file() && ledger_path.is_file() {
        rebuild_from_ledger(home, cfg)?;
    }

    // Load existing keys + (entity_id, content_sha256, created_secs) for exact dry-run parity.
    let mut existing_keys: HashSet<String> = HashSet::new();
    let mut existing_shas: HashMap<(Option<String>, String), Vec<i64>> = HashMap::new();
    if let Some(ro_conn) = open_decisions_ro(&db_path)? {
        let mut stmt = ro_conn
            .prepare("SELECT decision_key, entity_id, content_sha256, created_at FROM decisions")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (dk, eid, sha, created) in rows {
            existing_keys.insert(dk);
            if let Some(secs) = parse_utc_iso_to_secs(&created) {
                existing_shas.entry((eid, sha)).or_default().push(secs);
            }
        }
    }

    let mut report = ImportEventsReport {
        dry_run,
        scanned: events.len() as u64,
        ..Default::default()
    };

    let mut prepared: Vec<(DecisionRecord, String)> = Vec::new();
    for ev in &events {
        let summary_trimmed = ev.summary.trim();
        let topic = truncate_chars(first_nonempty_line(summary_trimmed), 120);
        if is_pr_merge_decision_event(ev.event_key.as_deref(), &ev.agent, &topic) {
            report.skipped += 1;
            *report
                .skipped_reasons
                .entry("not_a_decision:pr_merge".to_owned())
                .or_insert(0) += 1;
            continue;
        }

        let decision_key = normalize_event_decision_key(ev.id, ev.event_key.as_deref());
        if existing_keys.contains(&decision_key) {
            report.skipped += 1;
            *report
                .skipped_reasons
                .entry("existing_decision_key".to_owned())
                .or_insert(0) += 1;
            continue;
        }

        let decision_text = truncate_chars(summary_trimmed, 800);
        let domain_trimmed = ev.domain.trim();
        let entity_id = ev
            .entity_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let raw_artifact_id = ev
            .artifact_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let source_ref = match &raw_artifact_id {
            Some(aid) => format!("event:{}|{aid}", ev.id),
            None => format!("event:{}", ev.id),
        };
        let source_artifact = if ev.artifact_exists {
            raw_artifact_id.clone()
        } else {
            None
        };

        // Visibility mapping:
        // - sensitivity='private_self' ALWAYS -> 'private'.
        // - Otherwise 'work' only if domain, entity_id, linked artifact, and text all satisfy work_only policy;
        //   disallowed personal/side-project domains or sentinel text are conservatively mapped to 'private'
        //   so Owner decisions are preserved without ever entering work_only scope.
        let is_private_sens = ev.sensitivity.trim().eq_ignore_ascii_case("private_self");
        let visibility = if !is_private_sens
            && ev.artifact_work_allowed
            && policy.is_allowed_work_domain(domain_trimmed)
            && entity_id
                .as_deref()
                .is_none_or(|eid| policy.is_allowed_work_entity_id(eid))
            && !policy.contains_sentinel(&topic)
            && !policy.contains_sentinel(&decision_text)
            && !policy.contains_sentinel(&source_ref)
        {
            "work"
        } else {
            "private"
        };

        let ts_iso = normalize_event_ts(&ev.ts);
        let input = DecisionInput {
            decision_key: Some(decision_key),
            topic,
            decision_text,
            visibility: visibility.to_owned(),
            domain: if domain_trimmed.is_empty() {
                None
            } else {
                Some(domain_trimmed.to_owned())
            },
            entity_id,
            kind: Some("decision".to_owned()),
            context_summary: None,
            rationale: None,
            expected_outcome: None,
            confidence: Some(0.75),
            revisit_at: None,
            source_agent: Some(ev.agent.trim().to_owned()),
            source_artifact,
            source_ref: Some(source_ref),
            supersedes_key: None,
            expected_version: None,
        };

        let trust = classify_imported_event_trust(ev.event_key.as_deref(), &ev.agent);
        let rec = match validate_and_build_record_at(
            &input,
            Some(kb_pool),
            policy,
            trust,
            None,
            Some(&ts_iso),
        ) {
            Ok(r) => r,
            Err(DecisionError::PolicyViolation(_)) => {
                report.skipped += 1;
                *report
                    .skipped_reasons
                    .entry("policy_violation".to_owned())
                    .or_insert(0) += 1;
                continue;
            }
            Err(DecisionError::InvalidInput(_)) => {
                report.skipped += 1;
                *report
                    .skipped_reasons
                    .entry("invalid_input".to_owned())
                    .or_insert(0) += 1;
                continue;
            }
            Err(e) => return Err(e),
        };

        let agent_label = if rec.source_agent.is_empty() {
            "(empty)".to_owned()
        } else {
            rec.source_agent.clone()
        };

        if dry_run {
            let rec_secs = parse_utc_iso_to_secs(&rec.created_at).unwrap_or(0);
            let cutoff = rec_secs.saturating_sub(86_400);
            let sha_key = (rec.entity_id.clone(), rec.content_sha256.clone());
            let dup_24h = existing_shas
                .get(&sha_key)
                .is_some_and(|ts_list| ts_list.iter().any(|&t| t >= cutoff));
            if dup_24h {
                report.skipped += 1;
                *report
                    .skipped_reasons
                    .entry("duplicate_content_24h".to_owned())
                    .or_insert(0) += 1;
            } else {
                existing_keys.insert(rec.decision_key.clone());
                existing_shas.entry(sha_key).or_default().push(rec_secs);
                report.imported += 1;
                *report.by_agent.entry(agent_label).or_insert(0) += 1;
                *report.by_visibility.entry(rec.visibility.clone()).or_insert(0) += 1;
                *report.by_trust.entry(rec.trust.clone()).or_insert(0) += 1;
            }
        } else {
            existing_keys.insert(rec.decision_key.clone());
            prepared.push((rec, agent_label));
        }
    }

    if dry_run || prepared.is_empty() {
        return Ok(report);
    }

    let mut conn = open_decisions_rw(&db_path)?;
    let mut newly_imported = Vec::new();
    {
        let tx = conn.transaction()?;
        for (mut rec, agent_label) in prepared {
            match upsert_decision_tx(&tx, &mut rec)? {
                true => {
                    report.imported += 1;
                    *report.by_agent.entry(agent_label).or_insert(0) += 1;
                    *report.by_visibility.entry(rec.visibility.clone()).or_insert(0) += 1;
                    *report.by_trust.entry(rec.trust.clone()).or_insert(0) += 1;
                    newly_imported.push(rec);
                }
                false => {
                    report.skipped += 1;
                    *report
                        .skipped_reasons
                        .entry("duplicate_content_24h".to_owned())
                        .or_insert(0) += 1;
                }
            }
        }
        tx.commit()?;
    }
    for rec in newly_imported {
        append_ledger_entry(&ledger_path, &LedgerEntry::Decision(Box::new(rec)))?;
    }
    Ok(report)
}

/// Lists open decisions whose `revisit_at <= before_date` (excluding already `owner_verified=1`).
pub fn due_decisions(
    home: &Path,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    before_date: &str,
    limit: u32,
) -> Result<Vec<DecisionWithCalibration>, DecisionError> {
    let db_path = cfg.decisions.resolve_db_path(home);
    let Some(conn) = open_decisions_ro(&db_path)? else {
        return Ok(Vec::new());
    };
    let scope_f = policy.sql_filter(scope, ScopeTable::Decisions, "d");
    let ver_col = if decisions_table_has_version_col(&conn) {
        "d.version"
    } else {
        "1"
    };
    let mut sql_params = scope_f.params;
    sql_params.push(SqlValue::Text(before_date.to_owned()));
    sql_params.push(SqlValue::Integer(i64::from(limit.clamp(1, 50))));
    let sql = format!(
        "SELECT d.id, d.decision_key, d.topic, d.domain, d.entity_id, d.visibility, d.trust, d.kind,
                d.context_summary, d.decision_text, d.rationale, d.expected_outcome, d.confidence,
                d.revisit_at, d.status, d.superseded_by, d.source_agent, d.source_artifact,
                d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}
         FROM decisions d
         WHERE ({})
           AND d.status = 'open'
           AND d.revisit_at IS NOT NULL
           AND d.revisit_at <= ?
           AND NOT EXISTS(
             SELECT 1 FROM decision_calibrations dc
             WHERE dc.decision_id = d.id AND dc.owner_verified = 1 AND dc.verdict IN ('hit','miss')
           )
         ORDER BY d.revisit_at ASC, d.id ASC
         LIMIT ?",
        scope_f.sql
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(sql_params), row_to_decision_with_id)?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, rec) in rows {
        let latest = load_latest_calibration(&conn, id, &rec.decision_key)?;
        out.push(DecisionWithCalibration {
            unconfirmed_proposal: rec.trust != "owner_confirmed",
            decision: rec,
            latest_calibration: latest,
            score: None,
            conflict_warnings: Vec::new(),
        });
    }
    Ok(out)
}

fn normalize_topic_for_conflict(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| {
            !c.is_whitespace()
                && !c.is_ascii_punctuation()
                && !matches!(
                    c,
                    '，' | '。'
                        | '！'
                        | '？'
                        | '、'
                        | '；'
                        | '：'
                        | '“'
                        | '”'
                        | '‘'
                        | '’'
                        | '（'
                        | '）'
                        | '【'
                        | '】'
                        | '《'
                        | '》'
                        | '…'
                        | '—'
                        | '～'
                        | '·'
                )
        })
        .collect()
}

/// Term-level Jaccard overlap over `cjk_tokens(topic)`.
/// Requires `jaccard >= min_jaccard` and at least 2 shared terms (or exact/contained normalized
/// topic with `jaccard >= 0.5`) so sharing a single generic project/domain token does not trigger
/// false conflicts.
fn topic_overlap_score(
    a: &str,
    b: &str,
    min_overlap_chars: usize,
    min_jaccard: f64,
) -> Option<f64> {
    let ta: HashSet<String> = cjk_tokens(a).into_iter().collect();
    let tb: HashSet<String> = cjk_tokens(b).into_iter().collect();
    if ta.is_empty() || tb.is_empty() {
        return None;
    }
    let shared = ta.intersection(&tb).count();
    if shared == 0 {
        return None;
    }
    let union = ta.union(&tb).count();
    let jaccard = (shared as f64) / (union as f64);
    if jaccard < min_jaccard {
        return None;
    }
    let norm_a = normalize_topic_for_conflict(a);
    let norm_b = normalize_topic_for_conflict(b);
    let min_len = norm_a.chars().count().min(norm_b.chars().count());
    let exact_or_contained = min_len >= min_overlap_chars.max(2)
        && (norm_a == norm_b || norm_a.contains(&norm_b) || norm_b.contains(&norm_a));
    if shared >= 2 || (exact_or_contained && jaccard >= 0.5) {
        Some((jaccard * 1000.0).round() / 1000.0)
    } else {
        None
    }
}

fn is_active_conflict_status(status: &str) -> bool {
    matches!(status, "open" | "proposed")
}

fn is_superseded_pair(a: &DecisionRecord, b: &DecisionRecord) -> bool {
    a.supersedes_key.as_deref() == Some(b.decision_key.as_str())
        || b.supersedes_key.as_deref() == Some(a.decision_key.as_str())
        || a.superseded_by.as_deref() == Some(b.decision_key.as_str())
        || b.superseded_by.as_deref() == Some(a.decision_key.as_str())
}

fn load_active_decisions_for_conflict(
    home: &Path,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
) -> Result<Vec<DecisionRecord>, DecisionError> {
    let cd = &cfg.decisions.conflict_detection;
    if !cd.enabled {
        return Ok(Vec::new());
    }
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cutoff_secs = now_secs.saturating_sub(i64::from(cd.max_age_days) * 86_400);
    let cutoff_iso = epoch_secs_to_utc_iso(cutoff_secs);

    let db_path = cfg.decisions.resolve_db_path(home);
    let mut active: Vec<DecisionRecord> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    if let Some(conn) = open_decisions_ro(&db_path)? {
        let scope_f = policy.sql_filter(scope, ScopeTable::Decisions, "d");
        let ver_col = if decisions_table_has_version_col(&conn) {
            "d.version"
        } else {
            "1"
        };
        let mut params = scope_f.params;
        params.push(SqlValue::Text(cutoff_iso));
        let sql = format!(
            "SELECT d.id, d.decision_key, d.topic, d.domain, d.entity_id, d.visibility, d.trust, d.kind,
                    d.context_summary, d.decision_text, d.rationale, d.expected_outcome, d.confidence,
                    d.revisit_at, d.status, d.superseded_by, d.source_agent, d.source_artifact,
                    d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}
             FROM decisions d
             WHERE ({})
               AND d.status IN ('open', 'proposed')
               AND COALESCE(d.superseded_by, '') = ''
               AND d.updated_at >= ?
             ORDER BY d.updated_at DESC, d.id DESC
             LIMIT 500",
            scope_f.sql
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(params), row_to_decision_with_id)?
            .collect::<Result<Vec<_>, _>>()?;
        for (_, rec) in rows {
            if seen_keys.insert(rec.decision_key.clone()) {
                active.push(rec);
            }
        }
    }

    // Under Owner scope, include un-drained inbox proposals so write-before-sync conflicts are caught immediately.
    if scope == AccessScope::Owner {
        let inbox_path = cfg.decisions.resolve_inbox_path(home);
        for rec in read_inbox_proposals(&inbox_path) {
            if !is_active_conflict_status(&rec.status) {
                continue;
            }
            if parse_utc_iso_to_secs(&rec.updated_at).is_some_and(|ts| ts < cutoff_secs) {
                continue;
            }
            if seen_keys.insert(rec.decision_key.clone()) {
                active.push(rec);
            }
        }
    }
    Ok(active)
}

fn compute_conflicts_against(
    target: &DecisionRecord,
    candidates: &[DecisionRecord],
    cd: &crate::runtime_config::ConflictDetectionConfig,
) -> Vec<DecisionConflictWarning> {
    if !cd.enabled || !is_active_conflict_status(&target.status) {
        return Vec::new();
    }
    // Collect all keys explicitly superseded by any active candidate (e.g., pending inbox supersedes_key).
    let mut superseded_keys: HashSet<&str> = HashSet::new();
    if let Some(ref sk) = target.supersedes_key {
        superseded_keys.insert(sk.as_str());
    }
    for c in candidates {
        if let Some(ref sk) = c.supersedes_key {
            superseded_keys.insert(sk.as_str());
        }
    }

    let mut scored: Vec<(f64, DecisionConflictWarning)> = Vec::new();

    for other in candidates {
        if other.decision_key == target.decision_key {
            continue;
        }
        if !is_active_conflict_status(&other.status) {
            continue;
        }
        if is_superseded_pair(target, other) || superseded_keys.contains(other.decision_key.as_str())
        {
            continue;
        }

        // `same_entity` alone no longer triggers a conflict: topic/term overlap is always required.
        let Some(score) = topic_overlap_score(
            &target.topic,
            &other.topic,
            cd.min_topic_overlap_chars,
            cd.min_topic_jaccard,
        ) else {
            continue;
        };

        let same_entity = cd.match_by_entity
            && matches!(
                (
                    target.entity_id.as_deref().filter(|s| !s.is_empty()),
                    other.entity_id.as_deref().filter(|s| !s.is_empty()),
                ),
                (Some(e1), Some(e2)) if e1 == e2
            );

        let (reason, rank_score) = if same_entity {
            ("same_entity_overlapping_topic", score + 0.1)
        } else if cd.match_by_topic {
            ("overlapping_topic", score)
        } else {
            continue;
        };

        scored.push((
            rank_score,
            DecisionConflictWarning {
                decision_key: target.decision_key.clone(),
                conflicting_key: other.decision_key.clone(),
                reason: reason.to_owned(),
                conflicting_topic: other.topic.clone(),
                conflicting_status: other.status.clone(),
                conflicting_text_preview: truncate_chars(&other.decision_text, 120),
                overlap_score: score,
            },
        ));
    }

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.1.overlap_score
                    .partial_cmp(&a.1.overlap_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.1.conflicting_key.cmp(&b.1.conflicting_key))
    });
    scored.truncate(cd.max_conflicts_per_decision.max(1));
    scored.into_iter().map(|(_, w)| w).collect()
}

fn detect_conflicts_for_record(
    home: &Path,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    target: &DecisionRecord,
) -> Result<Vec<DecisionConflictWarning>, DecisionError> {
    if !cfg.decisions.conflict_detection.enabled {
        return Ok(Vec::new());
    }
    let active = load_active_decisions_for_conflict(home, scope, policy, cfg)?;
    Ok(compute_conflicts_against(
        target,
        &active,
        &cfg.decisions.conflict_detection,
    ))
}

/// Lists all unresolved active decision conflicts visible under `scope` (deduplicated unordered pairs).
pub fn list_decision_conflicts(
    home: &Path,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
) -> Result<Vec<DecisionConflictWarning>, DecisionError> {
    if !cfg.decisions.conflict_detection.enabled {
        return Ok(Vec::new());
    }
    let active = load_active_decisions_for_conflict(home, scope, policy, cfg)?;
    let mut seen_pairs: HashSet<(String, String)> = HashSet::new();
    let mut out = Vec::new();
    for rec in &active {
        for w in compute_conflicts_against(rec, &active, &cfg.decisions.conflict_detection) {
            let pair = if w.decision_key <= w.conflicting_key {
                (w.decision_key.clone(), w.conflicting_key.clone())
            } else {
                (w.conflicting_key.clone(), w.decision_key.clone())
            };
            if seen_pairs.insert(pair) {
                out.push(w);
            }
        }
    }
    out.sort_by(|a, b| {
        b.overlap_score
            .partial_cmp(&a.overlap_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.decision_key.cmp(&b.decision_key))
            .then_with(|| a.conflicting_key.cmp(&b.conflicting_key))
    });
    Ok(out)
}

/// Read-only recall over `ut-decisions.sqlite` (plus optional in-memory inbox overlay for `Owner`).
pub fn recall_decisions(
    home: &Path,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    q: &RecallQuery<'_>,
) -> Result<Vec<DecisionWithCalibration>, DecisionError> {
    let db_path = cfg.decisions.resolve_db_path(home);
    let cap = if q.limit == 0 {
        10
    } else {
        q.limit.clamp(1, 30)
    } as usize;
    let include_proposed = scope == AccessScope::Owner && q.include_proposed;

    let mut results: Vec<DecisionWithCalibration> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    if let Some(conn) = open_decisions_ro(&db_path)? {
        let scope_f = policy.sql_filter(scope, ScopeTable::Decisions, "d");
        let mut where_parts = vec![scope_f.sql];
        let mut sql_params = scope_f.params;

        if !include_proposed || scope != AccessScope::Owner {
            where_parts.push("d.trust = 'owner_confirmed'".to_owned());
        }
        if let Some(eid) = q.entity_id.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("d.entity_id = ?".to_owned());
            sql_params.push(SqlValue::Text(eid.to_owned()));
        }
        if let Some(dom) = q.domain.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("d.domain = ?".to_owned());
            sql_params.push(SqlValue::Text(dom.to_owned()));
        }
        match q.status.map(str::trim).filter(|s| !s.is_empty()) {
            Some("all") => {}
            Some(st) => {
                where_parts.push("d.status = ?".to_owned());
                sql_params.push(SqlValue::Text(st.to_owned()));
            }
            None => {
                where_parts.push("d.status NOT IN ('dropped', 'superseded')".to_owned());
            }
        }
        if let Some(due) = q.due_before.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("d.revisit_at IS NOT NULL AND d.revisit_at <= ?".to_owned());
            sql_params.push(SqlValue::Text(due.to_owned()));
        }

        let query_expr = q
            .query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                cjk_tokens(s)
                    .into_iter()
                    .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(" OR ")
            })
            .filter(|s| !s.is_empty());

        let ver_col = if decisions_table_has_version_col(&conn) {
            "d.version"
        } else {
            "1"
        };
        let (sql, final_params) = if let Some(expr) = query_expr {
            let mut p = Vec::with_capacity(sql_params.len() + 2);
            p.push(SqlValue::Text(expr));
            p.extend(sql_params);
            p.push(SqlValue::Integer((cap * 3).min(90) as i64));
            (
                format!(
                    "SELECT d.id, d.decision_key, d.topic, d.domain, d.entity_id, d.visibility, d.trust, d.kind,
                            d.context_summary, d.decision_text, d.rationale, d.expected_outcome, d.confidence,
                            d.revisit_at, d.status, d.superseded_by, d.source_agent, d.source_artifact,
                            d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}, abs(bm25(decisions_fts))
                     FROM decisions_fts
                     JOIN decisions d ON d.id = decisions_fts.rowid
                     WHERE decisions_fts MATCH ? AND {}
                     ORDER BY bm25(decisions_fts), d.updated_at DESC
                     LIMIT ?",
                    where_parts.join(" AND ")
                ),
                p,
            )
        } else {
            let mut p = sql_params;
            p.push(SqlValue::Integer((cap * 3).min(90) as i64));
            let order = if q.due_before.is_some() {
                "d.revisit_at ASC, d.updated_at DESC"
            } else {
                "d.updated_at DESC, d.id DESC"
            };
            (
                format!(
                    "SELECT d.id, d.decision_key, d.topic, d.domain, d.entity_id, d.visibility, d.trust, d.kind,
                            d.context_summary, d.decision_text, d.rationale, d.expected_outcome, d.confidence,
                            d.revisit_at, d.status, d.superseded_by, d.source_agent, d.source_artifact,
                            d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}, 0.0
                     FROM decisions d
                     WHERE {}
                     ORDER BY {order}
                     LIMIT ?",
                    where_parts.join(" AND ")
                ),
                p,
            )
        };

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(final_params), |r| {
                let (id, rec) = row_to_decision_with_id(r)?;
                let bm25: f64 = r.get(23)?;
                Ok((id, rec, bm25))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let max_bm25 = rows
            .iter()
            .map(|(_, _, b)| *b)
            .fold(0.0_f64, f64::max)
            .max(1e-6);

        for (id, rec, bm25) in rows {
            let latest = load_latest_calibration(&conn, id, &rec.decision_key)?;
            if let Some(want_verdict) = q.verdict.map(str::trim).filter(|s| !s.is_empty()) {
                let matched = latest
                    .as_ref()
                    .is_some_and(|c| c.verdict.eq_ignore_ascii_case(want_verdict));
                if !matched {
                    continue;
                }
            }
            let mut score = if bm25 > 0.0 { bm25 / max_bm25 } else { 0.5 };
            if let Some(ref cal) = latest {
                if cal.owner_verified {
                    score += 0.15;
                }
                if matches!(cal.verdict.as_str(), "miss" | "partial") {
                    score += 0.25;
                }
            }
            if rec.status == "open" {
                score += 0.05;
            }
            seen_keys.insert(rec.decision_key.clone());
            results.push(DecisionWithCalibration {
                unconfirmed_proposal: rec.trust != "owner_confirmed",
                decision: rec,
                latest_calibration: latest,
                score: Some((score * 1000.0).round() / 1000.0),
                conflict_warnings: Vec::new(),
            });
        }
    }

    // Owner read-your-own-writes overlay of un-drained inbox proposals (strictly owner-only).
    if include_proposed {
        let inbox_path = cfg.decisions.resolve_inbox_path(home);
        let q_tokens: Vec<String> = q
            .query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(cjk_tokens)
            .unwrap_or_default();
        for rec in read_inbox_proposals(&inbox_path).into_iter().rev() {
            if seen_keys.contains(&rec.decision_key) {
                continue;
            }
            match q.status.map(str::trim).filter(|s| !s.is_empty()) {
                Some("all") => {}
                Some(st) if rec.status != st => continue,
                Some(_) => {}
                None if matches!(rec.status.as_str(), "dropped" | "superseded") => continue,
                None => {}
            }
            if let Some(eid) = q.entity_id.map(str::trim).filter(|s| !s.is_empty())
                && rec.entity_id.as_deref() != Some(eid)
            {
                continue;
            }
            if let Some(dom) = q.domain.map(str::trim).filter(|s| !s.is_empty())
                && rec.domain != dom
            {
                continue;
            }
            if !q_tokens.is_empty() {
                let hay = format!("{} {} {}", rec.topic, rec.decision_text, rec.expected_outcome)
                    .to_lowercase();
                if !q_tokens.iter().any(|t| hay.contains(t)) {
                    continue;
                }
            }
            seen_keys.insert(rec.decision_key.clone());
            results.push(DecisionWithCalibration {
                unconfirmed_proposal: true,
                decision: rec,
                latest_calibration: None,
                score: Some(0.1),
                conflict_warnings: Vec::new(),
            });
        }
    }

    if q.query.is_some_and(|s| !s.trim().is_empty()) {
        results.sort_by(|a, b| {
            b.score
                .unwrap_or(0.0)
                .partial_cmp(&a.score.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.decision.updated_at.cmp(&a.decision.updated_at))
        });
    }
    results.truncate(cap);
    if cfg.decisions.conflict_detection.enabled && !results.is_empty() {
        let active = load_active_decisions_for_conflict(home, scope, policy, cfg)?;
        for item in &mut results {
            item.conflict_warnings = compute_conflicts_against(
                &item.decision,
                &active,
                &cfg.decisions.conflict_detection,
            );
        }
    }
    Ok(results)
}

fn row_to_decision_with_id(r: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, DecisionRecord)> {
    let version = r.get::<_, i64>(22)?.max(1) as u64;
    Ok((
        r.get(0)?,
        DecisionRecord {
            decision_key: r.get(1)?,
            topic: r.get(2)?,
            domain: r.get(3)?,
            entity_id: r.get(4)?,
            visibility: r.get(5)?,
            trust: r.get(6)?,
            kind: r.get(7)?,
            context_summary: r.get(8)?,
            decision_text: r.get(9)?,
            rationale: r.get(10)?,
            expected_outcome: r.get(11)?,
            confidence: r.get(12)?,
            revisit_at: r.get(13)?,
            status: r.get(14)?,
            superseded_by: r.get(15)?,
            supersedes_key: None,
            source_agent: r.get(16)?,
            source_artifact: r.get(17)?,
            source_ref: r.get(18)?,
            content_sha256: r.get(19)?,
            version,
            expected_version: None,
            created_at: r.get(20)?,
            updated_at: r.get(21)?,
        },
    ))
}

fn load_latest_calibration(
    conn: &Connection,
    decision_id: i64,
    decision_key: &str,
) -> Result<Option<CalibrationRecord>, DecisionError> {
    let row = conn
        .query_row(
            "SELECT calibration_key, calibrated_at, run_kind, verdict, observed_facts, lesson,
                    evidence_refs_json, model, owner_verified
             FROM decision_calibrations
             WHERE decision_id = ?
             ORDER BY owner_verified DESC, calibrated_at DESC, id DESC
             LIMIT 1",
            [decision_id],
            |r| {
                let refs_raw: String = r.get(6)?;
                let evidence_refs: Vec<String> =
                    serde_json::from_str(&refs_raw).unwrap_or_default();
                Ok(CalibrationRecord {
                    calibration_key: r.get(0)?,
                    decision_key: decision_key.to_owned(),
                    calibrated_at: r.get(1)?,
                    run_kind: r.get(2)?,
                    verdict: r.get(3)?,
                    observed_facts: r.get(4)?,
                    lesson: r.get(5)?,
                    evidence_refs,
                    model: r.get(7)?,
                    owner_verified: r.get::<_, i64>(8)? != 0,
                    next_revisit_at: None,
                })
            },
        )
        .optional()?;
    Ok(row)
}

/// Deterministic 0-LLM `ut_context_pack` assembly honoring `ScopePolicy` & `UtRuntimeConfig`.
pub fn build_context_pack(
    kb_pool: &ReadPool,
    home: Option<&Path>,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    q: &ContextPackQuery<'_>,
) -> Result<ContextPackResult, DecisionError> {
    let topic = q.topic.trim();
    if topic.is_empty() || topic.chars().count() > 240 {
        return Err(DecisionError::InvalidInput(
            "topic must be 1..=240 chars".into(),
        ));
    }
    let total_budget = q
        .token_budget
        .unwrap_or(cfg.context_pack.default_token_budget)
        .clamp(400, 6000);
    let half_life_days = cfg.context_pack.half_life_days;
    let (w_dec, w_ent, w_brief, w_chunk) = cfg.context_pack.section_weights.normalized();

    let mut used_tokens = 0i64;
    let mut dropped_sections = Vec::new();
    let mut sentinel_redacted = 0u64;

    // 1. Entities section (fast direct anchor lookup + indexed 1-hop outgoing relations)
    let ent_budget = ((total_budget as f64) * w_ent).round() as i64;
    let mut entities_out = Vec::new();
    let anchor_target = q.entity_id.filter(|s| !s.trim().is_empty()).unwrap_or(topic);
    let kb_conn = kb_pool
        .connection()
        .map_err(|e| DecisionError::Search(e.to_string()))?;
    if let Some(entry) = load_anchor_entity_fast(&kb_conn, scope, policy, anchor_target)? {
        if scope == AccessScope::WorkOnly && policy.contains_sentinel(&entry.to_string()) {
            sentinel_redacted += 1;
        } else {
            let est = estimate_tokens(&entry.to_string());
            if used_tokens + est <= total_budget {
                used_tokens += est;
                entities_out.push(entry);
            } else {
                dropped_sections.push("entities".to_owned());
            }
        }
    }
    // 1.5 Optional project staffing summary (high-signal, compact ~80-150 tokens; placed right
    // after anchor entity so default token budgets never starve project staffing & risk alerts).
    let mut staffing_summary = None;
    let mut staffing_gaps: Vec<ContextGap> = Vec::new();
    let anchor_entity_id: Option<String> = entities_out
        .first()
        .and_then(|e| e.get("id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            q.entity_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    let anchor_name: String = entities_out
        .first()
        .and_then(|e| e.get("name"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| topic.to_owned());
    if let Some(mut pctx) = crate::staffing::load_project_staffing_context(
        &kb_conn,
        anchor_entity_id.as_deref(),
        &anchor_name,
        None,
    )
    .map_err(|e| DecisionError::Search(e.to_string()))?
    {
        pctx.members_this_week.truncate(8);
        let serialized = serde_json::to_string(&pctx).unwrap_or_default();
        if scope == AccessScope::WorkOnly && policy.contains_sentinel(&serialized) {
            sentinel_redacted += 1;
        } else {
            let est = estimate_tokens(&serialized);
            if used_tokens + est <= total_budget {
                used_tokens += est;
                for alert in &pctx.alerts {
                    staffing_gaps.push(ContextGap {
                        code: alert.code.clone(),
                        severity: alert.severity.clone(),
                        detail: alert.detail.clone(),
                        count: None,
                    });
                }
                staffing_summary = Some(pctx);
            } else {
                dropped_sections.push("staffing_summary".to_owned());
            }
        }
    }
    let ent_leftover = (ent_budget - used_tokens).max(0);

    // 2. Related decisions section (strictly honoring trust + scope)
    let mut related_decisions = Vec::new();
    let mut recalled_decision_keys: HashSet<String> = HashSet::new();
    let dec_budget = if q.include_decisions {
        ((total_budget as f64) * w_dec).round() as i64 + ent_leftover
    } else {
        0
    };
    let mut dec_used = 0i64;
    if q.include_decisions
        && let Some(h) = home
    {
        let max_d = cfg.context_pack.max_decisions;
        // Confirmed decisions first
        let mut candidates = recall_decisions(
            h,
            scope,
            policy,
            cfg,
            &RecallQuery {
                query: Some(topic),
                entity_id: q.entity_id,
                domain: q.domain,
                status: None,
                verdict: None,
                due_before: None,
                include_proposed: false,
                limit: max_d,
            },
        )?;
        // Under Owner scope, append up to 2 unconfirmed proposals clearly marked.
        if scope == AccessScope::Owner {
            let proposed = recall_decisions(
                h,
                scope,
                policy,
                cfg,
                &RecallQuery {
                    query: Some(topic),
                    entity_id: q.entity_id,
                    domain: q.domain,
                    status: Some("proposed"),
                    verdict: None,
                    due_before: None,
                    include_proposed: true,
                    limit: 2,
                },
            )?;
            let existing: HashSet<String> = candidates
                .iter()
                .map(|c| c.decision.decision_key.clone())
                .collect();
            for p in proposed {
                if !existing.contains(&p.decision.decision_key) {
                    candidates.push(p);
                }
            }
        }

        // WorkOnly cross-ref defense: ensure decision.source_artifact (if present) is also allowed.
        let mut work_art_cache: HashMap<String, bool> = HashMap::new();
        for mut item in candidates {
            if scope == AccessScope::WorkOnly {
                if let Some(ref sa) = item.decision.source_artifact {
                    let allowed = *work_art_cache.entry(sa.clone()).or_insert_with(|| {
                        let art_f = policy.sql_filter(scope, ScopeTable::Artifacts, "a");
                        let mut p = Vec::with_capacity(art_f.params.len() + 1);
                        p.push(SqlValue::Text(sa.clone()));
                        p.extend(art_f.params);
                        kb_pool
                            .with_connection(|c| {
                                Ok(c.query_row(
                                    &format!("SELECT EXISTS(SELECT 1 FROM artifacts a WHERE a.id=? AND {})", art_f.sql),
                                    params_from_iter(p),
                                    |r| r.get::<_, bool>(0),
                                )?)
                            })
                            .unwrap_or(false)
                    });
                    if !allowed {
                        sentinel_redacted += 1;
                        continue;
                    }
                }
                let serialized = serde_json::to_string(&item).unwrap_or_default();
                if policy.contains_sentinel(&serialized) {
                    sentinel_redacted += 1;
                    continue;
                }
            }
            item.decision.context_summary =
                truncate_chars(&item.decision.context_summary, MAX_SNIPPET_CHARS);
            let est = estimate_tokens(&serde_json::to_string(&item).unwrap_or_default());
            if dec_used + est <= dec_budget && used_tokens + est <= total_budget {
                dec_used += est;
                used_tokens += est;
                recalled_decision_keys.insert(item.decision.decision_key.clone());
                related_decisions.push(item);
            } else if !dropped_sections.iter().any(|s| s == "related_decisions") {
                dropped_sections.push("related_decisions".to_owned());
            }
        }
    }
    let dec_leftover = (dec_budget - dec_used).max(0);

    // 3. Briefs / active claims section
    let brief_budget = ((total_budget as f64) * w_brief).round() as i64 + dec_leftover;
    let mut brief_used = 0i64;
    let mut claims_out = Vec::new();
    let claim_rows = claims_filtered_with_policy(
        kb_pool,
        scope,
        policy,
        &ClaimsQuery {
            topic: Some(topic),
            status: None,
            include_rejected: false,
            domain: q.domain,
            entity_id: q.entity_id,
            artifact_id: None,
            include_legacy: false,
            include_superseded: false,
            include_drafts: false,
            limit: 6,
        },
    )
    .map_err(|e| DecisionError::Search(e.to_string()))?;
    for c in claim_rows {
        let entry = serde_json::json!({
            "topic": truncate_chars(&c.topic, 120),
            "text": truncate_chars(&c.text, MAX_SNIPPET_CHARS),
            "status": c.status,
            "doc_date": c.doc_date,
            "source_artifact": c.source_artifact,
        });
        if scope == AccessScope::WorkOnly && policy.contains_sentinel(&entry.to_string()) {
            sentinel_redacted += 1;
            continue;
        }
        let est = estimate_tokens(&entry.to_string());
        if brief_used + est <= brief_budget && used_tokens + est <= total_budget {
            brief_used += est;
            used_tokens += est;
            claims_out.push(entry);
        } else if !dropped_sections.iter().any(|s| s == "claims") {
            dropped_sections.push("claims".to_owned());
        }
    }
    let brief_leftover = (brief_budget - brief_used).max(0);

    // 4. Two-stage filtered + time-decayed chunks + recent timeline
    let chunk_budget = ((total_budget as f64) * w_chunk).round() as i64 + brief_leftover;
    let search_opts = ContextSearchOptions {
        half_life_days,
        min_raw_relevance: cfg.context_pack.min_raw_relevance,
        noise_filter_enabled: cfg.context_pack.noise_filter_enabled,
        min_fact_body_chars: cfg.context_pack.min_fact_body_chars,
        extra_noise_patterns: &cfg.context_pack.extra_noise_patterns,
    };
    let (search_res, search_stats) = search_for_context_pack(
        kb_pool,
        scope,
        policy,
        topic,
        q.domain,
        q.entity_id,
        8,
        chunk_budget.max(200),
        &search_opts,
    )
    .map_err(|e| DecisionError::Search(e.to_string()))?;
    let mut recent_facts = Vec::new();
    for hit in search_res.hits {
        let untrusted = is_untrusted_external_kind(&hit.kind);
        let entry = serde_json::json!({
            "artifact_id": hit.artifact_id,
            "title": truncate_chars(&hit.title, 120),
            "kind": hit.kind,
            "domain": hit.domain,
            "snippet": truncate_chars(&hit.snippet, MAX_SNIPPET_CHARS),
            "score": (hit.score * 1000.0).round() / 1000.0,
            "updated_at": hit.updated_at,
            "untrusted_external": untrusted,
        });
        if scope == AccessScope::WorkOnly && policy.contains_sentinel(&entry.to_string()) {
            sentinel_redacted += 1;
            continue;
        }
        let est = estimate_tokens(&entry.to_string());
        if used_tokens + est <= total_budget {
            used_tokens += est;
            recent_facts.push(entry);
        } else if !dropped_sections.iter().any(|s| s == "recent_facts") {
            dropped_sections.push("recent_facts".to_owned());
        }
    }

    // Remaining budget -> fast recent timeline (no count(*) scan, single shared connection).
    let mut timeline_out = Vec::new();
    if used_tokens + 60 < total_budget {
        let cutoff_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
            .saturating_sub((q.lookback_days.clamp(1, 90) as i64) * 86_400);
        let cutoff_iso = epoch_secs_to_utc_iso(cutoff_secs);
        let ev_f = policy.sql_filter(scope, ScopeTable::Events, "ev");
        let mut ev_params = ev_f.params;
        let mut where_parts = vec![ev_f.sql, "ev.ts >= ?".to_owned()];
        ev_params.push(SqlValue::Text(cutoff_iso));
        if let Some(dom) = q.domain.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("ev.domain = ?".to_owned());
            ev_params.push(SqlValue::Text(dom.to_owned()));
        }
        if let Some(eid) = q.entity_id.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("ev.entity_id = ?".to_owned());
            ev_params.push(SqlValue::Text(eid.to_owned()));
        }
        let like = format!("%{topic}%");
        where_parts.push("ev.summary LIKE ?".to_owned());
        ev_params.push(SqlValue::Text(like));
        let tl_sql = format!(
            "SELECT ev.id, ev.event_key, ev.kind, ev.ts, ev.summary, ev.artifact_id
             FROM events ev
             WHERE {}
             ORDER BY ev.ts DESC, ev.id DESC
             LIMIT 6",
            where_parts.join(" AND ")
        );
        let mut stmt = kb_conn.prepare(&tl_sql)?;
        let rows = stmt
            .query_map(params_from_iter(ev_params), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, event_key, kind, ts, summary, artifact_id) in rows {
            if let Some(ref ek) = event_key
                && (recalled_decision_keys.contains(ek)
                    || recalled_decision_keys.contains(&format!("evt:{ek}")))
            {
                continue;
            }
            let entry = serde_json::json!({
                "id": id,
                "kind": kind,
                "ts": ts,
                "summary": truncate_chars(&summary, MAX_SNIPPET_CHARS),
                "artifact_id": artifact_id,
                "untrusted_external": is_untrusted_external_kind(&kind),
            });
            if scope == AccessScope::WorkOnly && policy.contains_sentinel(&entry.to_string()) {
                sentinel_redacted += 1;
                continue;
            }
            let est = estimate_tokens(&entry.to_string());
            if used_tokens + est <= total_budget {
                used_tokens += est;
                timeline_out.push(entry);
            } else {
                dropped_sections.push("timeline".to_owned());
                break;
            }
        }
    }

    // Collect deduplicated decision conflict warnings from recalled decisions.
    let mut pack_conflicts: Vec<DecisionConflictWarning> = Vec::new();
    let mut seen_conflict_pairs: HashSet<(String, String)> = HashSet::new();
    for item in &related_decisions {
        for w in &item.conflict_warnings {
            let pair = if w.decision_key <= w.conflicting_key {
                (w.decision_key.clone(), w.conflicting_key.clone())
            } else {
                (w.conflicting_key.clone(), w.decision_key.clone())
            };
            if seen_conflict_pairs.insert(pair) {
                pack_conflicts.push(w.clone());
            }
        }
    }

    // Build real, DB/ledger-grounded completeness gaps.
    let mut gaps: Vec<ContextGap> = Vec::new();

    // Gap 1: stale_source_data (newest scoped canonical artifact mtime older than stale_after_hours)
    let newest_mtime_secs = query_newest_artifact_mtime_secs(&kb_conn, scope, policy)?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let stale_limit_secs = (cfg.context_pack.stale_after_hours as i64).saturating_mul(3600);
    match newest_mtime_secs {
        None => {
            gaps.push(ContextGap {
                code: "stale_source_data".to_owned(),
                severity: "warn".to_owned(),
                detail: "no canonical artifacts found in scoped KB".to_owned(),
                count: None,
            });
        }
        Some(newest) if newest > 0 && now_secs.saturating_sub(newest) > stale_limit_secs => {
            let age_hours = now_secs.saturating_sub(newest) / 3600;
            gaps.push(ContextGap {
                code: "stale_source_data".to_owned(),
                severity: "warn".to_owned(),
                detail: format!(
                    "newest scoped artifact is {age_hours}h old (threshold {}h)",
                    cfg.context_pack.stale_after_hours
                ),
                count: None,
            });
        }
        _ => {}
    }

    // Gap 2: pending_capture_queue
    if q.capture_queue_pending > 0 {
        gaps.push(ContextGap {
            code: "pending_capture_queue".to_owned(),
            severity: "warn".to_owned(),
            detail: format!(
                "{} captured entries pending drain into ut-kb",
                q.capture_queue_pending
            ),
            count: Some(q.capture_queue_pending as usize),
        });
    }

    // Gap 3: media_or_unparsed_omitted
    if search_stats.media_or_unparsed_omitted > 0 {
        gaps.push(ContextGap {
            code: "media_or_unparsed_omitted".to_owned(),
            severity: "info".to_owned(),
            detail: format!(
                "{} matched candidate(s) contained unparsed media/attachment placeholders",
                search_stats.media_or_unparsed_omitted
            ),
            count: Some(search_stats.media_or_unparsed_omitted),
        });
    }

    // Gap 4: filtered_low_signal
    if search_stats.filtered_low_signal > 0 {
        let suffix = if recent_facts.is_empty() {
            " (all matched fact candidates were filtered out)"
        } else {
            ""
        };
        gaps.push(ContextGap {
            code: "filtered_low_signal".to_owned(),
            severity: "info".to_owned(),
            detail: format!(
                "{} low-signal chat/placeholder candidate(s) filtered before time-decay ranking{suffix}",
                search_stats.filtered_low_signal
            ),
            count: Some(search_stats.filtered_low_signal),
        });
    }

    // Gap 5: budget_truncated
    if !dropped_sections.is_empty() || search_stats.budget_truncated {
        let detail = if dropped_sections.is_empty() {
            format!("candidate facts truncated by token_budget={total_budget}")
        } else {
            format!(
                "sections truncated by token_budget={total_budget}: {}",
                dropped_sections.join(", ")
            )
        };
        gaps.push(ContextGap {
            code: "budget_truncated".to_owned(),
            severity: "warn".to_owned(),
            detail,
            count: None,
        });
    }

    // Gap 6: decision_conflicts_present
    if !pack_conflicts.is_empty() {
        gaps.push(ContextGap {
            code: "decision_conflicts_present".to_owned(),
            severity: "warn".to_owned(),
            detail: format!(
                "{} unresolved overlapping/conflicting active decision pair(s) detected",
                pack_conflicts.len()
            ),
            count: Some(pack_conflicts.len()),
        });
    }

    // Gap 7: unconfirmed_decisions_present
    let unconfirmed_count = related_decisions
        .iter()
        .filter(|d| d.unconfirmed_proposal)
        .count();
    if unconfirmed_count > 0 {
        gaps.push(ContextGap {
            code: "unconfirmed_decisions_present".to_owned(),
            severity: "info".to_owned(),
            detail: format!(
                "{unconfirmed_count} recalled decision(s) have trust='agent_proposed' awaiting owner confirmation"
            ),
            count: Some(unconfirmed_count),
        });
    }

    gaps.extend(staffing_gaps);

    let status = if !dropped_sections.is_empty() || gaps.iter().any(|g| g.severity == "warn") {
        "partial"
    } else {
        "complete"
    }
    .to_owned();

    Ok(ContextPackResult {
        topic: topic.to_owned(),
        entities: entities_out,
        claims: claims_out,
        recent_facts,
        related_decisions,
        conflict_warnings: pack_conflicts,
        staffing_summary,
        timeline: timeline_out,
        completeness: ContextPackCompleteness {
            status,
            token_budget: total_budget,
            used_tokens,
            half_life_days,
            dropped_sections,
            sentinel_redacted,
            filtered_low_signal: search_stats.filtered_low_signal,
            filtered_below_raw_threshold: search_stats.filtered_below_raw_threshold,
            gaps,
        },
    })
}

fn query_newest_artifact_mtime_secs(
    conn: &Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
) -> Result<Option<i64>, DecisionError> {
    // Fast O(mounts) path via `freshness` (~0.02ms on production DBs) without full artifacts scan.
    let mut stmt = conn.prepare(
        "SELECT id, CAST(last_indexed_at AS INTEGER) FROM freshness WHERE NULLIF(last_indexed_at,'') IS NOT NULL",
    )?;
    let mut best_fresh: Option<i64> = None;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (mount_id, raw_ts) = row?;
        if raw_ts <= 0 {
            continue;
        }
        if scope == AccessScope::WorkOnly {
            let banned = crate::policy::BUILTIN_WORK_ONLY_BANNED_MOUNT_PREFIXES
                .iter()
                .any(|p| mount_id.starts_with(p))
                || policy
                    .work_only
                    .banned_mount_prefixes
                    .iter()
                    .any(|p| !p.is_empty() && mount_id.starts_with(p.as_str()));
            if banned {
                continue;
            }
        } else if scope == AccessScope::NonSensitive
            && (mount_id.starts_with("personal") || mount_id.starts_with("self"))
        {
            continue;
        }
        let ts = normalize_epoch_secs(raw_ts);
        best_fresh = Some(best_fresh.map_or(ts, |prev| prev.max(ts)));
    }
    if best_fresh.is_some() {
        return Ok(best_fresh);
    }

    // Fallback for minimal fixtures/tests where `freshness` is unpopulated.
    let art_f = policy.sql_filter(scope, ScopeTable::Artifacts, "a");
    let raw: Option<i64> = conn.query_row(
        &format!(
            "SELECT MAX(CASE WHEN a.mtime > 100000000000 THEN a.mtime / 1000 ELSE a.mtime END)
             FROM artifacts a
             WHERE ({}) AND a.lifecycle = 'canonical'",
            art_f.sql
        ),
        params_from_iter(art_f.params),
        |r| r.get(0),
    )?;
    Ok(raw.map(normalize_epoch_secs))
}

fn load_anchor_entity_fast(
    conn: &Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
    target: &str,
) -> Result<Option<serde_json::Value>, DecisionError> {
    let q = target.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let ql = q.to_lowercase();
    let mut p = Vec::with_capacity(ent_f.params.len() + 5);
    p.push(SqlValue::Text(q.to_owned()));
    p.push(SqlValue::Text(ql.clone()));
    p.push(SqlValue::Text(ql.clone()));
    p.extend(ent_f.params.clone());
    p.push(SqlValue::Text(q.to_owned()));
    p.push(SqlValue::Text(ql));
    let found: Option<(String, String, String, String, String)> = conn
        .query_row(
            &format!(
                "SELECT e.id, e.kind, e.domain, e.name, e.summary
                 FROM entities e
                 WHERE (e.id = ? OR lower(e.name) = ? OR instr(lower(e.name), ?) > 0) AND ({})
                 ORDER BY CASE WHEN e.id = ? THEN 0 WHEN lower(e.name) = ? THEN 1 ELSE 2 END, length(e.name) ASC
                 LIMIT 1",
                ent_f.sql
            ),
            params_from_iter(p),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((id, kind, domain, name, summary)) = found else {
        return Ok(None);
    };

    // Fast indexed lookup on PRIMARY KEY (src, dst, rel) for top-4 outgoing scoped relations.
    let dst_f = policy.sql_filter(scope, ScopeTable::Entities, "ed");
    let mut rp = Vec::with_capacity(dst_f.params.len() + 1);
    rp.extend(dst_f.params);
    rp.push(SqlValue::Text(id.clone()));
    let priv_rel = if scope == AccessScope::Owner {
        ""
    } else {
        "AND lower(r.rel) != 'family_of' AND instr(lower(r.meta_json), 'private_self') = 0"
    };
    let mut rel_stmt = conn.prepare(&format!(
        "SELECT r.rel, r.dst, ed.name, ed.domain, r.confidence, r.meta_json
         FROM relations r
         JOIN entities ed ON ed.id = r.dst AND ({})
         WHERE r.src = ? {priv_rel}
         ORDER BY r.weight DESC
         LIMIT 8",
        dst_f.sql
    ))?;
    let mut rels = Vec::new();
    let rows = rel_stmt.query_map(params_from_iter(rp), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    for row in rows {
        let (rel, dst, peer_name, dst_domain, conf, meta_json) = row?;
        if !policy.allows_relation(scope, &rel, &meta_json, &id, &dst, &domain, &dst_domain) {
            continue;
        }
        rels.push(serde_json::json!({
            "rel": rel,
            "peer_id": dst,
            "peer_name": peer_name,
            "confidence": conf,
        }));
        if rels.len() >= 4 {
            break;
        }
    }

    Ok(Some(serde_json::json!({
        "id": id,
        "kind": kind,
        "domain": domain,
        "name": name,
        "summary": truncate_chars(&summary, MAX_SNIPPET_CHARS),
        "relations": rels,
    })))
}

fn is_untrusted_external_kind(kind: &str) -> bool {
    matches!(
        kind,
        "feishu_chat"
            | "feishu_dm"
            | "feishu_mail"
            | "wechat_dm"
            | "wechat_group"
            | "wechat_intel"
            | "wechat_article"
    )
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::WorkOnlyRules;
    use crate::store::Store;

    fn sample_policy() -> ScopePolicy {
        ScopePolicy {
            version: 1,
            work_only: WorkOnlyRules {
                banned_domains: vec!["work:personal-dev".into(), "work:session_turn".into()],
                banned_kinds: vec!["wechat_group".into()],
                banned_mount_prefixes: vec!["silijian:private".into()],
                banned_entity_ids: vec!["ent:proj:secret-side".into()],
                banned_entity_prefixes: vec!["ent:person:life:".into()],
                banned_id_substrings: vec!["private_notes".into()],
                banned_uri_substrings: vec!["/personal/".into()],
                offline_export_sentinels: vec!["top_secret_sentinel".into()],
            },
        }
    }

    #[test]
    fn full_decision_lifecycle_inbox_sync_rebuild_due_verify_and_config() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let mut cfg = UtRuntimeConfig::default();
        cfg.decisions.rate_limit_per_hour = 2;
        cfg.calibration.default_revisit_days = 5;
        let policy = sample_policy();

        // 1. Propose via inbox (MCP read-only path, never touches SQLite)
        let inp1 = DecisionInput {
            decision_key: Some("dec:2026-12-26:api-freeze".into()),
            topic: "API Freeze Policy".into(),
            decision_text: "Freeze public schema before beta release".into(),
            visibility: "work".into(),
            domain: Some("work:project:alpha".into()),
            entity_id: None,
            kind: Some("decision".into()),
            context_summary: Some("Beta partners require stability".into()),
            rationale: Some("Avoid breaking downstream SDKs".into()),
            expected_outcome: Some("Zero partner schema regressions in 2 weeks".into()),
            confidence: Some(0.8),
            revisit_at: Some("2026-12-25".into()),
            source_agent: Some("zhongshuling".into()),
            source_artifact: None,
            source_ref: Some("memo-1".into()),
            supersedes_key: None,
        expected_version: None,
        };
        let r1 = append_inbox_proposal(home, None, &policy, &cfg, &inp1).unwrap();
        assert_eq!(r1.status, "queued");
        assert_eq!(r1.trust, "agent_proposed");

        // Owner can immediately read un-drained inbox proposal via overlay
        let overlay = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Freeze"),
                include_proposed: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(overlay.len(), 1);
        assert!(overlay[0].unconfirmed_proposal);

        // WorkOnly sees ZERO proposals
        let work_pre = recall_decisions(
            home,
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Freeze"),
                include_proposed: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(work_pre.is_empty());

        // Cross-domain & secret & rate-limit guards work
        let bad_domain = DecisionInput {
            domain: Some("work:personal-dev".into()),
            ..inp1.clone()
        };
        assert!(matches!(
            append_inbox_proposal(home, None, &policy, &cfg, &bad_domain),
            Err(DecisionError::PolicyViolation(_))
        ));
        let fake_tok = format!("{}demo000000000000", "sk-ant-");
        let bad_secret = DecisionInput {
            decision_text: format!("Use token {fake_tok}"),
            ..inp1.clone()
        };
        assert!(matches!(
            append_inbox_proposal(home, None, &policy, &cfg, &bad_secret),
            Err(DecisionError::PolicyViolation(_))
        ));

        // 2nd proposal ok, 3rd hits configurable rate_limit_per_hour=2
        let inp2 = DecisionInput {
            decision_key: Some("dec:2026-12-26:priv-note".into()),
            topic: "Personal rest plan".into(),
            decision_text: "Stop work by 21:00 on weekdays".into(),
            visibility: "private".into(),
            domain: Some("personal:context".into()),
            revisit_at: Some("2026-12-25".into()),
            ..inp1.clone()
        };
        append_inbox_proposal(home, None, &policy, &cfg, &inp2).unwrap();
        let inp3 = DecisionInput {
            decision_key: Some("dec:2026-12-26:third".into()),
            topic: "Third proposal".into(),
            decision_text: "Should hit rate limit".into(),
            ..inp1.clone()
        };
        assert!(matches!(
            append_inbox_proposal(home, None, &policy, &cfg, &inp3),
            Err(DecisionError::RateLimitExceeded { count: 2, limit: 2 })
        ));

        // 2. Single-writer sync drains inbox -> ledger.jsonl + ut-decisions.sqlite
        let rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(rep.inbox_read, 2);
        assert_eq!(rep.accepted, 2);
        assert_eq!(rep.ledger_total, 2);

        // 3. Direct confirmed decision + due + auto_digest + owner_manual verify (append-only)
        let confirmed_inp = DecisionInput {
            decision_key: Some("dec:2026-12-26:work-confirmed".into()),
            topic: "Cache Layer Cutover".into(),
            decision_text: "Ship read-through cache before peak traffic".into(),
            visibility: "work".into(),
            domain: Some("work:project:alpha".into()),
            revisit_at: Some("2026-12-24".into()),
            ..inp1.clone()
        };
        let rec_ok = record_decision_direct(home, None, &policy, &cfg, &confirmed_inp, true).unwrap();
        assert_eq!(rec_ok.status, "recorded");
        assert_eq!(rec_ok.trust, "owner_confirmed");

        let due = due_decisions(home, AccessScope::WorkOnly, &policy, &cfg, "2026-12-26", 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].decision.decision_key, "dec:2026-12-26:work-confirmed");

        // Under owner_card mode, auto_digest attempting 'hit' is downgraded to 'pending_owner'
        let cal_auto = apply_calibration(
            home,
            &cfg,
            &CalibrationInput {
                decision_key: "dec:2026-12-26:work-confirmed".into(),
                run_kind: "auto_digest".into(),
                verdict: "hit".into(),
                observed_facts: "P95 dropped 40%".into(),
                lesson: "auto guess".into(),
                evidence_refs: vec!["art:1".into()],
                model: "qwen4-35b".into(),
                confidence: Some(0.95),
                owner_verified: false,
                next_revisit_at: None,
            },
        )
        .unwrap();
        assert_eq!(cal_auto.verdict, "pending_owner");
        assert!(!cal_auto.owner_verified);

        // Owner manual partial bumps revisit_at by default_revisit_days (5) & stays open
        let cal_partial = apply_calibration(
            home,
            &cfg,
            &CalibrationInput {
                decision_key: "dec:2026-12-26:work-confirmed".into(),
                run_kind: "owner_manual".into(),
                verdict: "partial".into(),
                observed_facts: "Cache live on 50% traffic".into(),
                lesson: "Roll out canary metrics earlier".into(),
                evidence_refs: vec!["art:1".into()],
                model: "owner".into(),
                confidence: None,
                owner_verified: true,
                next_revisit_at: None,
            },
        )
        .unwrap();
        assert!(cal_partial.owner_verified);

        // 4. Drop ut-decisions.sqlite completely and rebuild from ledger.jsonl -> 100% parity!
        let pre_recall = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                include_proposed: true,
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        let replayed = rebuild_from_ledger(home, &cfg).unwrap();
        assert!(replayed >= 4);
        let post_recall = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                include_proposed: true,
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pre_recall.len(), post_recall.len());
        let rebuilt_work = post_recall
            .iter()
            .find(|d| d.decision.decision_key == "dec:2026-12-26:work-confirmed")
            .unwrap();
        assert_eq!(rebuilt_work.decision.status, "open");
        assert_eq!(rebuilt_work.decision.revisit_at.as_deref(), Some("2026-12-29"));
        assert_eq!(
            rebuilt_work.latest_calibration.as_ref().unwrap().verdict,
            "partial"
        );

        // WorkOnly recalls ONLY work + owner_confirmed (never private, never agent_proposed)
        let work_only = recall_decisions(
            home,
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &RecallQuery {
                include_proposed: true,
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(work_only.len(), 1);
        assert_eq!(work_only[0].decision.decision_key, "dec:2026-12-26:work-confirmed");
    }

    #[test]
    fn import_revisits_maps_fields_and_context_pack_enforces_scope_and_budget() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        store
            .transaction(|tx| {
                tx.execute_batch(&format!(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:alpha','project','work:project:alpha','Alpha Launch','Core work project','[]','2026-12-26'),
                       ('ent:proj:secret-side','project','work:personal-dev','Side Proj','Personal side repo','[]','2026-12-26');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256) VALUES
                       ('art:work1','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///work/alpha.md','Alpha Rollout Plan','Work summary',{now_secs},'public_work','spec','canonical','source','sha1'),
                       ('art:side1','markdown','repo_doc','work:personal-dev','ent:proj:secret-side','repo:side','file:///personal/side.md','Alpha Side Hack','Personal side',{now_secs},'public_work','spec','canonical','source','sha2'),
                       ('art:dm1','feishu_dm','external_source','work:project:alpha','ent:proj:alpha','source:feishu_dm','source://dm/1','Alpha Private DM','DM secret',{now_secs},'standard','note','canonical','source','sha3');
                     INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       (1,'art:work1','work:project:alpha','ent:proj:alpha',0,'Rollout','Alpha rollout milestone ready for beta verification',12),
                       (2,'art:side1','work:personal-dev','ent:proj:secret-side',0,'Side','Alpha rollout secret personal-dev notes',12),
                       (3,'art:dm1','work:project:alpha','ent:proj:alpha',0,'DM','Alpha rollout secret dm message',12);"
                ))?;
                crate::store::rebuild_fts(tx)?;
                Ok(())
            })
            .unwrap();
        drop(store);

        // Import legacy active-revisits.jsonl
        let rev_path = home.join("active-revisits.jsonl");
        std::fs::write(
            &rev_path,
            concat!(
                r#"{"id":"rev_demo_1","kind":"event_counsel","topic":"Alpha Strategy","created_at":"2026-12-22","source":"counsel","core_verdict":"Keep option B flexible","look_for":"Stakeholder accepts pilot","revisit_at":"2026-12-28","status":"open","case_ref":"memo/alpha.md"}"#,
                "\n",
                r#"{"id":"rev_demo_2","kind":"event_divination","topic":"Beta Check","created_at":"2026-12-23","source":"divination","core_verdict":"Hold announcement","look_for":"Smooth sign-off","revisit_at":"2026-12-30","status":"open","case_ref":"memo/beta.md"}"#,
                "\n"
            ),
        )
        .unwrap();
        let cfg = UtRuntimeConfig::default();
        let policy = sample_policy();
        let imp = import_revisits_jsonl(home, &rev_path, &cfg).unwrap();
        assert_eq!(imp.read, 2);
        assert_eq!(imp.imported, 2);
        // Re-running is 100% idempotent
        let imp2 = import_revisits_jsonl(home, &rev_path, &cfg).unwrap();
        assert_eq!(imp2.imported, 0);
        assert_eq!(imp2.skipped_existing, 2);

        let pool = ReadPool::open(&db_path).unwrap();
        let work_pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Alpha",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(1200),
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        let work_json = serde_json::to_string(&work_pack).unwrap();
        assert!(work_json.contains("art:work1"));
        assert!(!work_json.contains("art:side1"), "banned work:personal-dev leaked!");
        assert!(!work_json.contains("art:dm1"), "feishu_dm leaked to work_only!");
        assert!(!work_json.contains("rev_demo_1"), "private revisit leaked to work_only!");
        assert!(work_pack.completeness.used_tokens <= 1200);
    }

    #[test]
    fn decision_conflict_detection_handles_entity_topic_supersedes_and_scope() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        // 1. Seed base confirmed decision on ent:proj:alpha
        let base = DecisionInput {
            decision_key: Some("dec:conf-base".into()),
            topic: "Alpha Airport 20-Vehicle Software Pricing".into(),
            decision_text: "Quote 300k CNY for software R&D customization".into(),
            visibility: "work".into(),
            domain: Some("work:project:alpha".into()),
            entity_id: Some("ent:proj:alpha".into()),
            kind: Some("decision".into()),
            context_summary: None,
            rationale: None,
            expected_outcome: Some("Customer signs quote".into()),
            confidence: Some(0.8),
            revisit_at: Some("2026-12-30".into()),
            source_agent: Some("owner".into()),
            source_artifact: None,
            source_ref: None,
            supersedes_key: None,
        expected_version: None,
        };
        let r0 = record_decision_direct(home, None, &policy, &cfg, &base, true).unwrap();
        assert!(r0.conflict_warnings.is_empty());

        // 2. Same entity with unrelated topic -> NO conflict warning (same_entity alone is not a conflict)
        let same_ent = DecisionInput {
            decision_key: Some("dec:conf-entity".into()),
            topic: "Unrelated Hardware Delivery Schedule".into(),
            decision_text: "Ship 20 tractors in two batches".into(),
            entity_id: Some("ent:proj:alpha".into()),
            ..base.clone()
        };
        let r1 = record_decision_direct(home, None, &policy, &cfg, &same_ent, true).unwrap();
        assert_eq!(r1.status, "recorded");
        assert!(
            r1.conflict_warnings.is_empty(),
            "same_entity without topic overlap must not warn: {:?}",
            r1.conflict_warnings
        );

        // 2b. Same entity WITH contradicting/overlapping topic -> flagged as same_entity_overlapping_topic
        let same_ent_overlap = DecisionInput {
            decision_key: Some("dec:conf-entity-overlap".into()),
            topic: "Alpha Airport 20-Vehicle Software Pricing Discount".into(),
            decision_text: "Offer 50k discount on software R&D customization".into(),
            entity_id: Some("ent:proj:alpha".into()),
            ..base.clone()
        };
        let r1b = record_decision_direct(home, None, &policy, &cfg, &same_ent_overlap, true).unwrap();
        assert_eq!(r1b.status, "recorded");
        assert_eq!(r1b.conflict_warnings.len(), 1);
        assert_eq!(r1b.conflict_warnings[0].conflicting_key, "dec:conf-base");
        assert_eq!(r1b.conflict_warnings[0].reason, "same_entity_overlapping_topic");
        assert!(r1b.conflict_warnings[0].overlap_score >= cfg.decisions.conflict_detection.min_topic_jaccard);

        // 3. Overlapping topic (no entity_id) via inbox -> warning surfaced immediately + on sync
        let overlap_topic = DecisionInput {
            decision_key: Some("dec:conf-topic".into()),
            topic: "Alpha Airport 20-Vehicle Scope Cut".into(),
            decision_text: "Exclude custom dispatch platform from scope".into(),
            entity_id: None,
            ..base.clone()
        };
        let r2 = append_inbox_proposal(home, None, &policy, &cfg, &overlap_topic).unwrap();
        assert_eq!(r2.status, "queued");
        assert!(
            r2.conflict_warnings
                .iter()
                .any(|w| w.conflicting_key == "dec:conf-base" && w.reason == "overlapping_topic")
        );
        let sync_rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(sync_rep.accepted, 1);
        assert!(
            sync_rep
                .conflict_warnings
                .iter()
                .any(|w| w.decision_key == "dec:conf-topic" && w.conflicting_key == "dec:conf-base")
        );

        // 4. Private overlapping decision must NEVER leak into work_only conflicts
        let priv_dec = DecisionInput {
            decision_key: Some("dec:conf-private".into()),
            topic: "Alpha Airport Personal Reflection".into(),
            decision_text: "Private reminder on personal bandwidth".into(),
            visibility: "private".into(),
            domain: Some("personal:context".into()),
            entity_id: None,
            ..base.clone()
        };
        record_decision_direct(home, None, &policy, &cfg, &priv_dec, true).unwrap();
        let work_conflicts =
            list_decision_conflicts(home, AccessScope::WorkOnly, &policy, &cfg).unwrap();
        assert!(
            work_conflicts
                .iter()
                .all(|w| w.decision_key != "dec:conf-private" && w.conflicting_key != "dec:conf-private")
        );

        // 5. Explicit supersedes_key does NOT false-positive against the superseded key
        let superseding = DecisionInput {
            decision_key: Some("dec:conf-base-v2".into()),
            topic: "Alpha Airport 20-Vehicle Software Pricing v2".into(),
            decision_text: "Updated quote to 350k CNY with integration scope".into(),
            entity_id: Some("ent:proj:alpha".into()),
            supersedes_key: Some("dec:conf-base".into()),
            expected_version: None,
            ..base.clone()
        };
        let r3 = record_decision_direct(home, None, &policy, &cfg, &superseding, true).unwrap();
        assert_eq!(r3.status, "recorded");
        assert!(
            r3.conflict_warnings
                .iter()
                .all(|w| w.conflicting_key != "dec:conf-base"),
            "supersedes_key must not warn against superseded key: {:?}",
            r3.conflict_warnings
        );

        // Recall also surfaces conflict warnings on active overlapping decisions
        let recalled = recall_decisions(
            home,
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Alpha Airport"),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            recalled
                .iter()
                .any(|d| d.decision.decision_key == "dec:conf-base-v2" && !d.conflict_warnings.is_empty())
        );
    }

    #[test]
    fn context_pack_noise_filter_raw_relevance_decoupling_and_all_gaps() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        // Make newest artifact 48h old so stale_source_data triggers (default 24h)
        let recent_48h = now_secs - 48 * 3600;
        let older_12d = now_secs - 12 * 86_400;
        let chat_hdr = "Chat: 机场20台车合同沟通 (chat-demo-1)\nType: group\nSender: 成员A (user-demo-1)\nMessage-ID: msg-demo-1\nTime: 2026-12-25T07:58:00Z\n\n";
        let filler = "unrelated quarterly office logistics summary report ".repeat(40);
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
                     VALUES('ent:proj:airport','project','work:project:airport','机场20台车','Airport fleet project','[]','2026-12-25')",
                    [],
                )?;
                let artifacts = [
                    ("art:noise_vc", "feishu_chat", "[机场20台车合同沟通] 成员A: [Video call]", recent_48h, format!("{chat_hdr}[Video call]")),
                    ("art:noise_late", "feishu_chat", "[机场20台车合同沟通] 成员B: 我得晚点", recent_48h, format!("{chat_hdr}我得晚点")),
                    ("art:noise_ok", "feishu_chat", "[机场20台车合同沟通] 成员A: OK，那晚点", recent_48h, format!("{chat_hdr}OK，那晚点")),
                    ("art:noise_meet", "feishu_chat", "[机场20台车合同沟通] 成员B: 我马上要进入一个会了", recent_48h, format!("{chat_hdr}我马上要进入一个会了")),
                    ("art:real_quote", "feishu_chat", "[机场20台车合同沟通] 成员C: 软件研发费用列了30万", older_12d, format!("{chat_hdr}机场20台车项目软件研发费用方案估算30万，需确认接口清单和验收范围")),
                    ("art:real_scope", "feishu_chat", "[机场20台车合同沟通] 成员D: 软件合同对接运控中心数据", older_12d, format!("{chat_hdr}机场20台车软件合同不包含新建平台，直接对接运控中心业务数据做车辆调度")),
                    // Brand-new (48h) weak match: only 1 peripheral word buried in long unrelated filler
                    ("art:weak_new", "markdown", "季度行政记录", recent_48h, format!("{filler} 机场 {filler}")),
                ];
                for (i, (id, kind, title, mtime, text)) in artifacts.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                         VALUES(?,?,'external_source','work:project:airport','ent:proj:airport','source:chat',?,?,?,?,'public_work','note','canonical','source',?)",
                        params![id, kind, format!("source://{id}"), title, title, mtime, format!("sha-{i}")],
                    )?;
                    tx.execute(
                        "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                         VALUES(?,?,'work:project:airport','ent:proj:airport',0,'msg',?,30)",
                        params![(i + 1) as i64, id, text],
                    )?;
                }
                crate::store::rebuild_fts(tx)?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        // Seed 2 conflicting decisions (1 confirmed + 1 agent_proposed) to trigger both decision gaps
        record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:air-1".into()),
                topic: "机场20台车软件报价".into(),
                decision_text: "按30万软件研发预算报价并明确不含新建平台".into(),
                visibility: "work".into(),
                domain: Some("work:project:airport".into()),
                entity_id: Some("ent:proj:airport".into()),
                kind: Some("decision".into()),
                context_summary: None,
                rationale: None,
                expected_outcome: None,
                confidence: Some(0.85),
                revisit_at: Some("2026-12-30".into()),
                source_agent: Some("owner".into()),
                source_artifact: None,
                source_ref: None,
                supersedes_key: None,
            expected_version: None,
            },
            true,
        )
        .unwrap();
        record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:air-2".into()),
                topic: "机场20台车软件范围提案".into(),
                decision_text: "评估是否纳入统一管理平台二期接口".into(),
                visibility: "work".into(),
                domain: Some("work:project:airport".into()),
                entity_id: Some("ent:proj:airport".into()),
                kind: Some("decision".into()),
                context_summary: None,
                rationale: None,
                expected_outcome: None,
                confidence: Some(0.65),
                revisit_at: Some("2026-12-30".into()),
                source_agent: Some("agent".into()),
                source_artifact: None,
                source_ref: None,
                supersedes_key: None,
            expected_version: None,
            },
            false,
        )
        .unwrap();

        let pool = ReadPool::open(&db_path).unwrap();
        let pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "机场20台车软件",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(1400),
                include_decisions: true,
                capture_queue_pending: 3,
            },
        )
        .unwrap();

        // Noise chats cleared; substantive facts preserved; weak brand-new chunk cut off in Stage 1
        let fact_ids: Vec<&str> = pack
            .recent_facts
            .iter()
            .filter_map(|v| v["artifact_id"].as_str())
            .collect();
        assert!(fact_ids.contains(&"art:real_quote"), "got {fact_ids:?}");
        assert!(fact_ids.contains(&"art:real_scope"), "got {fact_ids:?}");
        assert!(!fact_ids.contains(&"art:noise_vc"));
        assert!(!fact_ids.contains(&"art:noise_late"));
        assert!(!fact_ids.contains(&"art:noise_ok"));
        assert!(!fact_ids.contains(&"art:noise_meet"));
        assert!(!fact_ids.contains(&"art:weak_new"), "weak new doc should be cut by min_raw_relevance");
        assert_eq!(pack.completeness.filtered_low_signal, 4);
        assert!(pack.completeness.filtered_below_raw_threshold >= 1);

        let gap_codes: Vec<&str> = pack
            .completeness
            .gaps
            .iter()
            .map(|g| g.code.as_str())
            .collect();
        for expected in [
            "stale_source_data",
            "pending_capture_queue",
            "media_or_unparsed_omitted",
            "filtered_low_signal",
            "decision_conflicts_present",
            "unconfirmed_decisions_present",
        ] {
            assert!(
                gap_codes.contains(&expected),
                "missing expected gap {expected}, got {gap_codes:?}"
            );
        }

        // Tight token budget triggers budget_truncated gap
        let tight = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "机场20台车软件",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(400),
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert!(
            tight
                .completeness
                .gaps
                .iter()
                .any(|g| g.code == "budget_truncated"),
            "expected budget_truncated gap, got {:?}",
            tight.completeness.gaps
        );
    }

    #[test]
    fn context_pack_all_noise_candidates_degrade_gracefully_with_explicit_gap() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let chat_hdr = "Chat: 噪音测试群 (chat-demo-2)\nType: group\nSender: 成员A (user-demo-2)\nMessage-ID: msg-demo-2\nTime: 2026-12-26T00:00:00Z\n\n";
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:only_noise','feishu_chat','external_source','work:demo',NULL,'source:chat','source://n1','[噪音测试群] 成员A: [Video call]','noise',?,'public_work','note','canonical','source','sha-n1')",
                    params![now_secs],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(1,'art:only_noise','work:demo',NULL,0,'msg',?,10)",
                    params![format!("{chat_hdr}[Video call]")],
                )?;
                crate::store::rebuild_fts(tx)?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db_path).unwrap();
        let pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &sample_policy(),
            &UtRuntimeConfig::default(),
            &ContextPackQuery {
                topic: "噪音测试群",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(1400),
                include_decisions: false,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert!(pack.recent_facts.is_empty());
        assert_eq!(pack.completeness.filtered_low_signal, 1);
        assert!(
            pack.completeness
                .gaps
                .iter()
                .any(|g| g.code == "filtered_low_signal" && g.detail.contains("all matched"))
        );
    }

    #[test]
    fn import_decision_events_maps_fields_is_idempotent_and_enforces_work_only_isolation() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let long_first_line = format!("Decision headline: {}", "x".repeat(150));
        let multi_line_summary = format!("{long_first_line}\nSecond line with execution details.");
        store
            .transaction(|tx| {
                tx.execute_batch(&format!(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:alpha','project','work:project:alpha','Alpha Core','Enterprise project','[]','2026-12-26'),
                       ('ent:proj:secret-side','project','work:personal-dev','Side Repo','Personal side repo','[]','2026-12-26');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256) VALUES
                       ('art:work-ev1','project_event','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///work/ev1.md','Alpha Decision','Work summary',{now_secs},'standard','note','canonical','source','sha-w1'),
                       ('art:priv-ev1','markdown','wiki_note','personal:notes',NULL,'personal-wiki','file:///priv/ev1.md','Personal Note','Private summary',{now_secs},'private_self','note','canonical','source','sha-p1'),
                       ('art:side-ev1','markdown','repo_doc','work:personal-dev','ent:proj:secret-side','repo:side','file:///side/ev1.md','Side Note','Side summary',{now_secs},'public_work','note','canonical','source','sha-s1');"
                ))?;
                // 1. PR merge event (online:gh:pr:*) -> MUST be skipped as not_a_decision:pr_merge
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity)
                     VALUES(101,'online:gh:pr:demo-org/alpha-repo#42','decision','work:project:alpha','ent:proj:alpha','2026-11-30 09:47','git-remote','[PR #42 MERGED] chore: bump deps','art:work-ev1','standard')",
                    [],
                )?;
                // 1b. PR merge event with non-PR event_key but git-remote + [PR #N MERGED] topic -> MUST be skipped
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity)
                     VALUES(106,'ev:custom:pr','decision','work:project:alpha','ent:proj:alpha','2026-11-30 10:00','git-remote','[PR #99 MERGED] fix typo in docs','art:work-ev1','standard')",
                    [],
                )?;
                // 1c. Genuine project decision event (hub:project_events:*) -> owner_confirmed + open
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity)
                     VALUES(107,'hub:project_events:pe_alpha_dec-1','decision','work:project:alpha','ent:proj:alpha','2026-11-30 09:47','',?,'art:work-ev1','standard')",
                    params![multi_line_summary],
                )?;
                // 2. Private sensitivity event from machine collector (non-bot, non-project_events) -> agent_proposed
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity)
                     VALUES(102,NULL,'decision','work:project:alpha',NULL,'2026-12-08T10:34:00Z','planner','Keep private personal diary isolated from enterprise views','art:priv-ev1','private_self')",
                    [],
                )?;
                // 3. Event in a scope-policy banned work domain with unknown empty agent -> visibility='private' & agent_proposed
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity)
                     VALUES(103,'ev:side:1','decision','work:personal-dev','ent:proj:secret-side','2026-12-10T11:00:00Z','','Side project roadmap stays local to owner','art:side-ev1','public_work')",
                    [],
                )?;
                // 4. Non-decision event (must be ignored completely)
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity)
                     VALUES(104,'ev:note:1','note','work:project:alpha','ent:proj:alpha','2026-12-11T11:00:00Z','git-remote','Ordinary non-decision note','art:work-ev1','standard')",
                    [],
                )?;
                // 5. Bot-authored work decision with dangling artifact_id -> owner_confirmed + source_ref preserved
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity)
                     VALUES(105,'ev:dangling:1','decision','work:project:alpha','ent:proj:alpha','2026-12-12T08:00:00Z','bot:advisor','Retain historical milestone even if artifact pruned','art:missing-999','public_work')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db_path).unwrap();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        // Dry run: reports exact counts (2 PR merges skipped, 4 imported) without creating files
        let dry = import_decision_events(home, &pool, &policy, &cfg, true).unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.scanned, 6);
        assert_eq!(dry.imported, 4);
        assert_eq!(dry.skipped, 2);
        assert_eq!(dry.skipped_reasons.get("not_a_decision:pr_merge"), Some(&2));
        assert_eq!(dry.by_agent.get("bot:advisor"), Some(&1));
        assert_eq!(dry.by_agent.get("planner"), Some(&1));
        assert_eq!(dry.by_agent.get("(empty)"), Some(&2));
        assert_eq!(dry.by_visibility.get("work"), Some(&2));
        assert_eq!(dry.by_visibility.get("private"), Some(&2));
        assert_eq!(dry.by_trust.get("owner_confirmed"), Some(&2));
        assert_eq!(dry.by_trust.get("agent_proposed"), Some(&2));
        assert!(!cfg.decisions.resolve_db_path(home).exists());
        assert!(!cfg.decisions.resolve_ledger_path(home).exists());

        // Real import
        let real = import_decision_events(home, &pool, &policy, &cfg, false).unwrap();
        assert!(!real.dry_run);
        assert_eq!(real.scanned, 6);
        assert_eq!(real.imported, 4);
        assert_eq!(real.skipped, 2);
        assert_eq!(real.by_agent, dry.by_agent);
        assert_eq!(real.by_visibility, dry.by_visibility);
        assert_eq!(real.by_trust, dry.by_trust);

        // Idempotent second run: 0 imported, 2 PR merges skipped + 4 existing keys skipped
        let again = import_decision_events(home, &pool, &policy, &cfg, false).unwrap();
        assert_eq!(again.scanned, 6);
        assert_eq!(again.imported, 0);
        assert_eq!(again.skipped, 6);
        assert_eq!(again.skipped_reasons.get("not_a_decision:pr_merge"), Some(&2));
        assert_eq!(again.skipped_reasons.get("existing_decision_key"), Some(&4));

        // Verify field mappings under Owner scope (include_proposed=true sees all 4)
        let owner_all = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                include_proposed: true,
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(owner_all.len(), 4);

        let proj_dec = owner_all
            .iter()
            .find(|d| d.decision.decision_key == "evt:hub:project_events:pe_alpha_dec-1")
            .unwrap();
        assert!(proj_dec.decision.topic.chars().count() <= 120);
        assert!(!proj_dec.decision.topic.contains('\n'));
        assert_eq!(proj_dec.decision.domain, "work:project:alpha");
        assert_eq!(proj_dec.decision.entity_id.as_deref(), Some("ent:proj:alpha"));
        assert_eq!(proj_dec.decision.visibility, "work");
        assert_eq!(proj_dec.decision.trust, "owner_confirmed");
        assert_eq!(proj_dec.decision.status, "open");
        assert_eq!(proj_dec.decision.created_at, "2026-11-30T09:47:00Z");
        assert_eq!(proj_dec.decision.source_ref, "event:107|art:work-ev1");
        assert_eq!(proj_dec.decision.source_artifact.as_deref(), Some("art:work-ev1"));
        assert!(proj_dec.latest_calibration.is_none());

        let priv_dec = owner_all
            .iter()
            .find(|d| d.decision.decision_key == "evt:102")
            .unwrap();
        assert_eq!(priv_dec.decision.visibility, "private");
        assert_eq!(priv_dec.decision.trust, "agent_proposed");
        assert_eq!(priv_dec.decision.status, "proposed");

        let side_dec = owner_all
            .iter()
            .find(|d| d.decision.decision_key == "evt:ev:side:1")
            .unwrap();
        assert_eq!(side_dec.decision.visibility, "private");
        assert_eq!(side_dec.decision.domain, "work:personal-dev");
        assert_eq!(side_dec.decision.trust, "agent_proposed");
        assert_eq!(side_dec.decision.status, "proposed");

        let dangling_dec = owner_all
            .iter()
            .find(|d| d.decision.decision_key == "evt:ev:dangling:1")
            .unwrap();
        assert_eq!(dangling_dec.decision.source_artifact, None);
        assert_eq!(dangling_dec.decision.source_ref, "event:105|art:missing-999");
        assert_eq!(dangling_dec.decision.trust, "owner_confirmed");

        // WorkOnly scope MUST NOT see private_self, banned-domain, or agent_proposed items
        let work_all = recall_decisions(
            home,
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &RecallQuery {
                include_proposed: true,
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(work_all.len(), 2);
        assert!(
            work_all
                .iter()
                .all(|d| d.decision.visibility == "work"
                    && d.decision.trust == "owner_confirmed"
                    && d.decision.decision_key != "evt:102"
                    && d.decision.decision_key != "evt:ev:side:1")
        );

        // Querying specifically for private terms under WorkOnly returns 0 hits
        let work_priv_q = recall_decisions(
            home,
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("diary"),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(work_priv_q.is_empty());

        // Rebuild from ledger.jsonl restores all 4 imported decisions cleanly
        let replayed = rebuild_from_ledger(home, &cfg).unwrap();
        assert_eq!(replayed, 4);
        let owner_after = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                include_proposed: true,
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(owner_after.len(), 4);
    }

    #[test]
    fn nine_distinct_decisions_on_one_entity_yield_zero_conflicts_while_contradicting_pair_flags() {
        // Why min_topic_jaccard = 0.25 with >= 2 shared cjk_tokens terms:
        // Distinct project decisions under the same entity share at most 0-1 generic domain terms
        // (Jaccard < 0.08), whereas two decisions contradicting/modifying the same sub-topic share
        // the core subject terms (Jaccard >= 0.28..0.70).
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        let distinct_topics = [
            ("dec:proj:1", "[DEC-1] 本期交付系统清单（核心模块是否纳入）", "本期仅交付主控与调度核心模块"),
            ("dec:proj:2", "[DEC-2] Type I / Type II 车型正式代号与差异归口", "统一采用标准代号区分两代车型"),
            ("dec:proj:3", "[DEC-3] 生产 OS 版本（后台 VM vs 车端域控）", "后台用 LTS，车端锁定制版本"),
            ("dec:proj:4", "[DEC-4] 自动充电（Auto Charging）交付范围", "首期不含自动充电对接"),
            ("dec:proj:5", "[DEC-5] 未交付 VM 的文档兜底写法", "架构文档明确标注待客户环境就绪"),
            ("dec:proj:6", "[DEC-6] 术语对齐（Business Console / 软硬 RMU）", "对外材料统一英文标准缩写"),
            ("dec:proj:7", "[DEC-7] 测试环境网络隔离与白名单配置", "独立 VLAN 配合最小端口白名单"),
            ("dec:proj:8", "[DEC-8] 沟通方式与角色边界（不单聊、不替售后扛进度主责）", "全部结论回落公开群并抄送 PM"),
            ("dec:proj:9", "[DEC-9] 群内发言一律先给负责人审阅确认（绝对红线）", "关键口径先内部复核再对外发"),
        ];

        for (key, topic, text) in distinct_topics {
            let res = record_decision_direct(
                home,
                None,
                &policy,
                &cfg,
                &DecisionInput {
                    decision_key: Some(key.into()),
                    topic: topic.into(),
                    decision_text: text.into(),
                    visibility: "work".into(),
                    domain: Some("work:project:alpha".into()),
                    entity_id: Some("ent:proj:alpha".into()),
                    kind: Some("decision".into()),
                    context_summary: None,
                    rationale: None,
                    expected_outcome: None,
                    confidence: Some(0.85),
                    revisit_at: None,
                    source_agent: Some("owner".into()),
                    source_artifact: None,
                    source_ref: None,
                    supersedes_key: None,
                expected_version: None,
                },
                true,
            )
            .unwrap();
            assert!(
                res.conflict_warnings.is_empty(),
                "distinct decision {key} should not false-positive: {:?}",
                res.conflict_warnings
            );
        }

        let all_before = list_decision_conflicts(home, AccessScope::Owner, &policy, &cfg).unwrap();
        assert!(
            all_before.is_empty(),
            "9 distinct decisions on one entity must produce 0 conflicts, got: {all_before:?}"
        );

        // Now add a contradicting decision on the SAME entity and SAME sub-topic (自动充电交付范围)
        let contradicting = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:proj:4-contradict".into()),
                topic: "自动充电（Auto Charging）交付范围扩大至首期".into(),
                decision_text: "将自动充电接口提前纳入首期交付清单".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                entity_id: Some("ent:proj:alpha".into()),
                kind: Some("decision".into()),
                context_summary: None,
                rationale: None,
                expected_outcome: None,
                confidence: Some(0.8),
                revisit_at: None,
                source_agent: Some("owner".into()),
                source_artifact: None,
                source_ref: None,
                supersedes_key: None,
            expected_version: None,
            },
            true,
        )
        .unwrap();
        assert_eq!(contradicting.conflict_warnings.len(), 1);
        assert_eq!(contradicting.conflict_warnings[0].conflicting_key, "dec:proj:4");
        assert_eq!(
            contradicting.conflict_warnings[0].reason,
            "same_entity_overlapping_topic"
        );
        assert!(contradicting.conflict_warnings[0].overlap_score >= 0.25);

        let all_after = list_decision_conflicts(home, AccessScope::Owner, &policy, &cfg).unwrap();
        assert_eq!(all_after.len(), 1);
        assert_eq!(all_after[0].reason, "same_entity_overlapping_topic");
    }

    #[test]
    fn conflicts_are_capped_per_decision_and_sorted_by_overlap_score() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        assert_eq!(cfg.decisions.conflict_detection.max_conflicts_per_decision, 5);

        // Seed 7 overlapping decisions on the same topic with varying overlap scores
        let topics = [
            ("dec:cap:1", "Alpha Gateway Rate Limit Policy"),
            ("dec:cap:2", "Alpha Gateway Rate Limit Policy Strict"),
            ("dec:cap:3", "Alpha Gateway Rate Limit Policy Burst Quota"),
            ("dec:cap:4", "Alpha Gateway Rate Limit Policy Burst Quota Per Tenant"),
            ("dec:cap:5", "Alpha Gateway Rate Limit Policy Burst Quota Per Tenant Edge"),
            ("dec:cap:6", "Alpha Gateway Rate Limit Policy Burst Quota Per Tenant Edge Cache"),
            ("dec:cap:7", "Alpha Gateway Rate Limit Policy Burst Quota Per Tenant Edge Cache Global"),
        ];
        for (k, topic) in topics {
            record_decision_direct(
                home,
                None,
                &policy,
                &cfg,
                &DecisionInput {
                    decision_key: Some(k.into()),
                    topic: topic.into(),
                    decision_text: format!("Configure rule for {k}"),
                    visibility: "work".into(),
                    domain: Some("work:project:alpha".into()),
                    entity_id: Some("ent:proj:alpha".into()),
                    kind: Some("decision".into()),
                    context_summary: None,
                    rationale: None,
                    expected_outcome: None,
                    confidence: Some(0.8),
                    revisit_at: None,
                    source_agent: Some("owner".into()),
                    source_artifact: None,
                    source_ref: None,
                    supersedes_key: None,
                expected_version: None,
                },
                true,
            )
            .unwrap();
        }

        // Target matches all 7, must be capped at max_conflicts_per_decision=5 and sorted descending
        let target = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:cap:target".into()),
                topic: "Alpha Gateway Rate Limit Policy Override".into(),
                decision_text: "Override gateway rate limit policy".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                entity_id: Some("ent:proj:alpha".into()),
                kind: Some("decision".into()),
                context_summary: None,
                rationale: None,
                expected_outcome: None,
                confidence: Some(0.8),
                revisit_at: None,
                source_agent: Some("owner".into()),
                source_artifact: None,
                source_ref: None,
                supersedes_key: None,
            expected_version: None,
            },
            true,
        )
        .unwrap();
        assert_eq!(target.conflict_warnings.len(), 5);
        for pair in target.conflict_warnings.windows(2) {
            assert!(
                pair[0].overlap_score >= pair[1].overlap_score,
                "warnings must be sorted descending by overlap_score: {:?}",
                target.conflict_warnings
            );
        }
        assert_eq!(target.conflict_warnings[0].conflicting_key, "dec:cap:1");
    }

    #[test]
    fn drop_and_prune_write_ledger_sot_survive_rebuild_and_are_excluded_from_queries() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
                     VALUES('ent:proj:alpha','project','work:project:alpha','Alpha Core','Core','[]','2026-12-26')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:a1','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///a.md','Alpha Spec','Spec',?,'public_work','spec','canonical','source','sha-a1')",
                    params![now_secs],
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        // Simulate legacy backfill entries already in ledger + sqlite:
        // 1. A PR merge wrongly imported as owner_confirmed/open
        // 2. A machine-collector evt:* wrongly imported as owner_confirmed/open
        // 3. A genuine project decision evt:hub:project_events:*
        // 4. A superseded decision + its replacement
        let seed = [
            (
                "evt:online:gh:pr:demo/repo#74",
                "[PR #74 MERGED] Alpha Release Pipeline Tweaks",
                "Merged PR #74 for pipeline tweaks",
                "git-remote",
                Some("2026-12-20"),
                None,
            ),
            (
                "evt:collector:auto-1",
                "Alpha Release Pipeline Monitoring",
                "Auto-collected monitoring note",
                "ci-collector",
                Some("2026-12-20"),
                None,
            ),
            (
                "evt:hub:project_events:pe_alpha_1",
                "Alpha Release Pipeline Freeze",
                "Keep release pipeline frozen during peak week",
                "",
                Some("2026-12-20"),
                None,
            ),
            (
                "dec:alpha-old",
                "Alpha Release Pipeline Cadence",
                "Ship weekly on Fridays",
                "owner",
                Some("2026-12-20"),
                None,
            ),
            (
                "dec:alpha-new",
                "Alpha Release Pipeline Cadence v2",
                "Ship biweekly on Tuesdays",
                "owner",
                Some("2026-12-20"),
                Some("dec:alpha-old"),
            ),
        ];
        for (key, topic, text, agent, revisit, supersedes) in seed {
            record_decision_direct(
                home,
                None,
                &policy,
                &cfg,
                &DecisionInput {
                    decision_key: Some(key.into()),
                    topic: topic.into(),
                    decision_text: text.into(),
                    visibility: "work".into(),
                    domain: Some("work:project:alpha".into()),
                    entity_id: Some("ent:proj:alpha".into()),
                    kind: Some("decision".into()),
                    context_summary: None,
                    rationale: None,
                    expected_outcome: None,
                    confidence: Some(0.8),
                    revisit_at: revisit.map(str::to_owned),
                    source_agent: Some(agent.into()),
                    source_artifact: None,
                    source_ref: None,
                    supersedes_key: supersedes.map(str::to_owned),
                expected_version: None,
                },
                true,
            )
            .unwrap();
        }

        // Dry-run prune identifies 1 PR merge to drop and 1 machine-imported entry to lower
        let dry_prune = prune_non_decision_entries(home, &cfg, Some("not_a_decision:pr_merge"), true).unwrap();
        assert_eq!(dry_prune.dropped, vec!["evt:online:gh:pr:demo/repo#74"]);
        assert_eq!(dry_prune.lowered_trust, vec!["evt:collector:auto-1"]);

        // Real prune writes through upsert_decision_tx + append_ledger_entry
        let ledger_path = cfg.decisions.resolve_ledger_path(home);
        let lines_before = std::fs::read_to_string(&ledger_path).unwrap().lines().count();
        let real_prune = prune_non_decision_entries(home, &cfg, Some("not_a_decision:pr_merge"), false).unwrap();
        assert_eq!(real_prune.dropped_count, 1);
        assert_eq!(real_prune.lowered_trust_count, 1);
        let lines_after = std::fs::read_to_string(&ledger_path).unwrap().lines().count();
        assert_eq!(lines_after, lines_before + 2, "prune must append to ledger.jsonl");

        // Second prune is a no-op (idempotent)
        let second_prune = prune_non_decision_entries(home, &cfg, Some("not_a_decision:pr_merge"), false).unwrap();
        assert_eq!(second_prune.dropped_count, 0);
        assert_eq!(second_prune.lowered_trust_count, 0);

        // Rebuild from ledger.jsonl preserves dropped status, lowered trust, and superseded status!
        let replayed = rebuild_from_ledger(home, &cfg).unwrap();
        assert!(replayed >= 7);

        // Default recall excludes dropped AND superseded (and unconfirmed agent_proposed)
        let default_recall = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Alpha Release Pipeline"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        let keys: Vec<&str> = default_recall
            .iter()
            .map(|d| d.decision.decision_key.as_str())
            .collect();
        assert!(!keys.contains(&"evt:online:gh:pr:demo/repo#74"), "dropped leaked into recall: {keys:?}");
        assert!(!keys.contains(&"dec:alpha-old"), "superseded leaked into recall: {keys:?}");
        assert!(!keys.contains(&"evt:collector:auto-1"), "lowered agent_proposed leaked into default recall: {keys:?}");
        assert!(keys.contains(&"evt:hub:project_events:pe_alpha_1"));
        assert!(keys.contains(&"dec:alpha-new"));

        // Explicit --status dropped shows the dropped PR merge with rationale preserved
        let dropped_only = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                status: Some("dropped"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(dropped_only.len(), 1);
        assert_eq!(dropped_only[0].decision.decision_key, "evt:online:gh:pr:demo/repo#74");
        assert!(dropped_only[0].decision.rationale.contains("not_a_decision:pr_merge"));

        // due, conflicts, and context-pack related_decisions all exclude dropped & superseded
        let due = due_decisions(home, AccessScope::Owner, &policy, &cfg, "2026-12-26", 20).unwrap();
        assert!(due.iter().all(|d| !matches!(d.decision.status.as_str(), "dropped" | "superseded")));
        assert!(due.iter().all(|d| d.decision.decision_key != "evt:online:gh:pr:demo/repo#74"));
        assert!(due.iter().all(|d| d.decision.decision_key != "dec:alpha-old"));

        let conflicts = list_decision_conflicts(home, AccessScope::Owner, &policy, &cfg).unwrap();
        assert!(conflicts.iter().all(|c| {
            c.decision_key != "evt:online:gh:pr:demo/repo#74"
                && c.conflicting_key != "evt:online:gh:pr:demo/repo#74"
                && c.decision_key != "dec:alpha-old"
                && c.conflicting_key != "dec:alpha-old"
        }));

        let pool = ReadPool::open(&db_path).unwrap();
        let pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Alpha Release Pipeline",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(2000),
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert!(pack.related_decisions.iter().all(|d| {
            !matches!(d.decision.status.as_str(), "dropped" | "superseded")
                && d.decision.decision_key != "evt:online:gh:pr:demo/repo#74"
                && d.decision.decision_key != "dec:alpha-old"
        }));

        // Explicit drop_decisions on an active key works and is idempotent
        let d_dry = drop_decisions(
            home,
            &cfg,
            &["dec:alpha-new".into()],
            Some("superseded_by_manual_review"),
            true,
        )
        .unwrap();
        assert_eq!(d_dry.dropped_count, 1);
        let d_real = drop_decisions(
            home,
            &cfg,
            &["dec:alpha-new".into()],
            Some("superseded_by_manual_review"),
            false,
        )
        .unwrap();
        assert_eq!(d_real.dropped_count, 1);
        let d_again = drop_decisions(
            home,
            &cfg,
            &["dec:alpha-new".into()],
            Some("superseded_by_manual_review"),
            false,
        )
        .unwrap();
        assert_eq!(d_again.dropped_count, 0);
        assert_eq!(d_again.already_dropped_count, 1);
    }

    #[test]
    fn decision_optimistic_lock_hits_conflicts_inbox_sync_and_legacy_compat() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        // 1. Create-if-absent with expected_version=1 on missing key -> VersionConflict (current=0)
        let missing_err = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:release".into()),
                topic: "Release Cutover Cadence".into(),
                decision_text: "Should fail because key does not exist yet".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
                ..Default::default()
            },
            true,
        )
        .unwrap_err();
        assert!(matches!(
            missing_err,
            DecisionError::VersionConflict {
                expected_version: 1,
                current_version: 0,
                ..
            }
        ));

        // 2. Create-if-absent with expected_version=0 -> recorded at version 1
        let created = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:release".into()),
                topic: "Release Cutover Cadence".into(),
                decision_text: "Cut over every Tuesday morning".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(0),
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(created.status, "recorded");
        assert_eq!(created.version, 1);
        assert_eq!(created.expected_version, Some(0));

        // 3. Recall exposes current version == 1
        let recalled_v1 = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Cutover Cadence"),
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(recalled_v1.len(), 1);
        assert_eq!(recalled_v1[0].decision.version, 1);

        // 4. Direct update with matching expected_version=1 -> updated to version 2
        let updated = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:release".into()),
                topic: "Release Cutover Cadence".into(),
                decision_text: "Cut over every Wednesday morning after QA sign-off".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                rationale: Some("Extra QA buffer".into()),
                expected_version: Some(1),
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(updated.status, "updated");
        assert_eq!(updated.version, 2);

        // 5. Stale direct update with expected_version=1 -> rejected without overwriting v2
        let stale_err = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:release".into()),
                topic: "Release Cutover Cadence".into(),
                decision_text: "Stale writer attempting silent overwrite".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
                ..Default::default()
            },
            true,
        )
        .unwrap_err();
        assert!(matches!(
            stale_err,
            DecisionError::VersionConflict {
                expected_version: 1,
                current_version: 2,
                ..
            }
        ));

        // 6. Read-only MCP inbox pre-check rejects stale expected_version=1 before writing inbox
        let inbox_stale = append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:release".into()),
                topic: "Release Cutover Cadence".into(),
                decision_text: "Stale MCP proposal must not queue".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(
            inbox_stale,
            DecisionError::VersionConflict {
                expected_version: 1,
                current_version: 2,
                ..
            }
        ));

        // 7. Concurrent inbox proposals: two agents both read v2 and queue with expected_version=2.
        // Single-writer sync accepts the first (v2 -> v3) and rejects the second with version_conflict.
        let q1 = append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:release".into()),
                topic: "Release Cutover Cadence".into(),
                decision_text: "Proposal A: Cut over Wednesday 10:00".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(q1.status, "queued");
        assert_eq!(q1.version, 3);
        let q2 = append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:release".into()),
                topic: "Release Cutover Cadence".into(),
                decision_text: "Proposal B: Cut over Thursday 14:00 (must conflict)".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(q2.status, "queued");

        let sync_rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(sync_rep.inbox_read, 2);
        assert_eq!(sync_rep.accepted, 1);
        assert_eq!(sync_rep.rejected, 1);
        assert_eq!(sync_rep.version_conflicts, 1);
        assert_eq!(sync_rep.rejected_proposals.len(), 1);
        assert_eq!(sync_rep.rejected_proposals[0].reason, "version_conflict");
        assert_eq!(sync_rep.rejected_proposals[0].expected_version, Some(2));
        assert_eq!(sync_rep.rejected_proposals[0].current_version, Some(3));

        // 8. Rebuild from ledger.jsonl restores exact version 3 and winning text (Proposal A)
        rebuild_from_ledger(home, &cfg).unwrap();
        let after_rebuild = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Cutover Cadence"),
                include_proposed: true,
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(after_rebuild.len(), 1);
        assert_eq!(after_rebuild[0].decision.version, 3);
        assert!(after_rebuild[0].decision.decision_text.contains("Proposal A"));
        assert!(!after_rebuild[0].decision.decision_text.contains("Proposal B"));

        // 9. Backward compatibility: without expected_version, new decision defaults to v1 and
        // same-key different-content still refuses silent overwrite.
        let compat = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:compat:legacy".into()),
                topic: "Legacy No Lock".into(),
                decision_text: "Initial legacy content without expected_version".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(compat.version, 1);
        assert_eq!(compat.expected_version, None);

        let compat_err = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:compat:legacy".into()),
                topic: "Legacy No Lock".into(),
                decision_text: "Attempt overwrite without expected_version".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            true,
        )
        .unwrap_err();
        assert!(matches!(compat_err, DecisionError::InvalidInput(_)));
    }

    #[test]
    fn readonly_recall_and_schema_migration_handle_legacy_v1_decisions_db_without_version_col() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        let db_path = cfg.decisions.resolve_db_path(home);
        let ledger_path = cfg.decisions.resolve_ledger_path(home);
        std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();

        // Create a legacy v1 SQLite file WITHOUT `version` column and a legacy ledger line without `version`.
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE decisions (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               decision_key TEXT NOT NULL UNIQUE,
               topic TEXT NOT NULL,
               domain TEXT NOT NULL DEFAULT 'work',
               entity_id TEXT,
               visibility TEXT NOT NULL DEFAULT 'work',
               trust TEXT NOT NULL DEFAULT 'owner_confirmed',
               kind TEXT NOT NULL DEFAULT 'decision',
               context_summary TEXT NOT NULL DEFAULT '',
               decision_text TEXT NOT NULL,
               rationale TEXT NOT NULL DEFAULT '',
               expected_outcome TEXT NOT NULL DEFAULT '',
               confidence REAL NOT NULL DEFAULT 0.7,
               revisit_at TEXT,
               status TEXT NOT NULL DEFAULT 'open',
               superseded_by TEXT,
               source_agent TEXT NOT NULL DEFAULT '',
               source_artifact TEXT,
               source_ref TEXT NOT NULL DEFAULT '',
               content_sha256 TEXT NOT NULL DEFAULT '',
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );
             CREATE VIRTUAL TABLE decisions_fts USING fts5(topic_tok, body_tok);
             CREATE TABLE decision_calibrations (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               calibration_key TEXT NOT NULL UNIQUE,
               decision_id INTEGER NOT NULL,
               calibrated_at TEXT NOT NULL,
               run_kind TEXT NOT NULL,
               verdict TEXT NOT NULL,
               observed_facts TEXT NOT NULL,
               lesson TEXT NOT NULL DEFAULT '',
               evidence_refs_json TEXT NOT NULL DEFAULT '[]',
               model TEXT NOT NULL DEFAULT '',
               owner_verified INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO meta(key, value) VALUES('schema_version', '1');
             INSERT INTO decisions(decision_key, topic, domain, visibility, trust, kind, decision_text, content_sha256, created_at, updated_at)
             VALUES('dec:legacy:v1', 'Legacy Schema Topic', 'work', 'work', 'owner_confirmed', 'decision', 'Legacy v1 decision text', 'sha-legacy-1', '2026-12-20T00:00:00Z', '2026-12-20T00:00:00Z');",
        )
        .unwrap();
        drop(conn);

        // Read-only recall on legacy v1 DB succeeds and reports version == 1 (never writes).
        let recalled = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(recalled.len(), 1);
        assert_eq!(recalled[0].decision.decision_key, "dec:legacy:v1");
        assert_eq!(recalled[0].decision.version, 1);

        // Subsequent optimistic-lock update auto-migrates the sidecar table and bumps to v2.
        let updated = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:legacy:v1".into()),
                topic: "Legacy Schema Topic".into(),
                decision_text: "Updated legacy decision text with lock".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(updated.version, 2);
    }
}
