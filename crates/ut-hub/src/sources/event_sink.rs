//! "Single Capture, Dual Consumers" event sink for external sources.
//!
//! After `ut-kb` commits a batch of source records, every newly `added` or substantively `updated`
//! record is emitted as a compact, single-line JSON event to:
//! 1. an append-only NDJSON file (`ndjson_path`), with exclusive advisory locking on Unix and
//!    `0o600` permissions on newly created files; and/or
//! 2. an optional local 0-token router command (`hook_cmd` + `hook_args`), receiving the NDJSON
//!    batch on stdin with a bounded timeout.
//!
//! Fault-isolation rule: any I/O, spawn, exit-status, or timeout failure is logged via
//! `tracing::warn!` (never silently swallowed) and NEVER fails or rolls back the KB write.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::config::EventSinkConfig;
use crate::feishu::redact::Redactor;

/// Maximum UTF-8 byte length kept in `SinkEvent.text` so a single NDJSON line never explodes.
pub const MAX_EVENT_TEXT_BYTES: usize = 4 * 1024;
const HOOK_STDERR_KEEP: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SinkOp {
    Added,
    Updated,
}

/// Structured event emitted for each newly added or substantively updated source item.
/// Every field is always serialized (no `skip_serializing_if`) so downstream 0-token routers
/// can depend on a stable schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkEvent {
    pub source_kind: String,
    pub chat_id: String,
    pub chat_type: String,
    pub sender_id: String,
    pub sender_name: String,
    pub message_id: String,
    pub title: String,
    pub text: String,
    pub ts: String,
    pub sensitivity: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub artifact_id: Option<String>,
    pub op: SinkOp,
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes without splitting a multi-byte character.
/// Appends `…` (3 bytes) when truncated and `max_bytes >= 3`.
pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    const ELLIPSIS: &str = "…";
    if max_bytes < ELLIPSIS.len() {
        let mut end = max_bytes;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        return trimmed[..end].to_owned();
    }
    let mut end = max_bytes - ELLIPSIS.len();
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ELLIPSIS}", &trimmed[..end])
}

/// Emits `events` to every configured consumer in `cfg`.
/// Errors are logged via `tracing::warn!` and never propagated to callers.
pub(crate) fn emit_events(cfg: &EventSinkConfig, events: &[SinkEvent]) {
    if events.is_empty() || !cfg.is_active() {
        return;
    }
    let mut lines = Vec::with_capacity(events.len());
    for ev in events {
        match serde_json::to_string(ev) {
            Ok(mut line) => {
                line.push('\n');
                lines.push(line);
            }
            Err(err) => {
                tracing::warn!(
                    source_kind = %ev.source_kind,
                    artifact_id = ?ev.artifact_id,
                    error = %err,
                    "event_sink: failed to serialize sink event"
                );
            }
        }
    }
    if lines.is_empty() {
        return;
    }

    if let Some(path) = cfg
        .ndjson_path
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty())
        && let Err(err) = append_ndjson_lines(path, &lines)
    {
        tracing::warn!(
            path = %path.display(),
            events = lines.len(),
            error = %err,
            "event_sink: failed to append NDJSON events"
        );
    }

    if let Some(cmd) = cfg.normalized_hook_cmd() {
        let payload: String = lines.concat();
        if let Err(err) = run_hook(cmd, &cfg.hook_args, cfg.hook_timeout(), payload.as_bytes()) {
            let redacted = Redactor::new(Vec::<String>::new()).redact(&err);
            tracing::warn!(
                hook_cmd = %cmd,
                events = lines.len(),
                error = %redacted,
                "event_sink: hook_cmd failed"
            );
        }
    }
}

fn append_ndjson_lines(path: &Path, lines: &[String]) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    {
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
            .map_err(std::io::Error::from)?;
    }
    for line in lines {
        file.write_all(line.as_bytes())?;
    }
    file.flush()?;
    Ok(())
}

fn run_hook(
    program: &str,
    args: &[String],
    timeout: Duration,
    stdin_payload: &[u8],
) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.env_clear();
    for key in ["PATH", "HOME", "LANG", "TMPDIR"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    if std::env::var_os("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start `{program}`: {e}"))?;

    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while let Ok(n) = err_pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if buf.len() < HOOK_STDERR_KEEP {
                    let take = n.min(HOOK_STDERR_KEEP - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    if let Some(mut stdin_pipe) = child.stdin.take() {
        let write_res = stdin_pipe.write_all(stdin_payload);
        drop(stdin_pipe);
        if let Err(e) = write_res
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            let _ = child.kill();
            let _ = child.wait();
            drop(stderr_handle);
            return Err(format!("writing stdin to `{program}` failed: {e}"));
        }
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Detach stderr reader so an orphaned grandchild keeping stderr open
                    // cannot block past the configured timeout.
                    drop(stderr_handle);
                    return Err(format!("timed out after {} s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(20).min(deadline - now));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(stderr_handle);
                return Err(format!("waiting on `{program}` failed: {e}"));
            }
        }
    };

    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if status.success() {
        Ok(())
    } else {
        let tail = stderr.trim();
        if tail.is_empty() {
            Err(format!("exited with {:?}", status.code()))
        } else {
            Err(format!("exited with {:?}: {tail}", status.code()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_event(op: SinkOp) -> SinkEvent {
        SinkEvent {
            source_kind: "feishu_chat".into(),
            chat_id: "oc_test_chat_1".into(),
            chat_type: "group".into(),
            sender_id: "ou_test_user_1".into(),
            sender_name: "Alice".into(),
            message_id: "om_test_msg_1".into(),
            title: "Project sync".into(),
            text: "Hello team".into(),
            ts: "2026-12-21T08:00:00Z".into(),
            sensitivity: "standard".into(),
            domain: "work:project:harbor-roster".into(),
            entity_id: Some("ent:proj:harbor-roster".into()),
            artifact_id: Some("plugin:feishu-user-im:oc_test_chat_1:om_test_msg_1".into()),
            op,
        }
    }

    #[test]
    fn truncate_utf8_bytes_respects_char_boundaries_and_limit() {
        let ascii = "a".repeat(5000);
        let out = truncate_utf8_bytes(&ascii, MAX_EVENT_TEXT_BYTES);
        assert!(out.len() <= MAX_EVENT_TEXT_BYTES);
        assert!(out.ends_with('…'));

        let cjk = "中".repeat(2000); // 6000 bytes
        let out = truncate_utf8_bytes(&cjk, MAX_EVENT_TEXT_BYTES);
        assert!(out.len() <= MAX_EVENT_TEXT_BYTES);
        assert!(out.ends_with('…'));

        assert_eq!(truncate_utf8_bytes("short", 10), "short");
    }

    #[test]
    fn sink_event_serializes_all_required_fields() {
        let mut ev = sample_event(SinkOp::Added);
        ev.entity_id = None;
        ev.artifact_id = None;
        let val: serde_json::Value = serde_json::to_value(&ev).unwrap();
        let obj = val.as_object().unwrap();
        for key in [
            "source_kind",
            "chat_id",
            "chat_type",
            "sender_id",
            "sender_name",
            "message_id",
            "title",
            "text",
            "ts",
            "sensitivity",
            "domain",
            "entity_id",
            "artifact_id",
            "op",
        ] {
            assert!(obj.contains_key(key), "missing required key `{key}`");
        }
        assert_eq!(obj["op"], "added");
        assert!(obj["entity_id"].is_null());
        assert!(obj["artifact_id"].is_null());
    }

    #[cfg(unix)]
    #[test]
    fn emit_writes_ndjson_and_invokes_hook_independently() {
        use crate::sources::testutil::script;

        let dir = tempfile::TempDir::new().unwrap();
        let ndjson = dir.path().join("nested").join("events.ndjson");
        let hook_out = dir.path().join("hook-captured.ndjson");
        let hook = script(
            dir.path(),
            "router.sh",
            &format!("cat >> '{}'", hook_out.display()),
        );
        let cfg = EventSinkConfig {
            ndjson_path: Some(ndjson.clone()),
            hook_cmd: Some(hook),
            hook_args: Vec::new(),
            hook_timeout_secs: 5,
        };
        emit_events(&cfg, &[sample_event(SinkOp::Added), sample_event(SinkOp::Updated)]);

        let written = std::fs::read_to_string(&ndjson).unwrap();
        let lines: Vec<&str> = written.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: SinkEvent = serde_json::from_str(lines[0]).unwrap();
        let second: SinkEvent = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(first.op, SinkOp::Added);
        assert_eq!(second.op, SinkOp::Updated);

        let captured = std::fs::read_to_string(&hook_out).unwrap();
        assert_eq!(captured, written);
    }

    #[cfg(unix)]
    #[test]
    fn emit_isolates_ndjson_and_hook_failures() {
        use crate::sources::testutil::script;

        let dir = tempfile::TempDir::new().unwrap();
        // Passing a directory as ndjson_path forces open() to fail, yet hook_cmd must still run.
        let hook_out = dir.path().join("hook-ran.ndjson");
        let hook = script(
            dir.path(),
            "ok-hook.sh",
            &format!("cat > '{}'", hook_out.display()),
        );
        let cfg = EventSinkConfig {
            ndjson_path: Some(dir.path().to_path_buf()),
            hook_cmd: Some(hook),
            hook_args: Vec::new(),
            hook_timeout_secs: 5,
        };
        emit_events(&cfg, &[sample_event(SinkOp::Added)]);
        assert!(hook_out.is_file());

        // Timeout and non-zero hook failures never panic or block indefinitely.
        let slow = script(dir.path(), "slow.sh", "sleep 30");
        let slow_cfg = EventSinkConfig {
            ndjson_path: None,
            hook_cmd: Some(slow),
            hook_args: Vec::new(),
            hook_timeout_secs: 1,
        };
        let started = Instant::now();
        emit_events(&slow_cfg, &[sample_event(SinkOp::Added)]);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
