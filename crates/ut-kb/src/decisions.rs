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
use std::sync::atomic::{AtomicU64, Ordering};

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
const DEAD_LETTER_MAX_BYTES: u64 = 2 * 1024 * 1024;
const DEAD_LETTER_MAX_LINES: usize = 2000;
const DEAD_LETTER_KEEP_LINES: usize = 1000;

static DRAIN_SEQ: AtomicU64 = AtomicU64::new(0);

/// Resolved runtime paths for the decision ledger, sidecar SQLite, inbox, dead-letter, and locks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionsPaths {
    pub dir: PathBuf,
    pub db_path: PathBuf,
    pub ledger_path: PathBuf,
    pub inbox_path: PathBuf,
    pub dead_letter_path: PathBuf,
    pub sync_state_path: PathBuf,
    pub inbox_lock_path: PathBuf,
    pub write_lock_path: PathBuf,
}

/// Ensures `$UT_HOME/decisions/` (and parent directories for DB and ledger) exist with `0700`
/// permissions on Unix for the decisions runtime directory.
pub fn ensure_decisions_dir(
    home: &Path,
    cfg: &UtRuntimeConfig,
) -> Result<DecisionsPaths, DecisionError> {
    let db_path = cfg.decisions.resolve_db_path(home);
    let ledger_path = cfg.decisions.resolve_ledger_path(home);
    let inbox_path = cfg.decisions.resolve_inbox_path(home);
    let dir = inbox_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join("decisions"));

    ensure_dir_with_mode(&dir, dir != home)?;
    if let Some(parent) = db_path.parent()
        && parent != dir
    {
        ensure_dir_with_mode(parent, false)?;
    }
    if let Some(parent) = ledger_path.parent()
        && parent != dir
    {
        ensure_dir_with_mode(parent, false)?;
    }

    Ok(DecisionsPaths {
        dead_letter_path: dir.join("dead-letter.ndjson"),
        sync_state_path: dir.join("sync-state.json"),
        inbox_lock_path: dir.join(".inbox.lock"),
        write_lock_path: dir.join(".write.lock"),
        dir,
        db_path,
        ledger_path,
        inbox_path,
    })
}

fn ensure_dir_with_mode(dir: &Path, enforce_0700: bool) -> Result<(), DecisionError> {
    std::fs::create_dir_all(dir).map_err(|e| DecisionError::Io {
        path: dir.to_path_buf(),
        source: e,
    })?;
    #[cfg(unix)]
    if enforce_0700 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
            DecisionError::Io {
                path: dir.to_path_buf(),
                source: e,
            }
        })?;
    }
    #[cfg(not(unix))]
    let _ = enforce_0700;
    Ok(())
}

fn ensure_file_mode_0600(path: &Path) -> Result<(), DecisionError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
            DecisionError::Io {
                path: path.to_path_buf(),
                source: e,
            }
        })?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn open_append_0600(path: &Path) -> Result<File, DecisionError> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts.open(path).map_err(|e| DecisionError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    ensure_file_mode_0600(path)?;
    Ok(f)
}

fn acquire_exclusive_lock(lock_path: &Path) -> Result<File, DecisionError> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts.open(lock_path).map_err(|e| DecisionError::Io {
        path: lock_path.to_path_buf(),
        source: e,
    })?;
    ensure_file_mode_0600(lock_path)?;
    f.lock().map_err(|e| DecisionError::Io {
        path: lock_path.to_path_buf(),
        source: e,
    })?;
    Ok(f)
}

fn now_epoch_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn is_draining_filename(name: &str) -> bool {
    name.starts_with("inbox.draining.") && name.ends_with(".ndjson")
}

/// Returns `true` if any leftover `inbox.draining.*.ndjson` files exist in `decisions_dir`.
pub fn has_pending_draining_files(decisions_dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(decisions_dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str()
            && is_draining_filename(s)
            && entry.path().is_file()
        {
            return true;
        }
    }
    false
}

fn list_draining_files(decisions_dir: &Path) -> Result<Vec<PathBuf>, DecisionError> {
    if !decisions_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let rd = std::fs::read_dir(decisions_dir).map_err(|e| DecisionError::Io {
        path: decisions_dir.to_path_buf(),
        source: e,
    })?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str()
            && is_draining_filename(s)
            && entry.path().is_file()
        {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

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

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct ContextDecisionCalibration {
    pub verdict: String,
    pub owner_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct ContextDecision {
    pub decision_key: String,
    pub topic: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub decision_text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub rationale: String,
    pub status: String,
    pub trust: String,
    pub unconfirmed_proposal: bool,
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revisit_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_calibration: Option<ContextDecisionCalibration>,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeadLetterEntry {
    pub rejected_at: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<u64>,
    pub detail: String,
    #[serde(default)]
    pub raw_redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_line: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SyncState {
    pub last_run_at: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<String>,
    pub consecutive_failures: u32,
    pub inbox_read: u64,
    pub accepted: u64,
    pub deduped: u64,
    pub rejected: u64,
    #[serde(default)]
    pub dead_lettered: u64,
    #[serde(default)]
    pub malformed: u64,
    #[serde(default)]
    pub version_conflicts: u64,
    pub ledger_total: u64,
    #[serde(default)]
    pub needs_rebuild: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SyncReport {
    pub inbox_read: u64,
    pub accepted: u64,
    pub deduped: u64,
    pub rejected: u64,
    #[serde(default)]
    pub version_conflicts: u64,
    #[serde(default)]
    pub dead_lettered: u64,
    #[serde(default)]
    pub malformed: u64,
    #[serde(default)]
    pub draining_files_processed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_letter_path: Option<String>,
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
    pub related_decisions: Vec<ContextDecision>,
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

    if supersedes_key.as_deref() == Some(decision_key.as_str()) {
        return Err(DecisionError::InvalidInput(format!(
            "decision_key {decision_key:?} cannot supersede itself"
        )));
    }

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

/// Checks whether the derived `decisions` table has a specific column (backward-compatible
/// with pre-v2 read-only sidecar DBs).
fn decisions_table_has_col(conn: &Connection, col: &str) -> bool {
    conn.prepare("PRAGMA table_info(decisions)")
        .and_then(|mut st| {
            let cols = st
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(cols.iter().any(|c| c == col))
        })
        .unwrap_or(false)
}

fn decisions_table_has_version_col(conn: &Connection) -> bool {
    decisions_table_has_col(conn, "version")
}

fn decisions_table_has_supersedes_col(conn: &Connection) -> bool {
    decisions_table_has_col(conn, "supersedes_key")
}

/// Strictly read-only schema version probe (`PRAGMA user_version` + v2 column check).
/// Returns `Ok(None)` if `db_path` does not exist; returns `Ok(Some(1))` if the DB is missing
/// v2 columns (`version` or `supersedes_key`) even if `user_version` was bumped manually.
pub fn decisions_schema_user_version(db_path: &Path) -> Result<Option<i64>, DecisionError> {
    let Some(conn) = open_decisions_ro(db_path)? else {
        return Ok(None);
    };
    let uv: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !decisions_table_has_version_col(&conn) || !decisions_table_has_supersedes_col(&conn) {
        return Ok(Some(uv.min(1)));
    }
    Ok(Some(uv))
}

#[derive(Debug, Clone)]
struct DecisionReadOnlyState {
    version: u64,
    trust: String,
    status: String,
}

fn current_decision_state_readonly(
    home: &Path,
    cfg: &UtRuntimeConfig,
    decision_key: &str,
) -> Result<Option<DecisionReadOnlyState>, DecisionError> {
    let key = decision_key.trim();
    if key.is_empty() {
        return Ok(None);
    }
    let mut db_state: Option<DecisionReadOnlyState> = None;

    let db_path = cfg.decisions.resolve_db_path(home);
    if let Some(conn) = open_decisions_ro(&db_path)? {
        let ver_col = if decisions_table_has_version_col(&conn) {
            "version"
        } else {
            "1"
        };
        let found: Option<(i64, String, String)> = conn
            .query_row(
                &format!("SELECT {ver_col}, trust, status FROM decisions WHERE decision_key = ?"),
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((v, trust, status)) = found {
            db_state = Some(DecisionReadOnlyState {
                version: v.max(1) as u64,
                trust,
                status,
            });
        }
    }

    let mut ledger_state: Option<DecisionReadOnlyState> = None;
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
            match serde_json::from_str::<LedgerEntry>(trimmed) {
                Ok(LedgerEntry::Decision(rec)) if rec.decision_key == key => {
                    if ledger_ver == 0 {
                        ledger_ver = rec.version.max(1);
                    } else if rec.version > ledger_ver {
                        ledger_ver = rec.version;
                    } else if rec.expected_version == Some(ledger_ver)
                        || (rec.status == "dropped" && ledger_status.as_deref() != Some("dropped"))
                        || (ledger_trust.as_deref() == Some("owner_confirmed")
                            && rec.trust == "agent_proposed")
                        || (ledger_trust.as_deref() == Some("agent_proposed")
                            && rec.trust == "owner_confirmed")
                    {
                        ledger_ver = ledger_ver.saturating_add(1);
                    }
                    ledger_status = Some(rec.status);
                    ledger_trust = Some(rec.trust);
                }
                Ok(LedgerEntry::Calibration(cal))
                    if cal.decision_key == key && cal.owner_verified =>
                {
                    ledger_trust = Some("owner_confirmed".to_owned());
                    match cal.verdict.as_str() {
                        "hit" | "miss" => ledger_status = Some("calibrated".to_owned()),
                        "partial" | "inconclusive" => ledger_status = Some("open".to_owned()),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if ledger_ver > 0 {
            ledger_state = Some(DecisionReadOnlyState {
                version: ledger_ver,
                trust: ledger_trust.unwrap_or_else(|| "agent_proposed".to_owned()),
                status: ledger_status.unwrap_or_else(|| "proposed".to_owned()),
            });
        }
    }

    Ok(match (db_state, ledger_state) {
        (Some(d), Some(l)) => {
            if l.version >= d.version {
                Some(l)
            } else {
                Some(d)
            }
        }
        (Some(d), None) => Some(d),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    })
}

/// Returns the latest committed version for `decision_key` (`0` if absent) using strictly
/// read-only SQLite + `ledger.jsonl` inspection (never opens SQLite for write).
pub fn current_decision_version_readonly(
    home: &Path,
    cfg: &UtRuntimeConfig,
    decision_key: &str,
) -> Result<u64, DecisionError> {
    Ok(current_decision_state_readonly(home, cfg, decision_key)?
        .map(|s| s.version)
        .unwrap_or(0))
}

/// Appends one validated proposal line to `inbox.ndjson` (`O_APPEND`, `0600`) under `.inbox.lock`
/// without touching SQLite write locks. Used exclusively by read-only
/// `ut kb mcp --allow-decision-inbox` and `ut kb decision record --inbox`.
pub fn append_inbox_proposal(
    home: &Path,
    kb_pool: Option<&ReadPool>,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    input: &DecisionInput,
) -> Result<RecordOutcome, DecisionError> {
    let paths = ensure_decisions_dir(home, cfg)?;

    let mut record = validate_and_build_record(
        input,
        kb_pool,
        policy,
        cfg.decisions.default_trust,
        None,
    )?;

    // Pre-write read-only optimistic lock & anti-poisoning check (never opens SQLite for write).
    let existing_state = current_decision_state_readonly(home, cfg, &record.decision_key)?;
    let current_version = existing_state.as_ref().map(|s| s.version).unwrap_or(0);
    if let Some(ref st) = existing_state
        && record.trust == "agent_proposed"
        && st.trust == "owner_confirmed"
    {
        return Err(DecisionError::PolicyViolation(format!(
            "agent_proposed cannot overwrite or downgrade owner_confirmed decision {:?}; create a new decision_key with supersedes_key instead",
            record.decision_key
        )));
    }
    if let Some(exp) = input.expected_version {
        if exp != current_version {
            return Err(DecisionError::VersionConflict {
                decision_key: record.decision_key,
                expected_version: exp,
                current_version,
            });
        }
        if let Some(ref st) = existing_state
            && st.status == "dropped"
        {
            return Err(DecisionError::InvalidInput(format!(
                "decision_key {:?} is dropped and cannot be modified",
                record.decision_key
            )));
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

    // Hold millisecond-level `.inbox.lock` around rate-limit count + O_APPEND write to eliminate
    // TOCTOU races with concurrent `sync_decisions` atomic rename.
    {
        let _inbox_lock = acquire_exclusive_lock(&paths.inbox_lock_path)?;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let recent_count =
            count_recent_inbox_proposals(&paths.inbox_path, now_secs.saturating_sub(3600));
        if recent_count >= cfg.decisions.rate_limit_per_hour {
            return Err(DecisionError::RateLimitExceeded {
                count: recent_count,
                limit: cfg.decisions.rate_limit_per_hour,
            });
        }

        let mut f = open_append_0600(&paths.inbox_path)?;
        f.write_all(line.as_bytes()).map_err(|e| DecisionError::Io {
            path: paths.inbox_path.clone(),
            source: e,
        })?;
        f.flush().map_err(|e| DecisionError::Io {
            path: paths.inbox_path.clone(),
            source: e,
        })?;
        f.sync_data().map_err(|e| DecisionError::Io {
            path: paths.inbox_path.clone(),
            source: e,
        })?;
    }

    let conflict_warnings =
        detect_conflicts_for_record(home, AccessScope::Owner, policy, cfg, &record)?;

    Ok(RecordOutcome {
        status: "queued".to_owned(),
        decision_key: record.decision_key,
        trust: record.trust,
        content_sha256: record.content_sha256,
        version: record.version,
        expected_version: record.expected_version,
        queued_to: Some(paths.inbox_path.display().to_string()),
        conflict_warnings,
    })
}

fn read_raw_ndjson_lines(path: &Path) -> Result<Vec<String>, DecisionError> {
    let f = File::open(path).map_err(|e| DecisionError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    let mut lines = Vec::new();
    let mut reader = BufReader::new(f);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf).map_err(|e| DecisionError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf).trim().to_owned();
        if !line.is_empty() {
            lines.push(line);
        }
    }
    Ok(lines)
}

fn count_recent_inbox_proposals(inbox_path: &Path, cutoff_secs: i64) -> u32 {
    let Ok(lines) = read_raw_ndjson_lines(inbox_path) else {
        return 0;
    };
    let mut count = 0u32;
    for trimmed in lines {
        if let Ok(rec) = serde_json::from_str::<DecisionRecord>(&trimmed)
            && parse_utc_iso_to_secs(&rec.created_at).is_some_and(|ts| ts >= cutoff_secs)
        {
            count = count.saturating_add(1);
        }
    }
    count
}

fn read_inbox_proposals(inbox_path: &Path) -> Vec<DecisionRecord> {
    let Ok(lines) = read_raw_ndjson_lines(inbox_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for trimmed in lines {
        if let Ok(rec) = serde_json::from_str::<DecisionRecord>(&trimmed) {
            out.push(rec);
        }
    }
    out
}

fn rotate_inbox_to_draining(paths: &DecisionsPaths) -> Result<Option<PathBuf>, DecisionError> {
    let _inbox_lock = acquire_exclusive_lock(&paths.inbox_lock_path)?;
    let Ok(meta) = std::fs::metadata(&paths.inbox_path) else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() == 0 {
        return Ok(None);
    }
    let seq = DRAIN_SEQ.fetch_add(1, Ordering::Relaxed);
    let draining_name = format!(
        "inbox.draining.{}.{}.{}.ndjson",
        now_epoch_ms(),
        std::process::id(),
        seq
    );
    let draining_path = paths.dir.join(draining_name);
    std::fs::rename(&paths.inbox_path, &draining_path).map_err(|e| DecisionError::Io {
        path: paths.inbox_path.clone(),
        source: e,
    })?;
    ensure_file_mode_0600(&draining_path)?;
    Ok(Some(draining_path))
}

/// Initializes or atomically migrates derived sidecar `ut-decisions.sqlite` to Schema v2
/// (standard FTS5, no `content=''`) in a single `BEGIN IMMEDIATE` transaction.
pub fn init_decisions_schema(conn: &mut Connection) -> Result<(), DecisionError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 15000;
         PRAGMA foreign_keys = ON;",
    )?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (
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
             supersedes_key    TEXT,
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
         CREATE INDEX IF NOT EXISTS idx_cal_decision ON decision_calibrations(decision_id, owner_verified DESC, calibrated_at DESC);",
    )?;
    // Idempotent atomic in-place migration for pre-existing v1 `ut-decisions.sqlite` files.
    if !decisions_table_has_version_col(&tx) {
        tx.execute_batch(
            "ALTER TABLE decisions ADD COLUMN version INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1);",
        )?;
    }
    if !decisions_table_has_supersedes_col(&tx) {
        tx.execute_batch("ALTER TABLE decisions ADD COLUMN supersedes_key TEXT;")?;
    }
    if !decisions_table_has_version_col(&tx) {
        return Err(DecisionError::InvalidInput(
            "failed to verify version column during schema v2 migration".into(),
        ));
    }
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', '2')",
        [],
    )?;
    tx.commit()?;
    conn.execute_batch("PRAGMA user_version = 2;")?;
    Ok(())
}

fn open_decisions_rw(db_path: &Path) -> Result<Connection, DecisionError> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let mut conn = Connection::open(db_path)?;
    init_decisions_schema(&mut conn)?;
    Ok(conn)
}

fn open_decisions_ro(db_path: &Path) -> Result<Option<Connection>, DecisionError> {
    if !db_path.is_file() {
        return Ok(None);
    }
    let conn = match Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e @ rusqlite::Error::SqliteFailure(err, _))
            if err.code == rusqlite::ErrorCode::CannotOpen && !db_path.exists() =>
        {
            let _ = e;
            return Ok(None);
        }
        Err(e) => return Err(DecisionError::Sqlite(e)),
    };
    conn.busy_timeout(std::time::Duration::from_millis(5000))?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='decisions')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        // Sidecar DB file exists on disk before `init_decisions_schema` commits its initial schema.
        return Ok(None);
    }
    Ok(Some(conn))
}

/// Appends one or more entries to `ledger.jsonl` (`0600`) and calls `sync_data()` BEFORE
/// committing the derived SQLite transaction, ensuring plain-text SoT is always durable first.
fn append_ledger_entries_durable(
    ledger_path: &Path,
    entries: &[LedgerEntry],
) -> Result<(), DecisionError> {
    if entries.is_empty() {
        return Ok(());
    }
    if let Some(parent) = ledger_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let mut buf = String::new();
    for entry in entries {
        buf.push_str(&serde_json::to_string(entry)?);
        buf.push('\n');
    }
    let mut f = open_append_0600(ledger_path)?;
    f.write_all(buf.as_bytes()).map_err(|e| DecisionError::Io {
        path: ledger_path.to_path_buf(),
        source: e,
    })?;
    f.flush().map_err(|e| DecisionError::Io {
        path: ledger_path.to_path_buf(),
        source: e,
    })?;
    f.sync_data().map_err(|e| DecisionError::Io {
        path: ledger_path.to_path_buf(),
        source: e,
    })?;
    Ok(())
}

fn build_dead_letter_entry(
    reason: &str,
    decision_key: Option<String>,
    expected_version: Option<u64>,
    current_version: Option<u64>,
    detail: String,
    raw_line: &str,
) -> DeadLetterEntry {
    let has_secret = contains_high_risk_secret(raw_line) || contains_high_risk_secret(&detail);
    DeadLetterEntry {
        rejected_at: now_utc_iso(),
        reason: reason.to_owned(),
        decision_key,
        expected_version,
        current_version,
        detail: if has_secret {
            "redacted: contains high-risk credential or private key material".to_owned()
        } else {
            detail
        },
        raw_redacted: has_secret,
        raw_line: if has_secret {
            None
        } else {
            Some(truncate_chars(raw_line, MAX_INBOX_LINE_BYTES))
        },
    }
}

fn append_dead_letter_entries(
    dlq_path: &Path,
    entries: &[DeadLetterEntry],
) -> Result<(), DecisionError> {
    if entries.is_empty() {
        return Ok(());
    }
    if let Some(parent) = dlq_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let mut buf = String::new();
    for entry in entries {
        buf.push_str(&serde_json::to_string(entry)?);
        buf.push('\n');
    }
    {
        let mut f = open_append_0600(dlq_path)?;
        f.write_all(buf.as_bytes()).map_err(|e| DecisionError::Io {
            path: dlq_path.to_path_buf(),
            source: e,
        })?;
        f.flush().map_err(|e| DecisionError::Io {
            path: dlq_path.to_path_buf(),
            source: e,
        })?;
        f.sync_data().map_err(|e| DecisionError::Io {
            path: dlq_path.to_path_buf(),
            source: e,
        })?;
    }
    rotate_dead_letter_if_needed(dlq_path)?;
    Ok(())
}

fn rotate_dead_letter_if_needed(dlq_path: &Path) -> Result<(), DecisionError> {
    let Ok(meta) = std::fs::metadata(dlq_path) else {
        return Ok(());
    };
    let over_bytes = meta.len() > DEAD_LETTER_MAX_BYTES;
    let raw = std::fs::read_to_string(dlq_path).map_err(|e| DecisionError::Io {
        path: dlq_path.to_path_buf(),
        source: e,
    })?;
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if !over_bytes && lines.len() <= DEAD_LETTER_MAX_LINES {
        return Ok(());
    }
    let start = lines.len().saturating_sub(DEAD_LETTER_KEEP_LINES);
    let mut trimmed = lines[start..].join("\n");
    if !trimmed.is_empty() {
        trimmed.push('\n');
    }
    let tmp_path = dlq_path.with_extension(format!(
        "ndjson.tmp.{}.{}",
        std::process::id(),
        DRAIN_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp_path).map_err(|e| DecisionError::Io {
        path: tmp_path.clone(),
        source: e,
    })?;
    f.write_all(trimmed.as_bytes()).map_err(|e| DecisionError::Io {
        path: tmp_path.clone(),
        source: e,
    })?;
    f.flush().map_err(|e| DecisionError::Io {
        path: tmp_path.clone(),
        source: e,
    })?;
    f.sync_data().map_err(|e| DecisionError::Io {
        path: tmp_path.clone(),
        source: e,
    })?;
    drop(f);
    ensure_file_mode_0600(&tmp_path)?;
    std::fs::rename(&tmp_path, dlq_path).map_err(|e| DecisionError::Io {
        path: dlq_path.to_path_buf(),
        source: e,
    })?;
    Ok(())
}

fn read_sync_state(path: &Path) -> Option<SyncState> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_sync_state_atomic(path: &Path, state: &SyncState) -> Result<(), DecisionError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DecisionError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let json = serde_json::to_string_pretty(state)?;
    let tmp = path.with_extension(format!(
        "json.tmp.{}.{}",
        std::process::id(),
        DRAIN_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).map_err(|e| DecisionError::Io {
        path: tmp.clone(),
        source: e,
    })?;
    f.write_all(json.as_bytes()).map_err(|e| DecisionError::Io {
        path: tmp.clone(),
        source: e,
    })?;
    f.write_all(b"\n").map_err(|e| DecisionError::Io {
        path: tmp.clone(),
        source: e,
    })?;
    f.flush().map_err(|e| DecisionError::Io {
        path: tmp.clone(),
        source: e,
    })?;
    f.sync_data().map_err(|e| DecisionError::Io {
        path: tmp.clone(),
        source: e,
    })?;
    drop(f);
    ensure_file_mode_0600(&tmp)?;
    std::fs::rename(&tmp, path).map_err(|e| DecisionError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    Ok(())
}

fn commit_or_mark_rebuild(
    tx: rusqlite::Transaction<'_>,
    paths: &DecisionsPaths,
) -> Result<(), DecisionError> {
    if let Err(e) = tx.commit() {
        let mut st = read_sync_state(&paths.sync_state_path).unwrap_or_default();
        st.last_run_at = now_utc_iso();
        st.ok = false;
        st.consecutive_failures = st.consecutive_failures.saturating_add(1);
        st.needs_rebuild = true;
        st.last_error = Some(format!(
            "sqlite commit failed after durable ledger append; rebuild required: {e}"
        ));
        let _ = write_sync_state_atomic(&paths.sync_state_path, &st);
        return Err(DecisionError::Sqlite(e));
    }
    Ok(())
}

fn validate_inbox_record_for_sync(
    rec: &DecisionRecord,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
) -> Result<(), (&'static str, String)> {
    if !valid_decision_key(&rec.decision_key) {
        return Err((
            "invalid_input",
            format!("invalid decision_key {:?}", rec.decision_key),
        ));
    }
    if rec.topic.trim().is_empty() || rec.decision_text.trim().is_empty() {
        return Err((
            "invalid_input",
            format!(
                "inbox proposal {:?} has empty topic or decision_text",
                rec.decision_key
            ),
        ));
    }
    if !matches!(rec.visibility.as_str(), "work" | "private") {
        return Err((
            "invalid_input",
            format!("invalid visibility {:?}", rec.visibility),
        ));
    }
    if !matches!(rec.trust.as_str(), "agent_proposed" | "owner_confirmed") {
        return Err(("invalid_input", format!("invalid trust {:?}", rec.trust)));
    }
    if !matches!(
        rec.kind.as_str(),
        "decision" | "commitment" | "counsel" | "forecast"
    ) {
        return Err(("invalid_input", format!("invalid kind {:?}", rec.kind)));
    }
    if !matches!(
        rec.status.as_str(),
        "proposed" | "open" | "calibrated" | "superseded" | "dropped"
    ) {
        return Err(("invalid_input", format!("invalid status {:?}", rec.status)));
    }
    if cfg.decisions.default_trust == DecisionTrust::AgentProposed && rec.trust != "agent_proposed"
    {
        return Err((
            "policy_violation",
            format!(
                "inbox proposal {:?} cannot claim trust {:?} when default_trust is agent_proposed",
                rec.decision_key, rec.trust
            ),
        ));
    }
    if rec.trust == "agent_proposed" && rec.status != "proposed" {
        return Err((
            "policy_violation",
            format!(
                "agent_proposed inbox proposal {:?} must have status='proposed' (got {:?})",
                rec.decision_key, rec.status
            ),
        ));
    }
    for (field, val) in [
        ("topic", rec.topic.as_str()),
        ("decision_text", rec.decision_text.as_str()),
        ("context_summary", rec.context_summary.as_str()),
        ("rationale", rec.rationale.as_str()),
        ("expected_outcome", rec.expected_outcome.as_str()),
    ] {
        if contains_high_risk_secret(val) {
            return Err((
                "policy_violation",
                format!("{field} contains high-risk credential or private key material"),
            ));
        }
    }
    if rec.visibility == "work" {
        if !policy.is_allowed_work_domain(&rec.domain) {
            return Err((
                "policy_violation",
                format!("domain {:?} is not allowed with visibility='work'", rec.domain),
            ));
        }
        if let Some(ref eid) = rec.entity_id
            && !policy.is_allowed_work_entity_id(eid)
        {
            return Err((
                "policy_violation",
                format!("entity_id {eid:?} is banned under work_only policy"),
            ));
        }
        for val in [
            rec.topic.as_str(),
            rec.decision_text.as_str(),
            rec.context_summary.as_str(),
            rec.rationale.as_str(),
            rec.expected_outcome.as_str(),
            rec.source_ref.as_str(),
        ] {
            if policy.contains_sentinel(val) {
                return Err((
                    "policy_violation",
                    "work decision contains forbidden private sentinel term".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteAuthority {
    /// Untrusted/agent proposal (MCP inbox or unconfirmed direct record): cannot overwrite or
    /// downgrade `owner_confirmed`, and cannot trigger `supersedes_key` transitions.
    Proposal,
    /// Owner-authorized live mutation (record `--confirm`, drop, import).
    Owner,
    /// Explicit owner-initiated prune (`prune_non_decision_entries`) permitted to lower
    /// machine-imported entries to `agent_proposed`.
    OwnerPrune,
    /// Deterministic replay from `ledger.jsonl` (`rebuild_from_ledger`).
    LedgerReplay,
}

struct ExistingDecisionRow {
    id: i64,
    content_sha256: String,
    status: String,
    trust: String,
    rationale: String,
    version: i64,
    updated_at: String,
    source_agent: String,
}

fn upsert_decision_tx(
    tx: &rusqlite::Transaction<'_>,
    rec: &mut DecisionRecord,
    authority: WriteAuthority,
) -> Result<bool, DecisionError> {
    // Check explicit decision_key conflict / optimistic lock / dedup / lifecycle & trust transitions
    let existing: Option<ExistingDecisionRow> = tx
        .query_row(
            "SELECT id, content_sha256, status, trust, rationale, version, updated_at, source_agent FROM decisions WHERE decision_key = ?",
            [rec.decision_key.as_str()],
            |r| {
                Ok(ExistingDecisionRow {
                    id: r.get(0)?,
                    content_sha256: r.get(1)?,
                    status: r.get(2)?,
                    trust: r.get(3)?,
                    rationale: r.get(4)?,
                    version: r.get(5)?,
                    updated_at: r.get(6)?,
                    source_agent: r.get(7)?,
                })
            },
        )
        .optional()?;
    if let Some(ExistingDecisionRow {
        id: old_id,
        content_sha256: old_sha,
        status: old_status,
        trust: old_trust,
        rationale: old_rationale,
        version: old_ver_i64,
        updated_at: old_updated_at,
        source_agent: old_source_agent,
    }) = existing
    {
        let old_version = old_ver_i64.max(1) as u64;

        // Anti-poisoning invariant: untrusted proposals (`WriteAuthority::Proposal`) or
        // `agent_proposed` writes MUST NEVER overwrite or downgrade an `owner_confirmed`
        // decision (except explicit OwnerPrune or LedgerReplay).
        if old_trust == "owner_confirmed"
            && (authority == WriteAuthority::Proposal
                || (rec.trust == "agent_proposed" && authority == WriteAuthority::Owner))
        {
            return Err(DecisionError::PolicyViolation(format!(
                "agent_proposed cannot overwrite or downgrade owner_confirmed decision {:?}; create a new decision_key with supersedes_key instead",
                rec.decision_key
            )));
        }

        // Optimistic lock path: caller explicitly specified `expected_version`.
        if let Some(exp) = rec.expected_version {
            if exp != old_version {
                // Idempotent crash/ledger replay: if the exact same record instance was already
                // committed as `exp + 1` (e.g., SIGKILL after SQLite commit before draining file
                // unlink, or duplicate ledger replay), treat as idempotent dedup instead of
                // falsely dead-lettering as a version conflict.
                let is_exact_applied_replay = exp.saturating_add(1) == old_version
                    && old_sha == rec.content_sha256
                    && old_updated_at == rec.updated_at
                    && old_trust == rec.trust
                    && old_status == rec.status
                    && old_source_agent == rec.source_agent;
                if is_exact_applied_replay {
                    rec.version = old_version;
                    return Ok(false);
                }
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
                apply_supersedes_rule_tx(tx, rec, old_key)?;
            }
            let new_version = old_version.saturating_add(1);
            tx.execute(
                "UPDATE decisions SET
                    topic = ?, domain = ?, entity_id = ?, visibility = ?, trust = ?, kind = ?,
                    context_summary = ?, decision_text = ?, rationale = ?, expected_outcome = ?,
                    confidence = ?, revisit_at = ?, status = ?, supersedes_key = ?,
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
                    rec.supersedes_key,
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
        let should_drop = rec.status == "dropped"
            && matches!(
                authority,
                WriteAuthority::Owner | WriteAuthority::OwnerPrune | WriteAuthority::LedgerReplay
            );
        let should_lower_trust = matches!(
            authority,
            WriteAuthority::OwnerPrune | WriteAuthority::LedgerReplay
        ) && old_trust == "owner_confirmed"
            && rec.trust == "agent_proposed";
        let should_promote_trust = matches!(
            authority,
            WriteAuthority::Owner | WriteAuthority::LedgerReplay
        ) && old_trust == "agent_proposed"
            && rec.trust == "owner_confirmed";
        if !should_drop && !should_lower_trust && !should_promote_trust {
            rec.version = old_version;
            return Ok(false); // idempotent dedup
        }
        if should_promote_trust
            && let Some(ref old_key) = rec.supersedes_key
        {
            apply_supersedes_rule_tx(tx, rec, old_key)?;
        }
        let new_status = if should_drop {
            "dropped"
        } else if should_lower_trust && old_status == "open" && rec.status == "proposed" {
            "proposed"
        } else if should_promote_trust && old_status == "proposed" {
            "open"
        } else {
            old_status.as_str()
        };
        let new_trust = if should_lower_trust {
            "agent_proposed"
        } else if should_promote_trust {
            "owner_confirmed"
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
            "UPDATE decisions SET status = ?, trust = ?, rationale = ?, supersedes_key = COALESCE(?, supersedes_key), version = ?, updated_at = ? WHERE id = ?",
            params![
                new_status,
                new_trust,
                new_rationale,
                rec.supersedes_key,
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
        rec.status = new_status.to_owned();
        rec.trust = new_trust.to_owned();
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

    // Validate `supersedes_key`; only `owner_confirmed` atomically transitions target to `superseded`.
    // Unconfirmed `agent_proposed` retains `supersedes_key` metadata until owner `confirm_decision`.
    if let Some(ref old_key) = rec.supersedes_key {
        apply_supersedes_rule_tx(tx, rec, old_key)?;
    }

    rec.version = 1;
    tx.execute(
        "INSERT INTO decisions(
            decision_key, topic, domain, entity_id, visibility, trust, kind,
            context_summary, decision_text, rationale, expected_outcome,
            confidence, revisit_at, status, superseded_by, supersedes_key,
            source_agent, source_artifact, source_ref, content_sha256,
            version, created_at, updated_at
        ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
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
            rec.supersedes_key,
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

fn apply_supersedes_rule_tx(
    tx: &rusqlite::Transaction<'_>,
    rec: &DecisionRecord,
    old_key: &str,
) -> Result<(), DecisionError> {
    if old_key == rec.decision_key {
        return Err(DecisionError::InvalidInput(format!(
            "decision_key {:?} cannot supersede itself",
            rec.decision_key
        )));
    }
    let target: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT status, superseded_by FROM decisions WHERE decision_key = ?",
            [old_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((target_status, target_superseded_by)) = target else {
        return Err(DecisionError::InvalidInput(format!(
            "supersedes_key {old_key:?} does not exist"
        )));
    };
    if rec.trust != "owner_confirmed" {
        // Unconfirmed agent proposals keep `supersedes_key` metadata only; never modify target.
        return Ok(());
    }
    if target_status == "dropped" {
        return Err(DecisionError::InvalidInput(format!(
            "supersedes_key {old_key:?} is dropped and cannot be superseded"
        )));
    }
    if target_status == "superseded"
        && target_superseded_by.as_deref() != Some(rec.decision_key.as_str())
    {
        return Err(DecisionError::InvalidInput(format!(
            "supersedes_key {old_key:?} is already superseded by {:?}",
            target_superseded_by.unwrap_or_default()
        )));
    }
    tx.execute(
        "UPDATE decisions SET status = 'superseded', superseded_by = ?, updated_at = ? WHERE decision_key = ?",
        params![rec.decision_key.as_str(), rec.updated_at.as_str(), old_key],
    )?;
    Ok(())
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

/// Direct CLI record (`ut kb decision record`): validates in SQLite transaction, durably
/// appends to `ledger.jsonl` (`sync_data`), then commits `ut-decisions.sqlite` under `.write.lock`.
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
    let authority = if confirm || trust == DecisionTrust::OwnerConfirmed {
        WriteAuthority::Owner
    } else {
        WriteAuthority::Proposal
    };
    let mut rec = validate_and_build_record(input, kb_pool, policy, trust, None)?;
    let paths = ensure_decisions_dir(home, cfg)?;
    {
        let _write_lock = acquire_exclusive_lock(&paths.write_lock_path)?;
        let prev_needs_rebuild = read_sync_state(&paths.sync_state_path)
            .is_some_and(|s| s.needs_rebuild);
        if ((!paths.db_path.is_file() && paths.ledger_path.is_file()) || prev_needs_rebuild)
            && paths.ledger_path.is_file()
        {
            rebuild_from_ledger_locked(&paths, cfg)?;
            if prev_needs_rebuild {
                clear_needs_rebuild_flag(&paths.sync_state_path);
            }
        }
        let mut conn = open_decisions_rw(&paths.db_path)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let inserted = upsert_decision_tx(&tx, &mut rec, authority)?;
        if inserted {
            append_ledger_entries_durable(
                &paths.ledger_path,
                &[LedgerEntry::Decision(Box::new(rec.clone()))],
            )?;
        }
        commit_or_mark_rebuild(tx, &paths)?;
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
}

fn clear_needs_rebuild_flag(sync_state_path: &Path) {
    if let Some(mut st) = read_sync_state(sync_state_path)
        && st.needs_rebuild
    {
        st.needs_rebuild = false;
        let _ = write_sync_state_atomic(sync_state_path, &st);
    }
}

/// Drains `inbox.ndjson` (and any crash-leftover `inbox.draining.*.ndjson`) into
/// `ledger.jsonl` + `ut-decisions.sqlite` under `.write.lock` (single-writer serial path).
/// Malformed, conflicting, or policy-violating lines are preserved in `dead-letter.ndjson`
/// without blocking valid proposals in the same batch.
pub fn sync_decisions(
    home: &Path,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
) -> Result<SyncReport, DecisionError> {
    let paths = ensure_decisions_dir(home, cfg)?;
    let _write_lock = acquire_exclusive_lock(&paths.write_lock_path)?;
    let prev_state = read_sync_state(&paths.sync_state_path);

    match sync_decisions_locked(home, &paths, policy, cfg, prev_state.as_ref()) {
        Ok(report) => {
            let now = now_utc_iso();
            let state = SyncState {
                last_run_at: now.clone(),
                ok: true,
                last_ok_at: Some(now),
                consecutive_failures: 0,
                inbox_read: report.inbox_read,
                accepted: report.accepted,
                deduped: report.deduped,
                rejected: report.rejected,
                dead_lettered: report.dead_lettered,
                malformed: report.malformed,
                version_conflicts: report.version_conflicts,
                ledger_total: report.ledger_total,
                needs_rebuild: false,
                last_error: None,
            };
            write_sync_state_atomic(&paths.sync_state_path, &state)?;
            Ok(report)
        }
        Err((err, needs_rebuild)) => {
            let mut state = prev_state.unwrap_or_default();
            state.last_run_at = now_utc_iso();
            state.ok = false;
            state.consecutive_failures = state.consecutive_failures.saturating_add(1);
            state.needs_rebuild = state.needs_rebuild || needs_rebuild;
            state.last_error = Some(err.to_string());
            let _ = write_sync_state_atomic(&paths.sync_state_path, &state);
            Err(err)
        }
    }
}

fn sync_decisions_locked(
    home: &Path,
    paths: &DecisionsPaths,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    prev_state: Option<&SyncState>,
) -> Result<SyncReport, (DecisionError, bool)> {
    // If derived DB is missing, flagged for rebuild, or a previous sync crashed mid-drain
    // (leftover `inbox.draining.*.ndjson` while SoT `ledger.jsonl` exists — e.g. SIGKILL after
    // durable ledger append and before SQLite commit), rebuild SQLite from `ledger.jsonl` first
    // so draining replay is strictly idempotent with zero duplicate ledger lines.
    let has_leftover_draining = has_pending_draining_files(&paths.dir);
    let should_rebuild = paths.ledger_path.is_file()
        && (!paths.db_path.is_file()
            || prev_state.is_some_and(|s| s.needs_rebuild)
            || has_leftover_draining);
    if should_rebuild {
        rebuild_from_ledger_locked(paths, cfg).map_err(|e| (e, true))?;
    }

    let mut conn = open_decisions_rw(&paths.db_path).map_err(|e| (e, false))?;
    let mut report = SyncReport::default();

    // Atomically rotate non-empty `inbox.ndjson` into a unique `inbox.draining.*.ndjson` under
    // `.inbox.lock`, then process any crash-leftover draining files + the newly rotated file.
    rotate_inbox_to_draining(paths).map_err(|e| (e, false))?;
    let draining_files = list_draining_files(&paths.dir).map_err(|e| (e, false))?;

    if !draining_files.is_empty() {
        report.draining_files_processed = draining_files.len() as u64;
        let authority = if cfg.decisions.default_trust == DecisionTrust::OwnerConfirmed {
            WriteAuthority::Owner
        } else {
            WriteAuthority::Proposal
        };
        let mut accepted_entries: Vec<DecisionRecord> = Vec::new();
        let mut dead_letters: Vec<DeadLetterEntry> = Vec::new();

        {
            // Use `BEGIN IMMEDIATE` so SQLite acquires the WAL write lock upfront (honoring
            // `busy_timeout`) instead of failing immediately with `SQLITE_BUSY` on a deferred
            // read->write upgrade when concurrent read-only `append_inbox_proposal` callers hold
            // read snapshots.
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| (DecisionError::Sqlite(e), false))?;
            for draining_path in &draining_files {
                let raw_lines = read_raw_ndjson_lines(draining_path).map_err(|e| (e, false))?;
                for raw_line in raw_lines {
                    report.inbox_read += 1;
                    let mut rec = match serde_json::from_str::<DecisionRecord>(&raw_line) {
                        Ok(r) => r,
                        Err(e) => {
                            let detail = format!("malformed inbox JSON: {e}");
                            report.rejected += 1;
                            report.malformed += 1;
                            report.rejected_proposals.push(RejectedProposal {
                                decision_key: String::new(),
                                reason: "malformed_json".to_owned(),
                                expected_version: None,
                                current_version: None,
                                detail: detail.clone(),
                            });
                            dead_letters.push(build_dead_letter_entry(
                                "malformed_json",
                                None,
                                None,
                                None,
                                detail,
                                &raw_line,
                            ));
                            continue;
                        }
                    };

                    if let Err((reason, detail)) = validate_inbox_record_for_sync(&rec, policy, cfg)
                    {
                        report.rejected += 1;
                        report.rejected_proposals.push(RejectedProposal {
                            decision_key: rec.decision_key.clone(),
                            reason: reason.to_owned(),
                            expected_version: rec.expected_version,
                            current_version: None,
                            detail: detail.clone(),
                        });
                        dead_letters.push(build_dead_letter_entry(
                            reason,
                            Some(rec.decision_key),
                            rec.expected_version,
                            None,
                            detail,
                            &raw_line,
                        ));
                        continue;
                    }

                    match upsert_decision_tx(&tx, &mut rec, authority) {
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
                            let detail = format!(
                                "version conflict for {decision_key:?}: expected_version={expected_version}, current_version={current_version}"
                            );
                            report.rejected += 1;
                            report.version_conflicts += 1;
                            report.rejected_proposals.push(RejectedProposal {
                                decision_key: decision_key.clone(),
                                reason: "version_conflict".to_owned(),
                                expected_version: Some(expected_version),
                                current_version: Some(current_version),
                                detail: detail.clone(),
                            });
                            dead_letters.push(build_dead_letter_entry(
                                "version_conflict",
                                Some(decision_key),
                                Some(expected_version),
                                Some(current_version),
                                detail,
                                &raw_line,
                            ));
                        }
                        Err(DecisionError::PolicyViolation(detail)) => {
                            report.rejected += 1;
                            report.rejected_proposals.push(RejectedProposal {
                                decision_key: rec.decision_key.clone(),
                                reason: "policy_violation".to_owned(),
                                expected_version: rec.expected_version,
                                current_version: None,
                                detail: detail.clone(),
                            });
                            dead_letters.push(build_dead_letter_entry(
                                "policy_violation",
                                Some(rec.decision_key),
                                rec.expected_version,
                                None,
                                detail,
                                &raw_line,
                            ));
                        }
                        Err(DecisionError::InvalidInput(detail)) => {
                            report.rejected += 1;
                            report.rejected_proposals.push(RejectedProposal {
                                decision_key: rec.decision_key.clone(),
                                reason: "invalid_input".to_owned(),
                                expected_version: rec.expected_version,
                                current_version: None,
                                detail: detail.clone(),
                            });
                            dead_letters.push(build_dead_letter_entry(
                                "invalid_input",
                                Some(rec.decision_key),
                                rec.expected_version,
                                None,
                                detail,
                                &raw_line,
                            ));
                        }
                        Err(e @ DecisionError::Sqlite(_)) | Err(e @ DecisionError::Io { .. }) => {
                            // Never dead-letter transient storage/I/O errors (e.g. SQLITE_BUSY):
                            // abort the batch so the transaction rolls back, `inbox.draining.*`
                            // stays on disk, and the next sync replays cleanly with zero loss.
                            return Err((e, false));
                        }
                        Err(e) => {
                            let detail = e.to_string();
                            report.rejected += 1;
                            report.rejected_proposals.push(RejectedProposal {
                                decision_key: rec.decision_key.clone(),
                                reason: "rejected".to_owned(),
                                expected_version: rec.expected_version,
                                current_version: None,
                                detail: detail.clone(),
                            });
                            dead_letters.push(build_dead_letter_entry(
                                "rejected",
                                Some(rec.decision_key),
                                rec.expected_version,
                                None,
                                detail,
                                &raw_line,
                            ));
                        }
                    }
                }
            }

            // Durable SoT-first ordering:
            // 1. Archive rejected/malformed lines to dead-letter.ndjson (fsynced).
            // 2. Append accepted entries to ledger.jsonl (fsynced) BEFORE SQLite commit.
            //    If ledger write fails, `tx` drops and rolls back so SQLite never leads ledger.
            // 3. Commit SQLite; if commit fails after ledger fsync, flag `needs_rebuild = true`.
            if !dead_letters.is_empty() {
                append_dead_letter_entries(&paths.dead_letter_path, &dead_letters)
                    .map_err(|e| (e, false))?;
                report.dead_lettered = dead_letters.len() as u64;
                report.dead_letter_path = Some(paths.dead_letter_path.display().to_string());
            }
            if !accepted_entries.is_empty() {
                let ledger_entries: Vec<LedgerEntry> = accepted_entries
                    .iter()
                    .map(|r| LedgerEntry::Decision(Box::new(r.clone())))
                    .collect();
                append_ledger_entries_durable(&paths.ledger_path, &ledger_entries)
                    .map_err(|e| (e, false))?;
            }
            tx.commit().map_err(|e| (DecisionError::Sqlite(e), !accepted_entries.is_empty()))?;
        }

        // Remove processed draining files only after both ledger and SQLite are durable.
        for draining_path in &draining_files {
            std::fs::remove_file(draining_path).map_err(|e| {
                (
                    DecisionError::Io {
                        path: draining_path.clone(),
                        source: e,
                    },
                    false,
                )
            })?;
        }

        if cfg.decisions.conflict_detection.enabled && !accepted_entries.is_empty() {
            let active = load_active_decisions_for_conflict(home, AccessScope::Owner, policy, cfg)
                .map_err(|e| (e, false))?;
            let mut seen_pairs: HashSet<(String, String)> = HashSet::new();
            for rec in &accepted_entries {
                for w in compute_conflicts_against(rec, &active, &cfg.decisions.conflict_detection)
                {
                    let pair = (w.decision_key.clone(), w.conflicting_key.clone());
                    if seen_pairs.insert(pair) {
                        report.conflict_warnings.push(w);
                    }
                }
            }
        }
    }

    report.ledger_total = conn
        .query_row("SELECT count(*) FROM decisions", [], |r| r.get::<_, i64>(0))
        .map_err(|e| (DecisionError::Sqlite(e), false))? as u64;
    Ok(report)
}

/// Rebuilds `ut-decisions.sqlite` completely from plain-text `ledger.jsonl` (100% lossless recovery).
pub fn rebuild_from_ledger(home: &Path, cfg: &UtRuntimeConfig) -> Result<u64, DecisionError> {
    let paths = ensure_decisions_dir(home, cfg)?;
    let _write_lock = acquire_exclusive_lock(&paths.write_lock_path)?;
    let replayed = rebuild_from_ledger_locked(&paths, cfg)?;
    clear_needs_rebuild_flag(&paths.sync_state_path);
    Ok(replayed)
}

fn rebuild_from_ledger_locked(
    paths: &DecisionsPaths,
    cfg: &UtRuntimeConfig,
) -> Result<u64, DecisionError> {
    if paths.db_path.is_file() {
        let _ = std::fs::remove_file(&paths.db_path);
        let wal = PathBuf::from(format!("{}-wal", paths.db_path.display()));
        let shm = PathBuf::from(format!("{}-shm", paths.db_path.display()));
        let _ = std::fs::remove_file(wal);
        let _ = std::fs::remove_file(shm);
    }
    let mut conn = open_decisions_rw(&paths.db_path)?;
    if !paths.ledger_path.is_file() {
        return Ok(0);
    }
    let f = File::open(&paths.ledger_path).map_err(|e| DecisionError::Io {
        path: paths.ledger_path.clone(),
        source: e,
    })?;
    let mut replayed = 0u64;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<LedgerEntry>(trimmed)? {
            LedgerEntry::Decision(mut rec) => {
                if upsert_decision_tx(&tx, &mut rec, WriteAuthority::LedgerReplay)? {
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

    let paths = ensure_decisions_dir(home, cfg)?;
    let _write_lock = acquire_exclusive_lock(&paths.write_lock_path)?;
    if !paths.db_path.is_file() && paths.ledger_path.is_file() {
        rebuild_from_ledger_locked(&paths, cfg)?;
    }
    let mut conn = open_decisions_rw(&paths.db_path)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    apply_calibration_tx(&tx, &cal, cfg)?;
    append_ledger_entries_durable(
        &paths.ledger_path,
        &[LedgerEntry::Calibration(Box::new(cal.clone()))],
    )?;
    commit_or_mark_rebuild(tx, &paths)?;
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
    let paths = ensure_decisions_dir(home, cfg)?;
    let _write_lock = acquire_exclusive_lock(&paths.write_lock_path)?;
    if !paths.db_path.is_file() && paths.ledger_path.is_file() {
        rebuild_from_ledger_locked(&paths, cfg)?;
    }
    let mut conn = open_decisions_rw(&paths.db_path)?;
    let mut report = ImportRevisitsReport::default();
    let mut newly_imported = Vec::new();
    {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
            if upsert_decision_tx(&tx, &mut rec, WriteAuthority::Owner)? {
                report.imported += 1;
                newly_imported.push(rec);
            } else {
                report.skipped_existing += 1;
            }
        }
        let ledger_entries: Vec<LedgerEntry> = newly_imported
            .into_iter()
            .map(|r| LedgerEntry::Decision(Box::new(r)))
            .collect();
        append_ledger_entries_durable(&paths.ledger_path, &ledger_entries)?;
        commit_or_mark_rebuild(tx, &paths)?;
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
    let write_guard = if !dry_run {
        let paths = ensure_decisions_dir(home, cfg)?;
        let lock = acquire_exclusive_lock(&paths.write_lock_path)?;
        if !paths.db_path.is_file() && paths.ledger_path.is_file() {
            rebuild_from_ledger_locked(&paths, cfg)?;
        }
        Some((paths, lock))
    } else {
        None
    };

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
    let sup_col = if decisions_table_has_supersedes_col(&ro_conn) {
        "supersedes_key"
    } else {
        "NULL"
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
                            source_ref, content_sha256, created_at, updated_at, {ver_col}, {sup_col}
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
        let (paths, _lock) = write_guard.expect("write_guard present when !dry_run");
        let mut conn = open_decisions_rw(&paths.db_path)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut transitioned = Vec::new();
        for mut rec in to_drop {
            if upsert_decision_tx(&tx, &mut rec, WriteAuthority::Owner)? {
                dropped_keys.push(rec.decision_key.clone());
                transitioned.push(rec);
            } else {
                already_dropped.push(rec.decision_key);
            }
        }
        let ledger_entries: Vec<LedgerEntry> = transitioned
            .into_iter()
            .map(|r| LedgerEntry::Decision(Box::new(r)))
            .collect();
        append_ledger_entries_durable(&ledger_path, &ledger_entries)?;
        commit_or_mark_rebuild(tx, &paths)?;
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
    let write_guard = if !dry_run {
        let paths = ensure_decisions_dir(home, cfg)?;
        let lock = acquire_exclusive_lock(&paths.write_lock_path)?;
        if !paths.db_path.is_file() && paths.ledger_path.is_file() {
            rebuild_from_ledger_locked(&paths, cfg)?;
        }
        Some((paths, lock))
    } else {
        None
    };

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
    let sup_col = if decisions_table_has_supersedes_col(&ro_conn) {
        "supersedes_key"
    } else {
        "NULL"
    };
    let rows: Vec<DecisionRecord> = {
        let mut stmt = ro_conn.prepare(&format!(
            "SELECT id, decision_key, topic, domain, entity_id, visibility, trust, kind,
                    context_summary, decision_text, rationale, expected_outcome, confidence,
                    revisit_at, status, superseded_by, source_agent, source_artifact,
                    source_ref, content_sha256, created_at, updated_at, {ver_col}, {sup_col}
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
        let (paths, _lock) = write_guard.expect("write_guard present when !dry_run");
        let mut conn = open_decisions_rw(&paths.db_path)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut transitioned = Vec::new();
        for mut rec in to_drop {
            if upsert_decision_tx(&tx, &mut rec, WriteAuthority::Owner)? {
                dropped_keys.push(rec.decision_key.clone());
                transitioned.push(rec);
            }
        }
        for mut rec in to_lower {
            if upsert_decision_tx(&tx, &mut rec, WriteAuthority::OwnerPrune)? {
                lowered_keys.push(rec.decision_key.clone());
                transitioned.push(rec);
            }
        }
        let ledger_entries: Vec<LedgerEntry> = transitioned
            .into_iter()
            .map(|r| LedgerEntry::Decision(Box::new(r)))
            .collect();
        append_ledger_entries_durable(&ledger_path, &ledger_entries)?;
        commit_or_mark_rebuild(tx, &paths)?;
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
    let write_guard = if !dry_run {
        let paths = ensure_decisions_dir(home, cfg)?;
        let lock = acquire_exclusive_lock(&paths.write_lock_path)?;
        if !paths.db_path.is_file() && paths.ledger_path.is_file() {
            rebuild_from_ledger_locked(&paths, cfg)?;
        }
        Some((paths, lock))
    } else {
        None
    };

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

    let (paths, _lock) = write_guard.expect("write_guard present when !dry_run");
    let mut conn = open_decisions_rw(&paths.db_path)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut newly_imported = Vec::new();
    for (mut rec, agent_label) in prepared {
        let authority = if rec.trust == "owner_confirmed" {
            WriteAuthority::Owner
        } else {
            WriteAuthority::Proposal
        };
        match upsert_decision_tx(&tx, &mut rec, authority)? {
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
    let ledger_entries: Vec<LedgerEntry> = newly_imported
        .into_iter()
        .map(|r| LedgerEntry::Decision(Box::new(r)))
        .collect();
    append_ledger_entries_durable(&ledger_path, &ledger_entries)?;
    commit_or_mark_rebuild(tx, &paths)?;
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
    let sup_col = if decisions_table_has_supersedes_col(&conn) {
        "d.supersedes_key"
    } else {
        "NULL"
    };
    let mut sql_params = scope_f.params;
    sql_params.push(SqlValue::Text(before_date.to_owned()));
    sql_params.push(SqlValue::Integer(i64::from(limit.clamp(1, 50))));
    let sql = format!(
        "SELECT d.id, d.decision_key, d.topic, d.domain, d.entity_id, d.visibility, d.trust, d.kind,
                d.context_summary, d.decision_text, d.rationale, d.expected_outcome, d.confidence,
                d.revisit_at, d.status, d.superseded_by, d.source_agent, d.source_artifact,
                d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}, {sup_col}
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
        let sup_col = if decisions_table_has_supersedes_col(&conn) {
            "d.supersedes_key"
        } else {
            "NULL"
        };
        let mut params = scope_f.params;
        params.push(SqlValue::Text(cutoff_iso));
        let sql = format!(
            "SELECT d.id, d.decision_key, d.topic, d.domain, d.entity_id, d.visibility, d.trust, d.kind,
                    d.context_summary, d.decision_text, d.rationale, d.expected_outcome, d.confidence,
                    d.revisit_at, d.status, d.superseded_by, d.source_agent, d.source_artifact,
                    d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}, {sup_col}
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

#[derive(Debug, Default, Clone)]
struct DecisionRelevanceStats {
    total_docs: usize,
    document_frequency: HashMap<String, usize>,
}

fn decision_query_terms(query: &str) -> Vec<String> {
    const GENERIC_TERMS: &[&str] = &[
        "the", "and", "for", "with", "from", "work", "project", "ent", "proj", "status",
        "state", "progress", "update", "report", "项目", "工作", "方案", "文档", "记录",
        "系统", "问题", "推进", "确认", "相关", "目前", "最新", "进展", "管理", "架构",
        "合作", "沟通", "日报", "周报", "状态", "can", "we", "do", "does", "did", "is", "are",
        "to", "of", "in", "on", "our", "should", "what", "which", "who", "when", "where", "why",
        "how",
    ];
    let mut cleaned = query.to_lowercase();
    for term in GENERIC_TERMS.iter().filter(|term| !term.is_ascii()) {
        cleaned = cleaned.replace(term, " ");
    }
    cjk_tokens(&cleaned)
        .into_iter()
        .filter(|term| !GENERIC_TERMS.contains(&term.as_str()))
        .collect()
}

fn decision_relevance_haystacks(rec: &DecisionRecord) -> (String, String, String) {
    (
        rec.topic.to_lowercase(),
        format!(
            "{} {} {} {}",
            rec.context_summary, rec.decision_text, rec.rationale, rec.expected_outcome
        )
        .to_lowercase(),
        format!(
            "{} {}",
            rec.entity_id.as_deref().unwrap_or_default(),
            rec.domain
        )
        .to_lowercase(),
    )
}

fn contains_decision_term(haystack: &str, term: &str) -> bool {
    if term.chars().count() == 1 && !term.is_ascii() {
        return haystack.contains(term);
    }
    contains_term_with_boundary(haystack, term)
}

fn add_decision_relevance_record(
    stats: &mut DecisionRelevanceStats,
    terms: &[String],
    rec: &DecisionRecord,
) {
    let (topic, body, identity) = decision_relevance_haystacks(rec);
    stats.total_docs += 1;
    for term in terms {
        if contains_decision_term(&topic, term)
            || contains_decision_term(&body, term)
            || contains_decision_term(&identity, term)
        {
            *stats
                .document_frequency
                .entry(term.clone())
                .or_insert(0) += 1;
        }
    }
}

fn load_decision_relevance_stats(
    conn: &Connection,
    where_sql: &str,
    params: &[SqlValue],
    terms: &[String],
) -> Result<DecisionRelevanceStats, DecisionError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT d.topic, d.context_summary, d.decision_text, d.rationale, d.expected_outcome,
                d.entity_id, d.domain
         FROM decisions d
         WHERE {where_sql}"
    ))?;
    let rows = stmt.query_map(params_from_iter(params.iter().cloned()), |r| {
        Ok(DecisionRecord {
            decision_key: String::new(),
            topic: r.get(0)?,
            domain: r.get(6)?,
            entity_id: r.get(5)?,
            visibility: String::new(),
            trust: String::new(),
            kind: String::new(),
            context_summary: r.get(1)?,
            decision_text: r.get(2)?,
            rationale: r.get(3)?,
            expected_outcome: r.get(4)?,
            confidence: 0.0,
            revisit_at: None,
            status: String::new(),
            superseded_by: None,
            supersedes_key: None,
            source_agent: String::new(),
            source_artifact: None,
            source_ref: String::new(),
            content_sha256: String::new(),
            version: 1,
            expected_version: None,
            created_at: String::new(),
            updated_at: String::new(),
        })
    })?;
    let mut stats = DecisionRelevanceStats::default();
    for row in rows {
        let rec = row?;
        add_decision_relevance_record(&mut stats, terms, &rec);
    }
    Ok(stats)
}

fn query_has_question_marker(query: &str) -> bool {
    // "哪" alone also occurs inside names, so only its question forms count.
    const MARKERS: &[&str] = &[
        "谁", "吗", "什么", "是否", "如何", "怎么", "为何", "何时", "多少", "哪个", "哪些", "哪里",
        "哪天", "哪家",
    ];
    const LEADING: &[&str] = &[
        "can", "do", "does", "did", "is", "are", "should", "what", "which", "who", "when", "where",
        "why", "how",
    ];
    if query.contains(['?', '？']) || MARKERS.iter().any(|m| query.contains(m)) {
        return true;
    }
    let first = query.split_whitespace().next().unwrap_or_default();
    if LEADING.iter().any(|w| first.eq_ignore_ascii_case(w)) {
        return true;
    }
    // A-not-A questions: 要不要, 够不够, 有没有.
    let chars: Vec<char> = query.chars().collect();
    chars
        .windows(3)
        .any(|w| w[0] == w[2] && matches!(w[1], '不' | '没') && !w[0].is_ascii())
}

fn query_term_is_identifier(query: &str, term: &str) -> bool {
    if !term.is_ascii() {
        return false;
    }
    if term
        .chars()
        .any(|c| c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
    {
        return true;
    }
    query.split_whitespace().any(|raw| {
        let word = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        word.eq_ignore_ascii_case(term)
            && word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
    })
}

/// Relevance for decisions that have no other tie to the query: `None` unless the match is
/// distinctive enough to stand on its own.
fn decision_relevance_score(
    query: &str,
    rec: &DecisionRecord,
    stats: Option<&DecisionRelevanceStats>,
) -> Option<f64> {
    rank_decision_relevance(query, rec, stats)
        .filter(|(_, passes_gate)| *passes_gate)
        .map(|(score, _)| score)
}

/// Raw score plus whether it clears the standalone gate. Decisions already tied to the anchor
/// project rank by the raw score, otherwise weak matches would all tie and fall back to recency.
fn rank_decision_relevance(
    query: &str,
    rec: &DecisionRecord,
    stats: Option<&DecisionRelevanceStats>,
) -> Option<(f64, bool)> {
    let terms = decision_query_terms(query);
    if terms.is_empty() {
        // Every word is generic ("系统架构"): only the whole phrase in a topic is evidence.
        let phrase = query.trim().to_lowercase();
        return (phrase.chars().count() >= 4 && rec.topic.to_lowercase().contains(&phrase))
            .then_some((0.8, true));
    }
    let (topic, body, identity) = decision_relevance_haystacks(rec);
    let doc_count = stats.map_or(1, |s| s.total_docs.max(1));
    let query_lower = query.trim().to_lowercase();
    let mut matched = 0usize;
    let mut matched_idf = 0.0_f64;
    let mut total_idf = 0.0_f64;
    let mut strength = 0.0_f64;
    let mut topic_hits = 0usize;
    let mut high_topic_hits = 0usize;
    let mut high_body_hits = 0usize;
    let mut identifier_hit = false;
    let mut identity_hits = 0usize;
    for term in &terms {
        let in_topic = contains_decision_term(&topic, term);
        let in_body = contains_decision_term(&body, term);
        let in_identity = contains_decision_term(&identity, term);
        let df = stats
            .and_then(|s| s.document_frequency.get(term).copied())
            .unwrap_or(0);
        let idf = (((doc_count + 1) as f64) / ((df + 1) as f64)).ln() + 1.0;
        total_idf += idf;
        if !(in_topic || in_body || in_identity) {
            continue;
        }
        matched += 1;
        matched_idf += idf;
        let highly_distinctive = df <= 1 || (doc_count >= 10 && df * 5 <= doc_count);
        if in_topic {
            topic_hits += 1;
            strength += idf * 3.0;
            if highly_distinctive {
                high_topic_hits += 1;
            }
        } else if in_identity {
            identity_hits += 1;
            strength += idf * 2.0;
        } else {
            strength += idf;
            if highly_distinctive {
                high_body_hits += 1;
            }
        }
        if highly_distinctive && (in_topic || in_identity) && query_term_is_identifier(query, term) {
            identifier_hit = true;
        }
    }
    if matched == 0 {
        return None;
    }

    let coverage = matched as f64 / terms.len() as f64;
    let idf_coverage = matched_idf / total_idf.max(f64::EPSILON);
    let passes_absolute_gate = if terms.len() == 1 {
        identity_hits > 0
            || topic_hits > 0
            || high_body_hits >= 1
            || high_topic_hits >= 1
            || identifier_hit
            || (query_has_question_marker(query) && high_topic_hits >= 1)
    } else {
        coverage > 0.5
            || high_topic_hits >= 2
            || identifier_hit
            || (query_has_question_marker(query) && high_topic_hits >= 1)
    };
    let strength = (strength / (total_idf * 3.0)).min(1.0);
    let phrase_bonus = if query_lower.chars().count() >= 2
        && [topic.as_str(), body.as_str(), identity.as_str()]
            .iter()
            .any(|hay| hay.contains(&query_lower))
    {
        0.15
    } else {
        0.0
    };
    let topic_bonus = if topic_hits > 0 { 0.05 } else { 0.0 };
    let score = 0.3 * coverage + 0.35 * idf_coverage + 0.35 * strength + phrase_bonus + topic_bonus;
    Some((score.min(0.99), passes_absolute_gate))
}

/// Read-only recall over `ut-decisions.sqlite` (plus optional in-memory inbox overlay for `Owner`).
pub fn recall_decisions(
    home: &Path,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    q: &RecallQuery<'_>,
) -> Result<Vec<DecisionWithCalibration>, DecisionError> {
    let cap = if q.limit == 0 {
        10
    } else {
        q.limit.clamp(1, 30)
    } as usize;
    recall_decisions_with_cap(home, scope, policy, cfg, q, cap)
}

fn recall_decisions_with_cap(
    home: &Path,
    scope: AccessScope,
    policy: &ScopePolicy,
    cfg: &UtRuntimeConfig,
    q: &RecallQuery<'_>,
    cap: usize,
) -> Result<Vec<DecisionWithCalibration>, DecisionError> {
    let db_path = cfg.decisions.resolve_db_path(home);
    let include_proposed = scope == AccessScope::Owner && q.include_proposed;
    let query_text = q
        .query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    // The gate stands in for a missing filter. Once the caller names the entity, domain, verdict or
    // due date, the query only narrows and ranks, and a purely generic one narrows nothing.
    let has_explicit_filter = [q.entity_id, q.domain, q.verdict, q.due_before]
        .iter()
        .any(|v| v.is_some_and(|v| !v.trim().is_empty()));
    let query_text = query_text
        .filter(|query| !has_explicit_filter || !decision_query_terms(query).is_empty());
    let relevance_of = |query: &str, rec: &DecisionRecord, stats: Option<&DecisionRelevanceStats>| {
        if has_explicit_filter {
            rank_decision_relevance(query, rec, stats).map(|(score, _)| score)
        } else {
            decision_relevance_score(query, rec, stats)
        }
    };

    let mut results: Vec<DecisionWithCalibration> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut relevance_stats: Option<DecisionRelevanceStats> = None;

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

        let ver_col = if decisions_table_has_version_col(&conn) {
            "d.version"
        } else {
            "1"
        };
        let sup_col = if decisions_table_has_supersedes_col(&conn) {
            "d.supersedes_key"
        } else {
            "NULL"
        };
        relevance_stats = if let Some(query) = query_text.as_deref() {
            let terms = decision_query_terms(query);
            Some(load_decision_relevance_stats(
                &conn,
                &where_parts.join(" AND "),
                &sql_params,
                &terms,
            )?)
        } else {
            None
        };
        let (sql, final_params) = if let Some(query) = query_text.as_deref() {
            let fts_expr = cjk_tokens(query)
                .into_iter()
                .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" OR ");
            let query_terms = decision_query_terms(query);
            let mut query_parts = Vec::new();
            let mut p = sql_params;
            if !fts_expr.is_empty() {
                query_parts.push(
                    "d.id IN (SELECT rowid FROM decisions_fts WHERE decisions_fts MATCH ?)"
                        .to_owned(),
                );
                p.push(SqlValue::Text(fts_expr));
            }
            let query_lower = query.to_lowercase();
            query_parts.push(
                "lower(COALESCE(d.entity_id, '')) = ? OR lower(d.domain) = ?".to_owned(),
            );
            p.push(SqlValue::Text(query_lower.clone()));
            p.push(SqlValue::Text(query_lower));
            for term in query_terms {
                let pattern = format!("%{term}%");
                query_parts.push(
                    "lower(COALESCE(d.entity_id, '')) LIKE ? OR lower(d.domain) LIKE ?"
                        .to_owned(),
                );
                p.push(SqlValue::Text(pattern.clone()));
                p.push(SqlValue::Text(pattern));
            }
            where_parts.push(format!("({})", query_parts.join(" OR ")));
            (
                format!(
                    "SELECT d.id, d.decision_key, d.topic, d.domain, d.entity_id, d.visibility, d.trust, d.kind,
                            d.context_summary, d.decision_text, d.rationale, d.expected_outcome, d.confidence,
                            d.revisit_at, d.status, d.superseded_by, d.source_agent, d.source_artifact,
                            d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}, {sup_col}
                     FROM decisions d
                     WHERE {}
                     ORDER BY d.updated_at DESC, d.id DESC",
                    where_parts.join(" AND ")
                ),
                p,
            )
        } else {
            let p = sql_params;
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
                            d.source_ref, d.content_sha256, d.created_at, d.updated_at, {ver_col}, {sup_col}
                     FROM decisions d
                     WHERE {}
                     ORDER BY {order}",
                    where_parts.join(" AND ")
                ),
                p,
            )
        };

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(final_params), row_to_decision_with_id)?
            .collect::<Result<Vec<_>, _>>()?;

        for (id, rec) in rows {
            let latest = load_latest_calibration(&conn, id, &rec.decision_key)?;
            if let Some(want_verdict) = q.verdict.map(str::trim).filter(|s| !s.is_empty()) {
                let matched = latest
                    .as_ref()
                    .is_some_and(|c| c.verdict.eq_ignore_ascii_case(want_verdict));
                if !matched {
                    continue;
                }
            }
            let mut score = if let Some(query) = query_text.as_deref() {
                let Some(relevance) =
                    relevance_of(query, &rec, relevance_stats.as_ref())
                else {
                    continue;
                };
                relevance
            } else {
                0.5
            };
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
                score: Some((score.min(0.99) * 1000.0).round() / 1000.0),
                conflict_warnings: Vec::new(),
            });
        }
    }

    // Owner read-your-own-writes overlay of un-drained inbox proposals (strictly owner-only).
    if include_proposed {
        let inbox_path = cfg.decisions.resolve_inbox_path(home);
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
            let query_score = if let Some(query) = query_text.as_deref() {
                let Some(score) = relevance_of(query, &rec, relevance_stats.as_ref()) else {
                    continue;
                };
                Some(score)
            } else {
                None
            };
            seen_keys.insert(rec.decision_key.clone());
            results.push(DecisionWithCalibration {
                unconfirmed_proposal: true,
                decision: rec,
                latest_calibration: None,
                score: Some(query_score.unwrap_or(0.1)),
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
    let supersedes_key: Option<String> = r.get(23)?;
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
            supersedes_key,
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

fn compact_context_decision(item: &DecisionWithCalibration) -> ContextDecision {
    let decision = &item.decision;
    ContextDecision {
        decision_key: decision.decision_key.clone(),
        topic: decision.topic.clone(),
        decision_text: if decision.decision_text != decision.topic {
            decision.decision_text.clone()
        } else {
            String::new()
        },
        rationale: decision.rationale.clone(),
        status: decision.status.clone(),
        trust: decision.trust.clone(),
        unconfirmed_proposal: item.unconfirmed_proposal,
        version: decision.version,
        revisit_at: decision.revisit_at.clone(),
        entity_id: decision.entity_id.clone(),
        domain: (!decision.domain.is_empty()).then(|| decision.domain.clone()),
        score: item.score,
        latest_calibration: item.latest_calibration.as_ref().map(|cal| ContextDecisionCalibration {
            verdict: cal.verdict.clone(),
            owner_verified: cal.owner_verified,
        }),
    }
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
    let mut anchor_entity_id: Option<String> = entities_out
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
    let mut anchor_domain: Option<String> = entities_out
        .first()
        .and_then(|e| e.get("domain"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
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

    // 2. Briefs / active claims section (fetched before decisions so unused brief budget
    // can flow into related_decisions without starving claims or exceeding total_budget).
    let brief_budget = ((total_budget as f64) * w_brief).round() as i64;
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

    // 3. Related decisions section (strictly honoring trust + scope)
    let mut related_decisions: Vec<ContextDecision> = Vec::new();
    let mut related_decision_records: Vec<DecisionWithCalibration> = Vec::new();
    let mut recalled_decision_keys: HashSet<String> = HashSet::new();
    let dec_budget = if q.include_decisions {
        ((total_budget as f64) * w_dec).round() as i64 + ent_leftover + brief_leftover
    } else {
        0
    };
    let mut dec_used = 0i64;
    if q.include_decisions
        && let Some(h) = home
    {
        let max_d = cfg.context_pack.max_decisions;
        let direct_entity_id = anchor_entity_id
            .as_deref()
            .filter(|eid| !eid.trim().is_empty());
        let mut candidates = if let Some(eid) = direct_entity_id {
            recall_decisions_with_cap(
                h,
                scope,
                policy,
                cfg,
                &RecallQuery {
                    query: None,
                    entity_id: Some(eid),
                    domain: q.domain,
                    status: None,
                    verdict: None,
                    due_before: None,
                    include_proposed: false,
                    limit: 0,
                },
                usize::MAX,
            )?
        } else {
            Vec::new()
        };
        // Decisions outside the anchor are only eligible through absolute lexical relevance.
        if q.entity_id.is_none() {
            let topical = recall_decisions_with_cap(
                h,
                scope,
                policy,
                cfg,
                &RecallQuery {
                    query: Some(topic),
                    entity_id: None,
                    domain: q.domain,
                    status: None,
                    verdict: None,
                    due_before: None,
                    include_proposed: false,
                    limit: 0,
                },
                usize::MAX,
            )?;
            let existing: HashSet<String> = candidates
                .iter()
                .map(|item| item.decision.decision_key.clone())
                .collect();
            candidates.extend(
                topical
                    .into_iter()
                    .filter(|item| !existing.contains(&item.decision.decision_key)),
            );
        }
        // Under Owner scope, append up to 2 unconfirmed proposals clearly marked.
        let mut proposed_candidates = Vec::new();
        if scope == AccessScope::Owner {
            let mut proposed = if let Some(eid) = direct_entity_id {
                recall_decisions(
                    h,
                    scope,
                    policy,
                    cfg,
                    &RecallQuery {
                        query: None,
                        entity_id: Some(eid),
                        domain: q.domain,
                        status: Some("proposed"),
                        verdict: None,
                        due_before: None,
                        include_proposed: true,
                        limit: 2,
                    },
                )?
            } else {
                Vec::new()
            };
            if q.entity_id.is_none() {
                proposed.extend(recall_decisions(
                    h,
                    scope,
                    policy,
                    cfg,
                    &RecallQuery {
                        query: Some(topic),
                        entity_id: None,
                        domain: q.domain,
                        status: Some("proposed"),
                        verdict: None,
                        due_before: None,
                        include_proposed: true,
                        limit: 2,
                    },
                )?);
            }
            let existing: HashSet<String> = candidates
                .iter()
                .map(|c| c.decision.decision_key.clone())
                .collect();
            for p in proposed {
                if !existing.contains(&p.decision.decision_key) {
                    proposed_candidates.push(p);
                }
            }
            proposed_candidates.sort_by(|a, b| {
                b.score
                    .unwrap_or(0.0)
                    .partial_cmp(&a.score.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.decision.updated_at.cmp(&a.decision.updated_at))
            });
            proposed_candidates.truncate(2);
        }

        let anchor_id_for_sort = direct_entity_id;
        let topic_terms = decision_query_terms(topic);
        let mut pack_stats = DecisionRelevanceStats::default();
        for item in &candidates {
            add_decision_relevance_record(&mut pack_stats, &topic_terms, &item.decision);
        }
        let pack_relevance = |rec: &DecisionRecord| {
            rank_decision_relevance(topic, rec, Some(&pack_stats)).map_or(0.0, |(score, _)| score)
        };
        candidates.sort_by(|a, b| {
            let a_anchor = anchor_id_for_sort.is_some_and(|eid| {
                a.decision.entity_id.as_deref() == Some(eid)
            });
            let b_anchor = anchor_id_for_sort.is_some_and(|eid| {
                b.decision.entity_id.as_deref() == Some(eid)
            });
            b_anchor
                .cmp(&a_anchor)
                .then_with(|| {
                    pack_relevance(&b.decision).total_cmp(&pack_relevance(&a.decision))
                })
                .then_with(|| b.decision.updated_at.cmp(&a.decision.updated_at))
        });
        candidates.extend(proposed_candidates);
        let mut confirmed_seen = 0usize;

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
            // Counted after the visibility checks so hidden items never use up a slot.
            if !item.unconfirmed_proposal {
                if confirmed_seen >= max_d as usize {
                    continue;
                }
                confirmed_seen += 1;
            }
            let is_anchor = direct_entity_id.is_some_and(|eid| {
                item.decision.entity_id.as_deref() == Some(eid)
            });
            let relevance = pack_relevance(&item.decision);
            // Belonging to the project is a floor, scaled so relevance still separates the rest.
            let score = if is_anchor { 0.35 + 0.64 * relevance } else { relevance };
            item.score = Some((score.min(0.99) * 1000.0).round() / 1000.0);
            item.decision.context_summary =
                truncate_chars(&item.decision.context_summary, MAX_SNIPPET_CHARS);
            let compact = compact_context_decision(&item);
            let est = estimate_tokens(&serde_json::to_string(&compact).unwrap_or_default());
            if dec_used + est <= dec_budget && used_tokens + est <= total_budget {
                dec_used += est;
                used_tokens += est;
                recalled_decision_keys.insert(item.decision.decision_key.clone());
                related_decision_records.push(item);
                related_decisions.push(compact);
            } else if !dropped_sections.iter().any(|s| s == "related_decisions") {
                dropped_sections.push("related_decisions".to_owned());
            }
        }
    }
    let dec_leftover = if q.include_decisions {
        (dec_budget - dec_used).max(0)
    } else {
        ent_leftover + brief_leftover
    };

    // 4. Two-stage filtered + time-decayed chunks + recent timeline
    let chunk_budget = ((total_budget as f64) * w_chunk).round() as i64 + dec_leftover;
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
    let mut facts_overflow: Vec<(i64, serde_json::Value)> = Vec::new();
    let mut matched_artifact_ids: Vec<String> = Vec::new();
    // Reserve a modest slice for chronological timeline events once top-3 facts are secured,
    // so long fact lists never starve the timeline section; any unused reserve is spilled back
    // to overflow facts after timeline assembly.
    let timeline_reserve = if total_budget >= 600 {
        (total_budget / 6).clamp(160, 260)
    } else {
        0
    };
    let facts_soft_cap = total_budget.saturating_sub(timeline_reserve);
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
        let cap = if recent_facts.len() < 3 {
            total_budget
        } else {
            facts_soft_cap
        };
        if used_tokens + est <= cap {
            used_tokens += est;
            if matched_artifact_ids.len() < 5 {
                matched_artifact_ids.push(hit.artifact_id.clone());
            }
            recent_facts.push(entry);
        } else if used_tokens + est <= total_budget {
            if matched_artifact_ids.len() < 5 {
                matched_artifact_ids.push(hit.artifact_id.clone());
            }
            facts_overflow.push((est, entry));
        } else if !dropped_sections.iter().any(|s| s == "recent_facts") {
            dropped_sections.push("recent_facts".to_owned());
        }
    }

    // Fallback anchor resolution: if direct name/alias/token lookup found no entity, infer the
    // dominant scoped entity from the top matched facts so entity & timeline sections still bind.
    // This late, evidence-derived anchor is not reused for decisions because it is less reliable
    // than a topic-resolved entity and could pull an unrelated project's decisions.
    if entities_out.is_empty()
        && q.entity_id.map(str::trim).is_none_or(str::is_empty)
        && !matched_artifact_ids.is_empty()
        && let Some(entry) = infer_anchor_entity_from_artifacts(
            &kb_conn,
            scope,
            policy,
            &matched_artifact_ids,
        )?
    {
        if scope == AccessScope::WorkOnly && policy.contains_sentinel(&entry.to_string()) {
            sentinel_redacted += 1;
        } else {
            let est = estimate_tokens(&entry.to_string());
            if used_tokens + est <= total_budget {
                anchor_entity_id = entry
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                anchor_domain = entry
                    .get("domain")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                used_tokens += est;
                entities_out.push(entry);
            }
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
        let explicit_dom = q.domain.map(str::trim).filter(|s| !s.is_empty());
        let explicit_eid = q.entity_id.map(str::trim).filter(|s| !s.is_empty());
        let effective_eid = explicit_eid.or(anchor_entity_id.as_deref());
        if let Some(dom) = explicit_dom {
            where_parts.push("ev.domain = ?".to_owned());
            ev_params.push(SqlValue::Text(dom.to_owned()));
        }
        if let Some(eid) = effective_eid {
            if explicit_dom.is_none()
                && explicit_eid.is_none()
                && let Some(adom) = anchor_domain
                    .as_deref()
                    .filter(|d| d.starts_with("work:project:"))
            {
                where_parts.push("(ev.entity_id = ? OR ev.domain = ?)".to_owned());
                ev_params.push(SqlValue::Text(eid.to_owned()));
                ev_params.push(SqlValue::Text(adom.to_owned()));
            } else {
                where_parts.push("ev.entity_id = ?".to_owned());
                ev_params.push(SqlValue::Text(eid.to_owned()));
            }
        } else if explicit_dom.is_none() {
            // Unanchored query: match any meaningful topic token in event summary rather than
            // requiring the full multi-word prompt verbatim.
            let terms = tokenize_anchor_terms(topic);
            if terms.is_empty() {
                where_parts.push("ev.summary LIKE ?".to_owned());
                ev_params.push(SqlValue::Text(format!("%{topic}%")));
            } else {
                let mut likes = Vec::new();
                for t in terms.into_iter().take(4) {
                    likes.push("lower(ev.summary) LIKE ?".to_owned());
                    ev_params.push(SqlValue::Text(format!("%{t}%")));
                }
                where_parts.push(format!("({})", likes.join(" OR ")));
            }
        }
        let tl_sql = format!(
            "SELECT ev.id, ev.event_key, ev.kind, ev.ts, ev.summary, ev.artifact_id
             FROM events ev
             WHERE {}
             ORDER BY CASE WHEN ev.summary LIKE '[8580]%' THEN 1 ELSE 0 END, ev.ts DESC, ev.id DESC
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

    // Spill any unused timeline reserve back into overflow facts so budget is never wasted.
    for (est, entry) in facts_overflow {
        if used_tokens + est <= total_budget {
            used_tokens += est;
            recent_facts.push(entry);
        } else if !dropped_sections.iter().any(|s| s == "recent_facts") {
            dropped_sections.push("recent_facts".to_owned());
        }
    }

    // Collect deduplicated decision conflict warnings from recalled decisions.
    let mut pack_conflicts: Vec<DecisionConflictWarning> = Vec::new();
    let mut seen_conflict_pairs: HashSet<(String, String)> = HashSet::new();
    for item in &related_decision_records {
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

fn is_ascii_alnum_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// Checks whether `needle` (already lowercased) appears inside `haystack` (already lowercased)
/// while guarding pure-ASCII terms against mid-word collisions (e.g. "ai" inside "email").
fn contains_term_with_boundary(haystack: &str, needle: &str) -> bool {
    let n = needle.trim();
    if n.chars().count() < 2 {
        return false;
    }
    let ascii_only = n.bytes().all(|b| b.is_ascii());
    if !ascii_only {
        return haystack.contains(n);
    }
    let hb = haystack.as_bytes();
    let nb = n.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(n) {
        let idx = start + rel;
        let end = idx + nb.len();
        let left_ok = idx == 0 || !is_ascii_alnum_byte(hb[idx - 1]);
        let right_ok = end == hb.len() || !is_ascii_alnum_byte(hb[end]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Deterministic tokenizer for anchor entity and timeline matching (ASCII words + CJK runs,
/// dropping generic noise terms).
fn tokenize_anchor_terms(text: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "from", "work", "project", "status", "update", "report",
        "项目", "工作", "方案", "文档", "记录", "系统", "问题", "推进", "确认", "相关", "目前",
        "最新", "进展", "管理", "架构", "合作", "沟通", "日报", "周报",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut push_tok = |raw: &str| {
        let t = raw.trim().to_lowercase();
        if t.chars().count() < 2 || STOP.contains(&t.as_str()) {
            return;
        }
        if !out.contains(&t) {
            out.push(t);
        }
    };

    let mut ascii_buf = String::new();
    let mut cjk_buf = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            if !cjk_buf.is_empty() {
                push_tok(&cjk_buf);
                cjk_buf.clear();
            }
            ascii_buf.push(ch);
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            if !ascii_buf.is_empty() {
                push_tok(ascii_buf.trim_matches(|c| matches!(c, '.' | '-' | '_')));
                ascii_buf.clear();
            }
            cjk_buf.push(ch);
        } else {
            if !ascii_buf.is_empty() {
                push_tok(ascii_buf.trim_matches(|c| matches!(c, '.' | '-' | '_')));
                ascii_buf.clear();
            }
            if !cjk_buf.is_empty() {
                push_tok(&cjk_buf);
                cjk_buf.clear();
            }
        }
    }
    if !ascii_buf.is_empty() {
        push_tok(ascii_buf.trim_matches(|c| matches!(c, '.' | '-' | '_')));
    }
    if !cjk_buf.is_empty() {
        push_tok(&cjk_buf);
    }
    out
}

fn entity_kind_anchor_bonus(kind: &str) -> i32 {
    match kind {
        "project" | "program" | "workstream" => 30,
        "person" => 24,
        "org" => 18,
        "repo" => 12,
        _ => 0,
    }
}

type AnchorEntityRow = (String, String, String, String, String, String);

fn alias_anchor_bonus(kind: &str) -> i32 {
    match kind {
        "project" | "program" => 300,
        "workstream" => 60,
        "deliverable" => 10,
        _ => 0,
    }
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

    // Stage A ranks exact id/name before aliases, then name substrings. Alias terms are included
    // here so a broad name match cannot hide a more authoritative project/program alias.
    let terms = tokenize_anchor_terms(q);
    let alias_exact_pattern = format!(
        "%\"{}\"%",
        ql.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let alias_term_clauses: Vec<String> = terms
        .iter()
        .take(6)
        .map(|_| "lower(e.aliases_json) LIKE ?".to_owned())
        .collect();
    let alias_term_sql = if alias_term_clauses.is_empty() {
        "0".to_owned()
    } else {
        alias_term_clauses.join(" OR ")
    };
    let alias_term_order = alias_term_sql.clone();
    let mut p = Vec::with_capacity(ent_f.params.len() + terms.len() * 2 + 8);
    p.push(SqlValue::Text(q.to_owned()));
    p.push(SqlValue::Text(ql.clone()));
    p.push(SqlValue::Text(ql.clone()));
    p.push(SqlValue::Text(ql.clone()));
    for term in terms.iter().take(6) {
        p.push(SqlValue::Text(format!("%{term}%")));
    }
    p.extend(ent_f.params.clone());
    p.push(SqlValue::Text(q.to_owned()));
    p.push(SqlValue::Text(ql.clone()));
    p.push(SqlValue::Text(alias_exact_pattern));
    for term in terms.iter().take(6) {
        p.push(SqlValue::Text(format!("%{term}%")));
    }
    p.push(SqlValue::Text(ql.clone()));
    let mut stmt = conn.prepare(&format!(
        "SELECT e.id, e.kind, e.domain, e.name, e.summary, e.aliases_json
         FROM entities e
         WHERE (
           e.id = ?
           OR lower(e.name) = ?
           OR instr(lower(e.name), ?) > 0
           OR (length(trim(e.name)) >= 2 AND instr(?, lower(e.name)) > 0)
           OR ({alias_term_sql})
         ) AND ({})
         ORDER BY
           CASE
             WHEN e.id = ? THEN 0
             WHEN lower(e.name) = ? THEN 1
             WHEN lower(e.aliases_json) LIKE ? THEN 2
             WHEN ({alias_term_order}) THEN 3
             WHEN instr(lower(e.name), ?) > 0 THEN 4
             ELSE 5
           END,
           CASE
             WHEN e.kind IN ('project','program') THEN 0
             WHEN e.kind = 'workstream' THEN 1
             WHEN e.kind = 'person' THEN 2
             WHEN e.kind = 'org' THEN 3
             ELSE 4
           END,
           length(e.name) DESC
         LIMIT 96",
        ent_f.sql,
        alias_term_sql = alias_term_sql,
        alias_term_order = alias_term_order,
    ))?;
    let candidates = stmt
        .query_map(params_from_iter(p), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut ambiguous_alias = false;
    let mut best: Option<(i32, AnchorEntityRow)> = None;
    for cand in candidates {
        let (ref id, ref kind, _, ref name, _, ref aliases_json) = cand;
        let nl = name.trim().to_lowercase();
        if nl.is_empty() {
            continue;
        }
        let aliases: Vec<String> = serde_json::from_str(aliases_json).unwrap_or_default();
        let exact_alias = aliases.iter().any(|alias| alias.trim().eq_ignore_ascii_case(q));
        let contained_alias = aliases
            .iter()
            .filter_map(|alias| {
                let alias_lower = alias.trim().to_lowercase();
                (alias_lower.chars().count() >= 2
                    && contains_term_with_boundary(&ql, &alias_lower))
                    .then_some(alias_lower)
            })
            .max_by_key(|alias| alias.chars().count());
        let base_score = if id == q {
            10_000
        } else if nl == ql {
            9_000
        } else if exact_alias {
            8_500 + alias_anchor_bonus(kind)
        } else if let Some(alias) = contained_alias {
            8_000 + (alias.chars().count() as i32 * 10) + alias_anchor_bonus(kind)
        } else if nl.contains(&ql) {
            // Query is a substring of entity name: prefer closer length match + primary entity kinds.
            5_000 - (nl.chars().count() as i32).min(400) + entity_kind_anchor_bonus(kind)
        } else if contains_term_with_boundary(&ql, &nl) {
            // Entity name is embedded inside multi-word topic: prefer longest, most specific name.
            4_000 + (nl.chars().count() as i32) * 20 + entity_kind_anchor_bonus(kind)
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(s, _)| base_score > *s) {
            best = Some((base_score, cand));
            ambiguous_alias = false;
        } else if (8_000..9_000).contains(&base_score)
            && best.as_ref().is_some_and(|(s, _)| base_score == *s)
        {
            ambiguous_alias = true;
        }
    }
    // Two equally good alias owners: guessing would pull in the wrong project's decisions.
    if ambiguous_alias {
        return Ok(None);
    }
    if let Some((_, (id, kind, domain, name, summary, _))) = best {
        return build_anchor_entity_json(conn, scope, policy, id, kind, domain, name, summary)
            .map(Some);
    }

    // Stage B: tokenized alias / name / id-slug fallback for multi-word queries where the entity
    // appears via an alias or partial keyword combination.
    let terms = tokenize_anchor_terms(q);
    if terms.is_empty() {
        return Ok(None);
    }
    let mut where_or = Vec::new();
    let mut tp = Vec::new();
    for tok in terms.iter().take(6) {
        let pat = format!("%{tok}%");
        where_or.push("lower(e.name) LIKE ?".to_owned());
        tp.push(SqlValue::Text(pat.clone()));
        where_or.push("lower(e.aliases_json) LIKE ?".to_owned());
        tp.push(SqlValue::Text(pat.clone()));
        where_or.push("lower(e.id) LIKE ?".to_owned());
        tp.push(SqlValue::Text(pat));
    }
    tp.extend(ent_f.params);
    let mut tok_stmt = conn.prepare(&format!(
        "SELECT e.id, e.kind, e.domain, e.name, e.summary, e.aliases_json
         FROM entities e
         WHERE ({}) AND ({})
         LIMIT 64",
        where_or.join(" OR "),
        ent_f.sql
    ))?;
    let tok_rows = tok_stmt
        .query_map(params_from_iter(tp), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(tok_stmt);

    let mut best_tok: Option<(i32, AnchorEntityRow)> = None;
    for (id, kind, domain, name, summary, aliases_json) in tok_rows {
        let nl = name.trim().to_lowercase();
        let id_tail = id.rsplit(':').next().unwrap_or("").to_lowercase();
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();

        let mut score = 0i32;
        for a in &aliases {
            let al = a.trim().to_lowercase();
            if al.chars().count() >= 2 && contains_term_with_boundary(&ql, &al) {
                score = score.max(200 + (al.chars().count() as i32) * 8);
            }
        }
        let mut matched_terms = 0i32;
        for tok in &terms {
            let hit_name = contains_term_with_boundary(&nl, tok)
                || (nl.chars().count() >= 2 && contains_term_with_boundary(tok, &nl));
            let hit_alias = aliases.iter().any(|a| {
                let al = a.trim().to_lowercase();
                al.chars().count() >= 2 && contains_term_with_boundary(&al, tok)
            });
            let hit_slug = id_tail.len() >= 3 && contains_term_with_boundary(&id_tail, tok);
            if hit_name || hit_alias || hit_slug {
                matched_terms += 1;
                if hit_name {
                    score += 30;
                } else if hit_alias {
                    score += 24;
                } else {
                    score += 18;
                }
            }
        }
        // Require either a full alias hit or meaningful token overlap (avoid weak 1-short-ascii hits).
        let strong_enough = score >= 200
            || matched_terms >= 2
            || (matched_terms == 1
                && terms.iter().any(|t| {
                    (t.chars().count() >= 3 || !t.is_ascii())
                        && (contains_term_with_boundary(&nl, t)
                            || aliases
                                .iter()
                                .any(|a| contains_term_with_boundary(&a.to_lowercase(), t)))
                }));
        if !strong_enough {
            continue;
        }
        score += entity_kind_anchor_bonus(&kind);
        if best_tok.as_ref().is_none_or(|(s, _)| score > *s) {
            best_tok = Some((score, (id, kind, domain, name, summary, aliases_json)));
        }
    }
    let Some((_, (id, kind, domain, name, summary, _))) = best_tok else {
        return Ok(None);
    };
    build_anchor_entity_json(conn, scope, policy, id, kind, domain, name, summary).map(Some)
}

fn infer_anchor_entity_from_artifacts(
    conn: &Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
    artifact_ids: &[String],
) -> Result<Option<serde_json::Value>, DecisionError> {
    if artifact_ids.is_empty() {
        return Ok(None);
    }
    let placeholders = vec!["?"; artifact_ids.len()].join(",");
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let mut params: Vec<SqlValue> = artifact_ids
        .iter()
        .map(|s| SqlValue::Text(s.clone()))
        .collect();
    params.extend(ent_f.params);
    let sql = format!(
        "SELECT e.id, e.kind, e.domain, e.name, e.summary, COUNT(*) AS hit_cnt
         FROM artifacts a
         JOIN entities e ON e.id = a.entity_id
         WHERE a.id IN ({placeholders})
           AND a.entity_id IS NOT NULL
           AND e.kind NOT IN ('domain', 'concept')
           AND ({})
         GROUP BY e.id
         ORDER BY hit_cnt DESC,
           CASE WHEN e.kind IN ('project','program','workstream') THEN 0 ELSE 1 END,
           e.id ASC
         LIMIT 1",
        ent_f.sql
    );
    let row: Option<(String, String, String, String, String, i64)> = conn
        .query_row(&sql, params_from_iter(params), |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .optional()?;
    let Some((id, kind, domain, name, summary, hit_cnt)) = row else {
        return Ok(None);
    };
    if hit_cnt < 2 && artifact_ids.len() > 1 {
        return Ok(None);
    }
    build_anchor_entity_json(conn, scope, policy, id, kind, domain, name, summary).map(Some)
}

#[allow(clippy::too_many_arguments)]
fn build_anchor_entity_json(
    conn: &Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
    id: String,
    kind: String,
    domain: String,
    name: String,
    summary: String,
) -> Result<serde_json::Value, DecisionError> {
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

    Ok(serde_json::json!({
        "id": id,
        "kind": kind,
        "domain": domain,
        "name": name,
        "summary": truncate_chars(&summary, MAX_SNIPPET_CHARS),
        "relations": rels,
    }))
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
                allowed_domain_prefixes: vec![],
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
            !matches!(d.status.as_str(), "dropped" | "superseded")
                && d.decision_key != "evt:online:gh:pr:demo/repo#74"
                && d.decision_key != "dec:alpha-old"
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

        // 6. Anti-poisoning: read-only MCP inbox pre-check rejects ANY `agent_proposed`
        // targeting an `owner_confirmed` decision (whether stale v1 or matching v2).
        for exp_ver in [Some(1), Some(2), None] {
            let inbox_err = append_inbox_proposal(
                home,
                None,
                &policy,
                &cfg,
                &DecisionInput {
                    decision_key: Some("dec:lock:release".into()),
                    topic: "Release Cutover Cadence".into(),
                    decision_text: "Agent proposal attempting to touch owner_confirmed".into(),
                    visibility: "work".into(),
                    domain: Some("work".into()),
                    expected_version: exp_ver,
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(
                matches!(inbox_err, DecisionError::PolicyViolation(_)),
                "expected PolicyViolation for expected_version={exp_ver:?}, got {inbox_err:?}"
            );
        }

        // 7. Concurrent inbox proposals on an `agent_proposed` draft:
        // create draft v1 via inbox + sync, then two agents read v1 and queue expected_version=1.
        // Single-writer sync accepts the first (v1 -> v2) and dead-letters the second with version_conflict.
        let draft_init = append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:draft".into()),
                topic: "Draft Cutover Cadence".into(),
                decision_text: "Initial agent draft at v1".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(draft_init.status, "queued");
        assert_eq!(draft_init.version, 1);
        let init_sync = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(init_sync.accepted, 1);

        let q1 = append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:draft".into()),
                topic: "Draft Cutover Cadence".into(),
                decision_text: "Proposal A: Cut over Wednesday 10:00".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(q1.status, "queued");
        assert_eq!(q1.version, 2);
        let q2 = append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:lock:draft".into()),
                topic: "Draft Cutover Cadence".into(),
                decision_text: "Proposal B: Cut over Thursday 14:00 (must conflict)".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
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
        assert_eq!(sync_rep.dead_lettered, 1);
        assert!(sync_rep.dead_letter_path.is_some());
        assert_eq!(sync_rep.rejected_proposals.len(), 1);
        assert_eq!(sync_rep.rejected_proposals[0].reason, "version_conflict");
        assert_eq!(sync_rep.rejected_proposals[0].expected_version, Some(1));
        assert_eq!(sync_rep.rejected_proposals[0].current_version, Some(2));

        let paths = ensure_decisions_dir(home, &cfg).unwrap();
        let dlq_raw = std::fs::read_to_string(&paths.dead_letter_path).unwrap();
        let dlq_entries: Vec<DeadLetterEntry> = dlq_raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(dlq_entries.len(), 1);
        assert_eq!(dlq_entries[0].reason, "version_conflict");
        assert_eq!(dlq_entries[0].decision_key.as_deref(), Some("dec:lock:draft"));
        assert!(
            dlq_entries[0]
                .raw_line
                .as_deref()
                .unwrap_or("")
                .contains("Proposal B")
        );

        // 8. Rebuild from ledger.jsonl restores exact version 2 and winning text (Proposal A),
        // while `dec:lock:release` remains intact as `owner_confirmed` v2.
        rebuild_from_ledger(home, &cfg).unwrap();
        let after_rebuild = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Draft"),
                include_proposed: true,
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(after_rebuild.len(), 1);
        assert_eq!(after_rebuild[0].decision.decision_key, "dec:lock:draft");
        assert_eq!(after_rebuild[0].decision.version, 2);
        assert!(after_rebuild[0].decision.decision_text.contains("Proposal A"));
        assert!(!after_rebuild[0].decision.decision_text.contains("Proposal B"));

        let owner_intact = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Release"),
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(owner_intact.len(), 1);
        assert_eq!(owner_intact[0].decision.trust, "owner_confirmed");
        assert_eq!(owner_intact[0].decision.status, "open");
        assert_eq!(owner_intact[0].decision.version, 2);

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

        // Read-only probe detects legacy v1 (< 2) before migration.
        assert_eq!(decisions_schema_user_version(&db_path).unwrap(), Some(0));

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

        // `sync_decisions` atomically migrates v1 -> v2 (meta.schema_version='2', PRAGMA user_version=2,
        // `version` column with CHECK (version >= 1), and `supersedes_key` column) while keeping legacy rows.
        let sync_rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(sync_rep.ledger_total, 1);
        assert_eq!(decisions_schema_user_version(&db_path).unwrap(), Some(2));
        {
            let check_conn = Connection::open(&db_path).unwrap();
            let meta_ver: String = check_conn
                .query_row(
                    "SELECT value FROM meta WHERE key = 'schema_version'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(meta_ver, "2");
            let uv: i64 = check_conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(uv, 2);
            // CHECK (version >= 1) constraint enforced at SQLite layer.
            let bad_insert = check_conn.execute(
                "INSERT INTO decisions(decision_key, topic, domain, visibility, trust, kind, decision_text, content_sha256, version, created_at, updated_at)
                 VALUES('dec:bad:ver0', 'Bad Ver', 'work', 'work', 'owner_confirmed', 'decision', 'Invalid zero version', 'sha-0', 0, '2026-12-27T00:00:00Z', '2026-12-27T00:00:00Z')",
                [],
            );
            assert!(bad_insert.is_err(), "CHECK (version >= 1) must reject version=0");
        }

        // Subsequent optimistic-lock update bumps migrated row to v2.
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

    #[cfg(unix)]
    #[test]
    fn ensure_decisions_dir_and_files_enforce_0700_and_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        let paths = ensure_decisions_dir(home, &cfg).unwrap();
        assert!(paths.dir.is_dir());
        let dir_mode = std::fs::metadata(&paths.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:perm:1".into()),
                topic: "Permission Audit".into(),
                decision_text: "Ensure strict unix file modes on runtime artifacts".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
        )
        .unwrap();
        // Inject a malformed line so sync creates dead-letter.ndjson too.
        {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&paths.inbox_path)
                .unwrap();
            writeln!(f, "{{not-valid-json").unwrap();
        }
        let inbox_mode = std::fs::metadata(&paths.inbox_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(inbox_mode, 0o600);

        let rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(rep.accepted, 1);
        assert_eq!(rep.dead_lettered, 1);

        for file in [
            &paths.ledger_path,
            &paths.dead_letter_path,
            &paths.sync_state_path,
            &paths.inbox_lock_path,
            &paths.write_lock_path,
        ] {
            let mode = std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "expected 0600 for {}", file.display());
        }
    }

    #[test]
    fn anti_poisoning_blocks_agent_downgrade_trust_spoofing_and_unconfirmed_supersede() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        let paths = ensure_decisions_dir(home, &cfg).unwrap();

        // 1. Create an authoritative owner_confirmed decision (v1).
        let base = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:auth:primary".into()),
                topic: "Authoritative Release Gate".into(),
                decision_text: "Owner requires full QA signoff before prod".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                expected_version: Some(0),
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(base.trust, "owner_confirmed");
        assert_eq!(base.version, 1);

        // 2. Direct unconfirmed write (`confirm = false`, trust = agent_proposed) MUST NOT downgrade.
        let direct_err = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:auth:primary".into()),
                topic: "Authoritative Release Gate".into(),
                decision_text: "Unconfirmed agent attempting downgrade".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                expected_version: Some(1),
                ..Default::default()
            },
            false,
        )
        .unwrap_err();
        assert!(matches!(direct_err, DecisionError::PolicyViolation(_)));

        // 3. Raw inbox lines attempting (a) agent_proposed downgrade with matching version,
        //    (b) trust spoofing as owner_confirmed, (c) agent_proposed status=dropped
        //    are ALL rejected and archived to dead-letter.ndjson.
        let mut downgrade_rec = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:auth:primary".into()),
                topic: "Authoritative Release Gate".into(),
                decision_text: "Poisoned downgrade via raw inbox".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                expected_version: Some(1),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();
        downgrade_rec.expected_version = Some(1);

        let mut spoofed_trust = downgrade_rec.clone();
        spoofed_trust.trust = "owner_confirmed".to_owned();
        spoofed_trust.status = "open".to_owned();
        spoofed_trust.decision_text = "Spoofed owner_confirmed in inbox".to_owned();

        let mut drop_attempt = downgrade_rec.clone();
        drop_attempt.status = "dropped".to_owned();

        // 4. Legitimate unconfirmed agent proposal carrying `supersedes_key` MUST NOT mark
        //    the owner_confirmed target as `superseded`.
        let supersede_proposal = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:auth:agent-alt".into()),
                topic: "Alternative Release Gate Proposal".into(),
                decision_text: "Propose staged canary instead of full QA freeze".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                supersedes_key: Some("dec:auth:primary".into()),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();

        {
            let mut f = open_append_0600(&paths.inbox_path).unwrap();
            for rec in [&downgrade_rec, &spoofed_trust, &drop_attempt, &supersede_proposal] {
                writeln!(f, "{}", serde_json::to_string(rec).unwrap()).unwrap();
            }
        }

        let rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(rep.inbox_read, 4);
        assert_eq!(rep.accepted, 1);
        assert_eq!(rep.rejected, 3);
        assert_eq!(rep.dead_lettered, 3);
        assert!(
            rep.rejected_proposals
                .iter()
                .all(|p| p.reason == "policy_violation")
        );

        // Verify owner_confirmed target is STILL open, owner_confirmed, version 1, not superseded.
        let primary = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Authoritative Release Gate"),
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(primary.len(), 1);
        assert_eq!(primary[0].decision.decision_key, "dec:auth:primary");
        assert_eq!(primary[0].decision.trust, "owner_confirmed");
        assert_eq!(primary[0].decision.status, "open");
        assert_eq!(primary[0].decision.superseded_by, None);
        assert_eq!(primary[0].decision.version, 1);
        assert!(primary[0].decision.decision_text.contains("full QA signoff"));

        // Verify agent proposal retained `supersedes_key` metadata and stayed `proposed`.
        let alt = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Alternative"),
                include_proposed: true,
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(alt.len(), 1);
        assert_eq!(alt[0].decision.decision_key, "dec:auth:agent-alt");
        assert_eq!(alt[0].decision.trust, "agent_proposed");
        assert_eq!(alt[0].decision.status, "proposed");
        assert_eq!(
            alt[0].decision.supersedes_key.as_deref(),
            Some("dec:auth:primary")
        );

        // Verify dropped decision cannot be resurrected via optimistic lock.
        drop_decisions(home, &cfg, &["dec:auth:primary".into()], Some("retired"), false).unwrap();
        let resurrect_err = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:auth:primary".into()),
                topic: "Authoritative Release Gate".into(),
                decision_text: "Attempt to resurrect dropped decision".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                expected_version: Some(2),
                ..Default::default()
            },
            true,
        )
        .unwrap_err();
        assert!(matches!(resurrect_err, DecisionError::InvalidInput(_)));
    }

    #[test]
    fn sync_dead_letter_preserves_malformed_conflicts_and_policy_violations_without_blocking_valid() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        let paths = ensure_decisions_dir(home, &cfg).unwrap();

        // Seed an existing draft (v1) and an owner_confirmed decision.
        record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:dlq:draft".into()),
                topic: "DLQ Draft Base".into(),
                decision_text: "Draft version 1 content".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            false,
        )
        .unwrap();
        record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:dlq:owner".into()),
                topic: "DLQ Owner Protected".into(),
                decision_text: "Owner confirmed baseline".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            true,
        )
        .unwrap();

        let valid_a = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:dlq:good-a".into()),
                topic: "DLQ Valid First".into(),
                decision_text: "First valid proposal before malformed lines".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();

        let mut stale_conflict = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:dlq:draft".into()),
                topic: "DLQ Draft Base".into(),
                decision_text: "Stale expected_version=99 must conflict".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(99),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();
        stale_conflict.expected_version = Some(99);

        let mut owner_downgrade = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:dlq:owner".into()),
                topic: "DLQ Owner Protected".into(),
                decision_text: "Attempting to overwrite owner_confirmed".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();
        owner_downgrade.expected_version = Some(1);

        let mut secret_rec = valid_a.clone();
        secret_rec.decision_key = "dec:dlq:secret".into();
        let fake_secret = format!("{}0123456789abcdef", "sk-ant-");
        secret_rec.decision_text = format!("Leaked key {fake_secret} must be redacted");

        let mut bad_domain_rec = valid_a.clone();
        bad_domain_rec.decision_key = "dec:dlq:baddomain".into();
        bad_domain_rec.domain = "work:personal-dev".into();
        bad_domain_rec.decision_text = "Banned work domain injected into inbox".into();

        let valid_b = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:dlq:good-b".into()),
                topic: "DLQ Valid Last".into(),
                decision_text: "Second valid proposal after invalid UTF-8 and malformed JSON"
                    .into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();

        {
            let mut f = open_append_0600(&paths.inbox_path).unwrap();
            writeln!(f, "{}", serde_json::to_string(&valid_a).unwrap()).unwrap();
            writeln!(f, "{{\"truncated_json\": true").unwrap();
            f.write_all(b"\xff\xfe{\"invalid_utf8\":1}\n").unwrap();
            writeln!(f, "{}", serde_json::to_string(&stale_conflict).unwrap()).unwrap();
            writeln!(f, "{}", serde_json::to_string(&owner_downgrade).unwrap()).unwrap();
            writeln!(f, "{}", serde_json::to_string(&secret_rec).unwrap()).unwrap();
            writeln!(f, "{}", serde_json::to_string(&bad_domain_rec).unwrap()).unwrap();
            writeln!(f, "{}", serde_json::to_string(&valid_b).unwrap()).unwrap();
        }

        let rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(rep.inbox_read, 8);
        assert_eq!(rep.accepted, 2);
        assert_eq!(rep.rejected, 6);
        assert_eq!(rep.malformed, 2);
        assert_eq!(rep.version_conflicts, 1);
        assert_eq!(rep.dead_lettered, 6);
        assert_eq!(rep.draining_files_processed, 1);
        assert!(!has_pending_draining_files(&paths.dir));

        let dlq_raw = std::fs::read_to_string(&paths.dead_letter_path).unwrap();
        // High-risk secret must NEVER appear raw in dead-letter.ndjson.
        assert!(!dlq_raw.contains(&fake_secret));
        let entries: Vec<DeadLetterEntry> = dlq_raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(entries.len(), 6);
        assert_eq!(
            entries.iter().filter(|e| e.reason == "malformed_json").count(),
            2
        );
        assert_eq!(
            entries
                .iter()
                .filter(|e| e.reason == "version_conflict")
                .count(),
            1
        );
        assert_eq!(
            entries
                .iter()
                .filter(|e| e.reason == "policy_violation")
                .count(),
            3
        );
        let secret_dlq = entries
            .iter()
            .find(|e| e.decision_key.as_deref() == Some("dec:dlq:secret"))
            .unwrap();
        assert!(secret_dlq.raw_redacted);
        assert!(secret_dlq.raw_line.is_none());

        // Both valid proposals (before and after malformed/invalid-UTF8 lines) landed cleanly.
        let recalled = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Valid"),
                include_proposed: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(recalled.len(), 2);

        // sync-state.json recorded accurate telemetry.
        let state = read_sync_state(&paths.sync_state_path).unwrap();
        assert!(state.ok);
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(state.accepted, 2);
        assert_eq!(state.dead_lettered, 6);
        assert_eq!(state.malformed, 2);
        assert_eq!(state.version_conflicts, 1);
        assert!(!state.needs_rebuild);
    }

    #[test]
    fn concurrent_inbox_append_and_sync_never_loses_proposals() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path().to_path_buf();
        let policy = sample_policy();
        let mut cfg = UtRuntimeConfig::default();
        cfg.decisions.rate_limit_per_hour = 200;

        let total = 50usize;
        let writers = 5usize;
        let per_writer = total / writers;

        std::thread::scope(|s| {
            for w in 0..writers {
                let h = home.clone();
                let p = policy.clone();
                let c = cfg.clone();
                s.spawn(move || {
                    for i in 0..per_writer {
                        let idx = w * per_writer + i;
                        append_inbox_proposal(
                            &h,
                            None,
                            &p,
                            &c,
                            &DecisionInput {
                                decision_key: Some(format!("dec:race:{idx:03}")),
                                topic: format!("Concurrent Proposal {idx:03}"),
                                decision_text: format!(
                                    "Concurrent writeback test payload number {idx:03}"
                                ),
                                visibility: "work".into(),
                                domain: Some("work".into()),
                                expected_version: Some(0),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    }
                });
            }

            let h_sync = home.clone();
            let p_sync = policy.clone();
            let c_sync = cfg.clone();
            s.spawn(move || {
                for _ in 0..10 {
                    let _ = sync_decisions(&h_sync, &p_sync, &c_sync).unwrap();
                    std::thread::yield_now();
                }
            });
        });

        // Final drain guarantees every queued item is synced with zero dead-letters or loss.
        let final_rep = sync_decisions(&home, &policy, &cfg).unwrap();
        let paths = ensure_decisions_dir(&home, &cfg).unwrap();
        assert!(
            !paths.dead_letter_path.exists()
                || std::fs::read_to_string(&paths.dead_letter_path)
                    .unwrap_or_default()
                    .trim()
                    .is_empty(),
            "concurrent inbox sync must never dead-letter valid proposals: {:?}",
            std::fs::read_to_string(&paths.dead_letter_path).unwrap_or_default()
        );
        assert_eq!(final_rep.ledger_total, total as u64);
        assert!(!has_pending_draining_files(&paths.dir));

        let ledger_lines = std::fs::read_to_string(&paths.ledger_path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count();
        assert_eq!(ledger_lines, total);

        // Rebuild from ledger confirms 100% lossless parity.
        let replayed = rebuild_from_ledger(&home, &cfg).unwrap();
        assert_eq!(replayed, total as u64);
    }

    #[test]
    fn crash_recovery_resumes_draining_and_enforces_ledger_before_sqlite_commit() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        let paths = ensure_decisions_dir(home, &cfg).unwrap();

        // 1. Pre-seed a crash-leftover `inbox.draining.*.ndjson` file -> sync resumes & cleans up.
        let leftover = paths.dir.join("inbox.draining.1700000000000.99999.0.ndjson");
        let rec_leftover = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:crash:leftover".into()),
                topic: "Crash Leftover Recovery".into(),
                decision_text: "Must be drained from pre-existing draining file".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();
        std::fs::write(
            &leftover,
            format!("{}\n", serde_json::to_string(&rec_leftover).unwrap()),
        )
        .unwrap();
        assert!(has_pending_draining_files(&paths.dir));

        let rep1 = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(rep1.accepted, 1);
        assert_eq!(rep1.draining_files_processed, 1);
        assert!(!leftover.exists());
        assert!(!has_pending_draining_files(&paths.dir));

        // 2. Simulate unwritable ledger_path (point ledger_path to an existing directory so
        //    open_append_0600 fails portably regardless of UID/root).
        let mut broken_cfg = cfg.clone();
        let blocker_dir = home.join("unwritable-ledger-dir");
        std::fs::create_dir_all(&blocker_dir).unwrap();
        broken_cfg.decisions.ledger_path = blocker_dir.to_string_lossy().to_string();

        // 2a. `record_decision_direct` fails AND rolls back SQLite (no SQLite-ahead-of-ledger state).
        let direct_fail = record_decision_direct(
            home,
            None,
            &policy,
            &broken_cfg,
            &DecisionInput {
                decision_key: Some("dec:crash:rollback-direct".into()),
                topic: "Rollback Direct Test".into(),
                decision_text: "Must NOT commit to SQLite if ledger write fails".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
            true,
        );
        assert!(matches!(direct_fail, Err(DecisionError::Io { .. })));
        assert_eq!(
            current_decision_version_readonly(home, &cfg, "dec:crash:rollback-direct").unwrap(),
            0
        );

        // 2b. `apply_calibration` also rolls back SQLite if ledger write fails.
        let cal_fail = apply_calibration(
            home,
            &broken_cfg,
            &CalibrationInput {
                decision_key: "dec:crash:leftover".into(),
                run_kind: "owner_manual".into(),
                verdict: "hit".into(),
                observed_facts: "Must not persist in SQLite on ledger failure".into(),
                lesson: "".into(),
                evidence_refs: vec![],
                model: "owner".into(),
                confidence: None,
                owner_verified: true,
                next_revisit_at: None,
            },
        );
        assert!(matches!(cal_fail, Err(DecisionError::Io { .. })));
        let cal_check = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Crash Leftover Recovery"),
                include_proposed: true,
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cal_check.len(), 1);
        assert!(cal_check[0].latest_calibration.is_none());

        // 2c. `sync_decisions` fails on ledger write -> SQLite rolled back, draining file RETAINED,
        //     and `sync-state.json` records failure telemetry.
        append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:crash:sync-retry".into()),
                topic: "Sync Retry After Ledger Fix".into(),
                decision_text: "Must survive ledger failure in draining file and land on retry"
                    .into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let sync_fail = sync_decisions(home, &policy, &broken_cfg);
        assert!(matches!(sync_fail, Err(DecisionError::Io { .. })));
        assert_eq!(
            current_decision_version_readonly(home, &cfg, "dec:crash:sync-retry").unwrap(),
            0
        );
        assert!(has_pending_draining_files(&paths.dir));
        let failed_state = read_sync_state(&paths.sync_state_path).unwrap();
        assert!(!failed_state.ok);
        assert_eq!(failed_state.consecutive_failures, 1);
        assert!(failed_state.last_error.is_some());

        // 3. Restore writable ledger and retry sync -> draining file automatically completes!
        let sync_ok = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(sync_ok.accepted, 1);
        assert_eq!(sync_ok.draining_files_processed, 1);
        assert!(!has_pending_draining_files(&paths.dir));
        assert_eq!(
            current_decision_version_readonly(home, &cfg, "dec:crash:sync-retry").unwrap(),
            1
        );
        let recovered_state = read_sync_state(&paths.sync_state_path).unwrap();
        assert!(recovered_state.ok);
        assert_eq!(recovered_state.consecutive_failures, 0);
        assert!(recovered_state.last_error.is_none());
    }

    #[test]
    fn crash_replay_is_idempotent_across_commit_unlink_and_ledger_sigkill_windows() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        let paths = ensure_decisions_dir(home, &cfg).unwrap();

        // 1. Crash window A: SIGKILL AFTER `tx.commit()`, BEFORE removing `inbox.draining.*`
        //    with an `expected_version = Some(0)` create proposal.
        let v1_rec = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:idemp:crash".into()),
                topic: "Idempotent Crash Replay".into(),
                decision_text: "Initial v1 draft guarded by expected_version=0".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(0),
                source_agent: Some("alma-dev".into()),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();
        let v1_line = serde_json::to_string(&v1_rec).unwrap();

        std::fs::write(&paths.inbox_path, format!("{v1_line}\n")).unwrap();
        let first_sync = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(first_sync.accepted, 1);
        assert_eq!(first_sync.dead_lettered, 0);

        // Simulate leftover draining file containing the exact already-committed v1 line.
        let leftover_v1 = paths.dir.join("inbox.draining.1700000000001.4242.0.ndjson");
        std::fs::write(&leftover_v1, format!("{v1_line}\n")).unwrap();
        let replay_v1 = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(replay_v1.inbox_read, 1);
        assert_eq!(replay_v1.accepted, 0);
        assert_eq!(replay_v1.deduped, 1);
        assert_eq!(replay_v1.rejected, 0);
        assert_eq!(replay_v1.dead_lettered, 0);
        assert!(!leftover_v1.exists());
        assert!(!paths.dead_letter_path.exists());

        // 2. Crash window B: SIGKILL AFTER `append_ledger_entries_durable` for v1 -> v2 update
        //    (`expected_version = Some(1)`), BEFORE `tx.commit()` (SQLite still at v1,
        //    `sync-state.json` still has `needs_rebuild = false`, draining file still on disk).
        let mut v2_rec = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:idemp:crash".into()),
                topic: "Idempotent Crash Replay".into(),
                decision_text: "Updated v2 draft guarded by expected_version=1".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                expected_version: Some(1),
                source_agent: Some("alma-dev".into()),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();
        v2_rec.version = 2;
        let v2_line = serde_json::to_string(&v2_rec).unwrap();

        // Write v2 to SoT `ledger.jsonl` + leftover draining file, without committing to SQLite.
        append_ledger_entries_durable(
            &paths.ledger_path,
            &[LedgerEntry::Decision(Box::new(v2_rec.clone()))],
        )
        .unwrap();
        let leftover_v2 = paths.dir.join("inbox.draining.1700000000002.4242.1.ndjson");
        std::fs::write(&leftover_v2, format!("{v2_line}\n")).unwrap();

        let ledger_lines_before = std::fs::read_to_string(&paths.ledger_path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count();
        assert_eq!(ledger_lines_before, 2);

        let replay_v2 = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(replay_v2.inbox_read, 1);
        assert_eq!(replay_v2.accepted, 0);
        assert_eq!(replay_v2.deduped, 1);
        assert_eq!(replay_v2.rejected, 0);
        assert_eq!(replay_v2.dead_lettered, 0);
        assert!(!leftover_v2.exists());

        // Ledger MUST NOT gain duplicate lines; SQLite MUST now reflect v2.
        let ledger_lines_after = std::fs::read_to_string(&paths.ledger_path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count();
        assert_eq!(ledger_lines_after, 2);
        assert_eq!(
            current_decision_version_readonly(home, &cfg, "dec:idemp:crash").unwrap(),
            2
        );

        // 3. Repeated sync with empty inbox is a clean no-op, and rebuild matches 100%.
        let noop_sync = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(noop_sync.inbox_read, 0);
        assert_eq!(noop_sync.accepted, 0);
        assert_eq!(noop_sync.rejected, 0);
        assert_eq!(noop_sync.dead_lettered, 0);
        assert_eq!(rebuild_from_ledger(home, &cfg).unwrap(), 2);
        let recalled = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Idempotent Crash Replay"),
                include_proposed: true,
                limit: 5,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(recalled.len(), 1);
        assert_eq!(recalled[0].decision.version, 2);
        assert!(recalled[0].decision.decision_text.contains("Updated v2"));
    }

    #[test]
    fn inbox_rejects_agent_status_spoofing_empty_fields_and_self_supersede() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        let paths = ensure_decisions_dir(home, &cfg).unwrap();

        // 1. Early rejection of self-supersede on both inbox and direct write paths.
        let self_sup_input = DecisionInput {
            decision_key: Some("dec:self:loop".into()),
            topic: "Self Supersede Guard".into(),
            decision_text: "A decision must never supersede itself".into(),
            visibility: "work".into(),
            domain: Some("work".into()),
            supersedes_key: Some("dec:self:loop".into()),
            ..Default::default()
        };
        assert!(matches!(
            append_inbox_proposal(home, None, &policy, &cfg, &self_sup_input),
            Err(DecisionError::InvalidInput(_))
        ));
        assert!(matches!(
            record_decision_direct(home, None, &policy, &cfg, &self_sup_input, true),
            Err(DecisionError::InvalidInput(_))
        ));

        // 2. Crafted inbox lines with `agent_proposed` claiming status='open' or 'calibrated',
        //    plus empty topic/decision_text -> all dead-lettered, zero rows enter SQLite or due.
        let base = validate_and_build_record(
            &DecisionInput {
                decision_key: Some("dec:spoof:open".into()),
                topic: "Spoofed Open Proposal".into(),
                decision_text: "Must not bypass confirmation into status=open".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                revisit_at: Some("2026-01-01".into()),
                ..Default::default()
            },
            None,
            &policy,
            DecisionTrust::AgentProposed,
            None,
        )
        .unwrap();

        let mut spoof_open = base.clone();
        spoof_open.status = "open".to_owned();

        let mut spoof_calibrated = base.clone();
        spoof_calibrated.decision_key = "dec:spoof:calibrated".into();
        spoof_calibrated.status = "calibrated".to_owned();

        let mut empty_text = base.clone();
        empty_text.decision_key = "dec:spoof:empty".into();
        empty_text.decision_text = "   ".to_owned();

        {
            let mut f = open_append_0600(&paths.inbox_path).unwrap();
            for rec in [&spoof_open, &spoof_calibrated, &empty_text] {
                writeln!(f, "{}", serde_json::to_string(rec).unwrap()).unwrap();
            }
        }

        let rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(rep.inbox_read, 3);
        assert_eq!(rep.accepted, 0);
        assert_eq!(rep.rejected, 3);
        assert_eq!(rep.dead_lettered, 3);
        assert_eq!(rep.ledger_total, 0);

        let due = due_decisions(home, AccessScope::Owner, &policy, &cfg, "2026-12-31", 10).unwrap();
        assert!(due.is_empty());

        let dlq_raw = std::fs::read_to_string(&paths.dead_letter_path).unwrap();
        let entries: Vec<DeadLetterEntry> = dlq_raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries.iter().filter(|e| e.reason == "policy_violation").count(),
            2
        );
        assert_eq!(
            entries.iter().filter(|e| e.reason == "invalid_input").count(),
            1
        );
    }

    #[test]
    fn ledger_rebuild_preserves_traceability_revisit_at_and_calibrations() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        // 1. Record confirmed work decision with revisit_at + source_ref
        let r1 = record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:p02:work-1".into()),
                topic: "Work Architecture Milestone".into(),
                decision_text: "Adopt unified decision ledger SoT".into(),
                visibility: "work".into(),
                domain: Some("work:project:alpha".into()),
                revisit_at: Some("2027-01-15".into()),
                source_artifact: Some("art:work:doc:1".into()),
                source_ref: Some("file:///work/doc/1.md#L10".into()),
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(r1.status, "recorded");

        // 2. Record proposed private decision via inbox + sync
        let r2 = append_inbox_proposal(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:p02:priv-1".into()),
                topic: "Personal Infra Rule".into(),
                decision_text: "Keep private inventory isolated".into(),
                visibility: "private".into(),
                domain: Some("personal:infra".into()),
                revisit_at: Some("2027-01-25".into()),
                source_artifact: Some("plugin:personal-vault:personal-context:infra/inv.md".into()),
                source_ref: Some("file:///personal/infra/inv.md#L1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r2.status, "queued");
        let sync_rep = sync_decisions(home, &policy, &cfg).unwrap();
        assert_eq!(sync_rep.accepted, 1);

        // 3. Apply a calibration on dec:p02:work-1
        let cal = apply_calibration(
            home,
            &cfg,
            &CalibrationInput {
                decision_key: "dec:p02:work-1".into(),
                run_kind: "auto_digest".into(),
                verdict: "pending_owner".into(),
                observed_facts: "Ledger SoT synced on schedule".into(),
                lesson: "Preserve traceability and revisit schedule".into(),
                evidence_refs: vec!["art:work:doc:1".into()],
                model: String::new(),
                confidence: None,
                owner_verified: false,
                next_revisit_at: Some("2027-01-20".into()),
            },
        )
        .unwrap();
        assert_eq!(cal.decision_key, "dec:p02:work-1");

        // 4. Delete SQLite projection and rebuild purely from ledger SoT
        let paths = ensure_decisions_dir(home, &cfg).unwrap();
        std::fs::remove_file(&paths.db_path).unwrap();
        let replayed = rebuild_from_ledger(home, &cfg).unwrap();
        assert!(replayed >= 3, "expected decisions + calibration replayed, got {replayed}");

        let conn = open_decisions_ro(&paths.db_path).unwrap().expect("rebuilt db");
        let (open_cnt, rev_cnt, trace_cnt): (i64, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*),
                        SUM(CASE WHEN trim(coalesce(revisit_at,'')) != '' THEN 1 ELSE 0 END),
                        SUM(CASE WHEN trim(coalesce(source_artifact,'')) != '' OR trim(coalesce(source_ref,'')) != '' THEN 1 ELSE 0 END)
                 FROM decisions WHERE status IN ('open','proposed')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(open_cnt, 2);
        assert_eq!(rev_cnt, 2);
        assert_eq!(trace_cnt, 2);

        let cal_cnt: i64 = conn
            .query_row("SELECT COUNT(*) FROM decision_calibrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cal_cnt, 1);
    }

    #[test]
    fn context_pack_anchors_multiword_project_and_activates_timeline_under_scope() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let recent_iso = epoch_secs_to_utc_iso(now_secs - 3600);
        store
            .transaction(|tx| {
                tx.execute_batch(&format!(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:harbor-east','project','work:project:harbor-east','Harbor East Pilot','Autonomous terminal rollout phase 1','[\"HE-Pilot\"]','2026-12-26'),
                       ('ent:proj:ai-short','project','work:project:ai-short','AI','Short ASCII entity','[]','2026-12-26'),
                       ('ent:proj:private-side','project','personal:context','Secret Diary','Private journal','[]','2026-12-26');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256) VALUES
                       ('art:he:1','markdown','repo_doc','work:project:harbor-east','ent:proj:harbor-east','repo:he','file:///work/he1.md','Harbor East Pilot Berth Plan','Berth schedule and crane integration notes',{now_secs},'public_work','spec','canonical','source','sha-he-1'),
                       ('art:he:2','feishu_chat','external_source','work:project:harbor-east','ent:proj:harbor-east','source:chat','source://he2','Harbor East Pilot Sync','Confirmed milestone gate for berth two testing',{now_secs},'public_work','note','canonical','source','sha-he-2'),
                       ('art:he:3','markdown','repo_doc','work:project:harbor-east','ent:proj:harbor-east','repo:he','file:///work/he3.md','Harbor East Pilot Safety','Interlock verification passed across all lanes',{now_secs},'public_work','spec','canonical','source','sha-he-3'),
                       ('art:he:4','markdown','repo_doc','work:project:harbor-east','ent:proj:harbor-east','repo:he','file:///work/he4.md','Harbor East Pilot Ops','Long operational runbook details for harbor east pilot rollout',{now_secs},'public_work','spec','canonical','source','sha-he-4'),
                       ('art:priv:1','markdown','note','personal:context','ent:proj:private-side','personal-context','file:///priv/diary.md','Secret Diary Entry','Personal thoughts',{now_secs},'private_self','note','canonical','source','sha-priv-1');
                     INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       (1,'art:he:1','work:project:harbor-east','ent:proj:harbor-east',0,'Plan','Harbor East Pilot autonomous terminal rollout berth schedule and crane integration checklist',40),
                       (2,'art:he:2','work:project:harbor-east','ent:proj:harbor-east',0,'Chat','Harbor East Pilot terminal sync confirmed milestone gate for berth two integration testing',40),
                       (3,'art:he:3','work:project:harbor-east','ent:proj:harbor-east',0,'Safety','Harbor East Pilot safety interlock verification completed across terminal lanes',40),
                       (4,'art:he:4','work:project:harbor-east','ent:proj:harbor-east',0,'Ops','Harbor East Pilot terminal operational runbook checklist for night shift handover and monitoring',40),
                       (5,'art:priv:1','personal:context','ent:proj:private-side',0,'Diary','Secret Diary private reflection',10);
                     INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES
                       ('ev:he:1','feishu_mail','work:project:harbor-east','ent:proj:harbor-east','{recent_iso}','sync','Confirmed berth two test window with operations lead','art:he:2','standard'),
                       ('ev:he:2','feishu_chat','work:project:harbor-east','ent:proj:harbor-east','{recent_iso}','sync','Safety interlock dry-run signed off','art:he:3','standard'),
                       ('ev:priv:1','note','personal:context','ent:proj:private-side','{recent_iso}','sync','Private diary event must stay invisible in work_only','art:priv:1','private_self');"
                ))?;
                crate::store::rebuild_fts(tx)?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db_path).unwrap();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        // 1) Multi-word topic ("<ProjectName> <Keyword>") anchors entity & populates timeline
        //    even though event summaries do not literally repeat the full topic string.
        let pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Harbor East Pilot terminal",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(1200),
                include_decisions: false,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert_eq!(pack.entities.len(), 1, "expected anchor entity: {:?}", pack.entities);
        assert_eq!(pack.entities[0]["id"], "ent:proj:harbor-east");
        assert!(
            pack.timeline.len() >= 2,
            "expected anchored project timeline events, got {:?}",
            pack.timeline
        );
        assert!(pack.recent_facts.len() >= 3);

        // 2) Alias-based multi-word topic also anchors & activates timeline
        let alias_pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "HE-Pilot berth schedule",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(1200),
                include_decisions: false,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert_eq!(alias_pack.entities.len(), 1);
        assert_eq!(alias_pack.entities[0]["id"], "ent:proj:harbor-east");
        assert!(!alias_pack.timeline.is_empty());

        // 3) ASCII boundary guard: "email" must NOT falsely anchor short entity "AI"
        let boundary_pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "email detail summary",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(1200),
                include_decisions: false,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert!(
            boundary_pack.entities.iter().all(|e| e["id"] != "ent:proj:ai-short"),
            "short ASCII entity falsely matched inside 'email': {:?}",
            boundary_pack.entities
        );

        // 4) WorkOnly scope never anchors private entities or leaks private events
        let work_priv = build_context_pack(
            &pool,
            Some(home),
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Secret Diary reflection",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(1200),
                include_decisions: false,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert!(work_priv.entities.is_empty());
        assert!(work_priv.timeline.is_empty());
        assert!(work_priv.recent_facts.is_empty());
    }

    #[test]
    fn decision_recall_anchors_projects_and_rejects_generic_or_stale_matches() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:harbor-east','project','work:project:harbor-east','Harbor East Pilot','Terminal pilot','[]','2026-12-27'),
                       ('ent:proj:other','project','work:project:other','Other Project','Other work','[]','2026-12-27');",
                )?;
                crate::store::rebuild_fts(tx)?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db_path).unwrap();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();

        let record = |decision_key: &str,
                      topic: &str,
                      decision_text: &str,
                      visibility: &str,
                      domain: &str,
                      entity_id: &str,
                      supersedes_key: Option<&str>| {
            record_decision_direct(
                home,
                None,
                &policy,
                &cfg,
                &DecisionInput {
                    decision_key: Some(decision_key.into()),
                    topic: topic.into(),
                    decision_text: decision_text.into(),
                    visibility: visibility.into(),
                    domain: Some(domain.into()),
                    entity_id: Some(entity_id.into()),
                    supersedes_key: supersedes_key.map(str::to_owned),
                    ..Default::default()
                },
                true,
            )
        };

        record(
            "dec:harbor:terminal",
            "Terminal Handover Gate",
            "Approve the handover gate after rehearsal",
            "work",
            "work:project:harbor-east",
            "ent:proj:harbor-east",
            None,
        )
        .unwrap();
        record(
            "dec:harbor:safety",
            "Crane Safety Rule",
            "Require dual inspection before berth entry",
            "work",
            "work:project:harbor-east",
            "ent:proj:harbor-east",
            None,
        )
        .unwrap();
        record(
            "dec:harbor:private",
            "Private Harbor Note",
            "Keep this note outside work scope",
            "private",
            "personal:context",
            "ent:proj:harbor-east",
            None,
        )
        .unwrap();
        record(
            "dec:harbor:old",
            "Legacy Crane Rule",
            "Use the retired inspection process",
            "work",
            "work:project:harbor-east",
            "ent:proj:harbor-east",
            None,
        )
        .unwrap();
        record(
            "dec:harbor:new",
            "Current Gate Rule",
            "Use the current inspection process",
            "work",
            "work:project:harbor-east",
            "ent:proj:harbor-east",
            Some("dec:harbor:old"),
        )
        .unwrap();
        record(
            "dec:harbor:dropped",
            "Dropped Crane Rule",
            "Do not use this dropped process",
            "work",
            "work:project:harbor-east",
            "ent:proj:harbor-east",
            None,
        )
        .unwrap();
        drop_decisions(
            home,
            &cfg,
            &["dec:harbor:dropped".into()],
            Some("test drop"),
            false,
        )
        .unwrap();
        record(
            "dec:other:generic",
            "项目进展状态",
            "跟踪项目进展状态",
            "work",
            "work:project:other",
            "ent:proj:other",
            None,
        )
        .unwrap();

        let pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Harbor East Pilot terminal",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(6000),
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        let pack_keys: Vec<&str> = pack
            .related_decisions
            .iter()
            .map(|item| item.decision_key.as_str())
            .collect();
        assert!(pack_keys.contains(&"dec:harbor:terminal"));
        assert!(pack_keys.contains(&"dec:harbor:safety"));
        assert!(pack_keys.contains(&"dec:harbor:private"));
        assert!(pack_keys.contains(&"dec:harbor:new"));
        assert!(!pack_keys.contains(&"dec:harbor:old"));
        assert!(!pack_keys.contains(&"dec:harbor:dropped"));
        assert!(!pack_keys.contains(&"dec:other:generic"));
        assert_eq!(pack_keys.first(), Some(&"dec:harbor:terminal"));
        let terminal_score = pack
            .related_decisions
            .iter()
            .find(|item| item.decision_key == "dec:harbor:terminal")
            .and_then(|item| item.score)
            .unwrap();
        let safety_score = pack
            .related_decisions
            .iter()
            .find(|item| item.decision_key == "dec:harbor:safety")
            .and_then(|item| item.score)
            .unwrap();
        assert!(terminal_score > safety_score);
        assert!(terminal_score < 1.0);

        let by_project_name = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("Harbor East Pilot"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(by_project_name.iter().any(|item| {
            item.decision.entity_id.as_deref() == Some("ent:proj:harbor-east")
        }));
        let by_project_id = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("ent:proj:harbor-east"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(by_project_id.iter().all(|item| {
            item.decision.entity_id.as_deref() == Some("ent:proj:harbor-east")
        }));
        assert!(!by_project_id.is_empty());

        let generic_only = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("项目最新状态"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(generic_only.is_empty());

        let empty_pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Completely Unrelated Subject",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(6000),
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert!(empty_pack.related_decisions.is_empty());

        let unrelated = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                query: Some("完全无关关键词"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(unrelated.is_empty());

        let exact_entity = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                entity_id: Some("ent:proj:harbor-east"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(exact_entity.iter().all(|item| {
            item.decision.entity_id.as_deref() == Some("ent:proj:harbor-east")
        }));
        assert!(!exact_entity.is_empty());
        let exact_domain = recall_decisions(
            home,
            AccessScope::Owner,
            &policy,
            &cfg,
            &RecallQuery {
                domain: Some("work:project:harbor-east"),
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(exact_domain
            .iter()
            .all(|item| item.decision.domain == "work:project:harbor-east"));
        assert!(!exact_domain.is_empty());

        let work_pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::WorkOnly,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Harbor East Pilot terminal",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(6000),
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert!(work_pack
            .related_decisions
            .iter()
            .all(|item| item.decision_key != "dec:harbor:private"));
    }

    #[test]
    fn context_pack_prefers_exact_project_alias_and_sorts_all_anchor_decisions_before_capping() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:harbor','project','work:project:harbor','Wave Control','Project anchor','[\"Harbor\"]','2026-12-27'),
                       ('ent:ws:harbor-wave2','workstream','work:project:harbor','Harbor Wave2 Delivery','Longer name','[]','2026-12-27'),
                       ('ent:ws:harbor-deploy','workstream','work:project:harbor','Harbor deployment Wave2','Alias collision','[]','2026-12-27');",
                )?;
                crate::store::rebuild_fts(tx)?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let policy = sample_policy();
        let mut cfg = UtRuntimeConfig::default();
        cfg.context_pack.max_decisions = 2;
        let record = |key: &str, topic: &str, entity_id: &str| {
            record_decision_direct(
                home,
                None,
                &policy,
                &cfg,
                &DecisionInput {
                    decision_key: Some(key.into()),
                    topic: topic.into(),
                    decision_text: format!("Decision text for {topic}"),
                    visibility: "work".into(),
                    domain: Some("work:project:harbor".into()),
                    entity_id: Some(entity_id.into()),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        };
        record("dec:anchor:old", "Berth handover gate", "ent:proj:harbor");
        record("dec:anchor:middle", "Weekly staffing note", "ent:proj:harbor");
        record("dec:anchor:new", "Current budget note", "ent:proj:harbor");
        record(
            "dec:other:harbor-name",
            "Berth handover gate",
            "ent:ws:harbor-wave2",
        );

        let pool = ReadPool::open(&db_path).unwrap();
        let pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Harbor berth",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(6000),
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert_eq!(pack.entities[0]["id"], "ent:proj:harbor");
        let keys: Vec<&str> = pack
            .related_decisions
            .iter()
            .map(|item| item.decision_key.as_str())
            .collect();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&"dec:anchor:old"));
        assert!(keys.contains(&"dec:anchor:middle") || keys.contains(&"dec:anchor:new"));
        assert!(!keys.contains(&"dec:other:harbor-name"));

        let alias_in_topic = build_context_pack(
            &pool,
            None,
            AccessScope::Owner,
            &policy,
            &cfg,
            &ContextPackQuery {
                topic: "Harbor deployment",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: Some(6000),
                include_decisions: false,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        assert_eq!(alias_in_topic.entities[0]["id"], "ent:proj:harbor");

        let compact_pack = build_context_pack(
            &pool,
            Some(home),
            AccessScope::Owner,
            &policy,
            &UtRuntimeConfig::default(),
            &ContextPackQuery {
                topic: "Harbor berth",
                entity_id: None,
                domain: None,
                lookback_days: 14,
                token_budget: None,
                include_decisions: true,
                capture_queue_pending: 0,
            },
        )
        .unwrap();
        let compact_json = serde_json::to_string(&compact_pack).unwrap();
        assert!(compact_pack.completeness.used_tokens <= 1400);
        assert!(compact_json.contains("\"decision_key\""));
        assert!(!compact_json.contains("content_sha256"));
        assert!(!compact_json.contains("source_ref"));
        let missing_fields: ContextDecision =
            serde_json::from_value(serde_json::json!({"decision_key": "dec:test", "topic": "Test"}))
                .unwrap();
        assert_eq!(missing_fields.decision_text, "");
    }

    #[test]
    fn decision_recall_holdout_queries_have_explicit_hits_and_empty_results() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let policy = sample_policy();
        let cfg = UtRuntimeConfig::default();
        let record = |key: &str, topic: &str, text: &str| {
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
                    domain: Some("work:project:holdout".into()),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        };
        record("dec:holdout:kestrel", "Kestrel ownership", "Kestrel belongs to the platform team");
        record("dec:holdout:vehicle", "车型代号登记", "登记车型代号后再入库");
        record("dec:holdout:berth", "Berth handover", "Berth handover needs a signed gate");
        record("dec:holdout:security", "Security review", "Security review is required");
        record("dec:holdout:network", "Network failover", "Network failover uses a standby link");
        record("dec:holdout:training", "Training schedule", "Training schedule is published weekly");
        record("dec:holdout:delivery", "交付窗口", "交付窗口需要提前确认");
        record("dec:holdout:camera", "Camera calibration", "Camera calibration follows the checklist");
        record("dec:holdout:pricing", "Service pricing", "Service pricing awaits review");
        record("dec:holdout:staffing", "Staffing rotation", "Staffing rotation is monthly");
        record("dec:holdout:release", "Release checklist", "Release checklist has four gates");
        record("dec:holdout:handover", "Operations handover", "Operations handover follows the runbook");

        let queries = [
            ("Kestrel 归谁", vec!["dec:holdout:kestrel"]),
            ("车型代号", vec!["dec:holdout:vehicle"]),
            ("berth handover", vec!["dec:holdout:berth"]),
            ("security review", vec!["dec:holdout:security"]),
            ("network failover", vec!["dec:holdout:network"]),
            ("training schedule", vec!["dec:holdout:training"]),
            ("车型采购预算", Vec::new()),
            ("沟通一下交付时间", Vec::new()),
            ("完全不相关的词", Vec::new()),
            ("未知编号 ZX-999", Vec::new()),
            ("合同采购风险", Vec::new()),
            ("日报进展状态", Vec::new()),
        ];
        let mut failures = Vec::new();
        for (query, expected) in queries {
            let got = recall_decisions(
                home,
                AccessScope::Owner,
                &policy,
                &cfg,
                &RecallQuery {
                    query: Some(query),
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
            let actual: Vec<&str> = got
                .iter()
                .map(|item| item.decision.decision_key.as_str())
                .collect();
            if actual != expected {
                failures.push(format!("{query:?}: expected={expected:?}, actual={actual:?}"));
            }
        }
        assert!(failures.is_empty(), "holdout mismatches: {failures:?}");
    }

    #[test]
    fn anchored_decisions_rank_by_weak_topic_match_before_recency() {
        let rec = |topic: &str| DecisionRecord {
            topic: topic.into(),
            decision_text: topic.into(),
            domain: "work:project:harbor".into(),
            entity_id: Some("ent:proj:harbor".into()),
            ..sample_relevance_record()
        };
        let query = "Harbor 手持终端需要做到什么地步";
        let records = [rec("手持终端只做查询"), rec("泊位排期每周更新"), rec("岸桥巡检双人签字")];
        let mut stats = DecisionRelevanceStats::default();
        for r in &records {
            add_decision_relevance_record(&mut stats, &decision_query_terms(query), r);
        }
        let score = |r: &DecisionRecord| {
            rank_decision_relevance(query, r, Some(&stats)).map_or(0.0, |(s, _)| s)
        };
        assert!(score(&records[0]) > score(&records[1]));
        assert!(score(&records[0]) > score(&records[2]));
    }

    #[test]
    fn colloquial_question_recalls_a_distinctive_topic_term() {
        assert!(query_has_question_marker("预算够不够"));
        assert!(query_has_question_marker("Which decision covers budget"));
        assert!(!query_has_question_marker("哪吒预算"));
        assert!(query_has_question_marker("对外发言要先审吗"));
        assert!(!query_has_question_marker("车型采购预算"));
    }

    #[test]
    fn explicit_filters_replace_the_relevance_gate() {
        let dir = tempfile::TempDir::new().unwrap();
        let (home, policy, cfg) = (dir.path(), sample_policy(), UtRuntimeConfig::default());
        for (key, topic, entity) in [
            ("dec:a", "泊位额度上限", "ent:proj:alpha"),
            ("dec:b", "系统架构", "ent:proj:beta"),
        ] {
            let input = DecisionInput {
                decision_key: Some(key.into()),
                topic: topic.into(),
                decision_text: format!("{topic}已定"),
                visibility: "work".into(),
                domain: Some("work:project:demo".into()),
                entity_id: Some(entity.into()),
                ..Default::default()
            };
            record_decision_direct(home, None, &policy, &cfg, &input, true).unwrap();
        }
        let keys = |query: &str, entity_id: Option<&str>| -> Vec<String> {
            let q = RecallQuery { query: Some(query), entity_id, limit: 10, ..Default::default() };
            recall_decisions(home, AccessScope::Owner, &policy, &cfg, &q)
                .unwrap()
                .into_iter()
                .map(|d| d.decision.decision_key)
                .collect()
        };
        assert_eq!(keys("项目", Some("ent:proj:alpha")), ["dec:a"]);
        assert!(keys("项目", None).is_empty());
        // A topic made only of generic words is still findable by its full phrase.
        assert_eq!(keys("系统架构", None), ["dec:b"]);
        assert_eq!(keys("额度够不够", None), ["dec:a"]);
    }

    #[test]
    fn shared_alias_does_not_anchor_to_an_arbitrary_project() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    r#"INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:alpha','project','work:project:alpha','Alpha Yard','a','["港口"]','2026-12-27'),
                       ('ent:proj:beta','project','work:project:beta','Beta Yard','b','["港口","北港"]','2026-12-27');"#,
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);
        let pool = ReadPool::open(&db_path).unwrap();
        let conn = pool.connection().unwrap();
        let anchor = |q: &str| {
            load_anchor_entity_fast(&conn, AccessScope::Owner, &sample_policy(), q).unwrap()
        };
        assert!(anchor("港口").is_none());
        assert_eq!(anchor("北港").unwrap()["id"], "ent:proj:beta");
    }

    fn sample_relevance_record() -> DecisionRecord {
        DecisionRecord {
            decision_key: String::new(),
            topic: String::new(),
            domain: String::new(),
            entity_id: None,
            visibility: "work".into(),
            trust: "owner_confirmed".into(),
            kind: "decision".into(),
            context_summary: String::new(),
            decision_text: String::new(),
            rationale: String::new(),
            expected_outcome: String::new(),
            confidence: 0.7,
            revisit_at: None,
            status: "open".into(),
            superseded_by: None,
            supersedes_key: None,
            source_agent: String::new(),
            source_artifact: None,
            source_ref: String::new(),
            content_sha256: String::new(),
            version: 1,
            expected_version: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}
