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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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

impl Default for ContextPackConfig {
    fn default() -> Self {
        Self {
            default_token_budget: default_token_budget(),
            half_life_days: default_half_life_days(),
            section_weights: SectionWeights::default(),
            max_decisions: default_max_decisions(),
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
    }
}
