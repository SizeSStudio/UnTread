//! `lark-cli` as an external command: the owner's Feishu identity (12 §6: reads as me, approved sends as me).
//!
//! - The process gets a minimal environment (`PATH`, `HOME` = the CLI's own login dir, `LANG`): nothing from
//!   the hub's environment (secrets) reaches it.
//! - The message body goes over stdin, never argv (argv shows up in `ps`), as plain text (`--text`): with
//!   `--markdown` the CLI would fetch image links found in the body.
//! - Logs carry the subcommand and outcome only; stderr is redacted (tokens, ids, emails) and truncated.
//! - Only the outbox calls the send methods, and only for a row whose approval lock matches (`sender`).

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::{debug, warn};
use ut_protocol::api::views::{ChannelKind, Identity};

use crate::feishu::openapi::BoxFut;
use crate::feishu::redact::Redactor;
use crate::outbox::transport::{
    AuthProblem, AuthState, OutboundMessage, SendError, Transport, message_id_of,
};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const STDERR_KEEP: usize = 400;

#[derive(Debug, Clone)]
pub struct LarkCliConfig {
    pub bin: PathBuf,
    /// `HOME` for the CLI: where its login lives (under the hub account, never synced to nodes).
    pub home: PathBuf,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LarkCliError {
    #[error("lark-cli not installed")]
    Missing,
    /// Killed after the timeout. For a send this means "maybe sent".
    #[error("lark-cli timed out")]
    Timeout,
    /// Could not even start (other than not found): nothing ran.
    #[error("lark-cli failed to start: {0}")]
    Spawn(String),
    /// Ran and failed; `output` is redacted stderr (or stdout when stderr was empty).
    #[error("lark-cli exited with {code:?}: {output}")]
    Failed { code: Option<i32>, output: String },
}

#[derive(Debug, Clone)]
pub struct LarkCli {
    cfg: LarkCliConfig,
    redactor: Redactor,
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

impl LarkCli {
    /// `redactor` should know the instance's literal secrets; ids and tokens are masked by pattern anyway.
    pub fn new(cfg: LarkCliConfig, redactor: Redactor) -> Self {
        Self { cfg, redactor }
    }

    /// Runs `lark-cli <args>` with `stdin` and returns stdout.
    pub async fn run(&self, args: &[&str], stdin: Option<&str>) -> Result<String, LarkCliError> {
        let what = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let _ = std::fs::create_dir_all(&self.cfg.home);
        let mut cmd = Command::new(&self.cfg.bin);
        cmd.args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.cfg.home)
            .env("LANG", "en_US.UTF-8")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(LarkCliError::Missing);
            }
            Err(e) => return Err(LarkCliError::Spawn(self.redactor.redact(&e.to_string()))),
        };
        let pipe = child.stdin.take();
        // Writing stdin is inside the timeout too: a CLI that never reads would otherwise hang us.
        let io = async move {
            if let (Some(input), Some(mut pipe)) = (stdin, pipe) {
                // A CLI that exits before reading stdin is reported by its exit status below.
                let _ = pipe.write_all(input.as_bytes()).await;
                drop(pipe);
            }
            child.wait_with_output().await
        };
        let out = match tokio::time::timeout(self.cfg.timeout, io).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => return Err(LarkCliError::Spawn(self.redactor.redact(&e.to_string()))),
            Err(_) => {
                warn!(cmd = %what, "lark-cli timed out");
                return Err(LarkCliError::Timeout);
            }
        };
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success() {
            debug!(cmd = %what, "lark-cli ok");
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let raw = if stderr.trim().is_empty() {
            stdout.as_str()
        } else {
            stderr.as_ref()
        };
        let output = truncate(&self.redactor.redact(raw.trim()), STDERR_KEEP);
        warn!(cmd = %what, code = ?out.status.code(), error = %output, "lark-cli failed");
        Err(LarkCliError::Failed {
            code: out.status.code(),
            output,
        })
    }

    /// `auth status [--verify] --json` → is the user identity usable? Reads status fields only; token values
    /// in the output are never looked at or kept.
    pub async fn user_auth(&self, verify: bool) -> AuthState {
        let mut args = vec!["auth", "status", "--json"];
        if verify {
            args.push("--verify");
        }
        match self.run(&args, None).await {
            Ok(out) => parse_user_auth(&out, crate::store::now_ms()),
            Err(LarkCliError::Missing) => AuthState::NotReady(AuthProblem::CliMissing),
            Err(LarkCliError::Failed { code, output }) => match classify_failure(code, &output) {
                Some(p) => AuthState::NotReady(p),
                None => AuthState::NotReady(AuthProblem::Missing),
            },
            Err(_) => AuthState::NotReady(AuthProblem::Missing),
        }
    }

    /// Messages in a chat as the owner (sees replies the bot is not around for). Raw JSON items; the output
    /// shape is the CLI's (待真机: field names checked against a live login before triage relies on them).
    pub async fn chat_messages_as_user(
        &self,
        chat_id: &str,
        start_iso: &str,
        end_iso: &str,
    ) -> Result<Vec<Value>, LarkCliError> {
        let out = self
            .run(
                &[
                    "im",
                    "+chat-messages-list",
                    "--as",
                    "user",
                    "--chat-id",
                    chat_id,
                    "--start",
                    start_iso,
                    "--end",
                    end_iso,
                    "--order",
                    "asc",
                    "--page-all",
                    "--no-reactions",
                    "--json",
                ],
                None,
            )
            .await?;
        let v: Value = serde_json::from_str(&out).map_err(|e| LarkCliError::Failed {
            code: Some(0),
            output: format!("unreadable output: {e}"),
        })?;
        let items = v
            .get("items")
            .or_else(|| v.pointer("/data/items"))
            .or_else(|| v.get("messages"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items)
    }

    /// Lists human members of a Feishu chat as the owner (`lark-cli im +chat-members-list`).
    pub async fn chat_members_as_user(
        &self,
        chat_id: &str,
    ) -> Result<Vec<crate::outbox::mentions::MentionCandidate>, LarkCliError> {
        let out = self
            .run(
                &[
                    "im",
                    "+chat-members-list",
                    "--as",
                    "user",
                    "--chat-id",
                    chat_id,
                    "--member-types",
                    "user",
                    "--page-all",
                    "--json",
                ],
                None,
            )
            .await?;
        let v: Value = serde_json::from_str(&out).map_err(|e| LarkCliError::Failed {
            code: Some(0),
            output: format!("unreadable chat-members output: {e}"),
        })?;
        Ok(crate::outbox::mentions::parse_feishu_chat_members_json(&v))
    }

    fn send_args(msg: &OutboundMessage) -> Result<Vec<&str>, SendError> {
        let mut args = match (&msg.meta.reply_to, msg.channel) {
            (Some(reply_to), ChannelKind::FeishuChat | ChannelKind::FeishuDm) => {
                vec!["im", "+messages-reply", "--message-id", reply_to.as_str()]
            }
            (None, ChannelKind::FeishuChat) => {
                vec!["im", "+messages-send", "--chat-id", msg.target_ref.as_str()]
            }
            (None, ChannelKind::FeishuDm) => {
                vec!["im", "+messages-send", "--user-id", msg.target_ref.as_str()]
            }
            (_, other) => {
                return Err(SendError::Permanent(format!(
                    "sending as the owner on {other:?} is not wired yet"
                )));
            }
        };
        args.extend(["--as", "user"]);
        if msg.meta.feishu_card.is_some() {
            args.extend(["--msg-type", "interactive", "--content", "-"]);
        } else {
            args.extend(["--text", "-"]);
        }
        args.extend(["--idempotency-key", msg.idem_key.as_str(), "--json"]);
        Ok(args)
    }
}

/// Feishu error codes that mean "re-authorize" (exact codes only: a word like "scope" or "unauthorized"
/// in some other message must not park a send). 230027 is the IM "user not authorized" seen in S14.
const SCOPE_CODES: &[i64] = &[99_991_672, 99_991_679];
const EXPIRED_CODES: &[i64] = &[99_991_677];
const MISSING_CODES: &[i64] = &[230_027, 99_991_663, 99_991_668];

/// Error text → "re-authorize" problem, by the numeric codes in it.
pub fn classify_auth(err: &str) -> Option<AuthProblem> {
    let codes: Vec<i64> = err
        .split(|c: char| !c.is_ascii_digit())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse().ok())
        .collect();
    let any = |set: &[i64]| codes.iter().any(|c| set.contains(c));
    if any(SCOPE_CODES) {
        Some(AuthProblem::ScopeMissing)
    } else if any(EXPIRED_CODES) {
        Some(AuthProblem::Expired)
    } else if any(MISSING_CODES) {
        Some(AuthProblem::Missing)
    } else {
        None
    }
}

/// [`classify_auth`] plus the shell's "command not found" exit status (a wrapper script whose target
/// is gone).
fn classify_failure(code: Option<i32>, output: &str) -> Option<AuthProblem> {
    if code == Some(127) {
        return Some(AuthProblem::CliMissing);
    }
    classify_auth(output)
}

/// Failure text that means the request never left the machine.
fn looks_unsent(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    [
        "connection refused",
        "no such host",
        "dial tcp",
        "network is unreachable",
        "temporary failure in name resolution",
    ]
    .iter()
    .any(|n| e.contains(n))
}

/// `auth status --json` → state. `needs_refresh` with a live refresh token counts as ready: the next user
/// call refreshes it (the TS version learned this the hard way: treating it as not ready meant nothing ever
/// refreshed).
pub fn parse_user_auth(out: &str, now_ms: i64) -> AuthState {
    let Ok(v) = serde_json::from_str::<Value>(out) else {
        return AuthState::NotReady(AuthProblem::Missing);
    };
    let Some(u) = v.pointer("/identities/user").filter(|u| !u.is_null()) else {
        return AuthState::NotReady(AuthProblem::Missing);
    };
    let status = u.get("status").and_then(Value::as_str).unwrap_or_default();
    let refresh_alive = || {
        u.get("refreshExpiresAt")
            .or_else(|| u.get("refresh_expires_at"))
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
            .is_none_or(|t| t > now_ms)
    };
    match status {
        "ready" => AuthState::Ready,
        "needs_refresh" if refresh_alive() => AuthState::Ready,
        "needs_refresh" => AuthState::NotReady(AuthProblem::Expired),
        s if s.to_ascii_lowercase().contains("expired") => {
            AuthState::NotReady(AuthProblem::Expired)
        }
        _ => AuthState::NotReady(AuthProblem::Missing),
    }
}

/// Minimal RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) → epoch ms. Enough for the CLI's timestamps;
/// not worth a date crate.
fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut i = 19;
    let mut ms = 0;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        i = start;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let frac = s.get(start..i)?;
        let digits: String = frac.chars().chain("000".chars()).take(3).collect();
        ms = digits.parse::<i64>().ok()?;
    }
    let offset_min = match b.get(i)? {
        b'Z' | b'z' => 0,
        sign @ (b'+' | b'-') => {
            let oh = num(i + 1..i + 3)?;
            let om = num(i + 4..i + 6)?;
            let m = oh * 60 + om;
            if *sign == b'+' { m } else { -m }
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + h * 3600 + mi * 60 + se - offset_min * 60) * 1000) + ms)
}

impl Transport for LarkCli {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async move {
            if msg.identity != Identity::Owner {
                return Err(SendError::Permanent(
                    "lark-cli transport only sends as the owner".into(),
                ));
            }
            let args = Self::send_args(msg)?;
            let allow_at_all = msg.channel == ChannelKind::FeishuChat;
            let content = match msg.meta.feishu_card.as_ref() {
                Some(card) => crate::outbox::transport::feishu_card_payload_with_catalog(
                    card,
                    &msg.body,
                    &msg.resolved_mentions,
                    &msg.mention_catalog,
                    allow_at_all,
                )
                .to_string(),
                None => crate::outbox::transport::feishu_text_body_with_catalog(
                    &msg.body,
                    &msg.resolved_mentions,
                    &msg.mention_catalog,
                    allow_at_all,
                ),
            };
            match self.run(&args, Some(&content)).await {
                Ok(out) => {
                    let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
                    // Some CLI versions report API errors in a 0-exit JSON body.
                    let failed = v.get("ok").and_then(Value::as_bool) == Some(false)
                        || v.get("code")
                            .and_then(Value::as_i64)
                            .is_some_and(|c| c != 0);
                    if failed {
                        let text = self.redactor.redact(&v.to_string());
                        return Err(match classify_auth(&text) {
                            Some(problem) => SendError::Auth {
                                problem,
                                detail: truncate(&text, STDERR_KEEP),
                            },
                            None => SendError::Permanent(truncate(&text, STDERR_KEEP)),
                        });
                    }
                    // Exit 0 without a message id: maybe sent, maybe not. Never call it sent.
                    message_id_of(&v).filter(|m| !m.is_empty()).ok_or_else(|| {
                        SendError::Unknown("lark-cli answered without a message id".into())
                    })
                }
                Err(LarkCliError::Missing) => Err(SendError::Auth {
                    problem: AuthProblem::CliMissing,
                    detail: "lark-cli not installed".into(),
                }),
                Err(LarkCliError::Spawn(e)) => Err(SendError::Transient(e)),
                // Killed mid-flight: the message may be out. The idempotency key would absorb a resend for a
                // while, but the rule is simpler: never resend on doubt.
                Err(LarkCliError::Timeout) => Err(SendError::Unknown("lark-cli timed out".into())),
                Err(LarkCliError::Failed { code, output }) => {
                    Err(match classify_failure(code, &output) {
                        Some(problem) => SendError::Auth {
                            problem,
                            detail: output,
                        },
                        None if looks_unsent(&output) => SendError::Transient(output),
                        None => SendError::Permanent(output),
                    })
                }
            }
        })
    }

    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        // `--verify` talks to Feishu, which makes the CLI use (and so refresh) its token.
        Box::pin(self.user_auth(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_parses_common_shapes() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_rfc3339_ms("1970-01-01T08:00:00+08:00"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2026-12-09T00:00:00Z"),
            Some(1_796_774_400_000)
        );
        assert_eq!(parse_rfc3339_ms("nope"), None);
    }

    #[test]
    fn auth_status_rules() {
        let now = 1_796_774_400_000;
        let st = |j: &str| parse_user_auth(j, now);
        assert_eq!(
            st(r#"{"identities":{"user":{"status":"ready"}}}"#),
            AuthState::Ready
        );
        assert_eq!(
            st(
                r#"{"identities":{"user":{"status":"needs_refresh","refreshExpiresAt":"2027-01-01T00:00:00Z"}}}"#
            ),
            AuthState::Ready
        );
        assert_eq!(
            st(
                r#"{"identities":{"user":{"status":"needs_refresh","refreshExpiresAt":"2026-01-01T00:00:00Z"}}}"#
            ),
            AuthState::NotReady(AuthProblem::Expired)
        );
        assert_eq!(
            st(r#"{"identities":{"bot":{"status":"ready"}}}"#),
            AuthState::NotReady(AuthProblem::Missing)
        );
        assert_eq!(st("garbage"), AuthState::NotReady(AuthProblem::Missing));
    }

    #[test]
    fn auth_error_classes() {
        assert_eq!(
            classify_auth("access denied code=230027 user_unauthorized"),
            Some(AuthProblem::Missing)
        );
        assert_eq!(
            classify_auth("code 99991677 token expired"),
            Some(AuthProblem::Expired)
        );
        assert_eq!(
            classify_auth("99991672 lack of permission"),
            Some(AuthProblem::ScopeMissing)
        );
        assert_eq!(classify_auth("chat not found"), None);
        // Words alone do not count; only the exact codes do.
        assert_eq!(classify_auth("insufficient scope, unauthorized"), None);
        assert_eq!(classify_auth("code=2300271"), None);
        assert_eq!(
            classify_failure(Some(127), "sh: lark-cli: not found"),
            Some(AuthProblem::CliMissing)
        );
    }

    #[test]
    fn send_args_keeps_idempotency_key_and_interactive_flags_well_formed() {
        use ut_protocol::api::views::{FeishuCardSpec, OutboxMeta};

        let base = |channel: ChannelKind, reply_to: Option<&str>, card: bool| OutboundMessage {
            outbox_id: "ob_test_1".into(),
            identity: Identity::Owner,
            channel,
            target_ref: if channel == ChannelKind::FeishuDm {
                "ou_fake_user_1".into()
            } else {
                "oc_fake_chat_1".into()
            },
            meta: OutboxMeta {
                reply_to: reply_to.map(str::to_owned),
                feishu_card: card.then(|| {
                    Box::new(FeishuCardSpec {
                        header: "状态同步".into(),
                        ..Default::default()
                    })
                }),
                ..Default::default()
            },
            body: "hello".into(),
            resolved_mentions: Vec::new(),
            mention_catalog: Default::default(),
            idem_key: "mcp:abc123:v3".into(),
        };

        let chat_text = base(ChannelKind::FeishuChat, None, false);
        assert_eq!(
            LarkCli::send_args(&chat_text).unwrap(),
            vec![
                "im",
                "+messages-send",
                "--chat-id",
                "oc_fake_chat_1",
                "--as",
                "user",
                "--text",
                "-",
                "--idempotency-key",
                "mcp:abc123:v3",
                "--json",
            ]
        );

        // Regression test: interactive card must NOT split `--idempotency-key` from its value.
        let chat_card = base(ChannelKind::FeishuChat, None, true);
        assert_eq!(
            LarkCli::send_args(&chat_card).unwrap(),
            vec![
                "im",
                "+messages-send",
                "--chat-id",
                "oc_fake_chat_1",
                "--as",
                "user",
                "--msg-type",
                "interactive",
                "--content",
                "-",
                "--idempotency-key",
                "mcp:abc123:v3",
                "--json",
            ]
        );

        let reply_card = base(ChannelKind::FeishuChat, Some("om_fake_msg_9"), true);
        assert_eq!(
            LarkCli::send_args(&reply_card).unwrap(),
            vec![
                "im",
                "+messages-reply",
                "--message-id",
                "om_fake_msg_9",
                "--as",
                "user",
                "--msg-type",
                "interactive",
                "--content",
                "-",
                "--idempotency-key",
                "mcp:abc123:v3",
                "--json",
            ]
        );
    }
}
