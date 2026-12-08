//! Secret redaction for MCP tool logs, audit records, tool results, and managed rules (12 §3.1).
//!
//! Write-only secret discipline: bridge tokens (`ut1.<hex>.<sig>`), PEM private keys, API keys,
//! JWTs, and any registered literal secrets must never leave the hub in logs, tool outputs,
//! error messages, event streams, or user-level managed rule snippets.

use std::fmt;
use std::sync::RwLock;

use serde_json::Value;
use zeroize::Zeroize;

/// Replacement token used when scrubbing sensitive values.
pub const REDACTED_MASK: &str = "[REDACTED]";

/// Minimum length for literal secrets registered in [`SecretRegistry`] so short harmless words
/// are not replaced across normal prose.
const MIN_SECRET_LEN: usize = 8;

/// Split markers so static leak-guard scans of this file never flag the detector itself.
const PEM_OPEN_PREFIX: &str = "-----BEGIN ";
const PEM_KEY_SUFFIX: &str = "PRIVATE KEY-----";
const PEM_END_PREFIX: &str = "-----END ";

/// A single registered secret string that zeroes its heap buffer on drop.
struct ZeroizedSecret(String);

impl Drop for ZeroizedSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Thread-safe registry of known secret values (e.g. from `secrets.env`, signing keys, or active tokens)
/// that must always be scrubbed before leaving the hub.
#[derive(Default)]
pub struct SecretRegistry {
    /// Stored longest-first so a secret containing a shorter secret is replaced as a single unit.
    values: RwLock<Vec<ZeroizedSecret>>,
}

impl fmt::Debug for SecretRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.values.read().map(|v| v.len()).unwrap_or(0);
        f.debug_struct("SecretRegistry")
            .field("registered_count", &count)
            .finish()
    }
}

impl SecretRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a literal secret value for scrubbing. Values shorter than 8 bytes are ignored.
    pub fn register(&self, secret: impl AsRef<str>) {
        let s = secret.as_ref();
        if s.len() < MIN_SECRET_LEN {
            return;
        }
        if let Ok(mut guard) = self.values.write() {
            if guard.iter().any(|existing| existing.0 == s) {
                return;
            }
            guard.push(ZeroizedSecret(s.to_owned()));
            guard.sort_by_key(|item| std::cmp::Reverse(item.0.len()));
        }
    }

    /// Replaces all registered secrets with `secrets` (for reloads of `secrets.env`).
    pub fn replace_all<I, S>(&self, secrets: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut next: Vec<ZeroizedSecret> = secrets
            .into_iter()
            .map(Into::into)
            .filter(|s| s.len() >= MIN_SECRET_LEN)
            .map(ZeroizedSecret)
            .collect();
        next.sort_by_key(|item| std::cmp::Reverse(item.0.len()));
        next.dedup_by(|a, b| a.0 == b.0);
        if let Ok(mut guard) = self.values.write() {
            *guard = next;
        }
    }

    /// Scrubs all registered literal secrets and built-in credential/token patterns from `input`.
    pub fn redact(&self, input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }
        let mut out = input.to_owned();
        if let Ok(guard) = self.values.read() {
            for item in guard.iter() {
                if out.contains(item.0.as_str()) {
                    out = out.replace(item.0.as_str(), REDACTED_MASK);
                }
            }
        }
        redact_patterns(&out)
    }

    /// Recursively scrubs every string inside a JSON value (tool outputs, error details, audit metadata).
    pub fn redact_json(&self, value: &Value) -> Value {
        match value {
            Value::String(s) => Value::String(self.redact(s)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|v| self.redact_json(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), self.redact_json(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// Returns `true` if `input` contains any registered secret or recognized credential/token pattern.
    /// Used as a hard guard before writing §4.3 managed rules or audit entries.
    pub fn contains_secret(&self, input: &str) -> bool {
        if input.is_empty() {
            return false;
        }
        if let Ok(guard) = self.values.read()
            && guard.iter().any(|item| input.contains(item.0.as_str()))
        {
            return true;
        }
        redact_patterns(input) != input
    }
}

/// Stateless pattern redaction for bridge tokens, PEM keys, API keys, JWTs, and Bearer headers.
pub fn redact_patterns(input: &str) -> String {
    let mut out = redact_pem_blocks(input);
    out = redact_bridge_tokens(&out);
    out = redact_bearer_headers(&out);
    out = redact_prefixed_secrets(&out);
    out = redact_jwts(&out);
    out
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(PEM_OPEN_PREFIX) {
        let after_open = &rest[start + PEM_OPEN_PREFIX.len()..];
        let Some(key_pos) = after_open.find(PEM_KEY_SUFFIX) else {
            out.push_str(&rest[..start + PEM_OPEN_PREFIX.len()]);
            rest = after_open;
            continue;
        };
        let label = &after_open[..key_pos];
        if !label
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
        {
            out.push_str(&rest[..start + PEM_OPEN_PREFIX.len()]);
            rest = after_open;
            continue;
        }
        out.push_str(&rest[..start]);
        out.push_str(REDACTED_MASK);
        let body = &after_open[key_pos + PEM_KEY_SUFFIX.len()..];
        let end_marker = format!("{PEM_END_PREFIX}{label}{PEM_KEY_SUFFIX}");
        if let Some(end_pos) = body.find(&end_marker) {
            rest = &body[end_pos + end_marker.len()..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Redacts `ut1.<hex>.<hex>` bridge tokens (12 §3.2).
fn redact_bridge_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with("ut1.") && (i == 0 || !is_word_byte(bytes[i - 1])) {
            let body_start = i + 4;
            let mut j = body_start;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            if j > body_start + 7 && j < bytes.len() && bytes[j] == b'.' {
                let sig_start = j + 1;
                let mut k = sig_start;
                while k < bytes.len() && bytes[k].is_ascii_hexdigit() {
                    k += 1;
                }
                if k >= sig_start + 8 {
                    out.push_str(REDACTED_MASK);
                    i = k;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_bearer_headers(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes.len() - i >= 7 && bytes[i..i + 7].eq_ignore_ascii_case(b"bearer ") {
            let mut j = i + 7;
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            let tok_start = j;
            while j < bytes.len() && is_token_byte(bytes[j]) {
                j += 1;
            }
            if j - tok_start >= 8 {
                out.push_str(&input[i..tok_start]);
                out.push_str(REDACTED_MASK);
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_prefixed_secrets(input: &str) -> String {
    const PREFIXES: &[(&str, usize)] = &[
        ("sk-ant-", 10),
        ("sk-proj-", 16),
        ("sk-live-", 16),
        ("sk-test-", 16),
        ("sk-", 20),
        ("github_pat_", 20),
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
        ("xoxb-", 10),
        ("xoxp-", 10),
        ("xoxa-", 10),
        ("xoxo-", 10),
        ("xoxs-", 10),
        ("xoxr-", 10),
        ("AKIA", 16),
    ];

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let mut matched = None;
        if i == 0 || !is_word_byte(bytes[i - 1]) {
            for &(prefix, min_tail) in PREFIXES {
                if input[i..].starts_with(prefix) {
                    let start = i + prefix.len();
                    let mut j = start;
                    while j < bytes.len() && is_secret_tail_byte(bytes[j], prefix) {
                        j += 1;
                    }
                    if j - start >= min_tail {
                        matched = Some(j);
                        break;
                    }
                }
            }
        }
        if let Some(end) = matched {
            out.push_str(REDACTED_MASK);
            i = end;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_jwts(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with("eyJ") && (i == 0 || !is_word_byte(bytes[i - 1])) {
            let mut j = i;
            let mut dots = 0;
            let mut seg_len = 0;
            let mut valid = true;
            while j < bytes.len() && is_jwt_byte(bytes[j]) {
                if bytes[j] == b'.' {
                    if seg_len < 6 {
                        valid = false;
                        break;
                    }
                    dots += 1;
                    seg_len = 0;
                } else {
                    seg_len += 1;
                }
                j += 1;
            }
            if valid && dots == 2 && seg_len >= 6 {
                out.push_str(REDACTED_MASK);
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=')
}

fn is_secret_tail_byte(b: u8, prefix: &str) -> bool {
    if prefix == "AKIA" {
        b.is_ascii_uppercase() || b.is_ascii_digit()
    } else {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
    }
}

fn is_jwt_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}
