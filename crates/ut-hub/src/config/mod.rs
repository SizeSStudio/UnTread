//! Project config helpers (`projects.config_json` aliases, dirs, and external source bindings).

pub mod project;

/// Feishu internal ids must never appear in files that may sit in public repos.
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
