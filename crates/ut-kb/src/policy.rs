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

pub fn allows(scope: AccessScope, domain: &str, sensitivity: Sensitivity) -> bool {
    match scope {
        AccessScope::Owner => true,
        AccessScope::NonSensitive => {
            sensitivity != Sensitivity::PrivateSelf && domain != "study:personal"
        }
        AccessScope::WorkOnly => {
            domain.starts_with("work:") && sensitivity != Sensitivity::PrivateSelf
        }
    }
}

pub fn allows_artifact(scope: AccessScope, artifact: &Artifact) -> bool {
    allows(scope, &artifact.domain, artifact.sensitivity)
}

pub fn is_evidence_kind(kind: &str) -> bool {
    !matches!(kind, "feishu_mail" | "feishu_chat" | "feishu_dm" | "wechat_dm")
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
        assert!(!allows_evidence(
            AccessScope::Owner,
            "work:x",
            Sensitivity::PublicWork,
            "feishu_dm"
        ));
    }
}
