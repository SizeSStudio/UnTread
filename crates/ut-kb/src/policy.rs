//! Fail-closed access policy shared by storage and query paths.

use crate::model::{AccessScope, Artifact, Sensitivity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeError;

impl std::fmt::Display for ScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid or escalated KB access scope")
    }
}
impl std::error::Error for ScopeError {}

pub fn parse_scope(value: Option<&str>) -> Result<AccessScope, ScopeError> {
    match value.unwrap_or("owner") {
        "owner" => Ok(AccessScope::Owner),
        "non_sensitive" => Ok(AccessScope::NonSensitive),
        "work_only" => Ok(AccessScope::WorkOnly),
        _ => Err(ScopeError),
    }
}

pub fn scope_ceiling(
    caller_origin: &str,
    lane_domain: &str,
    self_scope: &str,
) -> Result<AccessScope, ScopeError> {
    let owner = caller_origin == "owner";
    let job_like = matches!(
        caller_origin,
        "job" | "system" | "timer" | "summary" | "work_specialist" | "group"
    );
    if owner && lane_domain == "owner" && matches!(self_scope, "full" | "owner") {
        Ok(AccessScope::Owner)
    } else if job_like && lane_domain == "work" {
        Ok(AccessScope::WorkOnly)
    } else if owner && lane_domain == "owner" && matches!(self_scope, "item" | "non_sensitive") {
        Ok(AccessScope::NonSensitive)
    } else {
        Err(ScopeError)
    }
}

pub fn can_narrow(ceiling: AccessScope, requested: AccessScope) -> bool {
    matches!(
        (ceiling, requested),
        (AccessScope::Owner, _)
            | (
                AccessScope::NonSensitive,
                AccessScope::NonSensitive | AccessScope::WorkOnly
            )
            | (AccessScope::WorkOnly, AccessScope::WorkOnly)
    )
}

pub fn is_private_domain(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    d == "study:personal" || d == "self" || d.starts_with("personal:") || d.starts_with("study:")
}

/// Returns true if a relation is inherently private (`family_of`) or marked private in `meta_json`
/// (`visibility == "private_self"` or `private == true`). Fail-closed on malformed JSON mentioning
/// `private_self`.
pub fn is_private_relation(rel: &str, meta_json: &str) -> bool {
    if rel.trim().eq_ignore_ascii_case("family_of") {
        return true;
    }
    let trimmed = meta_json.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return false;
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(val) => {
            if val
                .get("visibility")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("private_self"))
            {
                return true;
            }
            if val
                .get("private")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                return true;
            }
            false
        }
        Err(_) => trimmed.to_ascii_lowercase().contains("private_self"),
    }
}

pub fn allows(scope: AccessScope, domain: &str, sensitivity: Sensitivity) -> bool {
    match scope {
        AccessScope::Owner => true,
        AccessScope::NonSensitive => {
            sensitivity != Sensitivity::PrivateSelf && !is_private_domain(domain)
        }
        AccessScope::WorkOnly => {
            domain.starts_with("work:")
                && !is_private_domain(domain)
                && sensitivity != Sensitivity::PrivateSelf
        }
    }
}

pub fn allows_relation(
    scope: AccessScope,
    rel: &str,
    meta_json: &str,
    src_domain: &str,
    dst_domain: &str,
) -> bool {
    match scope {
        AccessScope::Owner => true,
        AccessScope::NonSensitive => {
            !is_private_relation(rel, meta_json)
                && !is_private_domain(src_domain)
                && !is_private_domain(dst_domain)
        }
        AccessScope::WorkOnly => {
            !is_private_relation(rel, meta_json)
                && src_domain.starts_with("work:")
                && dst_domain.starts_with("work:")
                && !is_private_domain(src_domain)
                && !is_private_domain(dst_domain)
        }
    }
}

pub fn allows_artifact(scope: AccessScope, artifact: &Artifact) -> bool {
    allows(scope, &artifact.domain, artifact.sensitivity)
}

pub fn is_evidence_kind(kind: &str) -> bool {
    !matches!(
        kind,
        "feishu_mail" | "feishu_chat" | "feishu_dm" | "wechat_dm"
    )
}

pub fn allows_evidence(
    scope: AccessScope,
    domain: &str,
    sensitivity: Sensitivity,
    kind: &str,
) -> bool {
    allows(scope, domain, sensitivity)
        && sensitivity != Sensitivity::PrivateSelf
        && is_evidence_kind(kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_is_fail_closed() {
        assert!(parse_scope(Some("wat")).is_err());
        assert!(!can_narrow(AccessScope::WorkOnly, AccessScope::Owner));
        assert!(!allows(
            AccessScope::WorkOnly,
            "study:personal",
            Sensitivity::PrivateSelf
        ));
        assert!(!allows(
            AccessScope::WorkOnly,
            "personal:wechat",
            Sensitivity::Standard
        ));
        assert!(!allows(
            AccessScope::NonSensitive,
            "personal:life",
            Sensitivity::Standard
        ));
        assert!(!allows_evidence(
            AccessScope::Owner,
            "work:x",
            Sensitivity::PublicWork,
            "feishu_dm"
        ));
        assert!(!allows_relation(
            AccessScope::WorkOnly,
            "family_of",
            "{}",
            "work:main",
            "work:main"
        ));
        assert!(!allows_relation(
            AccessScope::WorkOnly,
            "advises",
            r#"{"curated":true,"visibility":"private_self"}"#,
            "work:main",
            "work:main"
        ));
        assert!(!allows_relation(
            AccessScope::WorkOnly,
            "collaborates_with",
            "{}",
            "work:main",
            "personal:life"
        ));
        assert!(allows_relation(
            AccessScope::Owner,
            "family_of",
            r#"{"visibility":"private_self"}"#,
            "work:main",
            "personal:life"
        ));
        assert!(allows_relation(
            AccessScope::WorkOnly,
            "collaborates_with",
            r#"{"curated":true,"visibility":"standard"}"#,
            "work:main",
            "work:project:demo"
        ));
    }
}
