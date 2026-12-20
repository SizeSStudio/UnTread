//! Read-only discovery of local native CLI sessions (Wave D, opt-in import).
//!
//! Strictly bounded and read-only: scans only transcript JSONL metadata under
//! `$HOME/.claude/projects/` and `$HOME/.codex/sessions/`, never reads credentials,
//! auth tokens, or `agy` private profile data (12 §2.2), and passes every extracted
//! title/snippet through [`Redactor`] before returning.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ut_protocol::api::types::AgentId;
use ut_protocol::api::views::ExternalSessionSummary;

use crate::redact::Redactor;

const MAX_FILES_WALKED: usize = 400;
const MAX_FILES_PARSED: usize = 80;
const MAX_SCAN_BYTES: u64 = 64 * 1024;
const MAX_SCAN_LINES: usize = 40;
const MAX_TITLE_CHARS: usize = 120;

/// Discovers local native CLI sessions on this node under the user's home directory.
pub fn discover_external_sessions(
    agent_filter: Option<&AgentId>,
    cwd_filter: Option<&str>,
    limit: Option<u32>,
    redactor: &Redactor,
) -> Vec<ExternalSessionSummary> {
    let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    discover_in_home(&home, agent_filter, cwd_filter, limit, redactor)
}

pub(crate) fn discover_in_home(
    home: &Path,
    agent_filter: Option<&AgentId>,
    cwd_filter: Option<&str>,
    limit: Option<u32>,
    redactor: &Redactor,
) -> Vec<ExternalSessionSummary> {
    let cap = limit.unwrap_or(30).clamp(1, 100) as usize;
    let normalized_cwd = cwd_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_path_str);

    let want_claude = agent_filter.is_none_or(|a| a.0.eq_ignore_ascii_case("claude"));
    let want_codex = agent_filter.is_none_or(|a| a.0.eq_ignore_ascii_case("codex"));

    let mut candidates: Vec<(i64, &'static str, PathBuf)> = Vec::new();
    if want_claude {
        collect_jsonl(
            &home.join(".claude").join("projects"),
            2,
            "claude",
            &mut candidates,
        );
    }
    if want_codex {
        collect_jsonl(
            &home.join(".codex").join("sessions"),
            4,
            "codex",
            &mut candidates,
        );
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));

    let mut out = Vec::new();
    for (mtime_ms, kind, path) in candidates.into_iter().take(MAX_FILES_PARSED) {
        if out.len() >= cap {
            break;
        }
        let summary = match kind {
            "claude" => parse_claude_jsonl(&path, mtime_ms, redactor),
            "codex" => parse_codex_jsonl(&path, mtime_ms, redactor),
            _ => None,
        };
        let Some(summary) = summary else {
            continue;
        };
        if let Some(ref filter) = normalized_cwd {
            let matches = summary
                .cwd
                .as_deref()
                .map(normalize_path_str)
                .is_some_and(|c| c == *filter || c.starts_with(&format!("{filter}/")));
            if !matches {
                continue;
            }
        }
        out.push(summary);
    }
    out
}

fn normalize_path_str(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    trimmed.trim_end_matches('/').to_owned()
}

fn collect_jsonl(
    root: &Path,
    max_depth: usize,
    kind: &'static str,
    out: &mut Vec<(i64, &'static str, PathBuf)>,
) {
    if out.len() >= MAX_FILES_WALKED || !root.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_FILES_WALKED {
            break;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if max_depth > 0 {
                collect_jsonl(&path, max_depth - 1, kind, out);
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        // Skip Claude subagent sidecar files (`agent-*.jsonl`).
        if kind == "claude"
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("agent-"))
        {
            continue;
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        out.push((mtime_ms, kind, path));
    }
}

fn read_prefix_lines(path: &Path) -> Vec<String> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file.take(MAX_SCAN_BYTES));
    let mut lines = Vec::new();
    for line in reader.lines().take(MAX_SCAN_LINES) {
        let Ok(line) = line else {
            break;
        };
        if !line.trim().is_empty() {
            lines.push(line);
        }
    }
    lines
}

fn sanitize_snippet(raw: &str, redactor: &Redactor) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    let redacted = redactor.redact(trimmed);
    let truncated: String = redacted.chars().take(MAX_TITLE_CHARS).collect();
    if truncated.trim().is_empty() {
        None
    } else {
        Some(truncated)
    }
}

fn extract_text_content(val: &serde_json::Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        return Some(s.to_owned());
    }
    if let Some(arr) = val.as_array() {
        for item in arr {
            if item.get("type").and_then(|t| t.as_str()) == Some("text")
                && let Some(t) = item.get("text").and_then(|t| t.as_str())
                && !t.trim().is_empty()
            {
                return Some(t.to_owned());
            }
            if item.get("type").and_then(|t| t.as_str()) == Some("input_text")
                && let Some(t) = item.get("text").and_then(|t| t.as_str())
                && !t.trim().is_empty()
            {
                return Some(t.to_owned());
            }
        }
    }
    None
}

fn parse_claude_jsonl(
    path: &Path,
    mtime_ms: i64,
    redactor: &Redactor,
) -> Option<ExternalSessionSummary> {
    let lines = read_prefix_lines(path);
    let mut session_ref = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;

    for line in &lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(sid) = v.get("sessionId").and_then(|s| s.as_str())
            && !sid.trim().is_empty()
        {
            session_ref = Some(sid.trim().to_owned());
        }
        if cwd.is_none()
            && let Some(dir) = v.get("cwd").and_then(|s| s.as_str())
            && !dir.trim().is_empty()
        {
            cwd = Some(redactor.redact(dir.trim()));
        }
        if title.is_none() && v.get("type").and_then(|t| t.as_str()) == Some("user") {
            let is_meta = v.get("isMeta").and_then(|b| b.as_bool()).unwrap_or(false);
            if !is_meta
                && let Some(content) = v.get("message").and_then(|m| m.get("content"))
                && let Some(raw) = extract_text_content(content)
            {
                title = sanitize_snippet(&raw, redactor);
            }
        }
        if session_ref.is_some() && cwd.is_some() && title.is_some() {
            break;
        }
    }

    let session_ref = session_ref.filter(|s| !s.is_empty())?;
    Some(ExternalSessionSummary {
        agent: AgentId::from("claude"),
        session_ref,
        cwd,
        title,
        updated_at: (mtime_ms > 0).then_some(mtime_ms),
        source: "claude_jsonl".into(),
        node: None,
    })
}

fn parse_codex_jsonl(
    path: &Path,
    mtime_ms: i64,
    redactor: &Redactor,
) -> Option<ExternalSessionSummary> {
    let lines = read_prefix_lines(path);
    let mut session_ref: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;

    for line in &lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        if kind == "session_meta"
            && let Some(payload) = v.get("payload")
        {
            if let Some(id) = payload.get("id").and_then(|s| s.as_str())
                && !id.trim().is_empty()
            {
                session_ref = Some(id.trim().to_owned());
            }
            if let Some(dir) = payload.get("cwd").and_then(|s| s.as_str())
                && !dir.trim().is_empty()
            {
                cwd = Some(redactor.redact(dir.trim()));
            }
        }
        if session_ref.is_none()
            && let Some(id) = v.get("session_id").and_then(|s| s.as_str())
            && !id.trim().is_empty()
        {
            session_ref = Some(id.trim().to_owned());
        }
        if title.is_none()
            && kind == "event_msg"
            && v.get("payload")
                .and_then(|p| p.get("type"))
                .and_then(|t| t.as_str())
                == Some("user_message")
            && let Some(msg) = v
                .get("payload")
                .and_then(|p| p.get("message"))
                .and_then(|s| s.as_str())
        {
            title = sanitize_snippet(msg, redactor);
        }
        if title.is_none()
            && kind == "response_item"
            && v.get("payload")
                .and_then(|p| p.get("role"))
                .and_then(|r| r.as_str())
                == Some("user")
            && let Some(content) = v.get("payload").and_then(|p| p.get("content"))
            && let Some(raw) = extract_text_content(content)
        {
            title = sanitize_snippet(&raw, redactor);
        }
        if session_ref.is_some() && cwd.is_some() && title.is_some() {
            break;
        }
    }

    let session_ref = session_ref.filter(|s| !s.is_empty())?;
    Some(ExternalSessionSummary {
        agent: AgentId::from("codex"),
        session_ref,
        cwd,
        title,
        updated_at: (mtime_ms > 0).then_some(mtime_ms),
        source: "codex_jsonl".into(),
        node: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn discovers_claude_and_codex_sessions_with_redaction_and_cwd_filter() {
        let dir = TempDir::new().unwrap();
        let claude_proj = dir.path().join(".claude/projects/-work-alpha");
        let codex_day = dir.path().join(".codex/sessions/2026/12/19");
        std::fs::create_dir_all(&claude_proj).unwrap();
        std::fs::create_dir_all(&codex_day).unwrap();

        // Write a Claude session with a secret token that MUST be redacted.
        std::fs::write(
            claude_proj.join("sess-claude-1.jsonl"),
            concat!(
                r#"{"type":"user","sessionId":"sess-claude-1","cwd":"/work/alpha","message":{"role":"user","content":"Fix auth using token super-secret-value-xyz"}}"#,
                "\n"
            ),
        )
        .unwrap();
        // Sidecar agent file must be ignored.
        std::fs::write(
            claude_proj.join("agent-sidecar.jsonl"),
            r#"{"type":"user","sessionId":"agent-sidecar","cwd":"/work/alpha","message":{"role":"user","content":"ignore me"}}"#,
        )
        .unwrap();
        // Credentials file must never be scanned.
        std::fs::write(
            dir.path().join(".claude/.credentials.json"),
            r#"{"token":"nope"}"#,
        )
        .unwrap();

        // Write a Codex session in a different repo.
        std::fs::write(
            codex_day.join("rollout-2026-12-19.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"sess-codex-9","cwd":"/work/beta"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"user_message","message":"Benchmark parser throughput"}}"#,
                "\n"
            ),
        )
        .unwrap();

        let redactor = Redactor::new().with_secret("super-secret-value-xyz");

        let all = discover_in_home(dir.path(), None, None, Some(20), &redactor);
        assert_eq!(
            all.len(),
            2,
            "sidecar and credentials must be skipped: {all:?}"
        );
        let claude = all.iter().find(|s| s.agent.0 == "claude").expect("claude");
        assert_eq!(claude.session_ref, "sess-claude-1");
        assert_eq!(claude.cwd.as_deref(), Some("/work/alpha"));
        let title = claude.title.as_deref().unwrap_or_default();
        assert!(
            !title.contains("super-secret-value-xyz"),
            "secret leaked in title: {title}"
        );
        assert!(title.contains("Fix auth"));

        let filtered = discover_in_home(dir.path(), None, Some("/work/beta"), Some(20), &redactor);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].session_ref, "sess-codex-9");
        assert_eq!(
            filtered[0].title.as_deref(),
            Some("Benchmark parser throughput")
        );
    }
}
