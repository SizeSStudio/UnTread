//! Log and error redaction for Feishu credentials, tokens, and user identities.
//!
//! Secrets (`app_secret`, auth tokens, WS tickets) and user identity fields (`open_id`, `user_id`,
//! `union_id`, display names, emails) must never enter logs or surfaced error messages.

use std::fmt;
use url::Url;

/// Wrapper for sensitive secret values so `{:?}` and `{}` can never print the raw secret.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wraps a raw secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the underlying secret strictly at the boundary that sends it to Feishu.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

// Wipe the bytes when the last copy goes (hub-boot: secrets.env values live in these).
impl Drop for SecretString {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Redacts registered secrets plus known Feishu token, query-secret, and user-identity shapes.
#[derive(Clone, Default)]
pub struct Redactor {
    /// Known literal secrets, sorted longest-first so shorter substrings do not break masking.
    secrets: Vec<String>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redactor")
            .field("secret_count", &self.secrets.len())
            .finish()
    }
}

impl Redactor {
    /// Creates a redactor initialized with literal sensitive values to scrub verbatim.
    pub fn new<I, S>(secrets: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut list: Vec<String> = secrets
            .into_iter()
            .map(Into::into)
            .filter(|s| s.len() >= 4)
            .collect();
        list.sort_by_key(|b| std::cmp::Reverse(b.len()));
        list.dedup();
        Self { secrets: list }
    }

    /// Scrubs literal secrets, bearer/tenant tokens, sensitive query parameters, JSON credential/identity
    /// fields, Feishu IDs, and email addresses from `input`.
    pub fn redact(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for secret in &self.secrets {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), "[REDACTED]");
            }
        }
        out = redact_json_fields(&out);
        out = redact_bearer_tokens(&out);
        out = redact_query_params(&out);
        out = redact_prefixed_tokens(&out);
        out = redact_emails(&out);
        out
    }

    /// Sanitizes a URL for logging by dropping credentials and all query parameters.
    pub fn redact_url(&self, raw: &str) -> String {
        match Url::parse(raw) {
            Ok(mut parsed) => {
                let _ = parsed.set_username("");
                let _ = parsed.set_password(None);
                parsed.set_query(None);
                parsed.set_fragment(None);
                self.redact(parsed.as_str())
            }
            Err(_) => self.redact(raw),
        }
    }
}

const SENSITIVE_JSON_KEYS: &[&str] = &[
    "app_secret",
    "appsecret",
    "tenant_access_token",
    "user_access_token",
    "app_access_token",
    "preview_token",
    "verification_token",
    "token",
    "authorization",
    "open_id",
    "user_id",
    "union_id",
    "operator_id",
    "sender_id",
    "name",
];

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "ticket",
    "access_key",
    "token",
    "device_id",
    "app_secret",
    "authorization",
    "preview_token",
];

fn redact_json_fields(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'"'
            && let Some(key_end) = find_closing_quote(bytes, i + 1)
        {
            let key = &input[i + 1..key_end];
            if SENSITIVE_JSON_KEYS
                .iter()
                .any(|k| k.eq_ignore_ascii_case(key))
            {
                let mut j = key_end + 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b':' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len()
                        && bytes[j] == b'"'
                        && let Some(val_end) = find_closing_quote(bytes, j + 1)
                    {
                        out.push_str(&input[i..=j]);
                        out.push_str("[REDACTED]\"");
                        i = val_end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn find_closing_quote(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn redact_bearer_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if i + 7 <= bytes.len()
            && input[i..i + 6].eq_ignore_ascii_case("bearer")
            && bytes[i + 6].is_ascii_whitespace()
            && (i == 0 || !is_word_byte(bytes[i - 1]))
        {
            out.push_str(&input[i..i + 6]);
            let mut j = i + 6;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                out.push(bytes[j] as char);
                j += 1;
            }
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'"' | b'\'' | b',' | b'}' | b')' | b';')
            {
                j += 1;
            }
            out.push_str("[REDACTED]");
            i = j;
            continue;
        }
        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_query_params(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let at_boundary = i == 0 || !is_word_byte(bytes[i - 1]);
        if at_boundary {
            let mut matched = None;
            for key in SENSITIVE_QUERY_KEYS {
                let end = i + key.len();
                if end < bytes.len()
                    && input[i..end].eq_ignore_ascii_case(key)
                    && bytes[end] == b'='
                {
                    matched = Some(end + 1);
                    break;
                }
            }
            if let Some(val_start) = matched {
                out.push_str(&input[i..val_start]);
                out.push_str("[REDACTED]");
                let mut j = val_start;
                while j < bytes.len()
                    && !matches!(
                        bytes[j],
                        b'&' | b' '
                            | b'\t'
                            | b'\r'
                            | b'\n'
                            | b'"'
                            | b'\''
                            | b')'
                            | b'>'
                            | b';'
                            | b','
                    )
                {
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_prefixed_tokens(input: &str) -> String {
    const ID_PREFIXES: &[&str] = &["cli_", "ou_", "on_", "oc_", "om_", "ot_"];
    const TOKEN_PREFIXES: &[&str] = &["t-", "u-", "c-"];

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let at_boundary = i == 0 || !is_word_byte(bytes[i - 1]);
        if at_boundary {
            let mut handled = false;
            for prefix in ID_PREFIXES {
                if input[i..].starts_with(prefix) {
                    let tail_start = i + prefix.len();
                    let mut end = tail_start;
                    while end < bytes.len() && is_id_byte(bytes[end]) {
                        end += 1;
                    }
                    if end - tail_start >= 4 {
                        out.push_str(prefix);
                        out.push_str("[REDACTED]");
                        i = end;
                        handled = true;
                        break;
                    }
                }
            }
            if handled {
                continue;
            }
            for prefix in TOKEN_PREFIXES {
                if input[i..].starts_with(prefix) {
                    let tail_start = i + prefix.len();
                    let mut end = tail_start;
                    while end < bytes.len() && is_id_byte(bytes[end]) {
                        end += 1;
                    }
                    if end - tail_start >= 12 {
                        out.push_str("[REDACTED_TOKEN]");
                        i = end;
                        handled = true;
                        break;
                    }
                }
            }
            if handled {
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_emails(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if is_email_local_byte(bytes[i]) && (i == 0 || !is_email_local_byte(bytes[i - 1])) {
            let mut j = i;
            while j < bytes.len() && is_email_local_byte(bytes[j]) {
                j += 1;
            }
            if j > i && j < bytes.len() && bytes[j] == b'@' {
                let domain_start = j + 1;
                let mut k = domain_start;
                let mut saw_dot = false;
                while k < bytes.len() && is_email_domain_byte(bytes[k]) {
                    if bytes[k] == b'.' {
                        saw_dot = true;
                    }
                    k += 1;
                }
                if saw_dot && k > domain_start + 2 && bytes[k - 1] != b'.' {
                    out.push_str("[REDACTED_EMAIL]");
                    i = k;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_id_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}
