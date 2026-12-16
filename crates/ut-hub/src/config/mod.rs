//! Instance config the hub parses: `roles.yaml` (12 §2.1) and `ut-project.yaml` (12 §5.1).
//!
//! Both files deserialize into the `ut-protocol` types that `docs/tech/v030/*.schema.json` are generated
//! from (`deny_unknown_fields`, untagged/tagged enums), so a successful parse *is* the JSON-Schema check;
//! a separate JSON-Schema validator would only re-check the same rules from a second copy. What the schema
//! cannot express (cross-field and cross-reference rules) is checked here and reported all at once.

pub mod bindings;
pub mod hooks;
pub mod project;
pub mod roles;

/// Why a config file was rejected. `Invalid` lists every problem, not just the first, so one edit fixes all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// YAML syntax or schema mismatch (unknown field, wrong type, missing required field …).
    #[error("parse: {0}")]
    Parse(String),
    #[error("invalid: {}", .0.join("; "))]
    Invalid(Vec<String>),
}

impl ConfigError {
    /// Human-readable problems as a list (for `roles_snapshots.errors_json`, `projects.config_error`).
    pub fn issues(&self) -> Vec<String> {
        match self {
            Self::Parse(e) => vec![e.clone()],
            Self::Invalid(v) => v.clone(),
        }
    }
}

/// Feishu internal ids must never appear in files that may sit in public repos (README「ut-project.yaml 要点」).
pub(crate) fn looks_like_internal_id(s: &str) -> bool {
    let s = s.trim();
    ["oc_", "ou_", "om_", "on_"]
        .iter()
        .any(|p| s.starts_with(p) && s.len() > 8)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}
