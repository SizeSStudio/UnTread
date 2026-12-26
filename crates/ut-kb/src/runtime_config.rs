//! Configurable runtime settings (`$UT_HOME/ut-runtime-config.json`), strictly separated from
//! the `0600` fail-closed privacy `scope-policy.json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

const MAX_CONFIG_BYTES: u64 = 128 * 1024;

#[derive(Debug, Error)]
pub enum RuntimeConfigError {
    #[error("reading runtime config {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid runtime config JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("invalid runtime config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionTrust {
    OwnerConfirmed,
    AgentProposed,
}

impl DecisionTrust {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerConfirmed => "owner_confirmed",
            Self::AgentProposed => "agent_proposed",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, RuntimeConfigError> {
        match raw.trim() {
            "owner_confirmed" => Ok(Self::OwnerConfirmed),
            "agent_proposed" => Ok(Self::AgentProposed),
            other => Err(RuntimeConfigError::Invalid(format!(
                "invalid default_trust {other:?} (expected owner_confirmed or agent_proposed)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationMode {
    OwnerCard,
    AutoLlm,
    Hybrid,
}

impl CalibrationMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerCard => "owner_card",
            Self::AutoLlm => "auto_llm",
            Self::Hybrid => "hybrid",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, RuntimeConfigError> {
        match raw.trim() {
            "owner_card" => Ok(Self::OwnerCard),
            "auto_llm" => Ok(Self::AutoLlm),
            "hybrid" => Ok(Self::Hybrid),
            other => Err(RuntimeConfigError::Invalid(format!(
                "invalid calibration.mode {other:?} (expected owner_card, auto_llm, or hybrid)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConflictDetectionConfig {
    #[serde(default = "default_conflict_enabled")]
    pub enabled: bool,
    #[serde(default = "default_conflict_match_by_entity")]
    pub match_by_entity: bool,
    #[serde(default = "default_conflict_match_by_topic")]
    pub match_by_topic: bool,
    #[serde(default = "default_conflict_min_topic_overlap_chars")]
    pub min_topic_overlap_chars: usize,
    #[serde(default = "default_conflict_min_topic_jaccard")]
    pub min_topic_jaccard: f64,
    #[serde(default = "default_conflict_max_per_decision")]
    pub max_conflicts_per_decision: usize,
    #[serde(default = "default_conflict_max_age_days")]
    pub max_age_days: u32,
}

fn default_conflict_enabled() -> bool {
    true
}
fn default_conflict_match_by_entity() -> bool {
    true
}
fn default_conflict_match_by_topic() -> bool {
    true
}
fn default_conflict_min_topic_overlap_chars() -> usize {
    4
}
fn default_conflict_min_topic_jaccard() -> f64 {
    0.25
}
fn default_conflict_max_per_decision() -> usize {
    5
}
fn default_conflict_max_age_days() -> u32 {
    90
}

impl Default for ConflictDetectionConfig {
    fn default() -> Self {
        Self {
            enabled: default_conflict_enabled(),
            match_by_entity: default_conflict_match_by_entity(),
            match_by_topic: default_conflict_match_by_topic(),
            min_topic_overlap_chars: default_conflict_min_topic_overlap_chars(),
            min_topic_jaccard: default_conflict_min_topic_jaccard(),
            max_conflicts_per_decision: default_conflict_max_per_decision(),
            max_age_days: default_conflict_max_age_days(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DecisionsConfig {
    #[serde(default = "default_ledger_path")]
    pub ledger_path: String,
    #[serde(default = "default_db_path")]
    pub db_path: String,
    #[serde(default = "default_inbox_path")]
    pub inbox_path: String,
    #[serde(default = "default_trust")]
    pub default_trust: DecisionTrust,
    #[serde(default = "default_rate_limit_per_hour")]
    pub rate_limit_per_hour: u32,
    #[serde(default)]
    pub conflict_detection: ConflictDetectionConfig,
}

fn default_ledger_path() -> String {
    "decisions/ledger.jsonl".to_owned()
}
fn default_db_path() -> String {
    "ut-decisions.sqlite".to_owned()
}
fn default_inbox_path() -> String {
    "decisions/inbox.ndjson".to_owned()
}
fn default_trust() -> DecisionTrust {
    DecisionTrust::AgentProposed
}
fn default_rate_limit_per_hour() -> u32 {
    30
}

impl Default for DecisionsConfig {
    fn default() -> Self {
        Self {
            ledger_path: default_ledger_path(),
            db_path: default_db_path(),
            inbox_path: default_inbox_path(),
            default_trust: default_trust(),
            rate_limit_per_hour: default_rate_limit_per_hour(),
            conflict_detection: ConflictDetectionConfig::default(),
        }
    }
}

impl DecisionsConfig {
    pub fn resolve_ledger_path(&self, home: &Path) -> PathBuf {
        resolve_path(home, &self.ledger_path)
    }
    pub fn resolve_db_path(&self, home: &Path) -> PathBuf {
        resolve_path(home, &self.db_path)
    }
    pub fn resolve_inbox_path(&self, home: &Path) -> PathBuf {
        resolve_path(home, &self.inbox_path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CalibrationConfig {
    #[serde(default = "default_calibration_mode")]
    pub mode: CalibrationMode,
    #[serde(default = "default_auto_confidence_threshold")]
    pub auto_confidence_threshold: f64,
    #[serde(default = "default_revisit_days")]
    pub default_revisit_days: u32,
}

fn default_calibration_mode() -> CalibrationMode {
    CalibrationMode::OwnerCard
}
fn default_auto_confidence_threshold() -> f64 {
    0.85
}
fn default_revisit_days() -> u32 {
    7
}

impl Default for CalibrationConfig {
    fn default() -> Self {
        Self {
            mode: default_calibration_mode(),
            auto_confidence_threshold: default_auto_confidence_threshold(),
            default_revisit_days: default_revisit_days(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SectionWeights {
    #[serde(default = "default_w_decisions")]
    pub decisions: f64,
    #[serde(default = "default_w_entities")]
    pub entities: f64,
    #[serde(default = "default_w_briefs")]
    pub briefs: f64,
    #[serde(default = "default_w_chunks")]
    pub chunks: f64,
}

fn default_w_decisions() -> f64 {
    0.25
}
fn default_w_entities() -> f64 {
    0.15
}
fn default_w_briefs() -> f64 {
    0.20
}
fn default_w_chunks() -> f64 {
    0.40
}

impl Default for SectionWeights {
    fn default() -> Self {
        Self {
            decisions: default_w_decisions(),
            entities: default_w_entities(),
            briefs: default_w_briefs(),
            chunks: default_w_chunks(),
        }
    }
}

impl SectionWeights {
    pub fn normalized(&self) -> (f64, f64, f64, f64) {
        let sum = self.decisions + self.entities + self.briefs + self.chunks;
        if sum <= 0.0 || !sum.is_finite() {
            return (0.25, 0.15, 0.20, 0.40);
        }
        (
            self.decisions / sum,
            self.entities / sum,
            self.briefs / sum,
            self.chunks / sum,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContextPackConfig {
    #[serde(default = "default_token_budget")]
    pub default_token_budget: i64,
    #[serde(default = "default_half_life_days")]
    pub half_life_days: f64,
    #[serde(default)]
    pub section_weights: SectionWeights,
    #[serde(default = "default_max_decisions")]
    pub max_decisions: u32,
    #[serde(default = "default_min_raw_relevance")]
    pub min_raw_relevance: f64,
    #[serde(default = "default_noise_filter_enabled")]
    pub noise_filter_enabled: bool,
    #[serde(default = "default_min_fact_body_chars")]
    pub min_fact_body_chars: usize,
    #[serde(default)]
    pub extra_noise_patterns: Vec<String>,
    #[serde(default = "default_stale_after_hours")]
    pub stale_after_hours: u64,
}

fn default_token_budget() -> i64 {
    1400
}
fn default_half_life_days() -> f64 {
    14.0
}
fn default_max_decisions() -> u32 {
    8
}
fn default_min_raw_relevance() -> f64 {
    0.15
}
fn default_noise_filter_enabled() -> bool {
    true
}
fn default_min_fact_body_chars() -> usize {
    12
}
fn default_stale_after_hours() -> u64 {
    24
}

impl Default for ContextPackConfig {
    fn default() -> Self {
        Self {
            default_token_budget: default_token_budget(),
            half_life_days: default_half_life_days(),
            section_weights: SectionWeights::default(),
            max_decisions: default_max_decisions(),
            min_raw_relevance: default_min_raw_relevance(),
            noise_filter_enabled: default_noise_filter_enabled(),
            min_fact_body_chars: default_min_fact_body_chars(),
            extra_noise_patterns: Vec::new(),
            stale_after_hours: default_stale_after_hours(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UtRuntimeConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub decisions: DecisionsConfig,
    #[serde(default)]
    pub calibration: CalibrationConfig,
    #[serde(default)]
    pub context_pack: ContextPackConfig,
}

fn default_version() -> u32 {
    1
}

impl Default for UtRuntimeConfig {
    fn default() -> Self {
        Self {
            version: default_version(),
            decisions: DecisionsConfig::default(),
            calibration: CalibrationConfig::default(),
            context_pack: ContextPackConfig::default(),
        }
    }
}

impl UtRuntimeConfig {
    /// Loads `$UT_HOME/ut-runtime-config.json` (or explicit override path) if present, then
    /// applies environment variable overrides and validates all bounds.
    pub fn load_optional(path: Option<&Path>) -> Result<Self, RuntimeConfigError> {
        let mut cfg = if let Some(p) = path {
            if p.exists() {
                let meta = std::fs::metadata(p).map_err(|e| RuntimeConfigError::Io {
                    path: p.to_path_buf(),
                    source: e,
                })?;
                if meta.len() > MAX_CONFIG_BYTES {
                    return Err(RuntimeConfigError::Invalid(format!(
                        "runtime config {} exceeds {} bytes",
                        p.display(),
                        MAX_CONFIG_BYTES
                    )));
                }
                let raw = std::fs::read(p).map_err(|e| RuntimeConfigError::Io {
                    path: p.to_path_buf(),
                    source: e,
                })?;
                serde_json::from_slice::<Self>(&raw).map_err(|e| RuntimeConfigError::Json {
                    path: p.to_path_buf(),
                    source: e,
                })?
            } else {
                Self::default()
            }
        } else {
            Self::default()
        };
        cfg.apply_env_overrides()?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn apply_env_overrides(&mut self) -> Result<(), RuntimeConfigError> {
        if let Ok(v) = std::env::var("UT_DECISION_LEDGER_PATH")
            && !v.trim().is_empty()
        {
            self.decisions.ledger_path = v.trim().to_owned();
        }
        if let Ok(v) = std::env::var("UT_DECISION_DB_PATH")
            && !v.trim().is_empty()
        {
            self.decisions.db_path = v.trim().to_owned();
        }
        if let Ok(v) = std::env::var("UT_DECISION_INBOX_PATH")
            && !v.trim().is_empty()
        {
            self.decisions.inbox_path = v.trim().to_owned();
        }
        if let Ok(v) = std::env::var("UT_DECISION_DEFAULT_TRUST")
            && !v.trim().is_empty()
        {
            self.decisions.default_trust = DecisionTrust::parse(&v)?;
        }
        if let Ok(v) = std::env::var("UT_DECISION_RATE_LIMIT_PER_HOUR")
            && !v.trim().is_empty()
        {
            self.decisions.rate_limit_per_hour = v.trim().parse::<u32>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_DECISION_RATE_LIMIT_PER_HOUR must be integer, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_CALIBRATION_MODE")
            && !v.trim().is_empty()
        {
            self.calibration.mode = CalibrationMode::parse(&v)?;
        }
        if let Ok(v) = std::env::var("UT_CALIBRATION_AUTO_CONFIDENCE_THRESHOLD")
            && !v.trim().is_empty()
        {
            self.calibration.auto_confidence_threshold = v.trim().parse::<f64>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CALIBRATION_AUTO_CONFIDENCE_THRESHOLD must be float, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_CALIBRATION_DEFAULT_REVISIT_DAYS")
            && !v.trim().is_empty()
        {
            self.calibration.default_revisit_days = v.trim().parse::<u32>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CALIBRATION_DEFAULT_REVISIT_DAYS must be integer, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_CONTEXT_PACK_DEFAULT_TOKEN_BUDGET")
            && !v.trim().is_empty()
        {
            self.context_pack.default_token_budget = v.trim().parse::<i64>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CONTEXT_PACK_DEFAULT_TOKEN_BUDGET must be integer, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_CONTEXT_PACK_HALF_LIFE_DAYS")
            && !v.trim().is_empty()
        {
            self.context_pack.half_life_days = v.trim().parse::<f64>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CONTEXT_PACK_HALF_LIFE_DAYS must be float, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_CONTEXT_PACK_MAX_DECISIONS")
            && !v.trim().is_empty()
        {
            self.context_pack.max_decisions = v.trim().parse::<u32>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CONTEXT_PACK_MAX_DECISIONS must be integer, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_DECISION_CONFLICT_DETECTION_ENABLED")
            && !v.trim().is_empty()
        {
            self.decisions.conflict_detection.enabled = parse_bool_env(
                "UT_DECISION_CONFLICT_DETECTION_ENABLED",
                &v,
            )?;
        }
        if let Ok(v) = std::env::var("UT_DECISION_CONFLICT_MIN_TOPIC_OVERLAP_CHARS")
            && !v.trim().is_empty()
        {
            self.decisions.conflict_detection.min_topic_overlap_chars =
                v.trim().parse::<usize>().map_err(|_| {
                    RuntimeConfigError::Invalid(format!(
                        "UT_DECISION_CONFLICT_MIN_TOPIC_OVERLAP_CHARS must be integer, got {v:?}"
                    ))
                })?;
        }
        if let Ok(v) = std::env::var("UT_DECISION_CONFLICT_MIN_TOPIC_JACCARD")
            && !v.trim().is_empty()
        {
            self.decisions.conflict_detection.min_topic_jaccard =
                v.trim().parse::<f64>().map_err(|_| {
                    RuntimeConfigError::Invalid(format!(
                        "UT_DECISION_CONFLICT_MIN_TOPIC_JACCARD must be float, got {v:?}"
                    ))
                })?;
        }
        if let Ok(v) = std::env::var("UT_DECISION_CONFLICT_MAX_PER_DECISION")
            && !v.trim().is_empty()
        {
            self.decisions.conflict_detection.max_conflicts_per_decision =
                v.trim().parse::<usize>().map_err(|_| {
                    RuntimeConfigError::Invalid(format!(
                        "UT_DECISION_CONFLICT_MAX_PER_DECISION must be integer, got {v:?}"
                    ))
                })?;
        }
        if let Ok(v) = std::env::var("UT_DECISION_CONFLICT_MAX_AGE_DAYS")
            && !v.trim().is_empty()
        {
            self.decisions.conflict_detection.max_age_days =
                v.trim().parse::<u32>().map_err(|_| {
                    RuntimeConfigError::Invalid(format!(
                        "UT_DECISION_CONFLICT_MAX_AGE_DAYS must be integer, got {v:?}"
                    ))
                })?;
        }
        if let Ok(v) = std::env::var("UT_CONTEXT_PACK_MIN_RAW_RELEVANCE")
            && !v.trim().is_empty()
        {
            self.context_pack.min_raw_relevance = v.trim().parse::<f64>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CONTEXT_PACK_MIN_RAW_RELEVANCE must be float, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_CONTEXT_PACK_NOISE_FILTER_ENABLED")
            && !v.trim().is_empty()
        {
            self.context_pack.noise_filter_enabled =
                parse_bool_env("UT_CONTEXT_PACK_NOISE_FILTER_ENABLED", &v)?;
        }
        if let Ok(v) = std::env::var("UT_CONTEXT_PACK_MIN_FACT_BODY_CHARS")
            && !v.trim().is_empty()
        {
            self.context_pack.min_fact_body_chars = v.trim().parse::<usize>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CONTEXT_PACK_MIN_FACT_BODY_CHARS must be integer, got {v:?}"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("UT_CONTEXT_PACK_STALE_AFTER_HOURS")
            && !v.trim().is_empty()
        {
            self.context_pack.stale_after_hours = v.trim().parse::<u64>().map_err(|_| {
                RuntimeConfigError::Invalid(format!(
                    "UT_CONTEXT_PACK_STALE_AFTER_HOURS must be integer, got {v:?}"
                ))
            })?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), RuntimeConfigError> {
        if self.version != 1 {
            return Err(RuntimeConfigError::Invalid(format!(
                "unsupported runtime config version {} (expected 1)",
                self.version
            )));
        }
        if self.decisions.ledger_path.trim().is_empty()
            || self.decisions.db_path.trim().is_empty()
            || self.decisions.inbox_path.trim().is_empty()
        {
            return Err(RuntimeConfigError::Invalid(
                "decisions paths must be non-empty".into(),
            ));
        }
        if !(1..=500).contains(&self.decisions.rate_limit_per_hour) {
            return Err(RuntimeConfigError::Invalid(format!(
                "decisions.rate_limit_per_hour={} out of range [1, 500]",
                self.decisions.rate_limit_per_hour
            )));
        }
        let cd = &self.decisions.conflict_detection;
        if !(1..=120).contains(&cd.min_topic_overlap_chars) {
            return Err(RuntimeConfigError::Invalid(format!(
                "decisions.conflict_detection.min_topic_overlap_chars={} out of range [1, 120]",
                cd.min_topic_overlap_chars
            )));
        }
        if !cd.min_topic_jaccard.is_finite() || cd.min_topic_jaccard <= 0.0 || cd.min_topic_jaccard > 1.0 {
            return Err(RuntimeConfigError::Invalid(format!(
                "decisions.conflict_detection.min_topic_jaccard={} out of range (0.0, 1.0]",
                cd.min_topic_jaccard
            )));
        }
        if !(1..=50).contains(&cd.max_conflicts_per_decision) {
            return Err(RuntimeConfigError::Invalid(format!(
                "decisions.conflict_detection.max_conflicts_per_decision={} out of range [1, 50]",
                cd.max_conflicts_per_decision
            )));
        }
        if !(1..=3650).contains(&cd.max_age_days) {
            return Err(RuntimeConfigError::Invalid(format!(
                "decisions.conflict_detection.max_age_days={} out of range [1, 3650]",
                cd.max_age_days
            )));
        }
        let thr = self.calibration.auto_confidence_threshold;
        if !thr.is_finite() || !(0.5..=1.0).contains(&thr) {
            return Err(RuntimeConfigError::Invalid(format!(
                "calibration.auto_confidence_threshold={thr} out of range [0.5, 1.0]"
            )));
        }
        if !(1..=365).contains(&self.calibration.default_revisit_days) {
            return Err(RuntimeConfigError::Invalid(format!(
                "calibration.default_revisit_days={} out of range [1, 365]",
                self.calibration.default_revisit_days
            )));
        }
        if !(400..=6000).contains(&self.context_pack.default_token_budget) {
            return Err(RuntimeConfigError::Invalid(format!(
                "context_pack.default_token_budget={} out of range [400, 6000]",
                self.context_pack.default_token_budget
            )));
        }
        let hl = self.context_pack.half_life_days;
        if !hl.is_finite() || !(1.0..=365.0).contains(&hl) {
            return Err(RuntimeConfigError::Invalid(format!(
                "context_pack.half_life_days={hl} out of range [1.0, 365.0]"
            )));
        }
        if !(1..=30).contains(&self.context_pack.max_decisions) {
            return Err(RuntimeConfigError::Invalid(format!(
                "context_pack.max_decisions={} out of range [1, 30]",
                self.context_pack.max_decisions
            )));
        }
        let mrr = self.context_pack.min_raw_relevance;
        if !mrr.is_finite() || !(0.0..=1.0).contains(&mrr) {
            return Err(RuntimeConfigError::Invalid(format!(
                "context_pack.min_raw_relevance={mrr} out of range [0.0, 1.0]"
            )));
        }
        if self.context_pack.min_fact_body_chars > 500 {
            return Err(RuntimeConfigError::Invalid(format!(
                "context_pack.min_fact_body_chars={} exceeds 500",
                self.context_pack.min_fact_body_chars
            )));
        }
        if !(1..=8760).contains(&self.context_pack.stale_after_hours) {
            return Err(RuntimeConfigError::Invalid(format!(
                "context_pack.stale_after_hours={} out of range [1, 8760]",
                self.context_pack.stale_after_hours
            )));
        }
        let w = &self.context_pack.section_weights;
        for (name, val) in [
            ("decisions", w.decisions),
            ("entities", w.entities),
            ("briefs", w.briefs),
            ("chunks", w.chunks),
        ] {
            if !val.is_finite() || val < 0.0 {
                return Err(RuntimeConfigError::Invalid(format!(
                    "context_pack.section_weights.{name}={val} must be finite and >= 0"
                )));
            }
        }
        if (w.decisions + w.entities + w.briefs + w.chunks) <= 0.0 {
            return Err(RuntimeConfigError::Invalid(
                "context_pack.section_weights sum must be > 0".into(),
            ));
        }
        Ok(())
    }
}

fn parse_bool_env(name: &str, raw: &str) -> Result<bool, RuntimeConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(RuntimeConfigError::Invalid(format!(
            "{name} must be boolean, got {other:?}"
        ))),
    }
}

fn resolve_path(home: &Path, configured: &str) -> PathBuf {
    let p = PathBuf::from(configured.trim());
    if p.is_absolute() {
        p
    } else {
        home.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_json_overrides_work() {
        let def = UtRuntimeConfig::default();
        assert!(def.validate().is_ok());
        assert_eq!(def.decisions.rate_limit_per_hour, 30);
        assert_eq!(def.decisions.default_trust, DecisionTrust::AgentProposed);
        assert_eq!(def.calibration.mode, CalibrationMode::OwnerCard);
        assert_eq!(def.context_pack.default_token_budget, 1400);
        assert_eq!(def.context_pack.max_decisions, 8);

        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("ut-runtime-config.json");
        std::fs::write(
            &cfg_path,
            r#"{
              "version": 1,
              "decisions": { "rate_limit_per_hour": 12, "default_trust": "owner_confirmed" },
              "calibration": { "mode": "hybrid", "auto_confidence_threshold": 0.9, "default_revisit_days": 10 },
              "context_pack": { "default_token_budget": 2000, "half_life_days": 21.0, "max_decisions": 5 }
            }"#,
        )
        .unwrap();
        let loaded = UtRuntimeConfig::load_optional(Some(&cfg_path)).unwrap();
        assert_eq!(loaded.decisions.rate_limit_per_hour, 12);
        assert_eq!(loaded.decisions.default_trust, DecisionTrust::OwnerConfirmed);
        assert_eq!(loaded.calibration.mode, CalibrationMode::Hybrid);
        assert_eq!(loaded.calibration.default_revisit_days, 10);
        assert_eq!(loaded.context_pack.default_token_budget, 2000);
        assert_eq!(loaded.context_pack.max_decisions, 5);
    }

    #[test]
    fn rejects_unknown_fields_and_out_of_bounds_values() {
        let dir = tempfile::TempDir::new().unwrap();
        let bad_field = dir.path().join("bad-field.json");
        std::fs::write(&bad_field, r#"{"version":1,"unknown_key":123}"#).unwrap();
        assert!(matches!(
            UtRuntimeConfig::load_optional(Some(&bad_field)),
            Err(RuntimeConfigError::Json { .. })
        ));

        let bad_val = dir.path().join("bad-val.json");
        std::fs::write(
            &bad_val,
            r#"{"version":1,"context_pack":{"default_token_budget":50}}"#,
        )
        .unwrap();
        assert!(matches!(
            UtRuntimeConfig::load_optional(Some(&bad_val)),
            Err(RuntimeConfigError::Invalid(_))
        ));

        let bad_mrr = dir.path().join("bad-mrr.json");
        std::fs::write(
            &bad_mrr,
            r#"{"version":1,"context_pack":{"min_raw_relevance":1.5}}"#,
        )
        .unwrap();
        assert!(matches!(
            UtRuntimeConfig::load_optional(Some(&bad_mrr)),
            Err(RuntimeConfigError::Invalid(_))
        ));

        let bad_stale = dir.path().join("bad-stale.json");
        std::fs::write(
            &bad_stale,
            r#"{"version":1,"context_pack":{"stale_after_hours":0}}"#,
        )
        .unwrap();
        assert!(matches!(
            UtRuntimeConfig::load_optional(Some(&bad_stale)),
            Err(RuntimeConfigError::Invalid(_))
        ));
    }

    #[test]
    fn legacy_v1_runtime_config_without_new_fields_loads_backwards_compatibly() {
        let dir = tempfile::TempDir::new().unwrap();
        let legacy_path = dir.path().join("ut-runtime-config.json");
        // Exact v1 layout from Step 1 deployment (no conflict_detection / signal / stale fields)
        std::fs::write(
            &legacy_path,
            r#"{
              "version": 1,
              "decisions": {
                "ledger_path": "decisions/ledger.jsonl",
                "db_path": "ut-decisions.sqlite",
                "inbox_path": "decisions/inbox.ndjson",
                "default_trust": "agent_proposed",
                "rate_limit_per_hour": 30
              },
              "calibration": {
                "mode": "owner_card",
                "auto_confidence_threshold": 0.85,
                "default_revisit_days": 7
              },
              "context_pack": {
                "default_token_budget": 1400,
                "half_life_days": 14.0,
                "section_weights": {
                  "decisions": 0.25,
                  "entities": 0.15,
                  "briefs": 0.2,
                  "chunks": 0.4
                },
                "max_decisions": 8
              }
            }"#,
        )
        .unwrap();
        let cfg = UtRuntimeConfig::load_optional(Some(&legacy_path)).unwrap();
        assert!(cfg.decisions.conflict_detection.enabled);
        assert!(cfg.decisions.conflict_detection.match_by_entity);
        assert!(cfg.decisions.conflict_detection.match_by_topic);
        assert_eq!(cfg.decisions.conflict_detection.min_topic_overlap_chars, 4);
        assert!((cfg.decisions.conflict_detection.min_topic_jaccard - 0.25).abs() < 1e-9);
        assert_eq!(cfg.decisions.conflict_detection.max_conflicts_per_decision, 5);
        assert_eq!(cfg.decisions.conflict_detection.max_age_days, 90);
        assert!((cfg.context_pack.min_raw_relevance - 0.15).abs() < 1e-9);
        assert!(cfg.context_pack.noise_filter_enabled);
        assert_eq!(cfg.context_pack.min_fact_body_chars, 12);
        assert!(cfg.context_pack.extra_noise_patterns.is_empty());
        assert_eq!(cfg.context_pack.stale_after_hours, 24);
    }
}
