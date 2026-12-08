//! Error classes the session supervisor acts on (12 §4.1).
//!
//! Structured fields first (claude-agent-acp's `data.errorKind`, the ACP auth code), wording second. The
//! wording comes from what the agents themselves match on, not from guesses:
//! - agy 1.5.25 ships `QUOTA_RE = /RESOURCE_EXHAUSTED|quota|\b429\b|exhausted your capacity|rate.?limit/i` and
//!   treats `503` / `MODEL_CAPACITY_EXHAUSTED` as retryable model capacity (its own changelog strings);
//! - claude-agent-acp 0.115.1 `providerFailureCategory` (errorKind → quota / auth / rate / overload);
//! - the frozen TS `node/src/adapters/quota.ts` and `hub/src/retry.ts`;
//! - `docs/tech/log.md` 11-28: Google answered 403 with a ToS notice when it stopped an account.

use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use ut_protocol::api::types::ErrorClass as ProtoErrorClass;

/// What went wrong, in the terms §4.1 acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorClass {
    /// Network gone, process died, transport closed: back off and continue in the same session.
    Network,
    /// Upstream 5xx that is not a capacity signal: back off and continue.
    Server,
    /// The model has no capacity right now (503, overloaded, short rate limit): back off; >10 min → fallback seat.
    NoCapacity,
    /// Subscription quota used up: wait for the reset (when the text says) or hand the seat to `fallback`.
    Quota { resets: Option<String> },
    /// Login expired or missing: card to the owner naming the agent.
    AuthExpired,
    /// Account blocked (403 + ToS / suspended): card, never retried.
    Banned,
    /// Not something waiting fixes (bad request, our own bug).
    Other,
}

impl ErrorClass {
    /// §4.1: the first three are retried in place by the supervisor.
    pub fn retry_in_place(&self) -> bool {
        matches!(self, Self::Network | Self::Server | Self::NoCapacity)
    }

    /// §4.2: classes that can move the seat to `fallback`.
    pub fn may_fall_back(&self) -> bool {
        matches!(
            self,
            Self::NoCapacity | Self::Quota { .. } | Self::AuthExpired | Self::Banned
        )
    }

    /// Map to the wire `/node/v1` error class.
    pub fn to_protocol(&self) -> ProtoErrorClass {
        match self {
            Self::Network => ProtoErrorClass::Network,
            Self::Server => ProtoErrorClass::Upstream5xx,
            Self::NoCapacity => ProtoErrorClass::NoCapacity,
            Self::Quota { .. } => ProtoErrorClass::Quota,
            Self::AuthExpired => ProtoErrorClass::AuthExpired,
            Self::Banned => ProtoErrorClass::Banned,
            Self::Other => ProtoErrorClass::Other,
        }
    }

    /// Short, stable tag for fingerprinting and logs.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Server => "upstream_5xx",
            Self::NoCapacity => "no_capacity",
            Self::Quota { .. } => "quota",
            Self::AuthExpired => "auth_expired",
            Self::Banned => "banned",
            Self::Other => "other",
        }
    }

    /// Stable circuit-breaker fingerprint (12 §4.1): groups identical error shapes while ignoring
    /// ephemeral numbers like request IDs or timestamps and any appended stderr tail.
    pub fn fingerprint(&self, code: Option<i64>, message: &str) -> String {
        let base_message = message
            .split_once(" | stderr: ")
            .map(|(head, _)| head)
            .unwrap_or(message);
        let mut h = Sha256::new();
        h.update(self.tag().as_bytes());
        h.update(b":");
        if let Some(c) = code {
            h.update(c.to_string().as_bytes());
        }
        h.update(b":");
        let mut norm = String::with_capacity(160);
        let mut prev_digit = false;
        for c in base_message.chars().take(160) {
            if c.is_ascii_digit() {
                if !prev_digit {
                    norm.push('#');
                    prev_digit = true;
                }
            } else {
                prev_digit = false;
                norm.push(c.to_ascii_lowercase());
            }
        }
        h.update(norm.as_bytes());
        let digest = h.finalize();
        let hex: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        format!("{}:{hex}", self.tag())
    }
}

/// Parse a relative delay out of a quota reset hint (e.g. `reset after 2h3m`, `try again in ~12 min`,
/// `reset after 45s`). Returns `None` for wall-clock hints without a timezone reference.
pub fn parse_reset_delay(hint: &str) -> Option<Duration> {
    let lower = hint.to_ascii_lowercase();
    let tail = lower
        .split_once("reset after ")
        .map(|(_, r)| r)
        .or_else(|| lower.split_once("try again in ").map(|(_, r)| r))
        .unwrap_or(&lower);
    let mut total_secs: u64 = 0;
    let mut matched = false;
    let mut chars = tail.chars().peekable();
    while let Some(&c) = chars.peek() {
        if !c.is_ascii_digit() {
            chars.next();
            continue;
        }
        let mut num: u64 = 0;
        while let Some(&d) = chars.peek() {
            if let Some(v) = d.to_digit(10) {
                num = num.saturating_mul(10).saturating_add(u64::from(v));
                chars.next();
            } else {
                break;
            }
        }
        while matches!(chars.peek(), Some(' ' | '~')) {
            chars.next();
        }
        let mut unit = String::new();
        while let Some(&u) = chars.peek() {
            if u.is_ascii_alphabetic() {
                unit.push(u);
                chars.next();
            } else {
                break;
            }
        }
        match unit.as_str() {
            "h" | "hr" | "hrs" | "hour" | "hours" => {
                total_secs = total_secs.saturating_add(num.saturating_mul(3600));
                matched = true;
            }
            "m" | "min" | "mins" | "minute" | "minutes" => {
                total_secs = total_secs.saturating_add(num.saturating_mul(60));
                matched = true;
            }
            "s" | "sec" | "secs" | "second" | "seconds" => {
                total_secs = total_secs.saturating_add(num);
                matched = true;
            }
            "ms" if matched || total_secs == 0 => {
                return Some(Duration::from_millis(num));
            }
            _ => {}
        }
    }
    matched.then(|| Duration::from_secs(total_secs))
}

/// ACP reserves -32000 for "authentication required".
const ACP_AUTH_REQUIRED: i64 = -32000;

/// Classify one failure. `code`/`data` are the JSON-RPC error fields when there was one; `message` is the error
/// message, or the stop text / stderr tail when the agent ended the turn some other way.
pub fn classify(code: Option<i64>, message: &str, data: Option<&Value>) -> ErrorClass {
    if let Some(class) = data.and_then(classify_structured) {
        return class;
    }
    // The whole data blob is searched as text too: agents nest the upstream error in different places.
    let data_text = data.map(Value::to_string).unwrap_or_default();
    let text = format!("{message}\n{data_text}");
    let lower = text.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);

    if is_banned(&lower) {
        return ErrorClass::Banned;
    }
    if code == Some(ACP_AUTH_REQUIRED)
        || has("unauthenticated")
        || has("authentication required")
        || has("authentication_error")
        || has("authentication_failed")
        || has("invalid_grant")
        || has("not logged in")
        || has("please log in")
        || has("please sign in")
        || has("login required")
        || has("token has expired")
        || has_status(&lower, "401")
    {
        return ErrorClass::AuthExpired;
    }
    // Capacity before quota: Gemini wraps MODEL_CAPACITY_EXHAUSTED in RESOURCE_EXHAUSTED, which agy's QUOTA_RE
    // would otherwise read as quota.
    if has("model_capacity_exhausted")
        || has("no capacity available")
        || has("overloaded")
        || has("high traffic")
        || has("server_unavailable")
        || has_status(&lower, "503")
        || has_status(&lower, "529")
    {
        return ErrorClass::NoCapacity;
    }
    if has("exhausted your capacity")
        || has("quota")
        || has("usage limit")
        || has("out of usage")
        || has("out of extra usage")
        || has("requires usage credits")
        || has("hit your limit")
        || has("reached your limit")
        || (has("hit your ") && (has(" limit") || has("spend cap")))
        || has("resource_exhausted")
        || has("billing_error")
        || has("credit balance")
        || text.contains("额度")
    {
        return ErrorClass::Quota {
            resets: reset_hint(&text),
        };
    }
    // A bare 429 / rate limit with no quota wording is a short-window limit: wait it out like capacity.
    if has_status(&lower, "429")
        || has("rate limit")
        || has("rate_limit")
        || has("too many requests")
    {
        return ErrorClass::NoCapacity;
    }
    if has("econnreset")
        || has("econnrefused")
        || has("enotfound")
        || has("eai_again")
        || has("etimedout")
        || has("epipe")
        || has("fetch failed")
        || has("network")
        || has("socket hang up")
        || has("connection reset")
        || has("connection closed")
        || has("connection refused")
        || has("transport closed")
        || has("transport_lost")
        || has("broken pipe")
        || has("timed out")
        || has("deadline exceeded")
        || has("deadline_exceeded")
    {
        return ErrorClass::Network;
    }
    if has_status(&lower, "500")
        || has_status(&lower, "502")
        || has_status(&lower, "504")
        || has("internal server error")
        || has("bad gateway")
        || has("server_error")
    {
        return ErrorClass::Server;
    }
    ErrorClass::Other
}

/// claude-agent-acp puts `errorKind` in the error data (its `turnErrorData`).
fn classify_structured(data: &Value) -> Option<ErrorClass> {
    let kind = data.get("errorKind")?.as_str()?;
    let text = data.to_string();
    Some(match kind {
        "authentication_failed" | "oauth_org_not_allowed" => ErrorClass::AuthExpired,
        "billing_error" | "account_on_hold" => ErrorClass::Quota {
            resets: reset_hint(&text),
        },
        // A rate_limit that carries usage-limit data is the subscription window, otherwise a short limit.
        "rate_limit" => {
            let lower = text.to_ascii_lowercase();
            if lower.contains("usage")
                || lower.contains("resets")
                || lower.contains("limit reached")
            {
                ErrorClass::Quota {
                    resets: reset_hint(&text),
                }
            } else {
                ErrorClass::NoCapacity
            }
        }
        "overloaded" => ErrorClass::NoCapacity,
        "transport_lost" | "worker_shutdown" => ErrorClass::Network,
        "server_error" => ErrorClass::Server,
        "verification_required" => ErrorClass::Banned,
        _ => return None,
    })
}

fn is_banned(lower: &str) -> bool {
    let forbidden = has_status(lower, "403") || lower.contains("permission_denied");
    forbidden
        && (lower.contains("terms of service")
            || lower.contains("suspended")
            || lower.contains("disabled")
            || lower.contains("not eligible")
            || lower.contains("violat"))
}

/// `429` as a status, not as part of a longer number or an id.
fn has_status(lower: &str, status: &str) -> bool {
    lower.match_indices(status).any(|(at, _)| {
        let before = lower[..at].chars().next_back();
        let after = lower[at + status.len()..].chars().next();
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '.');
        edge(before) && edge(after)
    })
}

/// The reset wording as the agent wrote it; the supervisor turns it into a time with the owner's time zone.
/// Seen: `reset after 2h3m` (Gemini), `resets 3:40pm` / `resets Nov 19, 2am` (Claude), `try again in ~12 min`.
fn reset_hint(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for marker in [
        "reset after ",
        "resets at ",
        "resets ",
        "try again in ",
        "try again at ",
    ] {
        if let Some(at) = lower.find(marker) {
            let rest = &text[at..];
            let end = rest
                .find(['\n', '"', '.', ';'])
                .unwrap_or(rest.len())
                .min(80);
            return Some(rest[..end].trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agy_capacity_beats_resource_exhausted() {
        let c = classify(
            Some(-32603),
            "RESOURCE_EXHAUSTED: MODEL_CAPACITY_EXHAUSTED: No capacity available for model gemini-4-neon",
            None,
        );
        assert_eq!(c, ErrorClass::NoCapacity);
        assert!(c.retry_in_place());
    }

    #[test]
    fn agy_quota_with_reset() {
        let c = classify(
            None,
            "You have exhausted your capacity on this model. Your quota will reset after 2h3m.",
            None,
        );
        assert_eq!(
            c,
            ErrorClass::Quota {
                resets: Some("reset after 2h3m".into())
            }
        );
        assert!(c.may_fall_back());
    }

    #[test]
    fn bare_429_is_capacity_not_quota() {
        assert_eq!(
            classify(None, "HTTP 429 Too Many Requests", None),
            ErrorClass::NoCapacity
        );
        assert_eq!(
            classify(None, "upstream returned 503", None),
            ErrorClass::NoCapacity
        );
        assert_eq!(
            classify(None, "session 4290 ended", None),
            ErrorClass::Other
        );
    }

    #[test]
    fn claude_structured_kinds() {
        let q = classify(
            Some(-32603),
            "You've hit your session limit · resets 3:40pm",
            Some(&json!({"errorKind": "rate_limit", "rateLimit": {"usageLimit": true}})),
        );
        assert!(matches!(q, ErrorClass::Quota { .. }));
        let o = classify(Some(-32603), "x", Some(&json!({"errorKind": "overloaded"})));
        assert_eq!(o, ErrorClass::NoCapacity);
        let a = classify(
            Some(-32603),
            "x",
            Some(&json!({"errorKind": "authentication_failed"})),
        );
        assert_eq!(a, ErrorClass::AuthExpired);
    }

    #[test]
    fn auth_ban_network_server() {
        assert_eq!(
            classify(Some(-32000), "Authentication required", None),
            ErrorClass::AuthExpired
        );
        assert_eq!(
            classify(
                None,
                "403 PERMISSION_DENIED: account suspended for Terms of Service violation",
                None
            ),
            ErrorClass::Banned
        );
        assert_eq!(classify(None, "read ECONNRESET", None), ErrorClass::Network);
        assert_eq!(
            classify(None, "upstream 502 Bad Gateway", None),
            ErrorClass::Server
        );
        assert_eq!(
            classify(None, "invalid params: cwd", None),
            ErrorClass::Other
        );
    }

    #[test]
    fn fingerprint_normalizes_numbers_and_maps_protocol() {
        let c = ErrorClass::NoCapacity;
        assert_eq!(c.to_protocol(), ProtoErrorClass::NoCapacity);
        assert_eq!(
            ErrorClass::Server.to_protocol(),
            ProtoErrorClass::Upstream5xx
        );
        let f1 = c.fingerprint(Some(-32603), "503 overloaded req=12345");
        let f2 = c.fingerprint(Some(-32603), "503 overloaded req=99999");
        let f3 = c.fingerprint(
            Some(-32603),
            "503 overloaded req=42 | stderr: random trace alpha",
        );
        let f4 = c.fingerprint(
            Some(-32603),
            "503 overloaded req=77 | stderr: totally different beta",
        );
        assert_eq!(f1, f2);
        assert_eq!(f1, f3);
        assert_eq!(f3, f4);
        assert!(f1.starts_with("no_capacity:"));
    }

    #[test]
    fn parse_reset_delay_handles_gemini_and_generic_hints() {
        assert_eq!(
            parse_reset_delay("reset after 2h3m"),
            Some(Duration::from_secs(2 * 3600 + 3 * 60))
        );
        assert_eq!(
            parse_reset_delay("try again in ~12 min"),
            Some(Duration::from_secs(12 * 60))
        );
        assert_eq!(
            parse_reset_delay("reset after 45s"),
            Some(Duration::from_secs(45))
        );
        assert_eq!(parse_reset_delay("resets 3:40pm"), None);
    }
}
