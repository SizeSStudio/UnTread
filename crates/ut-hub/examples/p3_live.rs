//! P3 live probe against a real Feishu app (`docs/tech/12-rust-migration.md` §8 P3).
//!
//! Run only in a window where no other process holds the app's long connection: Feishu splits
//! events between concurrent connections.
//!
//! ```text
//! cargo run -p ut-hub --example p3_live -- <secrets.env> <log-file>
//! ```
//!
//! The secrets file needs `FEISHU_APP_ID` and `FEISHU_APP_SECRET`. The probe never prints them;
//! library logs go to `<log-file>`, which is scanned for leaks at the end. Driven from the bot DM:
//! `p3 card` (button card, click it), `p3 stream` (CardKit streaming), `p3 drop` (40 s outage then
//! reconnect + REST backfill), `p3 done` (summary and exit).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use ut_hub::feishu::{
    EventHandler, FeishuError, FeishuEvent, FeishuWsClient, FeishuWsConfig, FeishuWsHandle,
    NoopBackfillHook, ReconnectBackfillHook, ReconnectContext, SecretString,
};

const API: &str = "https://open.feishu.cn/open-apis";
const RUN_LIMIT: Duration = Duration::from_secs(25 * 60);

enum Cmd {
    Msg {
        event_id: String,
        chat_id: String,
        message_id: String,
        text: String,
        lag_ms: i64,
    },
    Click {
        event_id: String,
        lag_ms: i64,
        handler_us: u128,
    },
    Other(String),
}

struct Probe {
    tx: mpsc::UnboundedSender<Cmd>,
    open_ids: Arc<Mutex<HashSet<String>>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn lag(create_time: Option<&str>) -> i64 {
    create_time
        .and_then(|t| t.parse::<i64>().ok())
        .map(|t| now_ms() - t)
        .unwrap_or(-1)
}

impl EventHandler for Probe {
    fn handle(
        &self,
        event: FeishuEvent,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<Value>, FeishuError>> + Send + '_>,
    > {
        let started = Instant::now();
        Box::pin(async move {
            match event {
                FeishuEvent::ImMessageReceiveV1 { header, event, .. } => {
                    if let Some(id) = event
                        .sender
                        .sender_id
                        .as_ref()
                        .and_then(|s| s.open_id.clone())
                    {
                        self.open_ids.lock().unwrap().insert(id);
                    }
                    let text = serde_json::from_str::<Value>(&event.message.content)
                        .ok()
                        .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned))
                        .unwrap_or_default();
                    let _ = self.tx.send(Cmd::Msg {
                        event_id: header.event_id,
                        chat_id: event.message.chat_id.clone(),
                        message_id: event.message.message_id.clone(),
                        text,
                        lag_ms: lag(header.create_time.as_deref()),
                    });
                    Ok(None)
                }
                FeishuEvent::CardActionTrigger { header, event, .. } => {
                    if let Some(id) = event.operator.open_id.clone() {
                        self.open_ids.lock().unwrap().insert(id);
                    }
                    let _ = self.tx.send(Cmd::Click {
                        event_id: header.event_id,
                        lag_ms: lag(header.create_time.as_deref()),
                        handler_us: started.elapsed().as_micros(),
                    });
                    Ok(Some(
                        json!({"toast": {"type": "success", "content": "P3 收到点击"}}),
                    ))
                }
                FeishuEvent::Unknown { header, .. } => {
                    let _ = self.tx.send(Cmd::Other(header.event_type));
                    Ok(None)
                }
            }
        })
    }
}

struct Hook;
impl ReconnectBackfillHook for Hook {
    fn on_reconnected(
        &self,
        ctx: ReconnectContext,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), FeishuError>> + Send + '_>>
    {
        println!(
            "[hook] reconnected seq={} downtime={} ms",
            ctx.reconnect_sequence,
            ctx.downtime.as_millis()
        );
        Box::pin(async { Ok(()) })
    }
}

fn read_secrets(path: &str) -> (String, String) {
    let raw = std::fs::read_to_string(path).expect("read secrets file");
    let mut id = String::new();
    let mut secret = String::new();
    for line in raw.lines() {
        let line = line.trim().trim_start_matches("export ");
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().trim_matches('"').trim_matches('\'').to_owned();
            match k.trim() {
                "FEISHU_APP_ID" => id = v,
                "FEISHU_APP_SECRET" => secret = v,
                _ => {}
            }
        }
    }
    assert!(
        !id.is_empty() && !secret.is_empty(),
        "secrets file lacks FEISHU_APP_ID/SECRET"
    );
    (id, secret)
}

struct Api {
    http: reqwest::Client,
    app_id: String,
    secret: String,
    token: Option<(String, Instant)>,
}

impl Api {
    async fn token(&mut self) -> String {
        if let Some((t, at)) = &self.token
            && at.elapsed() < Duration::from_secs(60 * 60)
        {
            return t.clone();
        }
        let v: Value = self
            .http
            .post(format!("{API}/auth/v3/tenant_access_token/internal"))
            .json(&json!({"app_id": self.app_id, "app_secret": self.secret}))
            .send()
            .await
            .expect("token request")
            .json()
            .await
            .expect("token json");
        let t = v["tenant_access_token"]
            .as_str()
            .expect("token field")
            .to_owned();
        self.token = Some((t.clone(), Instant::now()));
        t
    }

    /// Returns (status code in body, elapsed ms, data). Never echoes request or token.
    async fn call(
        &mut self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> (i64, u128, Value) {
        let t = self.token().await;
        let started = Instant::now();
        let mut req = self
            .http
            .request(method, format!("{API}{path}"))
            .bearer_auth(t);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let v: Value = match req.send().await {
            Ok(r) => r.json().await.unwrap_or(Value::Null),
            Err(e) => json!({"code": -1, "msg": e.to_string()}),
        };
        let code = v["code"].as_i64().unwrap_or(-1);
        (code, started.elapsed().as_millis(), v["data"].clone())
    }

    async fn reply(&mut self, message_id: &str, msg_type: &str, content: Value) -> (i64, u128) {
        let (c, ms, _) = self
            .call(
                reqwest::Method::POST,
                &format!("/im/v1/messages/{message_id}/reply"),
                Some(json!({"msg_type": msg_type, "content": content.to_string()})),
            )
            .await;
        (c, ms)
    }

    async fn reply_text(&mut self, message_id: &str, text: &str) {
        let (c, ms) = self.reply(message_id, "text", json!({"text": text})).await;
        println!("[send] text reply code={c} {ms} ms");
    }
}

fn start(app_id: &str, secret: &SecretString, probe: Arc<Probe>, hook: bool) -> FeishuWsHandle {
    let cfg = FeishuWsConfig::new(app_id.to_owned(), secret.clone());
    let hook: Arc<dyn ReconnectBackfillHook> = if hook {
        Arc::new(Hook)
    } else {
        Arc::new(NoopBackfillHook)
    };
    let handle = FeishuWsClient::new(cfg, probe, hook)
        .expect("client")
        .start();
    let mut st = handle.subscribe_state();
    let t0 = Instant::now();
    tokio::spawn(async move {
        loop {
            let s = *st.borrow_and_update();
            println!("[state] {:?} at +{} ms", s, t0.elapsed().as_millis());
            if st.changed().await.is_err() {
                break;
            }
        }
    });
    handle
}

async fn stream_test(api: &mut Api, message_id: &str) {
    let card = json!({
        "schema": "2.0",
        "config": {"streaming_mode": true, "summary": {"content": "P3 流式"}},
        "body": {"elements": [{"tag": "markdown", "content": "…", "element_id": "md1"}]}
    });
    let (c, ms, data) = api
        .call(
            reqwest::Method::POST,
            "/cardkit/v1/cards",
            Some(json!({"type": "card_json", "data": card.to_string()})),
        )
        .await;
    println!("[cardkit] create code={c} {ms} ms");
    let Some(card_id) = data["card_id"].as_str().map(str::to_owned) else {
        return;
    };
    let (c, ms) = api
        .reply(
            message_id,
            "interactive",
            json!({"type": "card", "data": {"card_id": card_id}}),
        )
        .await;
    println!("[cardkit] send code={c} {ms} ms");
    let mut seq = 1;
    let mut text = String::new();
    // Two cadences: 300 ms (expected safe) then 100 ms (probe the rate limit).
    for (round, gap) in [(1, 300u64), (2, 100u64)] {
        let mut lat = Vec::new();
        let mut errs = Vec::new();
        for i in 0..20 {
            text.push_str(&format!("{round}.{i} "));
            let (c, ms, _) = api
                .call(
                    reqwest::Method::PUT,
                    &format!("/cardkit/v1/cards/{card_id}/elements/md1/content"),
                    Some(json!({"content": text, "sequence": seq})),
                )
                .await;
            seq += 1;
            lat.push(ms);
            if c != 0 {
                errs.push(c);
            }
            tokio::time::sleep(Duration::from_millis(gap)).await;
        }
        lat.sort_unstable();
        println!(
            "[cardkit] gap={gap} ms updates=20 p50={} p95={} max={} errors={:?}",
            lat[10], lat[18], lat[19], errs
        );
    }
    let (c, ms, _) = api
        .call(
            reqwest::Method::PATCH,
            &format!("/cardkit/v1/cards/{card_id}/settings"),
            Some(json!({"settings": json!({"config": {"streaming_mode": false}}).to_string(), "sequence": seq})),
        )
        .await;
    println!("[cardkit] close streaming code={c} {ms} ms");
}

async fn backfill(api: &mut Api, chat_id: &str, from_s: i64, to_s: i64) {
    let (c, ms, data) = api
        .call(
            reqwest::Method::GET,
            &format!(
                "/im/v1/messages?container_id_type=chat&container_id={chat_id}&start_time={from_s}&end_time={to_s}&page_size=50"
            ),
            None,
        )
        .await;
    let items = data["items"].as_array().cloned().unwrap_or_default();
    let user_msgs = items
        .iter()
        .filter(|m| m["sender"]["sender_type"].as_str() == Some("user"))
        .count();
    println!(
        "[backfill] list code={c} {ms} ms items={} from_user={user_msgs}",
        items.len()
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (secrets_path, log_path) = (&args[1], &args[2]);
    let (app_id, secret_raw) = read_secrets(secrets_path);
    let secret = SecretString::new(secret_raw.clone());

    let log_file = std::fs::File::create(log_path).expect("log file");
    tracing_subscriber::fmt()
        .with_writer(Mutex::new(log_file))
        .with_ansi(false)
        .with_env_filter("ut_hub=trace")
        .init();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let open_ids = Arc::new(Mutex::new(HashSet::new()));
    let probe = Arc::new(Probe {
        tx,
        open_ids: Arc::clone(&open_ids),
    });
    let mut api = Api {
        http: reqwest::Client::new(),
        app_id: app_id.clone(),
        secret: secret_raw.clone(),
        token: None,
    };

    let mut handle = start(&app_id, &secret, Arc::clone(&probe), true);
    let deadline = Instant::now() + RUN_LIMIT;
    let mut seen = HashSet::new();
    let mut dups = 0u32;
    let mut lags = Vec::new();
    let mut drop_window: Option<(i64, i64, String)> = None;

    println!("[ready] send `p3 card` / `p3 stream` / `p3 drop` / `p3 done` to the bot DM");
    while let Ok(Some(cmd)) = tokio::time::timeout_at(deadline.into(), rx.recv()).await {
        match cmd {
            Cmd::Other(t) => println!("[event] other type={t}"),
            Cmd::Click {
                event_id,
                lag_ms,
                handler_us,
            } => {
                if !seen.insert(event_id) {
                    dups += 1;
                }
                println!("[event] card.action.trigger lag={lag_ms} ms handler={handler_us} us");
            }
            Cmd::Msg {
                event_id,
                chat_id,
                message_id,
                text,
                lag_ms,
            } => {
                if !seen.insert(event_id) {
                    dups += 1;
                    println!("[event] duplicate im.message lag={lag_ms} ms");
                    continue;
                }
                lags.push(lag_ms);
                let cmdtxt = text.trim().to_lowercase();
                println!(
                    "[event] im.message lag={lag_ms} ms cmd={:?}",
                    cmdtxt.starts_with("p3").then_some(&cmdtxt)
                );
                match cmdtxt.as_str() {
                    "p3 card" => {
                        let card = json!({
                            "schema": "2.0",
                            "body": {"elements": [
                                {"tag": "markdown", "content": "P3 卡片点击测试：点下面的按钮"},
                                {"tag": "button", "text": {"tag": "plain_text", "content": "点我"},
                                 "type": "primary", "behaviors": [{"type": "callback", "value": {"p3": "click"}}]}
                            ]}
                        });
                        let (c, ms) = api.reply(&message_id, "interactive", card).await;
                        println!("[send] button card code={c} {ms} ms");
                    }
                    "p3 stream" => stream_test(&mut api, &message_id).await,
                    "p3 drop" => {
                        api.reply_text(&message_id, "P3：40 秒后断开 40 秒。断开期间请发一条「p3 missed」，看重连后会不会补投。").await;
                        tokio::time::sleep(Duration::from_secs(40)).await;
                        let from = now_ms() / 1000;
                        let _ = handle.close().await;
                        println!("[drop] closed; outage 40 s");
                        tokio::time::sleep(Duration::from_secs(40)).await;
                        let to = now_ms() / 1000;
                        handle = start(&app_id, &secret, Arc::clone(&probe), true);
                        drop_window = Some((from, to, chat_id.clone()));
                        backfill(&mut api, &chat_id, from, to).await;
                        println!("[drop] reconnected; watching for redelivery of `p3 missed`");
                    }
                    "p3 missed" => {
                        let note = match &drop_window {
                            Some((from, to, _)) => {
                                format!("arrived after outage window {from}..{to}")
                            }
                            None => "arrived with no outage".to_owned(),
                        };
                        println!("[drop] `p3 missed` {note}, lag={lag_ms} ms");
                    }
                    "p3 done" => {
                        api.reply_text(&message_id, "P3 结束，谢谢。").await;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    let _ = handle.close().await;
    lags.sort_unstable();
    if !lags.is_empty() {
        println!(
            "[summary] im.message n={} lag p50={} max={} ms duplicates={dups}",
            lags.len(),
            lags[lags.len() / 2],
            lags[lags.len() - 1]
        );
    }
    let log = std::fs::read_to_string(log_path).unwrap_or_default();
    let mut needles = vec![app_id.clone(), secret_raw.clone()];
    if let Some((t, _)) = &api.token {
        needles.push(t.clone());
    }
    needles.extend(open_ids.lock().unwrap().iter().cloned());
    let leaks = needles
        .iter()
        .filter(|n| !n.is_empty() && log.contains(n.as_str()))
        .count();
    println!(
        "[summary] log lines={} checked secrets/ids={} leaks={leaks}",
        log.lines().count(),
        needles.len()
    );
}
