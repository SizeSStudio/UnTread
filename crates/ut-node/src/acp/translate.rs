//! Translates raw ACP `session/update` notifications into wire [`AgentEvent`]s (12 §7, `ut-protocol::node`).
//!
//! Raw SDK types never cross `/node/v1`; this module normalizes updates into ordered, redacted
//! `AgentEvent` values. Streaming text chunks pass through a cross-chunk redaction buffer so
//! secrets split across chunk boundaries never leak, and tool summaries/diffs are redacted BEFORE
//! truncation so a truncated secret prefix cannot slip past pattern matching.

use serde_json::Value;
use ut_protocol::api::views::{DiffFileStat, DiffPayload, FileLocation};
use ut_protocol::node::{AgentEvent, PlanEntry, ToolStatus};

use crate::redact::Redactor;

/// Per-turn state for assigning stable `item` IDs across streamed chunks and buffering
/// cross-chunk secret prefixes.
#[derive(Debug, Default)]
pub struct TurnTranslator {
    seq: u32,
    active_message_item: Option<String>,
    active_message_text: String,
    msg_pending: String,
    active_thought_item: Option<String>,
    thought_pending: String,
    /// Last explicit turn usage seen in a `usage_update` (never derived from context `used`).
    /// Emitted once at turn end only if the `session/prompt` response carried no `usage`.
    fallback_usage: Option<(Option<u64>, Option<u64>, Option<f64>)>,
    /// Last context occupancy / command list sent this turn: agents repeat them, the hub needs changes.
    last_context: Option<(Option<u64>, Option<u64>)>,
    last_commands: Option<Vec<String>>,
}

impl TurnTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_item(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}-{}", self.seq)
    }

    /// Translate one ACP `session/update` `update` object into zero or more redacted [`AgentEvent`]s.
    pub fn translate(&mut self, update: &Value, redactor: &Redactor) -> Vec<AgentEvent> {
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut events = Vec::new();

        match kind {
            "agent_message_chunk" => {
                if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                    self.flush_thought(redactor, &mut events);
                    let item = match &self.active_message_item {
                        Some(id) => id.clone(),
                        None => {
                            let id = self.next_item("msg");
                            self.active_message_item = Some(id.clone());
                            self.active_message_text.clear();
                            self.msg_pending.clear();
                            id
                        }
                    };
                    self.msg_pending.push_str(text);
                    let safe = redactor.safe_flush_len(&self.msg_pending);
                    if safe > 0 {
                        let head = redactor.redact(&self.msg_pending[..safe]);
                        self.msg_pending.drain(..safe);
                        self.active_message_text.push_str(&head);
                        events.push(AgentEvent::MessageChunk { item, text: head });
                    }
                }
            }
            "agent_thought_chunk" => {
                if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                    let item = match &self.active_thought_item {
                        Some(id) => id.clone(),
                        None => {
                            let id = self.next_item("th");
                            self.active_thought_item = Some(id.clone());
                            self.thought_pending.clear();
                            id
                        }
                    };
                    self.thought_pending.push_str(text);
                    let safe = redactor.safe_flush_len(&self.thought_pending);
                    if safe > 0 {
                        let head = redactor.redact(&self.thought_pending[..safe]);
                        self.thought_pending.drain(..safe);
                        events.push(AgentEvent::ThoughtChunk { item, text: head });
                    }
                }
            }
            "tool_call" => {
                self.flush_thought(redactor, &mut events);
                self.flush_message(redactor, &mut events);
                let item = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| self.next_item("tc"));
                let title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let kind = update
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                // Redact BEFORE truncating so a secret straddling the 512-byte cutoff cannot leak its prefix.
                let input_summary = update.get("rawInput").and_then(|v| match v {
                    Value::Null => None,
                    Value::String(s) => Some(truncate(&redactor.redact(s), 512)),
                    other => Some(truncate(&redactor.redact(&other.to_string()), 512)),
                });
                let locations = parse_locations(update.get("locations"));
                events.push(AgentEvent::ToolCall {
                    item,
                    title,
                    kind,
                    input_summary,
                    locations,
                });
            }
            "tool_call_update" => {
                let item = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| self.next_item("tc"));
                let status = parse_tool_status(update.get("status").and_then(Value::as_str));
                let output_summary = extract_tool_output(update, redactor);
                let diff = extract_tool_diff(update, redactor);
                events.push(AgentEvent::ToolUpdate {
                    item,
                    status,
                    output_summary,
                    diff,
                });
            }
            "plan" => {
                let entries = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| {
                                let content = e.get("content")?.as_str()?.to_string();
                                let status = e
                                    .get("status")
                                    .and_then(Value::as_str)
                                    .unwrap_or("pending")
                                    .to_string();
                                Some(PlanEntry { content, status })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if !entries.is_empty() {
                    events.push(AgentEvent::Plan { entries });
                }
            }
            "usage_update" => {
                // `used` is cumulative context occupancy (tracked by `Lane::track` for §4.7 rollover),
                // NOT per-turn `input_tokens`. Record only explicit per-turn fields and emit at most
                // once at turn end so usage is never double-counted with the `session/prompt` response.
                let input_tokens = update.get("inputTokens").and_then(Value::as_u64);
                let output_tokens = update.get("outputTokens").and_then(Value::as_u64);
                let cost_usd = update
                    .pointer("/cost/amount")
                    .or_else(|| update.get("costUsd"))
                    .and_then(Value::as_f64);
                if input_tokens.is_some() || output_tokens.is_some() || cost_usd.is_some() {
                    self.fallback_usage = Some((input_tokens, output_tokens, cost_usd));
                }
                // Context occupancy goes up as its own `Usage` with only `used` / `size` set, so the
                // hub never books it as spend.
                let used = update.get("used").and_then(Value::as_u64);
                let size = update.get("size").and_then(Value::as_u64);
                if (used.is_some() || size.is_some()) && self.last_context != Some((used, size)) {
                    self.last_context = Some((used, size));
                    events.push(AgentEvent::Usage {
                        input_tokens: None,
                        output_tokens: None,
                        cost_usd: None,
                        used,
                        size,
                    });
                }
            }
            "available_commands_update" => {
                if let Some(list) = update.get("availableCommands").and_then(Value::as_array) {
                    let commands: Vec<String> = list
                        .iter()
                        .filter_map(|c| c.get("name").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect();
                    if self.last_commands.as_ref() != Some(&commands) {
                        self.last_commands = Some(commands.clone());
                        events.push(AgentEvent::Commands { commands });
                    }
                }
            }
            _ => {}
        }

        for ev in &mut events {
            redactor.redact_event(ev);
        }
        events
    }

    /// Flush any buffered chunks and open assistant message at the end of a turn.
    pub fn finish(&mut self, redactor: &Redactor) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        self.flush_thought(redactor, &mut events);
        self.flush_message(redactor, &mut events);
        for ev in &mut events {
            redactor.redact_event(ev);
        }
        events
    }

    /// Take the fallback `AgentEvent::Usage` captured from `usage_update` (explicit turn fields only)
    /// for turns whose `session/prompt` response did not carry a `usage` object.
    pub fn take_fallback_usage(&mut self) -> Option<AgentEvent> {
        let (input_tokens, output_tokens, cost_usd) = self.fallback_usage.take()?;
        Some(AgentEvent::Usage {
            input_tokens,
            output_tokens,
            cost_usd,
            used: None,
            size: None,
        })
    }

    fn flush_thought(&mut self, redactor: &Redactor, out: &mut Vec<AgentEvent>) {
        if let Some(item) = self.active_thought_item.take()
            && !self.thought_pending.is_empty()
        {
            let tail = redactor.redact(&std::mem::take(&mut self.thought_pending));
            out.push(AgentEvent::ThoughtChunk { item, text: tail });
        }
        self.thought_pending.clear();
    }

    fn flush_message(&mut self, redactor: &Redactor, out: &mut Vec<AgentEvent>) {
        if let Some(item) = self.active_message_item.take() {
            if !self.msg_pending.is_empty() {
                let tail = redactor.redact(&std::mem::take(&mut self.msg_pending));
                self.active_message_text.push_str(&tail);
                out.push(AgentEvent::MessageChunk {
                    item: item.clone(),
                    text: tail,
                });
            }
            let text = std::mem::take(&mut self.active_message_text);
            out.push(AgentEvent::MessageDone { item, text });
        }
        self.msg_pending.clear();
    }
}

fn parse_tool_status(raw: Option<&str>) -> ToolStatus {
    match raw {
        Some("pending") => ToolStatus::Pending,
        Some("in_progress" | "running") => ToolStatus::Running,
        Some("completed" | "done" | "ok") => ToolStatus::Completed,
        Some("failed" | "error" | "cancelled") => ToolStatus::Failed,
        _ => ToolStatus::Running,
    }
}

fn parse_locations(v: Option<&Value>) -> Vec<FileLocation> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|loc| {
                    let path = loc.get("path")?.as_str()?.to_string();
                    let line = loc
                        .get("line")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok());
                    Some(FileLocation { path, line })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_tool_output(update: &Value, redactor: &Redactor) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        return match raw {
            Value::Null => None,
            Value::String(s) => Some(truncate(&redactor.redact(s), 1024)),
            other => Some(truncate(&redactor.redact(&other.to_string()), 1024)),
        };
    }
    if let Some(arr) = update.get("content").and_then(Value::as_array) {
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|c| {
                c.pointer("/content/text")
                    .or_else(|| c.get("text"))
                    .and_then(Value::as_str)
            })
            .collect();
        if !parts.is_empty() {
            return Some(truncate(&redactor.redact(&parts.join("\n")), 1024));
        }
    }
    None
}

fn extract_tool_diff(update: &Value, redactor: &Redactor) -> Option<DiffPayload> {
    let arr = update.get("content").and_then(Value::as_array)?;
    let mut files = Vec::new();
    let mut unified_parts = Vec::new();
    for item in arr {
        if item.get("type").and_then(Value::as_str) != Some("diff") {
            continue;
        }
        let path = item
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let old_text = item.get("oldText").and_then(Value::as_str).unwrap_or("");
        let new_text = item.get("newText").and_then(Value::as_str).unwrap_or("");
        let removed = old_text.lines().count() as u32;
        let added = new_text.lines().count() as u32;
        files.push(DiffFileStat {
            path: path.clone(),
            added,
            removed,
        });
        unified_parts.push(format!(
            "--- a/{path}\n+++ b/{path}\n-{old_text}\n+{new_text}"
        ));
    }
    if files.is_empty() {
        return None;
    }
    let redacted_unified = redactor.redact(&unified_parts.join("\n"));
    Some(DiffPayload {
        files,
        unified: Some(truncate(&redacted_unified, 16 * 1024)),
        blob: None,
    })
}

fn truncate(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn translates_chunks_tool_calls_plan_and_finishes_message() {
        let r = Redactor::new().with_secret("topsecret99");
        let mut tr = TurnTranslator::new();

        let mut all = Vec::new();
        all.extend(tr.translate(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hello "}}),
            &r,
        ));
        all.extend(tr.translate(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "topsecret99"}}),
            &r,
        ));
        all.extend(tr.translate(
            &json!({"sessionUpdate": "tool_call", "toolCallId": "tc-1", "title": "Read file", "kind": "read", "locations": [{"path": "src/lib.rs", "line": 12}]}),
            &r,
        ));

        let streamed: String = all
            .iter()
            .filter_map(|e| match e {
                AgentEvent::MessageChunk { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "hello [REDACTED]");
        assert!(all.iter().any(|e| matches!(
            e,
            AgentEvent::MessageDone { text, .. } if text == "hello [REDACTED]"
        )));
        assert!(all.iter().any(|e| matches!(
            e,
            AgentEvent::ToolCall { item, title, kind, locations, .. }
                if item == "tc-1" && title == "Read file" && kind.as_deref() == Some("read") && locations.len() == 1
        )));

        let e4 = tr.translate(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "tc-1", "status": "completed", "rawOutput": "ok"}),
            &r,
        );
        assert!(matches!(
            &e4[0],
            AgentEvent::ToolUpdate { item, status: ToolStatus::Completed, output_summary: Some(s), .. }
                if item == "tc-1" && s == "ok"
        ));

        let e5 = tr.translate(
            &json!({"sessionUpdate": "plan", "entries": [{"content": "step 1", "status": "in_progress"}]}),
            &r,
        );
        assert!(matches!(&e5[0], AgentEvent::Plan { entries } if entries.len() == 1));
    }

    #[test]
    fn cross_chunk_redaction_and_redact_before_truncate_never_leak_prefixes() {
        let secret = ["sk", "ant", "api03-abcdefghij1234567890"].join("-");
        let r = Redactor::new().with_secret("bridge-tok-8888");
        let mut tr = TurnTranslator::new();

        // 1. Secret split across two streaming chunks (both prefixed token and registered literal).
        let (secret_head, secret_tail) = secret.split_at(17);
        let mut emitted = Vec::new();
        emitted.extend(tr.translate(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": format!("val={secret_head}")}}),
            &r,
        ));
        emitted.extend(tr.translate(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": format!("{secret_tail} and bridge-tok-")}}),
            &r,
        ));
        emitted.extend(tr.translate(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "8888 ok"}}),
            &r,
        ));
        emitted.extend(tr.finish(&r));

        let pfx_check = ["sk", "ant", ""].join("-");
        for ev in &emitted {
            let wire = serde_json::to_string(ev).unwrap();
            assert!(!wire.contains(&pfx_check), "leaked prefix: {wire}");
            assert!(!wire.contains("abcdefghij"), "leaked body: {wire}");
            assert!(!wire.contains("bridge-tok"), "leaked literal: {wire}");
        }
        assert!(emitted.iter().any(|e| matches!(
            e,
            AgentEvent::MessageDone { text, .. } if text == "val=[REDACTED] and [REDACTED] ok"
        )));

        // 2. Secret straddling the 512-byte tool input cutoff must be redacted BEFORE truncation.
        let mut long_input = "a".repeat(504);
        long_input.push(' ');
        long_input.push_str(&secret);
        let tc = tr.translate(
            &json!({"sessionUpdate": "tool_call", "toolCallId": "tc-2", "title": "run", "rawInput": long_input}),
            &r,
        );
        match &tc[0] {
            AgentEvent::ToolCall {
                input_summary: Some(s),
                ..
            } => {
                assert!(!s.contains("sk-ant"), "truncated secret prefix leaked: {s}");
            }
            other => panic!("unexpected {other:?}"),
        }

        // 3. `usage_update` with only `used`/`size` must NOT fabricate `input_tokens`: it goes up as
        // context occupancy only, once per change.
        let u = tr.translate(
            &json!({"sessionUpdate": "usage_update", "used": 9999, "size": 100000}),
            &r,
        );
        assert_eq!(
            u,
            vec![AgentEvent::Usage {
                input_tokens: None,
                output_tokens: None,
                cost_usd: None,
                used: Some(9999),
                size: Some(100000),
            }]
        );
        assert!(tr.take_fallback_usage().is_none());
        let again = tr.translate(
            &json!({"sessionUpdate": "usage_update", "used": 9999, "size": 100000}),
            &r,
        );
        assert!(again.is_empty(), "unchanged occupancy is not re-sent");

        // 4. `available_commands_update` → `Commands` (names only), once per change.
        let upd = json!({"sessionUpdate": "available_commands_update",
            "availableCommands": [{"name": "compact", "description": "x"}, {"name": "review"}]});
        assert_eq!(
            tr.translate(&upd, &r),
            vec![AgentEvent::Commands {
                commands: vec!["compact".into(), "review".into()]
            }]
        );
        assert!(tr.translate(&upd, &r).is_empty());
    }
}
