//! Bot-identity Feishu OpenAPI calls the hub needs for reading: tenant token, chat message history
//! (backfill after a disconnect, P3: Feishu does not redeliver), and the bot's chat list (names).
//!
//! User-identity reads and owner sends go through `lark-cli` instead (12 §6); that lives with the outbox.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::feishu::FeishuError;
use crate::feishu::client::DEFAULT_FEISHU_DOMAIN;
use crate::feishu::message::HistoryMessage;
use crate::feishu::redact::{Redactor, SecretString};

/// Feishu caps `page_size` at 50 for message history.
pub const HISTORY_PAGE_SIZE: u32 = 50;
/// Refresh the tenant token this long before Feishu says it expires.
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(300);
/// Token rejected as invalid / expired: refresh once and retry.
const TOKEN_INVALID_CODES: &[i64] = &[99_991_661, 99_991_663, 99_991_668];

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Error from [`OpenApi::call`]; every message is already redacted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiCallError {
    /// Never reached Feishu (bad URL, token fetch failed, connection refused): safe to retry.
    #[error("not sent: {0}")]
    NotSent(String),
    /// Feishu answered with a non-zero code.
    #[error("http {http} code={code} msg={msg}")]
    Code { http: u16, code: i64, msg: String },
    /// May or may not have taken effect (timeout after sending, unreadable answer).
    #[error("uncertain: {0}")]
    Uncertain(String),
}

impl ApiCallError {
    /// The message or card is gone (the owner deleted or recalled it): retrying cannot help.
    /// ※ Codes from the Feishu docs (230011 message recalled, 231003 message deleted, 200740 card not
    /// found) plus plain 404; to be confirmed on the real app (待真机).
    pub fn is_gone(&self) -> bool {
        matches!(self, Self::Code { http: 404, .. })
            || matches!(self, Self::Code { code, .. } if [230_011, 231_003, 200_740].contains(code))
    }
}

/// One page of a paged list call.
#[derive(Debug, Clone)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

/// A group the bot is in.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatInfo {
    pub chat_id: String,
    #[serde(default)]
    pub name: String,
}

/// What backfill needs from Feishu. Real impl is [`OpenApi`]; tests use an in-memory fake.
pub trait MessageHistory: Send + Sync {
    /// Messages in `chat_id` with `start_s <= create_time <= end_s` (seconds), oldest first.
    fn list_messages<'a>(
        &'a self,
        chat_id: &'a str,
        start_s: i64,
        end_s: i64,
        page_token: Option<&'a str>,
    ) -> BoxFut<'a, Result<Page<HistoryMessage>, FeishuError>>;

    /// Groups the bot belongs to (p2p chats are not listed by Feishu).
    fn list_chats<'a>(
        &'a self,
        page_token: Option<&'a str>,
    ) -> BoxFut<'a, Result<Page<ChatInfo>, FeishuError>>;
}

#[derive(Deserialize)]
struct Envelope<T> {
    code: i64,
    #[serde(default)]
    msg: String,
    data: Option<T>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct ListData<T> {
    #[serde(default, deserialize_with = "crate::feishu::null_as_default")]
    items: Vec<T>,
    #[serde(default, deserialize_with = "crate::feishu::null_as_default")]
    has_more: bool,
    #[serde(default)]
    page_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenResp {
    code: i64,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    tenant_access_token: Option<String>,
    #[serde(default)]
    expire: u64,
}

struct CachedToken {
    token: SecretString,
    refresh_at: Instant,
}

/// Bot-identity OpenAPI client. Cheap to clone.
#[derive(Clone)]
pub struct OpenApi {
    inner: Arc<Inner>,
}

struct Inner {
    base: String,
    app_id: String,
    app_secret: SecretString,
    http: reqwest::Client,
    redactor: Redactor,
    token: Mutex<Option<CachedToken>>,
}

impl std::fmt::Debug for OpenApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenApi")
            .field("base", &self.inner.base)
            .finish_non_exhaustive()
    }
}

impl OpenApi {
    /// `domain` is `https://open.feishu.cn` in production or a local fake in tests.
    pub fn new(
        domain: Option<&str>,
        app_id: impl Into<String>,
        app_secret: SecretString,
        timeout: Duration,
    ) -> Result<Self, FeishuError> {
        let app_id = app_id.into();
        let redactor = Redactor::new([app_secret.expose(), app_id.as_str()]);
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| FeishuError::Config(redactor.redact(&e.to_string())))?;
        let base = format!(
            "{}/open-apis",
            domain
                .unwrap_or(DEFAULT_FEISHU_DOMAIN)
                .trim_end_matches('/')
        );
        Ok(Self {
            inner: Arc::new(Inner {
                base,
                app_id,
                app_secret,
                http,
                redactor,
                token: Mutex::new(None),
            }),
        })
    }

    pub fn redactor(&self) -> &Redactor {
        &self.inner.redactor
    }

    async fn tenant_token(&self, force: bool) -> Result<SecretString, FeishuError> {
        let mut slot = self.inner.token.lock().await;
        if !force
            && let Some(c) = slot.as_ref()
            && Instant::now() < c.refresh_at
        {
            return Ok(c.token.clone());
        }
        let resp = self
            .inner
            .http
            .post(format!(
                "{}/auth/v3/tenant_access_token/internal",
                self.inner.base
            ))
            .json(&json!({ "app_id": self.inner.app_id, "app_secret": self.inner.app_secret.expose() }))
            .send()
            .await
            .map_err(|e| self.api_err(&e.to_string()))?;
        let body: TokenResp = resp
            .json()
            .await
            .map_err(|e| self.api_err(&e.to_string()))?;
        let token = match (body.code, body.tenant_access_token) {
            (0, Some(t)) if !t.is_empty() => SecretString::new(t),
            (code, _) => {
                return Err(self.api_err(&format!("tenant token code={code} msg={}", body.msg)));
            }
        };
        let ttl = Duration::from_secs(body.expire.max(60));
        *slot = Some(CachedToken {
            token: token.clone(),
            refresh_at: Instant::now() + ttl.saturating_sub(TOKEN_REFRESH_MARGIN),
        });
        Ok(token)
    }

    /// GET `{base}{path}` with the tenant token; refreshes the token once if Feishu rejects it.
    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, FeishuError> {
        let mut url = url::Url::parse(&format!("{}{}", self.inner.base, path))
            .map_err(|e| self.api_err(&e.to_string()))?;
        url.query_pairs_mut()
            .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        let mut force = false;
        loop {
            let token = self.tenant_token(force).await?;
            let resp = self
                .inner
                .http
                .get(url.clone())
                .bearer_auth(token.expose())
                .send()
                .await
                .map_err(|e| self.api_err(&e.to_string()))?;
            let status = resp.status();
            let body: Value = resp
                .json()
                .await
                .map_err(|e| self.api_err(&format!("http {status}: {e}")))?;
            let env: Envelope<T> =
                serde_json::from_value(body).map_err(|e| self.api_err(&e.to_string()))?;
            if env.code == 0 {
                return env.data.ok_or_else(|| self.api_err("response has no data"));
            }
            if !force && TOKEN_INVALID_CODES.contains(&env.code) {
                force = true;
                continue;
            }
            return Err(self.api_err(&format!("{path} code={} msg={}", env.code, env.msg)));
        }
    }

    /// Any-method call with the tenant token, for writes (bot sends, CardKit, card updates). Unlike `get`,
    /// the error says whether the request may have reached Feishu: a send that timed out must not be retried
    /// blindly (outbox `unknown`), one that never connected can be.
    pub(crate) async fn call<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<T, ApiCallError> {
        let mut url = url::Url::parse(&format!("{}{}", self.inner.base, path))
            .map_err(|e| ApiCallError::NotSent(self.redact(&e.to_string())))?;
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let mut force = false;
        loop {
            let token = self
                .tenant_token(force)
                .await
                .map_err(|e| ApiCallError::NotSent(e.to_string()))?;
            let mut req = self
                .inner
                .http
                .request(method.clone(), url.clone())
                .bearer_auth(token.expose());
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) if e.is_connect() || e.is_builder() => {
                    return Err(ApiCallError::NotSent(self.redact(&e.to_string())));
                }
                Err(e) => return Err(ApiCallError::Uncertain(self.redact(&e.to_string()))),
            };
            let status = resp.status();
            let raw: Value = match resp.json().await {
                Ok(v) => v,
                // A gateway's plain-text 429 is still "rate limited, not taken": retry with backoff.
                Err(_) if status.as_u16() == 429 => {
                    return Err(ApiCallError::Code {
                        http: 429,
                        code: -1,
                        msg: "rate limited (non-JSON body)".into(),
                    });
                }
                // The request was accepted at the HTTP level; whether it took effect is unknown.
                Err(e) => {
                    return Err(ApiCallError::Uncertain(
                        self.redact(&format!("http {status}: {e}")),
                    ));
                }
            };
            let code = raw.get("code").and_then(Value::as_i64).unwrap_or(-1);
            if code == 0 {
                let data = raw.get("data").cloned().unwrap_or(Value::Null);
                return serde_json::from_value(data)
                    .map_err(|e| ApiCallError::Uncertain(self.redact(&e.to_string())));
            }
            if !force && TOKEN_INVALID_CODES.contains(&code) {
                force = true;
                continue;
            }
            let msg = raw.get("msg").and_then(Value::as_str).unwrap_or_default();
            return Err(ApiCallError::Code {
                http: status.as_u16(),
                code,
                msg: self.redact(msg),
            });
        }
    }

    /// Queries `/open-apis/bot/v3/info` with the tenant token to discover the bot's own `open_id`
    /// and display name (used to match `@bot` mentions in `group_agents`, Issue #507).
    pub(crate) async fn bot_info(&self) -> Result<(Option<String>, Option<String>), FeishuError> {
        let mut force = false;
        loop {
            let token = self.tenant_token(force).await?;
            let resp = self
                .inner
                .http
                .get(format!("{}/bot/v3/info", self.inner.base))
                .bearer_auth(token.expose())
                .send()
                .await
                .map_err(|e| self.api_err(&e.to_string()))?;
            let raw: Value = resp
                .json()
                .await
                .map_err(|e| self.api_err(&e.to_string()))?;
            let code = raw.get("code").and_then(Value::as_i64).unwrap_or(-1);
            if code == 0 {
                let bot = raw.get("bot").unwrap_or(&Value::Null);
                let open_id = bot
                    .get("open_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let app_name = bot
                    .get("app_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                return Ok((open_id, app_name));
            }
            if !force && TOKEN_INVALID_CODES.contains(&code) {
                force = true;
                continue;
            }
            let msg = raw.get("msg").and_then(Value::as_str).unwrap_or_default();
            return Err(self.api_err(&format!("/bot/v3/info code={code} msg={msg}")));
        }
    }

    /// Uploads a binary file to Feishu IM (`POST /open-apis/im/v1/files`) as `multipart/form-data`
    /// and returns its `file_key` (Issue #507).
    pub(crate) async fn upload_file(
        &self,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<String, ApiCallError> {
        let file_type = feishu_file_type(file_name);
        let safe_name = file_name.replace(['"', '\r', '\n'], "_");
        let boundary = "----UnTreadFeishuUploadBoundary7e2f9a1c";
        let mut payload = Vec::with_capacity(bytes.len() + 512);
        payload.extend_from_slice(
            format!(
                "--{boundary}\r\n\
                 Content-Disposition: form-data; name=\"file_type\"\r\n\r\n\
                 {file_type}\r\n\
                 --{boundary}\r\n\
                 Content-Disposition: form-data; name=\"file_name\"\r\n\r\n\
                 {safe_name}\r\n\
                 --{boundary}\r\n\
                 Content-Disposition: form-data; name=\"file\"; filename=\"{safe_name}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        payload.extend_from_slice(bytes);
        payload.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let url = format!("{}/im/v1/files", self.inner.base);
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let mut force = false;
        loop {
            let token = self
                .tenant_token(force)
                .await
                .map_err(|e| ApiCallError::NotSent(e.to_string()))?;
            let resp = match self
                .inner
                .http
                .post(&url)
                .bearer_auth(token.expose())
                .header(reqwest::header::CONTENT_TYPE, &content_type)
                .body(payload.clone())
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) if e.is_connect() || e.is_builder() => {
                    return Err(ApiCallError::NotSent(self.redact(&e.to_string())));
                }
                Err(e) => return Err(ApiCallError::Uncertain(self.redact(&e.to_string()))),
            };
            let status = resp.status();
            let raw: Value = match resp.json().await {
                Ok(v) => v,
                Err(_) if status.as_u16() == 429 => {
                    return Err(ApiCallError::Code {
                        http: 429,
                        code: -1,
                        msg: "rate limited (non-JSON body)".into(),
                    });
                }
                Err(e) => {
                    return Err(ApiCallError::Uncertain(
                        self.redact(&format!("http {status}: {e}")),
                    ));
                }
            };
            let code = raw.get("code").and_then(Value::as_i64).unwrap_or(-1);
            if code == 0 {
                let key = raw
                    .pointer("/data/file_key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                return key.ok_or_else(|| {
                    ApiCallError::Uncertain("im/v1/files answered without file_key".into())
                });
            }
            if !force && TOKEN_INVALID_CODES.contains(&code) {
                force = true;
                continue;
            }
            let msg = raw.get("msg").and_then(Value::as_str).unwrap_or_default();
            return Err(ApiCallError::Code {
                http: status.as_u16(),
                code,
                msg: self.redact(msg),
            });
        }
    }

    fn redact(&self, msg: &str) -> String {
        self.inner.redactor.redact(msg)
    }

    fn api_err(&self, msg: &str) -> FeishuError {
        FeishuError::Endpoint(self.inner.redactor.redact(msg))
    }
}

impl MessageHistory for OpenApi {
    fn list_messages<'a>(
        &'a self,
        chat_id: &'a str,
        start_s: i64,
        end_s: i64,
        page_token: Option<&'a str>,
    ) -> BoxFut<'a, Result<Page<HistoryMessage>, FeishuError>> {
        Box::pin(async move {
            let mut q = vec![
                ("container_id_type", "chat".to_owned()),
                ("container_id", chat_id.to_owned()),
                ("start_time", start_s.to_string()),
                ("end_time", end_s.to_string()),
                ("sort_type", "ByCreateTimeAsc".to_owned()),
                ("page_size", HISTORY_PAGE_SIZE.to_string()),
            ];
            if let Some(t) = page_token {
                q.push(("page_token", t.to_owned()));
            }
            let d: ListData<HistoryMessage> = self.get("/im/v1/messages", &q).await?;
            Ok(page(d))
        })
    }

    fn list_chats<'a>(
        &'a self,
        page_token: Option<&'a str>,
    ) -> BoxFut<'a, Result<Page<ChatInfo>, FeishuError>> {
        Box::pin(async move {
            let mut q = vec![("page_size", "100".to_owned())];
            if let Some(t) = page_token {
                q.push(("page_token", t.to_owned()));
            }
            let d: ListData<ChatInfo> = self.get("/im/v1/chats", &q).await?;
            Ok(page(d))
        })
    }
}

/// Maps a validated filename extension to Feishu `im/v1/files` `file_type`.
fn feishu_file_type(file_name: &str) -> &'static str {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("pdf") => "pdf",
        Some("doc" | "docx") => "doc",
        Some("xls" | "xlsx") => "xls",
        Some("ppt" | "pptx") => "ppt",
        _ => "stream",
    }
}

fn page<T>(d: ListData<T>) -> Page<T> {
    Page {
        items: d.items,
        next: d.page_token.filter(|t| d.has_more && !t.is_empty()),
    }
}

impl OpenApi {
    /// Lists up to 10 pages of human members in `chat_id` as the bot identity
    /// (`GET /im/v1/chats/:chat_id/members?member_id_type=open_id`).
    pub async fn list_chat_members(&self, chat_id: &str) -> Result<Vec<Value>, ApiCallError> {
        let path = format!("/im/v1/chats/{chat_id}/members");
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..10 {
            let mut q = vec![
                ("member_id_type", "open_id".to_owned()),
                ("page_size", "100".to_owned()),
            ];
            if let Some(t) = token.as_deref() {
                q.push(("page_token", t.to_owned()));
            }
            let d: ListData<Value> = self
                .call(reqwest::Method::GET, &path, &q, None)
                .await?;
            all.extend(d.items);
            token = d.page_token.filter(|t| d.has_more && !t.is_empty());
            if token.is_none() {
                break;
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
#[path = "openapi_tests.rs"]
mod tests;
