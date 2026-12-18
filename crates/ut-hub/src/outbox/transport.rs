//! How an approved row leaves the hub. Owner identity → `lark-cli --as user` (the user login lives only on
//! the hub, 12 §3.1); bot identity → OpenAPI with the app's tenant token. Tests plug in a fake.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use ut_protocol::api::views::{ChannelKind, FeishuCardSpec, Identity, OutboxMeta};

use crate::feishu::openapi::{ApiCallError, BoxFut, OpenApi};
use crate::outbox::mentions::{
    MentionCatalog, MentionRenderMode, is_valid_mention_target, render_feishu_text,
    replace_mentions_inline,
};

/// A verified Feishu mention resolved on the hub from `OutboxMeta.mentions`
/// (human display name → `ou_...`, or `"all"` in group chats).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMention {
    pub display: String,
    pub open_id: String,
}

/// One message to deliver, snapshotted from the row when it was claimed.
#[derive(Debug, Clone)]
pub struct OutboundMessage {
    pub outbox_id: String,
    pub identity: Identity,
    pub channel: ChannelKind,
    pub target_ref: String,
    pub meta: OutboxMeta,
    pub body: String,
    /// Verified Feishu `@mention` bindings resolved inside `ut-hub` at claim time.
    pub resolved_mentions: Vec<ResolvedMention>,
    /// Two-tier candidate catalog (target chat members first, then known contacts) used by the
    /// Feishu outbound renderer to resolve inline `@DisplayName` mentions automatically.
    pub mention_catalog: MentionCatalog,
    /// Channel-side idempotency key (≤ 50 chars, [`super::channel_idem_key`]), the same on every retry.
    pub idem_key: String,
}

/// Why the owner identity cannot send right now (`outbox.error_json.reason` = `awaiting_auth:<code>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthProblem {
    /// `lark-cli` is not installed on the hub.
    CliMissing,
    /// No user login.
    Missing,
    /// Login (refresh token) expired.
    Expired,
    /// Logged in, but the token lacks a scope this send needs.
    ScopeMissing,
    /// `gh` / `glab` CLI is not installed on the hub.
    GitCliMissing,
    /// GitHub / GitLab CLI login is missing or expired.
    GitAuthExpired,
}

impl AuthProblem {
    pub fn code(self) -> &'static str {
        match self {
            Self::CliMissing => "lark_cli_missing",
            Self::Missing => "user_auth_missing",
            Self::Expired => "user_auth_expired",
            Self::ScopeMissing => "user_scope_missing",
            Self::GitCliMissing => "git_cli_missing",
            Self::GitAuthExpired => "git_auth_expired",
        }
    }

    /// Can the hub fix it by itself (refresh the login)? A missing scope or a missing CLI needs the
    /// owner; retrying those automatically only re-sends into the same refusal.
    pub fn renewable(self) -> bool {
        matches!(self, Self::Missing | Self::Expired)
    }

    /// One line for the owner: what to do, not what broke.
    pub fn hint(self) -> &'static str {
        match self {
            Self::CliMissing => "主上没装 lark-cli：装好并以主账号登录后会自动补发",
            Self::Missing => "飞书个人身份没登录：在主上运行 lark-cli auth login，登录后自动补发",
            Self::Expired => "飞书个人身份授权过期：重新授权（lark-cli auth login）后自动补发",
            Self::ScopeMissing => "飞书个人身份缺发消息权限：重新授权并勾选消息权限后自动补发",
            Self::GitCliMissing => "主上没装 gh / glab CLI：安装并完成后重新登录即可补发评论",
            Self::GitAuthExpired => "GitHub / GitLab CLI 登录已失效：在主上重新登录后点击重试",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// Nothing was sent; send again after auth comes back (status `awaiting_auth`, not counted as an attempt).
    #[error("auth: {problem:?}: {detail}")]
    Auth {
        problem: AuthProblem,
        detail: String,
    },
    /// Nothing was sent; safe to retry later.
    #[error("transient: {0}")]
    Transient(String),
    /// Will not work by retrying (bad target, unsupported channel, content refused).
    #[error("permanent: {0}")]
    Permanent(String),
    /// May have been sent. Never retried automatically (status `unknown`).
    #[error("unknown outcome: {0}")]
    Unknown(String),
}

impl SendError {
    /// Class code for events and `error_json` (the detail text only goes to the log).
    pub fn class(&self) -> &'static str {
        match self {
            Self::Auth { problem, .. } => problem.code(),
            Self::Transient(_) => "send_transient",
            Self::Permanent(_) => "send_refused",
            Self::Unknown(_) => "send_outcome_unknown",
        }
    }

    /// Fixed hint for the owner, per class.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Auth { problem, .. } => problem.hint(),
            Self::Transient(_) => "暂时发不出去（网络或对方限流），没有发出；稍后可在客户端重试",
            Self::Permanent(_) => "对方拒收（目标不存在、机器人不在群里或没权限），没有发出",
            Self::Unknown(_) => "可能已发出；请到目标处确认，确认没发出再手动重试",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthState {
    Ready,
    NotReady(AuthProblem),
}

pub trait Transport: Send + Sync {
    /// Delivers `msg`; `Ok` carries the channel's message ref.
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>>;

    /// Self-check and renew the identity's authorization if it can be done without the owner (refresh
    /// token still valid). Called before a row waiting on auth is retried.
    fn renew<'a>(&'a self, identity: Identity) -> BoxFut<'a, AuthState>;
}

/// Picks the transport by channel and identity: GitHub / GitLab comments go through
/// `git_comment` (if configured), Feishu channels route by identity (`owner` vs `bot`).
pub struct Router {
    pub owner: Arc<dyn Transport>,
    pub bot: Arc<dyn Transport>,
    pub git_comment: Option<Arc<dyn Transport>>,
}

impl Transport for Router {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        if matches!(
            msg.channel,
            ChannelKind::GithubComment | ChannelKind::GitlabComment
        ) {
            return match &self.git_comment {
                Some(t) => t.send(msg),
                None => Box::pin(async {
                    Err(SendError::Permanent(
                        "git comment transport is not configured".into(),
                    ))
                }),
            };
        }
        match msg.identity {
            Identity::Owner => self.owner.send(msg),
            Identity::Bot => self.bot.send(msg),
        }
    }

    fn renew<'a>(&'a self, identity: Identity) -> BoxFut<'a, AuthState> {
        match identity {
            Identity::Owner => self.owner.renew(identity),
            Identity::Bot => self.bot.renew(identity),
        }
    }
}

/// Bot-identity sends over OpenAPI (`im/v1/messages`, `uuid` = idempotency key).
pub struct BotTransport {
    api: OpenApi,
    blobs_dir: Option<std::path::PathBuf>,
}

impl BotTransport {
    pub fn new(api: OpenApi) -> Self {
        Self {
            api,
            blobs_dir: None,
        }
    }

    /// Configures the hub blob store directory so `meta.attachments` can be uploaded to Feishu
    /// (Issue #507).
    pub fn with_blobs_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.blobs_dir = Some(dir);
        self
    }
}

#[derive(Deserialize)]
struct SentData {
    #[serde(default)]
    message_id: Option<String>,
}

pub(crate) fn map_api_error(e: ApiCallError) -> SendError {
    match e {
        ApiCallError::NotSent(m) => SendError::Transient(m),
        ApiCallError::Uncertain(m) => SendError::Unknown(m),
        // 5xx / rate limit: Feishu did not take it.
        ApiCallError::Code { http, code, msg }
            if http >= 500 || http == 429 || code == 99_991_400 =>
        {
            SendError::Transient(format!("code={code} {msg}"))
        }
        // Bot not in the chat, no permission, bad target: retrying will not help.
        ApiCallError::Code { code, msg, .. } => SendError::Permanent(format!("code={code} {msg}")),
    }
}

fn normalize_header_template(tone: Option<&str>) -> &'static str {
    match tone
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("blue" | "info") => "blue",
        Some("wathet" | "sky" | "cyan") => "wathet",
        Some("turquoise" | "teal") => "turquoise",
        Some("green" | "success" | "ok") => "green",
        Some("yellow") => "yellow",
        Some("orange" | "amber" | "warn" | "warning") => "orange",
        Some("red" | "danger" | "error") => "red",
        Some("carmine" | "rose") => "carmine",
        Some("violet") => "violet",
        Some("purple") => "purple",
        Some("indigo") => "indigo",
        Some("grey" | "gray" | "neutral") => "grey",
        _ => "blue",
    }
}

fn header_tag_color(tone: Option<&str>) -> &'static str {
    match normalize_header_template(tone) {
        "blue" => "blue",
        "wathet" => "wathet",
        "turquoise" => "turquoise",
        "green" => "green",
        "yellow" => "yellow",
        "orange" => "orange",
        "red" => "red",
        "carmine" => "carmine",
        "violet" => "violet",
        "purple" => "purple",
        "indigo" => "indigo",
        _ => "neutral",
    }
}

fn section_bg_style(tone: Option<&str>) -> Option<&'static str> {
    match tone
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("blue" | "info") => Some("blue-50"),
        Some("wathet" | "sky" | "cyan") => Some("wathet-50"),
        Some("turquoise" | "teal") => Some("turquoise-50"),
        Some("green" | "success" | "ok") => Some("green-50"),
        Some("yellow") => Some("yellow-50"),
        Some("orange" | "amber" | "warn" | "warning") => Some("orange-50"),
        Some("red" | "danger" | "error") => Some("red-50"),
        Some("carmine" | "rose") => Some("carmine-50"),
        Some("violet") => Some("violet-50"),
        Some("purple") => Some("purple-50"),
        Some("indigo") => Some("indigo-50"),
        Some("grey" | "gray" | "neutral") => Some("grey-50"),
        _ => None,
    }
}

fn metric_font_color(tone: Option<&str>) -> Option<&'static str> {
    match tone
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("blue" | "info") => Some("blue"),
        Some("green" | "success" | "ok") => Some("green"),
        Some("orange" | "amber" | "warn" | "warning") => Some("orange"),
        Some("red" | "danger" | "error") => Some("red"),
        Some("purple" | "violet" | "indigo") => Some("purple"),
        Some("grey" | "gray" | "neutral") => Some("grey"),
        _ => None,
    }
}

fn safe_open_url(raw: Option<&str>) -> Option<&str> {
    let url = raw?.trim();
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://")).then_some(url)
}

/// Renders a Feishu plain-text body with controlled + automatic inline `<at user_id="...">` tags.
#[cfg(test)]
pub(crate) fn feishu_text_body(body: &str, mentions: &[ResolvedMention]) -> String {
    feishu_text_body_with_catalog(body, mentions, &MentionCatalog::default(), true)
}

/// Renders a Feishu plain-text body with both explicit `mentions` and automatic inline `@DisplayName`
/// / `@all` resolution backed by `catalog`.
pub(crate) fn feishu_text_body_with_catalog(
    body: &str,
    mentions: &[ResolvedMention],
    catalog: &MentionCatalog,
    allow_at_all: bool,
) -> String {
    render_feishu_text(body, mentions, catalog, allow_at_all)
}

/// Builds a Feishu Card JSON 2.0 payload (`schema: "2.0"`) from the single structured source of truth
/// (`card` + `body` + hub-resolved `mentions`), matching the desktop WYSIWYG preview 1:1.
#[cfg(test)]
pub(crate) fn feishu_card_payload(
    card: &FeishuCardSpec,
    body: &str,
    mentions: &[ResolvedMention],
) -> Value {
    feishu_card_payload_with_catalog(card, body, mentions, &MentionCatalog::default(), true)
}

/// Builds a Feishu Card JSON 2.0 payload (`schema: "2.0"`) with automatic inline `@DisplayName` /
/// `@all` resolution backed by `catalog`.
pub(crate) fn feishu_card_payload_with_catalog(
    card: &FeishuCardSpec,
    body: &str,
    mentions: &[ResolvedMention],
    catalog: &MentionCatalog,
    allow_at_all: bool,
) -> Value {
    let template = normalize_header_template(card.tone.as_deref());
    let mut placed = vec![false; mentions.len()];
    let mut elements: Vec<Value> = Vec::new();

    // 1. Metrics row (Card 2.0 column_set; never set `padding` on column_set/column to avoid 230099).
    if !card.metrics.is_empty() {
        let flex_mode = match card.metrics.len() {
            2 => "bisect",
            3 => "trisect",
            _ => "none",
        };
        let columns: Vec<Value> = card
            .metrics
            .iter()
            .map(|m| {
                let mut md = format!("<font color='grey'>{}</font>\n", m.label.trim());
                let val = m.value.trim();
                if let Some(color) = metric_font_color(m.tone.as_deref()) {
                    md.push_str(&format!("**<font color='{color}'>{val}</font>**"));
                } else {
                    md.push_str(&format!("**{val}**"));
                }
                if let Some(hint) = m.hint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    md.push_str(&format!("\n<font color='grey'>{hint}</font>"));
                }
                json!({
                    "tag": "column",
                    "width": "weighted",
                    "weight": 1,
                    "vertical_align": "top",
                    "background_style": "grey-50",
                    "elements": [{
                        "tag": "markdown",
                        "content": md,
                    }],
                })
            })
            .collect();
        elements.push(json!({
            "tag": "column_set",
            "flex_mode": flex_mode,
            "background_style": "grey-50",
            "horizontal_spacing": "small",
            "columns": columns,
        }));
    }

    // 2. Key-value fields (2-up column_set rows with real single `\n` and Markdown rendering).
    if !card.fields.is_empty() {
        for chunk in card.fields.chunks(2) {
            let columns: Vec<Value> = chunk
                .iter()
                .map(|field| {
                    let val = replace_mentions_inline(
                        &field.value,
                        mentions,
                        &mut placed,
                        catalog,
                        MentionRenderMode::CardMarkdown,
                        allow_at_all,
                    );
                    let content = format!("**{}**\n{}", field.label.trim(), val);
                    json!({
                        "tag": "column",
                        "width": "weighted",
                        "weight": 1,
                        "vertical_align": "top",
                        "elements": [{
                            "tag": "markdown",
                            "content": content,
                        }],
                    })
                })
                .collect();
            elements.push(json!({
                "tag": "column_set",
                "flex_mode": if chunk.len() == 2 { "bisect" } else { "none" },
                "horizontal_spacing": "medium",
                "columns": columns,
            }));
        }
    }

    // 3. Main Markdown body (never dropped!).
    let body_trimmed = body.trim();
    let body_idx = if !body_trimmed.is_empty() {
        let rendered_body = replace_mentions_inline(
            body_trimmed,
            mentions,
            &mut placed,
            catalog,
            MentionRenderMode::CardMarkdown,
            allow_at_all,
        );
        let idx = elements.len();
        elements.push(json!({
            "tag": "markdown",
            "content": rendered_body,
        }));
        Some(idx)
    } else {
        None
    };

    // 4. Grouped Markdown sections (optional title + optional tinted callout background).
    for section in &card.sections {
        let rendered_md = replace_mentions_inline(
            section.markdown.trim(),
            mentions,
            &mut placed,
            catalog,
            MentionRenderMode::CardMarkdown,
            allow_at_all,
        );
        let content = match section.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(title) if !rendered_md.is_empty() => format!("**{title}**\n{rendered_md}"),
            Some(title) => format!("**{title}**"),
            None => rendered_md,
        };
        if content.is_empty() {
            continue;
        }
        if let Some(bg) = section_bg_style(section.tone.as_deref()) {
            elements.push(json!({
                "tag": "column_set",
                "flex_mode": "none",
                "background_style": bg,
                "columns": [{
                    "tag": "column",
                    "width": "weighted",
                    "weight": 1,
                    "vertical_align": "top",
                    "background_style": bg,
                    "elements": [{
                        "tag": "markdown",
                        "content": content,
                    }],
                }],
            }));
        } else {
            if !elements.is_empty() {
                elements.push(json!({ "tag": "hr" }));
            }
            elements.push(json!({
                "tag": "markdown",
                "content": content,
            }));
        }
    }

    // 5. Any explicitly requested mention not already placed inline is prepended so Feishu always pings them.
    let unplaced: Vec<String> = mentions
        .iter()
        .enumerate()
        .filter(|(i, m)| !placed[*i] && is_valid_mention_target(&m.open_id, allow_at_all))
        .map(|(_, m)| {
            if m.open_id.eq_ignore_ascii_case("all") {
                r#"<at id="all"></at>"#.to_owned()
            } else {
                format!(r#"<at id="{}"></at>"#, m.open_id)
            }
        })
        .collect();
    if !unplaced.is_empty() {
        let mention_el = json!({
            "tag": "markdown",
            "content": unplaced.join(" "),
        });
        let insert_at = body_idx.unwrap_or(0);
        elements.insert(insert_at, mention_el);
    }

    // 6. Action buttons (Card 2.0 `button` with `behaviors: open_url` inside a horizontal column_set).
    if !card.actions.is_empty() {
        if !elements.is_empty() {
            elements.push(json!({ "tag": "hr" }));
        }
        let columns: Vec<Value> = card
            .actions
            .iter()
            .map(|action| {
                let mut btn = json!({
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": action.label},
                    "type": if action.primary { "primary" } else { "default" },
                });
                if let Some(url) = safe_open_url(action.url.as_deref()) {
                    btn["behaviors"] = json!([{
                        "type": "open_url",
                        "default_url": url,
                        "pc_url": "",
                        "ios_url": "",
                        "android_url": "",
                    }]);
                }
                json!({
                    "tag": "column",
                    "width": "auto",
                    "elements": [btn],
                })
            })
            .collect();
        elements.push(json!({
            "tag": "column_set",
            "flex_mode": "none",
            "horizontal_spacing": "small",
            "columns": columns,
        }));
    }

    // 7. Footer note (Card 2.0 notation markdown).
    if let Some(note) = card.note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        elements.push(json!({
            "tag": "markdown",
            "text_size": "notation",
            "content": format!("<font color='grey'>{note}</font>"),
        }));
    }

    let mut header = json!({
        "template": template,
        "title": {"tag": "plain_text", "content": card.header},
    });
    if let Some(sub) = card
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        header["subtitle"] = json!({"tag": "plain_text", "content": sub});
    }
    if let Some(tag) = card.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        header["text_tag_list"] = json!([{
            "tag": "text_tag",
            "text": {"tag": "plain_text", "content": tag},
            "color": header_tag_color(card.tone.as_deref()),
        }]);
    }

    json!({
        "schema": "2.0",
        "config": {
            "wide_screen_mode": true,
            "update_multi": true,
        },
        "header": header,
        "body": {
            "elements": elements,
        },
    })
}

fn feishu_content(
    channel: ChannelKind,
    meta: &OutboxMeta,
    body: &str,
    mentions: &[ResolvedMention],
    catalog: &MentionCatalog,
) -> Result<(String, &'static str), SendError> {
    let allow_at_all = channel == ChannelKind::FeishuChat;
    match &meta.feishu_card {
        Some(card) => Ok((
            feishu_card_payload_with_catalog(card, body, mentions, catalog, allow_at_all)
                .to_string(),
            "interactive",
        )),
        None => Ok((
            json!({
                "text": feishu_text_body_with_catalog(body, mentions, catalog, allow_at_all)
            })
            .to_string(),
            "text",
        )),
    }
}

impl Transport for BotTransport {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async move {
            let (content, msg_type) = feishu_content(
                msg.channel,
                &msg.meta,
                &msg.body,
                &msg.resolved_mentions,
                &msg.mention_catalog,
            )?;
            // With `reply_to` the target is the replied message's chat; the outbox checked at enqueue that
            // it is `target_ref` (and locked it into the hash), so the card names where the reply lands.
            let (path, query, body) = match (&msg.meta.reply_to, msg.channel) {
                (Some(reply_to), ChannelKind::FeishuChat | ChannelKind::FeishuDm) => (
                    format!("/im/v1/messages/{reply_to}/reply"),
                    vec![],
                    json!({ "msg_type": msg_type, "content": content, "uuid": msg.idem_key }),
                ),
                (None, ChannelKind::FeishuChat) => (
                    "/im/v1/messages".to_owned(),
                    vec![("receive_id_type", "chat_id".to_owned())],
                    json!({ "receive_id": msg.target_ref, "msg_type": msg_type, "content": content, "uuid": msg.idem_key }),
                ),
                (None, ChannelKind::FeishuDm) => (
                    "/im/v1/messages".to_owned(),
                    vec![("receive_id_type", "open_id".to_owned())],
                    json!({ "receive_id": msg.target_ref, "msg_type": msg_type, "content": content, "uuid": msg.idem_key }),
                ),
                (_, other) => {
                    return Err(SendError::Permanent(format!(
                        "bot identity cannot send on {other:?}"
                    )));
                }
            };
            let data: SentData = self
                .api
                .call(reqwest::Method::POST, &path, &query, Some(&body))
                .await
                .map_err(map_api_error)?;
            // Code 0 without a message id: we cannot tell what happened, so never call it sent.
            let primary_id = data
                .message_id
                .filter(|m| !m.is_empty())
                .ok_or_else(|| SendError::Unknown("send answered without a message id".into()))?;

            // Issue #507: upload and send any validated bot file attachments to the same target.
            if !msg.meta.attachments.is_empty() {
                let blobs_dir = self.blobs_dir.as_ref().ok_or_else(|| {
                    SendError::Permanent("blob store not configured for bot attachments".into())
                })?;
                const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
                for (idx, att) in msg.meta.attachments.iter().enumerate() {
                    let sha = att
                        .blob
                        .as_ref()
                        .and_then(|b| b.0.strip_prefix("blob:"))
                        .filter(|h| {
                            h.len() == 64
                                && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                        })
                        .ok_or_else(|| {
                            SendError::Permanent(format!(
                                "invalid attachment blob ref for `{}`",
                                att.name
                            ))
                        })?;
                    let blob_path = blobs_dir.join(sha);
                    let att_name = att.name.clone();
                    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
                        let meta = std::fs::metadata(&blob_path).map_err(|e| {
                            format!("attachment blob `{att_name}` missing on hub: {e}")
                        })?;
                        if meta.len() > MAX_ATTACHMENT_BYTES {
                            return Err(format!("attachment `{att_name}` exceeds 20 MiB limit"));
                        }
                        std::fs::read(&blob_path).map_err(|e| {
                            format!("failed reading attachment blob `{att_name}`: {e}")
                        })
                    })
                    .await
                    .map_err(|e| SendError::Transient(format!("blob read task failed: {e}")))?
                    .map_err(SendError::Permanent)?;
                    let file_key = self
                        .api
                        .upload_file(&att.name, &bytes)
                        .await
                        .map_err(map_api_error)?;
                    let file_content = json!({ "file_key": file_key }).to_string();
                    let att_idem = format!("{}:att:{idx}", msg.idem_key);
                    let (att_path, att_query, att_body) = match msg.channel {
                        ChannelKind::FeishuChat => (
                            "/im/v1/messages".to_owned(),
                            vec![("receive_id_type", "chat_id".to_owned())],
                            json!({
                                "receive_id": msg.target_ref,
                                "msg_type": "file",
                                "content": file_content,
                                "uuid": att_idem,
                            }),
                        ),
                        ChannelKind::FeishuDm => (
                            "/im/v1/messages".to_owned(),
                            vec![("receive_id_type", "open_id".to_owned())],
                            json!({
                                "receive_id": msg.target_ref,
                                "msg_type": "file",
                                "content": file_content,
                                "uuid": att_idem,
                            }),
                        ),
                        other => {
                            return Err(SendError::Permanent(format!(
                                "bot attachments not supported on {other:?}"
                            )));
                        }
                    };
                    let _: SentData = self
                        .api
                        .call(reqwest::Method::POST, &att_path, &att_query, Some(&att_body))
                        .await
                        .map_err(map_api_error)?;
                }
            }
            Ok(primary_id)
        })
    }

    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        // The tenant token refreshes itself inside `OpenApi`.
        Box::pin(async { AuthState::Ready })
    }
}

/// Picks the message id out of whatever JSON shape a send returned.
pub(crate) fn message_id_of(v: &Value) -> Option<String> {
    [
        v.get("message_id"),
        v.pointer("/data/message_id"),
        v.pointer("/data/id"),
    ]
    .into_iter()
    .flatten()
    .find_map(|x| x.as_str().map(str::to_owned))
}
