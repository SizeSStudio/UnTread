//! Secret redaction before text leaves `ut-node` in `AgentEvent`s or logs (12 §3.1, §3.2).
//!
//! Hand-written linear scanner instead of a regex crate: avoids adding a regex engine dependency
//! while covering the exact credential shapes guarded by `scripts/leak-guard.sh` plus any
//! dynamically registered per-run bridge tokens.

use ut_protocol::node::AgentEvent;
use zeroize::Zeroizing;

const REDACTED: &str = "[REDACTED]";

/// Process-wide secrets every [`Redactor`] masks: credentials the node hands to an agent process
/// (`claude-agent-acp`'s provider token, `acp::provider_env`), which that agent might echo back.
static GLOBAL_SECRETS: std::sync::Mutex<Vec<Zeroizing<String>>> = std::sync::Mutex::new(Vec::new());

/// Shorter values are not registered: masking every occurrence of a short string would garble text.
const MIN_GLOBAL_SECRET_LEN: usize = 8;

/// Mask `secret` in every [`Redactor`] created from now on (and in this process only).
pub fn register_global_secret(secret: &str) {
    if secret.len() < MIN_GLOBAL_SECRET_LEN {
        return;
    }
    let mut g = GLOBAL_SECRETS.lock().unwrap_or_else(|p| p.into_inner());
    if !g.iter().any(|s| s.as_str() == secret) {
        g.push(Zeroizing::new(secret.to_owned()));
    }
}

/// Redacts registered per-run secrets and well-known credential patterns.
#[derive(Clone)]
pub struct Redactor {
    literals: Vec<Zeroizing<String>>,
}

impl Default for Redactor {
    fn default() -> Self {
        let literals = GLOBAL_SECRETS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        Self { literals }
    }
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor")
            .field("literal_count", &self.literals.len())
            .finish()
    }
}

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a concrete secret (e.g. current run's bridge token) so it can never be echoed out.
    pub fn with_secret(mut self, secret: impl Into<String>) -> Self {
        let s = secret.into();
        if !s.is_empty() {
            self.literals.push(Zeroizing::new(s));
        }
        self
    }

    pub fn add_secret(&mut self, secret: impl Into<String>) {
        let s = secret.into();
        if !s.is_empty() {
            self.literals.push(Zeroizing::new(s));
        }
    }

    /// Redact all secret patterns and registered literals in `input`.
    pub fn redact(&self, input: &str) -> String {
        let mut s = input.to_string();
        for lit in &self.literals {
            if !lit.is_empty() && s.contains(lit.as_str()) {
                s = s.replace(lit.as_str(), REDACTED);
            }
        }
        s = redact_pem_blocks(&s);
        s = redact_prefixed_tokens(&s);
        s
    }

    /// Return the largest UTF-8 byte offset `<= input.len()` that is safe to emit in a streaming
    /// chunk without splitting a registered literal, prefixed token, or PEM private key block.
    ///
    /// Callers flush `self.redact(&pending[..safe])` and retain `&pending[safe..]` for the next
    /// chunk (or flush everything at end-of-message/turn).
    pub fn safe_flush_len(&self, input: &str) -> usize {
        if input.is_empty() {
            return 0;
        }
        let mut limit = input.len();
        let bytes = input.as_bytes();

        // 1. PEM blocks: hold from an unclosed `-----BEGIN ` (or a partial prefix of it at EOF).
        const PEM_BEGIN: &str = "-----BEGIN ";
        let mut scan = 0usize;
        while let Some(rel) = input[scan..].find(PEM_BEGIN) {
            let start = scan + rel;
            let tail = &input[start..];
            if let Some(end_rel) = tail.find("-----END ") {
                let after_end = &tail[end_rel + 9..];
                if let Some(close_rel) = after_end.find("-----") {
                    scan = start + end_rel + 9 + close_rel + 5;
                    continue;
                }
            }
            // Unclosed PEM block (or header not finished yet): hold from `start` unless > 64 KiB.
            if input.len() - start < 64 * 1024 {
                limit = limit.min(start);
            }
            break;
        }
        for len in 1..PEM_BEGIN.len().min(input.len() + 1) {
            let start = input.len() - len;
            if input.is_char_boundary(start) && PEM_BEGIN.starts_with(&input[start..]) {
                limit = limit.min(start);
            }
        }

        // 2. Registered dynamic literals: hold any suffix that is a prefix of a literal.
        for lit in &self.literals {
            let l = lit.as_str();
            if l.is_empty() {
                continue;
            }
            let min_start = input.len().saturating_sub(l.len());
            let mut idx = min_start;
            while idx < input.len() && !input.is_char_boundary(idx) {
                idx += 1;
            }
            while idx < input.len() {
                if l.starts_with(&input[idx..]) {
                    limit = limit.min(idx);
                    break;
                }
                let ch = input[idx..].chars().next().expect("idx < input.len()");
                idx += ch.len_utf8();
            }
        }

        // 3. Prefixed token rules:
        //    (a) a tail suffix that is a partial prefix of `rule.prefix`, or
        //    (b) an active `rule.prefix` followed solely by valid token bytes up to EOF.
        for rule in TOKEN_RULES {
            // (a) partial prefix at EOF
            for len in 1..rule.prefix.len().min(input.len() + 1) {
                let start = input.len() - len;
                if input.is_char_boundary(start)
                    && rule.prefix.starts_with(&input[start..])
                    && (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
                {
                    limit = limit.min(start);
                }
            }
            // (b) active token running all the way to EOF (cap lookback at 4 KiB).
            let mut back = input.len();
            let floor = input.len().saturating_sub(4096);
            while back > floor && token_byte_allowed(rule, bytes[back - 1]) {
                back -= 1;
            }
            // Check every candidate start of `rule.prefix` inside `[back - prefix.len() ..]`,
            // snapping to a valid UTF-8 char boundary before slicing `input`.
            if input.len() >= rule.prefix.len() {
                let mut search_from = back.saturating_sub(rule.prefix.len());
                while search_from > 0 && !input.is_char_boundary(search_from) {
                    search_from -= 1;
                }
                let mut pos = search_from;
                while let Some(rel) = input[pos..].find(rule.prefix) {
                    let start = pos + rel;
                    let after = start + rule.prefix.len();
                    let boundary_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
                    if boundary_ok && bytes[after..].iter().all(|&b| token_byte_allowed(rule, b)) {
                        limit = limit.min(start);
                        break;
                    }
                    pos = after;
                }
            }
        }

        limit
    }

    /// Redact every user-visible string field of an [`AgentEvent`] before sending to the hub.
    pub fn redact_event(&self, ev: &mut AgentEvent) {
        match ev {
            AgentEvent::MessageChunk { text, .. }
            | AgentEvent::MessageDone { text, .. }
            | AgentEvent::ThoughtChunk { text, .. }
            | AgentEvent::CommandOutput { text, .. } => {
                *text = self.redact(text);
            }
            AgentEvent::ToolCall {
                title,
                input_summary,
                ..
            } => {
                *title = self.redact(title);
                if let Some(summary) = input_summary {
                    *summary = self.redact(summary);
                }
            }
            AgentEvent::ToolUpdate {
                output_summary,
                diff,
                ..
            } => {
                if let Some(summary) = output_summary {
                    *summary = self.redact(summary);
                }
                if let Some(d) = diff
                    && let Some(u) = &mut d.unified
                {
                    *u = self.redact(u);
                }
            }
            AgentEvent::Plan { entries } => {
                for e in entries {
                    e.content = self.redact(&e.content);
                }
            }
            AgentEvent::PermissionRequest { title, detail, .. } => {
                *title = self.redact(title);
                *detail = self.redact(detail);
            }
            AgentEvent::Ask { question, .. } => {
                *question = self.redact(question);
            }
            AgentEvent::Error { message, .. } => {
                *message = self.redact(message);
            }
            // Slash command names are agent-defined identifiers, but run them through anyway: a
            // misbehaving agent must not get a secret into `lanes.available_commands_json`.
            AgentEvent::Commands { commands } => {
                for c in commands {
                    *c = self.redact(c);
                }
            }
            AgentEvent::SessionStarted { resolved_cwd, .. } => {
                if let Some(dir) = resolved_cwd {
                    *dir = self.redact(dir);
                }
            }
            AgentEvent::InterjectResult { .. }
            | AgentEvent::Usage { .. }
            | AgentEvent::TurnEnded { .. } => {}
        }
    }
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        let after_begin = &rest[start..];
        let Some(header_end) = after_begin.find("-----") else {
            break;
        };
        // Find the closing "-----" of the BEGIN line (after "-----BEGIN ").
        let Some(line_end_rel) = after_begin[header_end + 5..].find("-----") else {
            break;
        };
        let header = &after_begin[..header_end + 5 + line_end_rel + 5];
        if !header.contains("PRIVATE KEY") {
            let advance = start + header.len();
            out.push_str(&rest[..advance]);
            rest = &rest[advance..];
            continue;
        }
        out.push_str(&rest[..start]);
        out.push_str(REDACTED);
        if let Some(end_marker) = after_begin.find("-----END ") {
            let tail = &after_begin[end_marker + 9..];
            if let Some(close_rel) = tail.find("-----") {
                rest = &tail[close_rel + 5..];
            } else {
                rest = "";
            }
        } else {
            // Unclosed private key block: mask the remainder so partial streamed chunks never leak.
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

struct TokenRule {
    prefix: &'static str,
    min_tail: usize,
    allow_dash_underscore: bool,
    allow_dot: bool,
}

const TOKEN_RULES: &[TokenRule] = &[
    TokenRule {
        prefix: "sk-ant-",
        min_tail: 10,
        allow_dash_underscore: true,
        allow_dot: false,
    },
    TokenRule {
        prefix: "sk-",
        min_tail: 32,
        allow_dash_underscore: false,
        allow_dot: false,
    },
    TokenRule {
        prefix: "github_pat_",
        min_tail: 30,
        allow_dash_underscore: true,
        allow_dot: false,
    },
    TokenRule {
        prefix: "ghp_",
        min_tail: 30,
        allow_dash_underscore: false,
        allow_dot: false,
    },
    TokenRule {
        prefix: "gho_",
        min_tail: 30,
        allow_dash_underscore: false,
        allow_dot: false,
    },
    TokenRule {
        prefix: "ghu_",
        min_tail: 30,
        allow_dash_underscore: false,
        allow_dot: false,
    },
    TokenRule {
        prefix: "ghs_",
        min_tail: 30,
        allow_dash_underscore: false,
        allow_dot: false,
    },
    TokenRule {
        prefix: "ghr_",
        min_tail: 30,
        allow_dash_underscore: false,
        allow_dot: false,
    },
    TokenRule {
        prefix: "AKIA",
        min_tail: 16,
        allow_dash_underscore: false,
        allow_dot: false,
    },
    // UT bridge tokens: `ut1.<hex>.<sig>`
    TokenRule {
        prefix: "ut1.",
        min_tail: 8,
        allow_dash_underscore: true,
        allow_dot: true,
    },
];

fn token_byte_allowed(rule: &TokenRule, b: u8) -> bool {
    if rule.prefix == "AKIA" {
        b.is_ascii_uppercase() || b.is_ascii_digit()
    } else {
        b.is_ascii_alphanumeric()
            || (rule.allow_dash_underscore && (b == b'-' || b == b'_'))
            || (rule.allow_dot && b == b'.')
    }
}

fn redact_prefixed_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let slice = &input[i..];
        let mut matched: Option<usize> = None;
        for rule in TOKEN_RULES {
            if let Some(tail) = slice.strip_prefix(rule.prefix) {
                // Avoid matching in the middle of an identifier (except when preceded by non-alnum).
                let boundary_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                if !boundary_ok {
                    continue;
                }
                let len = tail
                    .bytes()
                    .take_while(|&b| token_byte_allowed(rule, b))
                    .count();
                if len >= rule.min_tail {
                    // For `ut1.`, require a second `.` (claims + sig) so prose isn't masked.
                    if rule.prefix == "ut1." && !tail[..len].contains('.') {
                        continue;
                    }
                    matched = Some(rule.prefix.len() + len);
                    break;
                }
            }
        }
        if let Some(span) = matched {
            out.push_str(REDACTED);
            i += span;
        } else {
            let ch = slice.chars().next().expect("i < bytes.len()");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_dynamic_secrets_and_known_patterns() {
        let r = Redactor::new().with_secret("my-bridge-secret-xyz");
        let fake_key = ["sk", "ant", "api03-abcdefghij123456"].join("-");
        let fake_pat = format!("{}0123456789abcdef0123456789abcdef", "ghp_");
        let pem = format!(
            "{}BEGIN RSA PRIVATE KEY{}\nMIIE...\n{}END RSA PRIVATE KEY{}",
            "-----", "-----", "-----", "-----"
        );
        let msg = format!(
            "tok=my-bridge-secret-xyz key={fake_key} pat={fake_pat} bridge=ut1.7b7d.sig123456 {pem} ok"
        );
        let cleaned = r.redact(&msg);
        assert!(!cleaned.contains("my-bridge-secret-xyz"), "{cleaned}");
        assert!(!cleaned.contains(&fake_key), "{cleaned}");
        assert!(!cleaned.contains(&fake_pat), "{cleaned}");
        assert!(!cleaned.contains("ut1.7b7d.sig123456"), "{cleaned}");
        assert!(!cleaned.contains("MIIE"), "{cleaned}");
        assert!(cleaned.ends_with(" ok"), "{cleaned}");
    }

    #[test]
    fn redacts_agent_event_in_place() {
        let r = Redactor::new().with_secret("secret-token-42");
        let mut ev = AgentEvent::MessageChunk {
            item: "m1".into(),
            text: "echo secret-token-42 done".into(),
        };
        r.redact_event(&mut ev);
        match ev {
            AgentEvent::MessageChunk { text, .. } => {
                assert_eq!(text, "echo [REDACTED] done");
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn safe_flush_len_holds_split_secrets_and_streams_clean_text() {
        let r = Redactor::new().with_secret("bridge-secret-99");
        assert_eq!(r.safe_flush_len("hello world "), "hello world ".len());

        // Split registered literal
        let s1 = "tok=bridge-sec";
        assert_eq!(r.safe_flush_len(s1), 4);

        // Split sk-ant- token (both partial prefix and active token running to EOF)
        let pfx = ["sk", "ant"].join("-");
        let s2 = format!("key={pfx}-api03-abcdefghij123456");
        assert_eq!(r.safe_flush_len(&s2), 4);
        let s3 = format!("{s2}7890 done");
        assert_eq!(r.safe_flush_len(&s3), s3.len());
        assert_eq!(r.redact(&s3), "key=[REDACTED] done");

        // Split PEM block
        let pem_start = format!("prefix {}BEGIN RSA PRIVATE KEY{}\nMIIE", "-----", "-----");
        assert_eq!(r.safe_flush_len(&pem_start), 7);

        // Multi-byte UTF-8 (Chinese) must never panic on char boundaries
        assert_eq!(
            r.safe_flush_len("继续 -> finished"),
            "继续 -> finished".len()
        );
        let cjk_secret = format!("中文{pfx}-api");
        assert_eq!(r.safe_flush_len(&cjk_secret), "中文".len());
    }
}
