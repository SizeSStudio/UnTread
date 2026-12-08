//! Secret redaction before text leaves `ut-node` in `AgentEvent`s or logs (12 §3.1, §3.2).
//!
//! Hand-written linear scanner instead of a regex crate: avoids adding a regex engine dependency
//! while covering the exact credential shapes guarded by `scripts/leak-guard.sh` plus any
//! dynamically registered per-run bridge tokens.

use ut_protocol::node::AgentEvent;
use zeroize::Zeroizing;

const REDACTED: &str = "[REDACTED]";

/// Redacts registered per-run secrets and well-known credential patterns.
#[derive(Clone, Default)]
pub struct Redactor {
    literals: Vec<Zeroizing<String>>,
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
            AgentEvent::SessionStarted { .. }
            | AgentEvent::InterjectResult { .. }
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
                    .take_while(|&b| {
                        if rule.prefix == "AKIA" {
                            b.is_ascii_uppercase() || b.is_ascii_digit()
                        } else {
                            b.is_ascii_alphanumeric()
                                || (rule.allow_dash_underscore && (b == b'-' || b == b'_'))
                                || (rule.allow_dot && b == b'.')
                        }
                    })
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
}
