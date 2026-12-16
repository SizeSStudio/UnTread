//! A local fake of the Feishu open platform for real-binary tests: endpoint discovery, the WS long
//! connection (`pbbp2.Frame`), tenant token, chat list / history, message send / reply / patch and the
//! CardKit calls. Every HTTP request is recorded. All ids and keys are obviously fake.

#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use ut_hub::feishu::proto::{Frame, FrameMethod, Header, header_key, message_type};

#[derive(Debug, Clone)]
pub(crate) struct Req {
    pub(crate) at: Instant,
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) body: Value,
}

enum Cmd {
    Send(Frame),
    Close,
}

pub(crate) struct FakeFeishu {
    pub(crate) url: String,
    reqs: Arc<Mutex<Vec<Req>>>,
    history: Arc<Mutex<Vec<Value>>>,
    conns: Arc<AtomicUsize>,
    /// Close frames the hub sent (an orderly shutdown sends one).
    closes: Arc<AtomicUsize>,
    conn_notify: Arc<Notify>,
    acks: tokio::sync::Mutex<mpsc::UnboundedReceiver<Frame>>,
    cmd: mpsc::UnboundedSender<Cmd>,
    seq: AtomicUsize,
    _tasks: Vec<tokio::task::JoinHandle<()>>,
}

fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

fn route(method: &str, path: &str, query: &str, history: &[Value], n: usize) -> Value {
    let ok = |data: Value| json!({ "code": 0, "msg": "ok", "data": data });
    match (method, path) {
        ("POST", "/open-apis/auth/v3/tenant_access_token/internal") => json!({
            "code": 0, "msg": "ok", "tenant_access_token": "t-fake-tenant-token-000000", "expire": 7200
        }),
        // Feishu sends `null` for an empty list; the hub must take it as empty.
        ("GET", "/open-apis/im/v1/chats") => ok(json!({ "items": null, "has_more": false })),
        ("GET", "/open-apis/im/v1/messages") => {
            let chat = param(query, "container_id").unwrap_or_default();
            let start: i64 = param(query, "start_time")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let end: i64 = param(query, "end_time")
                .and_then(|v| v.parse().ok())
                .unwrap_or(i64::MAX);
            let items: Vec<Value> = history
                .iter()
                .filter(|m| m["chat_id"] == chat)
                .filter(|m| {
                    let s = m["create_time"]
                        .as_str()
                        .and_then(|t| t.parse::<i64>().ok())
                        .unwrap_or(0)
                        / 1000;
                    s >= start && s <= end
                })
                .cloned()
                .collect();
            ok(json!({ "items": items, "has_more": false }))
        }
        ("POST", "/open-apis/im/v1/messages") => {
            ok(json!({ "message_id": format!("om_fake_sent_{n}") }))
        }
        ("POST", p) if p.starts_with("/open-apis/im/v1/messages/") && p.ends_with("/reply") => {
            ok(json!({ "message_id": format!("om_fake_reply_{n}") }))
        }
        ("PATCH", p) if p.starts_with("/open-apis/im/v1/messages/") => ok(json!({})),
        ("POST", "/open-apis/cardkit/v1/cards") => {
            ok(json!({ "card_id": format!("card_fake_{n}") }))
        }
        (_, p) if p.starts_with("/open-apis/cardkit/v1/cards/") => ok(json!({})),
        _ => json!({ "code": 404, "msg": format!("fake has no route {method} {path}") }),
    }
}

impl FakeFeishu {
    /// `reconnect_secs` × the hub's `timing_unit_ms` is the reconnect delay.
    pub(crate) async fn start() -> Self {
        let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http.local_addr().unwrap();
        let ws_url = format!(
            "ws://{}/ws/v2?device_id=fake_device&service_id=42&ticket=fake_ticket_0000&access_key=fake_access_0000",
            ws.local_addr().unwrap()
        );
        let reqs = Arc::new(Mutex::new(Vec::<Req>::new()));
        let history = Arc::new(Mutex::new(Vec::<Value>::new()));
        let counter = Arc::new(AtomicUsize::new(0));

        let (r2, h2, c2) = (reqs.clone(), history.clone(), counter.clone());
        let http_task = tokio::spawn(async move {
            while let Ok((mut s, _)) = http.accept().await {
                let (reqs, history, counter, ws_url) =
                    (r2.clone(), h2.clone(), c2.clone(), ws_url.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let head_end = loop {
                        let n = match s.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let mut first = head.lines().next().unwrap_or("").split_whitespace();
                    let method = first.next().unwrap_or("").to_owned();
                    let target = first.next().unwrap_or("").to_owned();
                    let (path, query) = match target.split_once('?') {
                        Some((p, q)) => (p.to_owned(), q.to_owned()),
                        None => (target.clone(), String::new()),
                    };
                    let len: usize = head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + len {
                        match s.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let body: Value =
                        serde_json::from_slice(&buf[head_end..(head_end + len).min(buf.len())])
                            .unwrap_or(Value::Null);
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    reqs.lock().unwrap().push(Req {
                        at: Instant::now(),
                        method: method.clone(),
                        path: path.clone(),
                        query: query.clone(),
                        body,
                    });
                    let resp = if path == "/callback/ws/endpoint" {
                        json!({ "code": 0, "msg": "ok", "data": { "URL": ws_url, "ClientConfig": {
                            "ReconnectCount": -1, "ReconnectInterval": 1, "ReconnectNonce": 0, "PingInterval": 120
                        }}})
                    } else {
                        let h = history.lock().unwrap().clone();
                        route(&method, &path, &query, &h, n)
                    };
                    let bytes = serde_json::to_vec(&resp).unwrap();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&bytes).await;
                    let _ = s.shutdown().await;
                });
            }
        });

        let conns = Arc::new(AtomicUsize::new(0));
        let conn_notify = Arc::new(Notify::new());
        let (ack_tx, ack_rx) = mpsc::unbounded_channel();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
        let closes = Arc::new(AtomicUsize::new(0));
        let (cn, nn, cl) = (conns.clone(), conn_notify.clone(), closes.clone());
        let ws_task = tokio::spawn(async move {
            while let Ok((stream, _)) = ws.accept().await {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                cn.fetch_add(1, Ordering::SeqCst);
                nn.notify_waiters();
                loop {
                    tokio::select! {
                        c = cmd_rx.recv() => match c {
                            Some(Cmd::Send(f)) => {
                                if ws.send(Message::Binary(f.encode_to_bytes().into())).await.is_err() { break; }
                            }
                            Some(Cmd::Close) => { let _ = ws.close(None).await; break; }
                            None => return,
                        },
                        m = ws.next() => match m {
                            Some(Ok(Message::Binary(b))) => {
                                let Ok(f) = Frame::decode_from_bytes(&b) else { continue };
                                match f.frame_method() {
                                    Some(FrameMethod::Control) if f.header(header_key::TYPE) == Some(message_type::PING) => {
                                        let pong = Frame {
                                            seq_id: f.seq_id, log_id: f.log_id, service: f.service,
                                            method: FrameMethod::Control as i32,
                                            headers: vec![Header { key: header_key::TYPE.into(), value: message_type::PONG.into() }],
                                            payload_encoding: None, payload_type: None,
                                            payload: Some(br#"{"ReconnectCount":-1,"ReconnectInterval":1,"ReconnectNonce":0,"PingInterval":120}"#.to_vec()),
                                            log_id_new: None,
                                        };
                                        if ws.send(Message::Binary(pong.encode_to_bytes().into())).await.is_err() { break; }
                                    }
                                    Some(FrameMethod::Data) => { let _ = ack_tx.send(f); }
                                    _ => {}
                                }
                            }
                            Some(Ok(Message::Ping(d))) => { let _ = ws.send(Message::Pong(d)).await; }
                            Some(Ok(Message::Close(_))) => { cl.fetch_add(1, Ordering::SeqCst); break; }
                            Some(Err(_)) | None => break,
                            _ => {}
                        }
                    }
                }
            }
        });

        Self {
            url: format!("http://{http_addr}"),
            reqs,
            history,
            conns,
            closes,
            conn_notify,
            acks: tokio::sync::Mutex::new(ack_rx),
            cmd: cmd_tx,
            seq: AtomicUsize::new(1),
            _tasks: vec![http_task, ws_task],
        }
    }

    pub(crate) fn requests(&self) -> Vec<Req> {
        self.reqs.lock().unwrap().clone()
    }

    pub(crate) fn close_frames(&self) -> usize {
        self.closes.load(Ordering::SeqCst)
    }

    pub(crate) fn connections(&self) -> usize {
        self.conns.load(Ordering::SeqCst)
    }

    pub(crate) async fn wait_connections(&self, n: usize, within: Duration) {
        let deadline = Instant::now() + within;
        while self.connections() < n {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {n} WS connections (have {})",
                self.connections()
            );
            let _ = tokio::time::timeout(
                left.min(Duration::from_millis(200)),
                self.conn_notify.notified(),
            )
            .await;
        }
    }

    /// Waits for a recorded request matching `pred`.
    pub(crate) async fn wait_request(&self, within: Duration, pred: impl Fn(&Req) -> bool) -> Req {
        let deadline = Instant::now() + within;
        loop {
            if let Some(r) = self.requests().into_iter().find(|r| pred(r)) {
                return r;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for a matching request"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub(crate) fn add_history(&self, item: Value) {
        self.history.lock().unwrap().push(item);
    }

    pub(crate) fn disconnect(&self) {
        let _ = self.cmd.send(Cmd::Close);
    }

    /// Sends one event (`event` or `card` type) as a single data frame; returns its frame message id.
    pub(crate) fn push_event(&self, kind: &str, payload: &Value) -> String {
        let n = self.seq.fetch_add(1, Ordering::SeqCst) as u64;
        let mid = format!("fake_frame_{n}");
        let h = |k: &str, v: String| Header {
            key: k.to_owned(),
            value: v,
        };
        let f = Frame {
            seq_id: n,
            log_id: 1000 + n,
            service: 42,
            method: FrameMethod::Data as i32,
            headers: vec![
                h(header_key::TYPE, kind.to_owned()),
                h(header_key::MESSAGE_ID, mid.clone()),
                h(header_key::SUM, "1".into()),
                h(header_key::SEQ, "0".into()),
                h(header_key::TRACE_ID, format!("fake_trace_{n}")),
            ],
            payload_encoding: None,
            payload_type: Some("application/json".into()),
            payload: Some(serde_json::to_vec(payload).unwrap()),
            log_id_new: None,
        };
        let _ = self.cmd.send(Cmd::Send(f));
        mid
    }

    /// Next ack frame from the hub, with how long it took.
    pub(crate) async fn next_ack(&self, within: Duration) -> Frame {
        let mut rx = self.acks.lock().await;
        tokio::time::timeout(within, rx.recv())
            .await
            .expect("no ack in time")
            .expect("ack channel closed")
    }
}

/// `im.message.receive_v1` for a text message.
pub(crate) fn message_event(
    event_id: &str,
    message_id: &str,
    chat_id: &str,
    chat_type: &str,
    sender_open_id: &str,
    text: &str,
    create_ms: i64,
) -> Value {
    json!({
        "schema": "2.0",
        "header": {
            "event_id": event_id, "event_type": "im.message.receive_v1",
            "create_time": create_ms.to_string(), "token": "fake_event_token",
            "app_id": "cli_fake_app", "tenant_key": "fake_tenant"
        },
        "event": {
            "sender": { "sender_id": { "open_id": sender_open_id }, "sender_type": "user", "tenant_key": "fake_tenant" },
            "message": {
                "message_id": message_id, "create_time": create_ms.to_string(), "chat_id": chat_id,
                "chat_type": chat_type, "message_type": "text",
                "content": json!({ "text": text }).to_string(), "mentions": []
            }
        }
    })
}

/// A history item as `GET /im/v1/messages` returns it.
pub(crate) fn history_item(
    message_id: &str,
    chat_id: &str,
    sender_open_id: &str,
    text: &str,
    create_ms: i64,
) -> Value {
    json!({
        "message_id": message_id, "msg_type": "text", "create_time": create_ms.to_string(),
        "deleted": false, "chat_id": chat_id,
        "sender": { "id": sender_open_id, "id_type": "open_id", "sender_type": "user" },
        "body": { "content": json!({ "text": text }).to_string() }, "mentions": []
    })
}

/// `card.action.trigger` for an approval button.
pub(crate) fn card_click(
    event_id: &str,
    operator_open_id: &str,
    card_msg: &str,
    value: Value,
) -> Value {
    json!({
        "schema": "2.0",
        "header": {
            "event_id": event_id, "event_type": "card.action.trigger",
            "create_time": "1700000001000", "token": "fake_event_token",
            "app_id": "cli_fake_app", "tenant_key": "fake_tenant"
        },
        "event": {
            "operator": { "tenant_key": "fake_tenant", "open_id": operator_open_id },
            "token": "fake_callback_token",
            "action": { "value": value, "tag": "button" },
            "host": "im_message",
            "context": { "open_message_id": card_msg, "open_chat_id": "oc_fake_owner_dm" }
        }
    })
}
