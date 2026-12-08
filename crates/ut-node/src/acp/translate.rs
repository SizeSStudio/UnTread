//! Translates raw ACP `session/update` notifications into wire [`AgentEvent`]s (12 §7, `ut-protocol::node`).
//!
//! Raw SDK types never cross `/node/v1`; this module normalizes updates into ordered, redacted
//! `AgentEvent` values.

use serde_json::Value;
use ut_protocol::api::views::{DiffFileStat, DiffPayload, FileLocation};
use ut_protocol::node::{AgentEvent, PlanEntry, ToolStatus};

use crate::redact::Redactor;

/// Per-turn state for assigning stable `item` IDs across streamed chunks.
#[derive(Debug, Default)]
pub struct TurnTranslator {
    seq: u32,
    active_message_item: Option<String>,
    active_message_text: String,
    active_thought_item: Option<String>,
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
                    let item = match &self.active_message_item {
                        Some(id) => id.clone(),
                        None => {
                            let id = self.next_item("msg");
                            self.active_message_item = Some(id.clone());
                            self.active_message_text.clear();
                            id
                        }
                    };
                    self.active_message_text.push_str(text);
                    events.push(AgentEvent::MessageChunk {
                        item,
                        text: text.to_string(),
                    });
                }
            }
            "agent_thought_chunk" => {
                if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                    let item = match &self.active_thought_item {
                        Some(id) => id.clone(),
                        None => {
                            let id = self.next_item("th");
                            self.active_thought_item = Some(id.clone());
                            id
                        }
                    };
                    events.push(AgentEvent::ThoughtChunk {
                        item,
                        text: text.to_string(),
                    });
                }
            }
            "tool_call" => {
                self.flush_message(&mut events);
                self.active_thought_item = None;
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
                let input_summary = update.get("rawInput").and_then(|v| match v {
                    Value::Null => None,
                    Value::String(s) => Some(truncate(s, 512)),
                    other => Some(truncate(&other.to_string(), 512)),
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
                let output_summary = extract_tool_output(update);
                let diff = extract_tool_diff(update);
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
                let input_tokens = update
                    .get("inputTokens")
                    .or_else(|| update.get("used"))
                    .and_then(Value::as_u64);
                let output_tokens = update.get("outputTokens").and_then(Value::as_u64);
                let cost_usd = update
                    .pointer("/cost/amount")
                    .or_else(|| update.get("costUsd"))
                    .and_then(Value::as_f64);
                if input_tokens.is_some() || output_tokens.is_some() || cost_usd.is_some() {
                    events.push(AgentEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cost_usd,
                    });
                }
            }
            _ => {}
        }

        for ev in &mut events {
            redactor.redact_event(ev);
        }
        events
    }

    /// Flush any open assistant message at the end of a turn as `AgentEvent::MessageDone`.
    pub fn finish(&mut self, redactor: &Redactor) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        self.flush_message(&mut events);
        self.active_thought_item = None;
        for ev in &mut events {
            redactor.redact_event(ev);
        }
        events
    }

    fn flush_message(&mut self, out: &mut Vec<AgentEvent>) {
        if let Some(item) = self.active_message_item.take() {
            let text = std::mem::take(&mut self.active_message_text);
            out.push(AgentEvent::MessageDone { item, text });
        }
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

fn extract_tool_output(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        return match raw {
            Value::Null => None,
            Value::String(s) => Some(truncate(s, 1024)),
            other => Some(truncate(&other.to_string(), 1024)),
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
            return Some(truncate(&parts.join("\n"), 1024));
        }
    }
    None
}

fn extract_tool_diff(update: &Value) -> Option<DiffPayload> {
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
    Some(DiffPayload {
        files,
        unified: Some(truncate(&unified_parts.join("\n"), 16 * 1024)),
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

        let e1 = tr.translate(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hello "}}),
            &r,
        );
        let e2 = tr.translate(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "topsecret99"}}),
            &r,
        );
        assert_eq!(e1.len(), 1);
        assert_eq!(e2.len(), 1);
        let item_id = match (&e1[0], &e2[0]) {
            (
                AgentEvent::MessageChunk { item: i1, text: t1 },
                AgentEvent::MessageChunk { item: i2, text: t2 },
            ) => {
                assert_eq!(i1, i2);
                assert_eq!(t1, "hello ");
                assert_eq!(t2, "[REDACTED]");
                i1.clone()
            }
            other => panic!("{other:?}"),
        };

        let e3 = tr.translate(
            &json!({"sessionUpdate": "tool_call", "toolCallId": "tc-1", "title": "Read file", "kind": "read", "locations": [{"path": "src/lib.rs", "line": 12}]}),
            &r,
        );
        assert_eq!(e3.len(), 2);
        assert!(matches!(
            &e3[0],
            AgentEvent::MessageDone { item, text } if item == &item_id && text == "hello [REDACTED]"
        ));
        assert!(matches!(
            &e3[1],
            AgentEvent::ToolCall { item, title, kind, locations, .. }
                if item == "tc-1" && title == "Read file" && kind.as_deref() == Some("read") && locations.len() == 1
        ));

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
}
