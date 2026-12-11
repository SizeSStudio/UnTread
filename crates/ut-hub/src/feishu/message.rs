//! One shape for a Feishu chat message, whether it came live (`im.message.receive_v1`) or from
//! `GET /im/v1/messages` during backfill, plus rendering its `content` JSON into readable text.
//!
//! Rendered text names people by display name, never by `ou_…` (12 §6 acceptance 2); the internal ids
//! stay in the struct's `*_id` fields and only ever reach `*_ref` columns.

use serde::Deserialize;
use serde_json::Value;

use crate::feishu::event::{ImMessageReceiveV1, MessageMention};

/// Feishu's key for「@所有人」(`@_all` in the content; the mention, when listed, has no open id). Stored
/// as is in `messages.mention_refs` as a reserved value: triage treats it like an @ of the owner.
pub const MENTION_ALL: &str = "@_all";

/// A mentioned user: placeholder key in the text (`@_user_1`), id if Feishu gave one, display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    pub key: String,
    pub open_id: Option<String>,
    pub name: String,
}

/// Normalized chat message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingMessage {
    pub message_id: String,
    pub chat_id: String,
    /// `p2p` | `group` | … ; `None` when backfill could not tell.
    pub chat_type: Option<String>,
    /// Topic id (`omt_…`) when the message is in a topic; not a message id.
    pub thread_id: Option<String>,
    /// Root of the reply chain (a message id), kept apart from the topic id: triage needs both.
    pub root_id: Option<String>,
    /// The message this one directly replies to.
    pub parent_id: Option<String>,
    /// `open_id` for users, `app_id` for apps; `None` when Feishu omitted it.
    pub sender_id: Option<String>,
    /// `user` | `app` | …
    pub sender_type: String,
    pub create_time_ms: i64,
    pub msg_type: String,
    pub content: String,
    pub mentions: Vec<Mention>,
}

impl IncomingMessage {
    pub fn from_event(ev: &ImMessageReceiveV1) -> Self {
        let m = &ev.message;
        Self {
            message_id: m.message_id.clone(),
            chat_id: m.chat_id.clone(),
            chat_type: Some(m.chat_type.clone()),
            thread_id: m.thread_id.clone(),
            root_id: m.root_id.clone(),
            parent_id: m.parent_id.clone(),
            sender_id: ev
                .sender
                .sender_id
                .as_ref()
                .and_then(|u| u.open_id.clone().or_else(|| u.user_id.clone())),
            sender_type: ev.sender.sender_type.clone(),
            create_time_ms: m.create_time.parse().unwrap_or(0),
            msg_type: m.message_type.clone(),
            content: m.content.clone(),
            mentions: m.mentions.iter().map(event_mention).collect(),
        }
    }

    /// `chat_type` is not in the history API; the caller fills it from what it already knows.
    pub fn from_history(item: &HistoryMessage, chat_type: Option<String>) -> Self {
        Self {
            message_id: item.message_id.clone(),
            chat_id: item.chat_id.clone(),
            chat_type,
            thread_id: item.thread_id.clone(),
            root_id: item.root_id.clone(),
            parent_id: item.parent_id.clone(),
            sender_id: item.sender.id.clone(),
            sender_type: item.sender.sender_type.clone(),
            create_time_ms: item.create_time.parse().unwrap_or(0),
            msg_type: item.msg_type.clone(),
            content: item.body.content.clone(),
            mentions: item
                .mentions
                .iter()
                .map(|m| Mention {
                    key: m.key.clone(),
                    open_id: (m.id_type.as_deref().unwrap_or("open_id") == "open_id")
                        .then(|| m.id.clone())
                        .flatten(),
                    name: m.name.clone(),
                })
                .collect(),
        }
    }

    /// Text shown to people and indexed for search.
    pub fn text(&self) -> String {
        render_content(&self.msg_type, &self.content, &self.mentions)
    }
}

fn event_mention(m: &MessageMention) -> Mention {
    Mention {
        key: m.key.clone(),
        open_id: m.id.open_id.clone(),
        name: m.name.clone(),
    }
}

/// One item of `GET /open-apis/im/v1/messages` (only the fields we use; unknown ones ignored).
#[derive(Debug, Clone, Deserialize)]
pub struct HistoryMessage {
    pub message_id: String,
    #[serde(default)]
    pub root_id: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub msg_type: String,
    pub create_time: String,
    #[serde(default, deserialize_with = "crate::feishu::null_as_default")]
    pub deleted: bool,
    /// Empty when the item leaves it out; the backfill fills in the chat it asked for.
    #[serde(default, deserialize_with = "crate::feishu::null_as_default")]
    pub chat_id: String,
    pub sender: HistorySender,
    #[serde(default)]
    pub body: HistoryBody,
    #[serde(default, deserialize_with = "crate::feishu::null_as_default")]
    pub mentions: Vec<HistoryMention>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HistorySender {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub id_type: Option<String>,
    #[serde(default)]
    pub sender_type: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistoryBody {
    #[serde(default)]
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HistoryMention {
    pub key: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub id_type: Option<String>,
    #[serde(default)]
    pub name: String,
}

/// Renders a message `content` JSON into plain text. Mention placeholders become `@name`; non-text
/// messages become a short bracketed label so a reader knows something was there.
pub fn render_content(msg_type: &str, content: &str, mentions: &[Mention]) -> String {
    let parsed: Option<Value> = serde_json::from_str(content).ok();
    let body = match (msg_type, parsed.as_ref()) {
        ("text", Some(v)) => v["text"].as_str().unwrap_or_default().to_owned(),
        // Malformed content: show what came rather than nothing.
        ("text", None) => content.to_owned(),
        ("post", Some(v)) => render_post(v),
        ("image", _) => "[图片]".to_owned(),
        ("file", v) => labelled("[文件]", v.and_then(|v| v["file_name"].as_str())),
        ("media", v) => labelled("[视频]", v.and_then(|v| v["file_name"].as_str())),
        ("audio", _) => "[语音]".to_owned(),
        ("sticker", _) => "[表情]".to_owned(),
        ("interactive", _) => "[卡片]".to_owned(),
        ("share_chat", _) => "[群名片]".to_owned(),
        ("share_user", _) => "[个人名片]".to_owned(),
        ("merge_forward", _) => "[合并转发]".to_owned(),
        ("system", _) => "[系统消息]".to_owned(),
        (other, _) => format!("[{other}]"),
    };
    replace_mentions(body, mentions)
}

fn labelled(label: &str, name: Option<&str>) -> String {
    match name {
        Some(n) if !n.is_empty() => format!("{label} {n}"),
        _ => label.to_owned(),
    }
}

/// Live events carry `{title, content}`; history may wrap it per locale (`{"zh_cn": {...}}`).
fn render_post(v: &Value) -> String {
    let post = if v.get("content").is_some() {
        v
    } else {
        match v
            .as_object()
            .and_then(|o| o.values().find(|x| x.get("content").is_some()))
        {
            Some(inner) => inner,
            None => return String::new(),
        }
    };
    let mut lines = Vec::new();
    if let Some(t) = post["title"].as_str().filter(|t| !t.is_empty()) {
        lines.push(t.to_owned());
    }
    for para in post["content"].as_array().into_iter().flatten() {
        let mut line = String::new();
        for el in para.as_array().into_iter().flatten() {
            match el["tag"].as_str().unwrap_or_default() {
                "text" | "md" | "code_block" => line.push_str(el["text"].as_str().unwrap_or("")),
                "a" => line.push_str(el["text"].as_str().unwrap_or("")),
                // Name only: `user_id` here is an internal id.
                "at" => {
                    let name = el["user_name"].as_str().unwrap_or("");
                    if name.is_empty() {
                        line.push_str("@某人");
                    } else {
                        line.push('@');
                        line.push_str(name);
                    }
                }
                "img" => line.push_str("[图片]"),
                "media" => line.push_str("[视频]"),
                "emotion" => line.push_str("[表情]"),
                "hr" => line.push_str("---"),
                _ => {}
            }
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn replace_mentions(mut text: String, mentions: &[Mention]) -> String {
    // Longest key first so `@_user_10` is not eaten by `@_user_1`.
    let mut sorted: Vec<&Mention> = mentions.iter().collect();
    sorted.sort_by_key(|m| std::cmp::Reverse(m.key.len()));
    for m in sorted {
        if m.key.is_empty() {
            continue;
        }
        let name = if m.name.is_empty() { "某人" } else { &m.name };
        text = text.replace(&m.key, &format!("@{name}"));
    }
    text.replace("@_all", "@所有人")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mention(key: &str, name: &str) -> Mention {
        Mention {
            key: key.into(),
            open_id: Some(format!("ou_fake_{name}")),
            name: name.into(),
        }
    }

    #[test]
    fn text_mentions_become_names() {
        let ms = [mention("@_user_1", "Alex"), mention("@_user_10", "Bailey")];
        let out = render_content(
            "text",
            r#"{"text":"@_user_1 和 @_user_10 看下，@_all"}"#,
            &ms,
        );
        assert_eq!(out, "@Alex 和 @Bailey 看下，@所有人");
        assert!(!out.contains("ou_"));
    }

    #[test]
    fn post_direct_and_locale_wrapped() {
        let direct = r#"{"title":"周报","content":[[{"tag":"text","text":"进展 "},{"tag":"at","user_id":"ou_fake_x","user_name":"Alex"}],[{"tag":"a","text":"链接","href":"https://example.invalid"},{"tag":"img","image_key":"img_x"}]]}"#;
        assert_eq!(
            render_content("post", direct, &[]),
            "周报\n进展 @Alex\n链接[图片]"
        );
        let wrapped = r#"{"zh_cn":{"title":"","content":[[{"tag":"text","text":"你好"}]]}}"#;
        assert_eq!(render_content("post", wrapped, &[]), "你好");
    }

    #[test]
    fn non_text_labels() {
        assert_eq!(
            render_content("image", r#"{"image_key":"k"}"#, &[]),
            "[图片]"
        );
        assert_eq!(
            render_content("file", r#"{"file_name":"a.pdf"}"#, &[]),
            "[文件] a.pdf"
        );
        assert_eq!(render_content("hongbao", "{}", &[]), "[hongbao]");
        assert_eq!(render_content("text", "not json", &[]), "not json");
    }
}
