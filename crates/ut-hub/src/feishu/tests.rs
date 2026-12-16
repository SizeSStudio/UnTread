use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tracing_subscriber::fmt::MakeWriter;

use super::*;

// Fictional test fixtures chosen so they never resemble real Feishu IDs (safe for leak-guard).
const TEST_APP_ID: &str = "cli_demo_app_999";
const TEST_APP_SECRET: &str = "demo-secret-value-never-log-778899";
const TEST_TICKET: &str = "demo_ws_ticket_xyz987654";
const TEST_ACCESS_KEY: &str = "demo_access_key_uvw123456";
const TEST_DEVICE_ID: &str = "demo_device_id_rst456789";
const TEST_EVENT_TOKEN: &str = "demo_verify_token_abc111222";
const TEST_CALLBACK_TOKEN: &str = "demo_card_callback_tok_333444";
const TEST_PREVIEW_TOKEN: &str = "demo_preview_tok_555666";
const TEST_OPEN_ID: &str = "ou_demo_user_alpha";
const TEST_USER_ID: &str = "u_demo_staff_9001";
const TEST_UNION_ID: &str = "on_demo_union_beta";
const TEST_USER_NAME: &str = "DemoTesterAlice";

// ---------------------------------------------------------------------------
// Test helpers: in-memory tracing capture, mock handler, mock backfill hook,
// and minimal local HTTP + WebSocket fake Feishu gateway.
// ---------------------------------------------------------------------------

static GLOBAL_LOG_CAPTURE: OnceLock<LogBuffer> = OnceLock::new();

fn install_global_log_capture() -> LogBuffer {
    GLOBAL_LOG_CAPTURE
        .get_or_init(|| {
            let buf = LogBuffer::default();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .with_writer(buf.clone())
                .finish();
            let _ = tracing::subscriber::set_global_default(subscriber);
            buf
        })
        .clone()
}

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn snapshot_len(&self) -> usize {
        self.0.lock().expect("log buffer lock").len()
    }

    fn slice_from(&self, offset: usize) -> String {
        let guard = self.0.lock().expect("log buffer lock");
        let start = offset.min(guard.len());
        String::from_utf8_lossy(&guard[start..]).into_owned()
    }
}

struct BufWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for BufWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("log buffer lock")
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = BufWriter;

    fn make_writer(&'a self) -> Self::Writer {
        BufWriter(Arc::clone(&self.0))
    }
}

struct RecordingHandler {
    events: Mutex<Vec<FeishuEvent>>,
    notify: Notify,
    delay: Duration,
    card_response: Option<Value>,
}

impl RecordingHandler {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            notify: Notify::new(),
            delay: Duration::ZERO,
            card_response: None,
        })
    }

    fn with_card_response(response: Value) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            notify: Notify::new(),
            delay: Duration::ZERO,
            card_response: Some(response),
        })
    }

    fn with_delay(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            notify: Notify::new(),
            delay,
            card_response: None,
        })
    }

    fn snapshot(&self) -> Vec<FeishuEvent> {
        self.events.lock().expect("events lock").clone()
    }

    async fn wait_for_count(&self, expected: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if self.events.lock().expect("events lock").len() >= expected {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {expected} events (got {})",
                self.events.lock().expect("events lock").len()
            );
            let _ = tokio::time::timeout(remaining, self.notify.notified()).await;
        }
    }
}

impl EventHandler for RecordingHandler {
    fn handle(
        &self,
        event: FeishuEvent,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Value>, FeishuError>> + Send + '_>> {
        Box::pin(async move {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            let is_card = matches!(event, FeishuEvent::CardActionTrigger { .. });
            self.events.lock().expect("events lock").push(event);
            self.notify.notify_waiters();
            if is_card {
                Ok(self.card_response.clone())
            } else {
                Ok(None)
            }
        })
    }
}

struct RecordingBackfillHook {
    calls: Mutex<Vec<ReconnectContext>>,
    notify: Notify,
}

impl RecordingBackfillHook {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            notify: Notify::new(),
        })
    }

    fn snapshot(&self) -> Vec<ReconnectContext> {
        self.calls.lock().expect("backfill calls lock").clone()
    }

    async fn wait_for_count(&self, expected: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if self.calls.lock().expect("backfill calls lock").len() >= expected {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {expected} backfill callbacks (got {})",
                self.calls.lock().expect("backfill calls lock").len()
            );
            let _ = tokio::time::timeout(remaining, self.notify.notified()).await;
        }
    }
}

impl ReconnectBackfillHook for RecordingBackfillHook {
    fn on_reconnected(
        &self,
        ctx: ReconnectContext,
    ) -> Pin<Box<dyn Future<Output = Result<(), FeishuError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.lock().expect("backfill calls lock").push(ctx);
            self.notify.notify_waiters();
            Ok(())
        })
    }
}

#[derive(Debug, Clone)]
struct CapturedEndpointReq {
    path: String,
    locale: Option<String>,
    body: Value,
}

#[derive(Debug)]
struct ReceivedAck {
    frame: Frame,
    received_at: Instant,
}

enum ServerCommand {
    SendFrame(Frame),
    CloseConnection,
}

struct FakeGateway {
    http_url: String,
    endpoint_requests: Arc<Mutex<Vec<CapturedEndpointReq>>>,
    ws_connections: Arc<AtomicUsize>,
    pings_received: Arc<Mutex<Vec<(Instant, Frame)>>>,
    reply_pong: Arc<AtomicBool>,
    ack_rx: mpsc::UnboundedReceiver<ReceivedAck>,
    cmd_tx: mpsc::UnboundedSender<ServerCommand>,
    conn_notify: Arc<Notify>,
    _http_task: tokio::task::JoinHandle<()>,
    _ws_task: tokio::task::JoinHandle<()>,
}

impl FakeGateway {
    async fn start(
        initial_cfg: ServerClientConfig,
        pong_cfg: ServerClientConfig,
        fail_first_endpoint_calls: usize,
    ) -> Self {
        let ws_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake ws listener");
        let ws_addr = ws_listener.local_addr().expect("ws local addr");

        let http_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake http listener");
        let http_addr = http_listener.local_addr().expect("http local addr");

        let endpoint_requests = Arc::new(Mutex::new(Vec::new()));
        let endpoint_requests_clone = Arc::clone(&endpoint_requests);
        let ws_url = format!(
            "ws://{ws_addr}/ws/v2?device_id={TEST_DEVICE_ID}&service_id=42&ticket={TEST_TICKET}&access_key={TEST_ACCESS_KEY}"
        );

        let http_task = tokio::spawn(async move {
            let mut count = 0usize;
            while let Ok((mut stream, _)) = http_listener.accept().await {
                count += 1;
                let reqs = Arc::clone(&endpoint_requests_clone);
                let ws_url_resp = ws_url.clone();
                let cfg_resp = initial_cfg.clone();
                let should_fail = count <= fail_first_endpoint_calls;

                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }

                    let head = String::from_utf8_lossy(&buf[..header_end]);
                    let first_line = head.lines().next().unwrap_or("");
                    let path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_owned();

                    let mut content_len = 0usize;
                    let mut locale = None;
                    for line in head.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.eq_ignore_ascii_case("locale") {
                                locale = Some(v.trim().to_owned());
                            }
                        }
                    }

                    while buf.len() < header_end + content_len {
                        let n = match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let body: Value =
                        serde_json::from_slice(&buf[header_end..header_end + content_len])
                            .unwrap_or(Value::Null);
                    reqs.lock().expect("reqs lock").push(CapturedEndpointReq {
                        path,
                        locale,
                        body,
                    });

                    let resp_json = if should_fail {
                        json!({
                            "code": endpoint_code::SYSTEM_BUSY,
                            "msg": format!("system busy for {TEST_APP_SECRET} {TEST_OPEN_ID} ticket={TEST_TICKET}"),
                            "data": null
                        })
                    } else {
                        json!({
                            "code": endpoint_code::OK,
                            "msg": "ok",
                            "data": {
                                "URL": ws_url_resp,
                                "ClientConfig": cfg_resp
                            }
                        })
                    };
                    let body_bytes = serde_json::to_vec(&resp_json).expect("serialize resp");
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body_bytes.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&body_bytes).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let ws_connections = Arc::new(AtomicUsize::new(0));
        let ws_connections_clone = Arc::clone(&ws_connections);
        let pings_received = Arc::new(Mutex::new(Vec::new()));
        let pings_clone = Arc::clone(&pings_received);
        let pong_config_clone = Arc::new(Mutex::new(pong_cfg));
        let reply_pong = Arc::new(AtomicBool::new(true));
        let reply_pong_clone = Arc::clone(&reply_pong);
        let conn_notify = Arc::new(Notify::new());
        let conn_notify_clone = Arc::clone(&conn_notify);

        let (ack_tx, ack_rx) = mpsc::unbounded_channel();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();

        let ws_task = tokio::spawn(async move {
            while let Ok((stream, _)) = ws_listener.accept().await {
                let mut ws = match tokio_tungstenite::accept_async(stream).await {
                    Ok(ws) => ws,
                    Err(_) => continue,
                };
                ws_connections_clone.fetch_add(1, Ordering::SeqCst);
                conn_notify_clone.notify_waiters();

                loop {
                    tokio::select! {
                        cmd = cmd_rx.recv() => {
                            match cmd {
                                Some(ServerCommand::SendFrame(frame)) => {
                                    let bytes = frame.encode_to_bytes();
                                    if ws.send(Message::Binary(bytes.into())).await.is_err() {
                                        break;
                                    }
                                }
                                Some(ServerCommand::CloseConnection) => {
                                    let _ = ws.close(None).await;
                                    break;
                                }
                                None => return,
                            }
                        }
                        msg = ws.next() => {
                            match msg {
                                Some(Ok(Message::Binary(bytes))) => {
                                    let Ok(frame) = Frame::decode_from_bytes(&bytes) else {
                                        continue;
                                    };
                                    match frame.frame_method() {
                                        Some(FrameMethod::Control) if frame.header(header_key::TYPE) == Some(message_type::PING) => {
                                            pings_clone.lock().expect("pings lock").push((Instant::now(), frame.clone()));
                                            if reply_pong_clone.load(Ordering::SeqCst) {
                                                let cfg = pong_config_clone.lock().expect("pong cfg lock").clone();
                                                let pong = Frame {
                                                    seq_id: frame.seq_id,
                                                    log_id: frame.log_id,
                                                    service: frame.service,
                                                    method: FrameMethod::Control as i32,
                                                    headers: vec![Header {
                                                        key: header_key::TYPE.to_owned(),
                                                        value: message_type::PONG.to_owned(),
                                                    }],
                                                    payload_encoding: None,
                                                    payload_type: None,
                                                    payload: Some(serde_json::to_vec(&cfg).expect("serialize pong")),
                                                    log_id_new: None,
                                                };
                                                if ws.send(Message::Binary(pong.encode_to_bytes().into())).await.is_err() {
                                                    break;
                                                }
                                            }
                                        }
                                        Some(FrameMethod::Data) => {
                                            let _ = ack_tx.send(ReceivedAck {
                                                frame,
                                                received_at: Instant::now(),
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                                Some(Ok(Message::Ping(d))) => {
                                    let _ = ws.send(Message::Pong(d)).await;
                                }
                                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                                _ => {}
                            }
                        }
                    }
                }
            }
        });

        Self {
            http_url: format!("http://{http_addr}"),
            endpoint_requests,
            ws_connections,
            pings_received,
            reply_pong,
            ack_rx,
            cmd_tx,
            conn_notify,
            _http_task: http_task,
            _ws_task: ws_task,
        }
    }

    fn send_frame(&self, frame: Frame) {
        self.cmd_tx
            .send(ServerCommand::SendFrame(frame))
            .expect("send server frame command");
    }

    fn force_disconnect(&self) {
        self.cmd_tx
            .send(ServerCommand::CloseConnection)
            .expect("send server disconnect command");
    }

    async fn wait_for_connections(&self, expected: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if self.ws_connections.load(Ordering::SeqCst) >= expected {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {expected} WS connections (got {})",
                self.ws_connections.load(Ordering::SeqCst)
            );
            let _ = tokio::time::timeout(remaining, self.conn_notify.notified()).await;
        }
    }

    async fn recv_ack(&mut self, timeout: Duration) -> ReceivedAck {
        tokio::time::timeout(timeout, self.ack_rx.recv())
            .await
            .expect("timed out waiting for ack frame")
            .expect("ack channel closed")
    }
}

fn sample_im_message_json(text: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": "2.0",
        "header": {
            "event_id": "ev_demo_msg_001",
            "event_type": "im.message.receive_v1",
            "create_time": "1700000000000",
            "token": TEST_EVENT_TOKEN,
            "app_id": TEST_APP_ID,
            "tenant_key": "tk_demo_tenant",
            "custom_header_flag": "keep_me"
        },
        "event": {
            "sender": {
                "sender_id": {
                    "open_id": TEST_OPEN_ID,
                    "user_id": TEST_USER_ID,
                    "union_id": TEST_UNION_ID,
                    "future_id_field": 42
                },
                "sender_type": "user",
                "tenant_key": "tk_demo_tenant",
                "extra_sender_note": "preserved"
            },
            "message": {
                "message_id": "om_demo_msg_001",
                "root_id": "om_demo_root_001",
                "parent_id": "om_demo_parent_001",
                "create_time": "1700000000123",
                "chat_id": "oc_demo_chat_001",
                "thread_id": "omt_demo_thread_001",
                "chat_type": "group",
                "message_type": "text",
                "content": json!({ "text": text }).to_string(),
                "mentions": [
                    {
                        "key": "@_user_1",
                        "id": {
                            "open_id": TEST_OPEN_ID,
                            "user_id": TEST_USER_ID,
                            "union_id": TEST_UNION_ID
                        },
                        "name": TEST_USER_NAME,
                        "tenant_key": "tk_demo_tenant",
                        "unknown_mention_ext": true
                    }
                ],
                "unknown_message_ext": { "nested": [1, 2, 3] }
            },
            "unknown_event_field": "verbatim"
        },
        "unknown_top_level": "envelope_extra"
    }))
    .expect("serialize sample im message")
}

fn sample_card_action_json() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": "2.0",
        "header": {
            "event_id": "ev_demo_card_001",
            "event_type": "card.action.trigger",
            "create_time": "1700000001000",
            "token": TEST_EVENT_TOKEN,
            "app_id": TEST_APP_ID,
            "tenant_key": "tk_demo_tenant"
        },
        "event": {
            "operator": {
                "tenant_key": "tk_demo_tenant",
                "user_id": TEST_USER_ID,
                "open_id": TEST_OPEN_ID,
                "union_id": TEST_UNION_ID,
                "extra_operator_role": "approver"
            },
            "token": TEST_CALLBACK_TOKEN,
            "action": {
                "value": { "k": "appr", "id": "appr_demo_1", "v": "approve" },
                "tag": "button",
                "name": "approve_btn",
                "timezone": "Asia/Shanghai",
                "extra_action_meta": "keep"
            },
            "host": "im_message",
            "delivery_type": "url_preview",
            "context": {
                "url": "https://example.invalid/card?preview=1",
                "preview_token": TEST_PREVIEW_TOKEN,
                "open_message_id": "om_demo_card_msg_1",
                "open_chat_id": "oc_demo_chat_001",
                "extra_ctx": 99
            },
            "unknown_card_field": "kept_verbatim"
        }
    }))
    .expect("serialize sample card action")
}

fn make_data_frame(
    seq_id: u64,
    message_id: &str,
    msg_type: &str,
    sum: usize,
    seq: usize,
    payload: Vec<u8>,
) -> Frame {
    Frame {
        seq_id,
        log_id: 9000 + seq_id,
        service: 42,
        method: FrameMethod::Data as i32,
        headers: vec![
            Header {
                key: header_key::TYPE.to_owned(),
                value: msg_type.to_owned(),
            },
            Header {
                key: header_key::MESSAGE_ID.to_owned(),
                value: message_id.to_owned(),
            },
            Header {
                key: header_key::SUM.to_owned(),
                value: sum.to_string(),
            },
            Header {
                key: header_key::SEQ.to_owned(),
                value: seq.to_string(),
            },
            Header {
                key: header_key::TRACE_ID.to_owned(),
                value: format!("trace_demo_{seq_id}"),
            },
        ],
        payload_encoding: None,
        payload_type: Some("application/json".to_owned()),
        payload: Some(payload),
        log_id_new: Some(format!("log_new_{seq_id}")),
    }
}

fn test_ws_config(domain: String) -> FeishuWsConfig {
    let mut cfg = FeishuWsConfig::new(TEST_APP_ID, TEST_APP_SECRET);
    cfg.domain = domain;
    cfg.timing_unit = Duration::from_millis(20);
    cfg.ping_timeout = Duration::from_millis(500);
    cfg.handshake_timeout = Duration::from_secs(2);
    cfg.endpoint_timeout = Duration::from_secs(2);
    cfg.ack_timeout = Duration::from_millis(1_500);
    cfg.fragment_ttl = Duration::from_millis(120);
    cfg
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[test]
fn pbbp2_proto2_required_zero_fields_always_encoded() {
    let ping = Frame::new_ping(0);
    let bytes = ping.encode_to_bytes();

    // Proto2 required tags 1 (0x08), 2 (0x10), 3 (0x18), 4 (0x20) must all be present on the wire
    // even when every value is 0, matching `@larksuiteoapi/node-sdk`'s `pbbp2.Frame.decode`.
    assert!(bytes.windows(2).any(|w| w == [0x08, 0x00]));
    assert!(bytes.windows(2).any(|w| w == [0x10, 0x00]));
    assert!(bytes.windows(2).any(|w| w == [0x18, 0x00]));
    assert!(bytes.windows(2).any(|w| w == [0x20, 0x00]));

    let decoded = Frame::decode_from_bytes(&bytes).expect("decode ping frame");
    assert_eq!(decoded, ping);
    assert_eq!(decoded.frame_method(), Some(FrameMethod::Control));
    assert_eq!(decoded.header(header_key::TYPE), Some(message_type::PING));

    // Truncated/corrupt varint wire bytes must return a decode error.
    assert!(Frame::decode_from_bytes(&[0x08, 0x80]).is_err());
}

#[test]
fn fragment_assembler_out_of_order_duplicate_and_expiry() {
    let redactor = Redactor::default();
    let mut asm = FragmentAssembler::new(Duration::from_millis(100));
    let t0 = Instant::now();

    // Single-packet fast path.
    let single = asm
        .push(
            FragmentMeta {
                message_id: "msg_single".to_owned(),
                trace_id: None,
                sum: 1,
                seq: 0,
            },
            b"hello".to_vec(),
            t0,
            &redactor,
        )
        .expect("single packet");
    assert_eq!(single, Some(b"hello".to_vec()));
    assert_eq!(asm.pending_count(), 0);

    // Out-of-order 3-fragment payload + duplicate fragment 0.
    let mk = |seq: usize| FragmentMeta {
        message_id: "msg_ooo".to_owned(),
        trace_id: Some("tr_1".to_owned()),
        sum: 3,
        seq,
    };
    assert_eq!(
        asm.push(mk(2), b"-part2".to_vec(), t0, &redactor).unwrap(),
        None
    );
    assert_eq!(
        asm.push(mk(0), b"part0".to_vec(), t0, &redactor).unwrap(),
        None
    );
    assert_eq!(
        asm.push(mk(0), b"part0".to_vec(), t0, &redactor).unwrap(),
        None
    );
    assert_eq!(asm.pending_count(), 1);
    let assembled = asm.push(mk(1), b"-part1".to_vec(), t0, &redactor).unwrap();
    assert_eq!(assembled, Some(b"part0-part1-part2".to_vec()));
    assert_eq!(asm.pending_count(), 0);

    // Malformed metadata and sum mismatch.
    assert_eq!(
        asm.push(
            FragmentMeta {
                message_id: "bad".to_owned(),
                trace_id: None,
                sum: 0,
                seq: 0
            },
            vec![],
            t0,
            &redactor
        ),
        Err(FragmentError::InvalidBounds { sum: 0, seq: 0 })
    );
    assert_eq!(
        asm.push(
            FragmentMeta {
                message_id: "msg_mismatch".to_owned(),
                trace_id: None,
                sum: 2,
                seq: 0
            },
            b"a".to_vec(),
            t0,
            &redactor
        ),
        Ok(None)
    );
    assert_eq!(
        asm.push(
            FragmentMeta {
                message_id: "msg_mismatch".to_owned(),
                trace_id: None,
                sum: 3,
                seq: 1
            },
            b"b".to_vec(),
            t0,
            &redactor
        ),
        Err(FragmentError::SumMismatch {
            got: 3,
            expected: 2
        })
    );

    // Missing fragment timeout expires and clears pending entry.
    let expired = asm.purge_expired(t0 + Duration::from_millis(200), &redactor);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].message_id, "msg_mismatch");
    assert_eq!(expired[0].received, 1);
    assert_eq!(expired[0].expected_sum, 2);
    assert_eq!(asm.pending_count(), 0);
}

#[test]
fn event_parsing_preserves_official_fields_and_unknown_extra() {
    let im_bytes = sample_im_message_json("hello world");
    let im_event = FeishuEvent::from_json_bytes(&im_bytes).expect("parse im.message.receive_v1");
    match im_event {
        FeishuEvent::ImMessageReceiveV1 {
            schema,
            header,
            event,
            extra,
        } => {
            assert_eq!(schema.as_deref(), Some("2.0"));
            assert_eq!(header.event_id, "ev_demo_msg_001");
            assert_eq!(
                header.extra.get("custom_header_flag"),
                Some(&json!("keep_me"))
            );
            assert_eq!(
                extra.get("unknown_top_level"),
                Some(&json!("envelope_extra"))
            );
            assert_eq!(event.sender.sender_type, "user");
            assert_eq!(
                event
                    .sender
                    .sender_id
                    .as_ref()
                    .and_then(|u| u.open_id.as_deref()),
                Some(TEST_OPEN_ID)
            );
            assert_eq!(
                event
                    .sender
                    .sender_id
                    .as_ref()
                    .and_then(|u| u.extra.get("future_id_field")),
                Some(&json!(42))
            );
            assert_eq!(event.message.message_id, "om_demo_msg_001");
            assert_eq!(event.message.root_id.as_deref(), Some("om_demo_root_001"));
            assert_eq!(
                event.message.thread_id.as_deref(),
                Some("omt_demo_thread_001")
            );
            assert_eq!(event.message.mentions.len(), 1);
            assert_eq!(
                event.message.mentions[0].extra.get("unknown_mention_ext"),
                Some(&json!(true))
            );
            assert_eq!(
                event.message.extra.get("unknown_message_ext"),
                Some(&json!({ "nested": [1, 2, 3] }))
            );
            assert_eq!(
                event.extra.get("unknown_event_field"),
                Some(&json!("verbatim"))
            );
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    let card_bytes = sample_card_action_json();
    let card_event = FeishuEvent::from_json_bytes(&card_bytes).expect("parse card.action.trigger");
    match card_event {
        FeishuEvent::CardActionTrigger { header, event, .. } => {
            assert_eq!(header.event_type, EVENT_CARD_ACTION_TRIGGER);
            assert_eq!(event.operator.open_id.as_deref(), Some(TEST_OPEN_ID));
            assert_eq!(
                event.operator.extra.get("extra_operator_role"),
                Some(&json!("approver"))
            );
            assert_eq!(event.token.as_deref(), Some(TEST_CALLBACK_TOKEN));
            assert_eq!(event.action.tag.as_deref(), Some("button"));
            assert_eq!(
                event.action.value,
                Some(json!({ "k": "appr", "id": "appr_demo_1", "v": "approve" }))
            );
            assert_eq!(
                event.action.extra.get("extra_action_meta"),
                Some(&json!("keep"))
            );
            let ctx = event.context.as_ref().expect("card context");
            assert_eq!(ctx.open_message_id.as_deref(), Some("om_demo_card_msg_1"));
            assert_eq!(ctx.extra.get("extra_ctx"), Some(&json!(99)));
            assert_eq!(
                event.extra.get("unknown_card_field"),
                Some(&json!("kept_verbatim"))
            );
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    let unknown_bytes = serde_json::to_vec(&json!({
        "schema": "2.0",
        "header": { "event_id": "ev_other_1", "event_type": "im.chat.updated_v1" },
        "event": { "chat_id": "oc_demo_chat_001", "custom": "raw" }
    }))
    .unwrap();
    let unknown = FeishuEvent::from_json_bytes(&unknown_bytes).expect("parse unknown event");
    assert!(matches!(unknown, FeishuEvent::Unknown { .. }));
    assert_eq!(unknown.event_type(), "im.chat.updated_v1");
}

#[test]
fn redactor_masks_secrets_tokens_queries_ids_and_emails() {
    let redactor = Redactor::new([TEST_APP_SECRET, TEST_APP_ID]);
    let email = format!("sample_person{}demo.invalid", "@");
    let raw = format!(
        "secret={TEST_APP_SECRET} Bearer tok_xyz123456 t-abcdef0123456789 \
         url=wss://example.invalid/ws?ticket={TEST_TICKET}&access_key={TEST_ACCESS_KEY}&device_id={TEST_DEVICE_ID} \
         bare_kv ticket={TEST_TICKET} access_key={TEST_ACCESS_KEY} \
         {{\"app_secret\":\"{TEST_APP_SECRET}\",\"token\":\"{TEST_EVENT_TOKEN}\",\"open_id\":\"{TEST_OPEN_ID}\",\"user_id\":\"{TEST_USER_ID}\",\"name\":\"{TEST_USER_NAME}\"}} \
         bare={TEST_OPEN_ID} {TEST_UNION_ID} mail={email}"
    );
    let scrubbed = redactor.redact(&raw);
    for forbidden in [
        TEST_APP_SECRET,
        TEST_APP_ID,
        "tok_xyz123456",
        "t-abcdef0123456789",
        TEST_TICKET,
        TEST_ACCESS_KEY,
        TEST_DEVICE_ID,
        TEST_EVENT_TOKEN,
        TEST_OPEN_ID,
        TEST_USER_ID,
        TEST_UNION_ID,
        TEST_USER_NAME,
        email.as_str(),
    ] {
        assert!(
            !scrubbed.contains(forbidden),
            "redacted text leaked `{forbidden}`: {scrubbed}"
        );
    }

    let safe_url = redactor.redact_url(&format!(
        "wss://example.invalid/ws/v2?ticket={TEST_TICKET}&device_id={TEST_DEVICE_ID}"
    ));
    assert_eq!(safe_url, "wss://example.invalid/ws/v2");

    // Custom Debug on config and events must also mask credentials and user identities.
    let cfg = test_ws_config("http://127.0.0.1:9999".to_owned());
    let cfg_dbg = format!("{cfg:?}");
    assert!(!cfg_dbg.contains(TEST_APP_SECRET));
    assert!(!cfg_dbg.contains(TEST_APP_ID));

    let card = FeishuEvent::from_json_bytes(&sample_card_action_json()).unwrap();
    let card_dbg = format!("{card:?}");
    for forbidden in [
        TEST_EVENT_TOKEN,
        TEST_CALLBACK_TOKEN,
        TEST_PREVIEW_TOKEN,
        TEST_OPEN_ID,
        TEST_USER_ID,
        TEST_UNION_ID,
    ] {
        assert!(
            !card_dbg.contains(forbidden),
            "card Debug leaked `{forbidden}`: {card_dbg}"
        );
    }
}

// ---------------------------------------------------------------------------
// Offline end-to-end integration tests against the local fake WS gateway
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ws_handshake_keepalive_and_server_config_update() {
    let initial_cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 5,
        reconnect_nonce_secs: 0,
        ping_interval_secs: 10,
    };
    let updated_pong_cfg = ServerClientConfig {
        reconnect_count: 7,
        reconnect_interval_secs: 3,
        reconnect_nonce_secs: 1,
        ping_interval_secs: 2, // 2 * 20ms = 40ms
    };
    let gw = FakeGateway::start(initial_cfg, updated_pong_cfg.clone(), 0).await;

    let handler = RecordingHandler::new();
    let client = FeishuWsClient::new(
        test_ws_config(gw.http_url.clone()),
        handler,
        Arc::new(NoopBackfillHook),
    )
    .expect("build client");
    let handle = client.start();

    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    // Verify endpoint HTTP handshake payload & locale header.
    let reqs = gw.endpoint_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, WS_ENDPOINT_PATH);
    assert_eq!(reqs[0].locale.as_deref(), Some("zh"));
    assert_eq!(reqs[0].body["AppID"], TEST_APP_ID);
    assert_eq!(reqs[0].body["AppSecret"], TEST_APP_SECRET);

    // Wait for >= 3 pings: initial ping gets pong with PingInterval=2 (40ms), then pings arrive fast.
    let deadline = Instant::now() + Duration::from_secs(2);
    while gw.pings_received.lock().unwrap().len() < 3 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let pings = gw.pings_received.lock().unwrap().clone();
    assert!(
        pings.len() >= 3,
        "expected >= 3 keepalive pings, got {}",
        pings.len()
    );
    assert!(pings.iter().all(|(_, f)| f.service == 42));
    assert_eq!(handle.server_config(), updated_pong_cfg);
    assert_eq!(handle.state(), ConnectionState::Connected);

    handle.close().await.expect("clean shutdown");
}

#[tokio::test]
async fn ws_dispatch_events_and_ack_under_3s_with_card_response() {
    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 5,
        reconnect_nonce_secs: 0,
        ping_interval_secs: 20,
    };
    let mut gw = FakeGateway::start(cfg.clone(), cfg, 0).await;

    let toast_body = json!({
        "toast": { "type": "success", "content": "approved" }
    });
    let handler = RecordingHandler::with_card_response(toast_body.clone());
    let client = FeishuWsClient::new(
        test_ws_config(gw.http_url.clone()),
        Arc::clone(&handler) as Arc<dyn EventHandler>,
        Arc::new(NoopBackfillHook),
    )
    .expect("build client");
    let handle = client.start();

    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    // 1. Push im.message.receive_v1 and measure ack latency.
    let sent_msg_at = Instant::now();
    gw.send_frame(make_data_frame(
        101,
        "om_demo_msg_001",
        message_type::EVENT,
        1,
        0,
        sample_im_message_json("ping from user"),
    ));
    let msg_ack = gw.recv_ack(Duration::from_secs(3)).await;
    let msg_latency = msg_ack.received_at.duration_since(sent_msg_at);
    assert!(
        msg_latency < Duration::from_secs(3),
        "im.message.receive_v1 ack exceeded 3s: {msg_latency:?}"
    );
    assert_eq!(msg_ack.frame.seq_id, 101);
    assert_eq!(msg_ack.frame.service, 42);
    assert!(msg_ack.frame.header(header_key::BIZ_RT).is_some());
    let ack_payload: AckPayload =
        serde_json::from_slice(msg_ack.frame.payload.as_deref().unwrap()).unwrap();
    assert_eq!(ack_payload.code, 200);
    assert!(ack_payload.data.is_none());

    // 2. Push card.action.trigger (delivered with `type = "card"` header too) and verify base64
    //    response body + ack latency < 3s.
    let sent_card_at = Instant::now();
    gw.send_frame(make_data_frame(
        102,
        "om_demo_card_msg_1",
        message_type::CARD,
        1,
        0,
        sample_card_action_json(),
    ));
    let card_ack = gw.recv_ack(Duration::from_secs(3)).await;
    let card_latency = card_ack.received_at.duration_since(sent_card_at);
    assert!(
        card_latency < Duration::from_secs(3),
        "card.action.trigger ack exceeded 3s: {card_latency:?}"
    );
    eprintln!(
        "[p3-probe] im.message.receive_v1 ack={:.2}ms, card.action.trigger ack={:.2}ms",
        msg_latency.as_secs_f64() * 1000.0,
        card_latency.as_secs_f64() * 1000.0,
    );
    assert_eq!(card_ack.frame.seq_id, 102);
    let card_ack_payload: AckPayload =
        serde_json::from_slice(card_ack.frame.payload.as_deref().unwrap()).unwrap();
    assert_eq!(card_ack_payload.code, 200);
    let decoded_b64 = BASE64_STANDARD
        .decode(card_ack_payload.data.expect("card ack response data"))
        .expect("decode base64");
    let decoded_json: Value = serde_json::from_slice(&decoded_b64).expect("decode json");
    assert_eq!(decoded_json, toast_body);

    handler.wait_for_count(2, Duration::from_secs(2)).await;
    let events = handler.snapshot();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event_type(), EVENT_IM_MESSAGE_RECEIVE_V1);
    assert_eq!(events[1].event_type(), EVENT_CARD_ACTION_TRIGGER);

    handle.close().await.expect("clean shutdown");
}

#[tokio::test]
async fn ws_slow_handler_still_acks_within_3s_budget() {
    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 5,
        reconnect_nonce_secs: 0,
        ping_interval_secs: 20,
    };
    let mut gw = FakeGateway::start(cfg.clone(), cfg, 0).await;

    let mut ws_cfg = test_ws_config(gw.http_url.clone());
    ws_cfg.ack_timeout = Duration::from_millis(120);

    let handler = RecordingHandler::with_delay(Duration::from_secs(5));
    let client = FeishuWsClient::new(ws_cfg, handler, Arc::new(NoopBackfillHook)).unwrap();
    let handle = client.start();

    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    let sent_at = Instant::now();
    gw.send_frame(make_data_frame(
        201,
        "om_demo_slow_1",
        message_type::EVENT,
        1,
        0,
        sample_im_message_json("slow"),
    ));
    let ack = gw.recv_ack(Duration::from_secs(3)).await;
    let latency = ack.received_at.duration_since(sent_at);
    assert!(
        latency < Duration::from_secs(3),
        "slow-handler timeout ack exceeded 3s: {latency:?}"
    );
    let ack_payload: AckPayload =
        serde_json::from_slice(ack.frame.payload.as_deref().unwrap()).unwrap();
    assert_eq!(ack_payload.code, 500);

    handle.close().await.expect("clean shutdown");
}

#[tokio::test]
async fn ws_fragmented_large_event_out_of_order_and_missing_fragment_timeout() {
    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 5,
        reconnect_nonce_secs: 0,
        ping_interval_secs: 20,
    };
    let mut gw = FakeGateway::start(cfg.clone(), cfg, 0).await;

    let handler = RecordingHandler::new();
    let client = FeishuWsClient::new(
        test_ws_config(gw.http_url.clone()),
        Arc::clone(&handler) as Arc<dyn EventHandler>,
        Arc::new(NoopBackfillHook),
    )
    .unwrap();
    let handle = client.start();

    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    // 1. Construct a large (~80 KiB) JSON event and split into 4 fragments sent out of order.
    let large_text = "A".repeat(80 * 1024);
    let full_payload = sample_im_message_json(&large_text);
    let chunk_size = full_payload.len().div_ceil(4);
    let chunks: Vec<Vec<u8>> = full_payload
        .chunks(chunk_size)
        .map(|c| c.to_vec())
        .collect();
    assert_eq!(chunks.len(), 4);

    // Send seq 3, 1, 0 first (incomplete -> no ack yet), then seq 2 (completes & acks).
    for seq in [3usize, 1, 0] {
        gw.send_frame(make_data_frame(
            300 + seq as u64,
            "om_demo_large_frag",
            message_type::EVENT,
            4,
            seq,
            chunks[seq].clone(),
        ));
    }
    let final_sent_at = Instant::now();
    gw.send_frame(make_data_frame(
        302,
        "om_demo_large_frag",
        message_type::EVENT,
        4,
        2,
        chunks[2].clone(),
    ));

    let ack = gw.recv_ack(Duration::from_secs(3)).await;
    let frag_latency = ack.received_at.duration_since(final_sent_at);
    assert!(frag_latency < Duration::from_secs(3));
    eprintln!(
        "[p3-probe] 80KiB 4-fragment out-of-order reassembly+ack={:.2}ms",
        frag_latency.as_secs_f64() * 1000.0,
    );
    assert_eq!(ack.frame.seq_id, 302);
    let ack_payload: AckPayload =
        serde_json::from_slice(ack.frame.payload.as_deref().unwrap()).unwrap();
    assert_eq!(ack_payload.code, 200);

    handler.wait_for_count(1, Duration::from_secs(2)).await;
    match &handler.snapshot()[0] {
        FeishuEvent::ImMessageReceiveV1 { event, .. } => {
            let parsed_content: Value = serde_json::from_str(&event.message.content).unwrap();
            assert_eq!(parsed_content["text"].as_str(), Some(large_text.as_str()));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // 2. Send an incomplete 3-fragment event (missing seq 1), wait past fragment_ttl, then verify
    //    the connection stays healthy and processes a subsequent message cleanly.
    gw.send_frame(make_data_frame(
        310,
        "om_demo_incomplete",
        message_type::EVENT,
        3,
        0,
        b"{\"partial\":".to_vec(),
    ));
    gw.send_frame(make_data_frame(
        312,
        "om_demo_incomplete",
        message_type::EVENT,
        3,
        2,
        b"true}".to_vec(),
    ));
    tokio::time::sleep(Duration::from_millis(260)).await;

    gw.send_frame(make_data_frame(
        320,
        "om_demo_after_timeout",
        message_type::EVENT,
        1,
        0,
        sample_im_message_json("still alive"),
    ));
    let ack2 = gw.recv_ack(Duration::from_secs(3)).await;
    assert_eq!(ack2.frame.seq_id, 320);
    handler.wait_for_count(2, Duration::from_secs(2)).await;

    handle.close().await.expect("clean shutdown");
}

#[tokio::test]
async fn ws_disconnect_and_reconnect_invokes_backfill_hook() {
    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 2, // 40ms with timing_unit=20ms
        reconnect_nonce_secs: 1,    // 0..=20ms jitter
        ping_interval_secs: 5,      // 100ms
    };
    let gw = FakeGateway::start(cfg.clone(), cfg, 0).await;

    let handler = RecordingHandler::new();
    let backfill = RecordingBackfillHook::new();
    let mut ws_cfg = test_ws_config(gw.http_url.clone());
    ws_cfg.ping_timeout = Duration::from_millis(180);

    let client = FeishuWsClient::new(
        ws_cfg,
        handler,
        Arc::clone(&backfill) as Arc<dyn ReconnectBackfillHook>,
    )
    .unwrap();
    let handle = client.start();

    // Initial connection must NOT trigger the reconnect backfill hook.
    gw.wait_for_connections(1, Duration::from_secs(3)).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        backfill.snapshot().is_empty(),
        "initial connect must not invoke backfill hook"
    );

    // 1. Peer disconnects -> client reconnects -> backfill hook fires with sequence 1.
    gw.force_disconnect();
    gw.wait_for_connections(2, Duration::from_secs(3)).await;
    backfill.wait_for_count(1, Duration::from_secs(3)).await;

    let first_call = &backfill.snapshot()[0];
    assert_eq!(first_call.reconnect_sequence, 1);
    assert!(first_call.reconnected_at >= first_call.disconnected_at);

    // 2. Simulate half-open connection (stop replying to pings) -> pong watchdog disconnects ->
    //    re-enable pong -> client reconnects -> backfill hook fires with sequence 2.
    gw.reply_pong.store(false, Ordering::SeqCst);
    gw.wait_for_connections(3, Duration::from_secs(3)).await;
    gw.reply_pong.store(true, Ordering::SeqCst);
    backfill.wait_for_count(2, Duration::from_secs(3)).await;

    let calls = backfill.snapshot();
    assert_eq!(calls[1].reconnect_sequence, 2);
    assert!(gw.endpoint_requests.lock().unwrap().len() >= 3);

    handle.close().await.expect("clean shutdown");
}

#[tokio::test]
async fn ws_logs_never_leak_secret_token_or_user_identity() {
    let log_buf = install_global_log_capture();
    let log_start = log_buf.snapshot_len();

    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 1,
        reconnect_nonce_secs: 0,
        ping_interval_secs: 20,
    };
    // Fail the first endpoint call with an error message echoing secrets & user IDs to verify
    // error-path redaction alongside normal handshake, event dispatch, and fragment expiry logs.
    let mut gw = FakeGateway::start(cfg.clone(), cfg, 1).await;

    let mut ws_cfg = test_ws_config(gw.http_url.clone());
    // Default reconnect_interval before first server config is 120s -> 240ms at 2ms/unit.
    ws_cfg.timing_unit = Duration::from_millis(2);
    let handler = RecordingHandler::new();
    let client = FeishuWsClient::new(
        ws_cfg,
        Arc::clone(&handler) as Arc<dyn EventHandler>,
        Arc::new(NoopBackfillHook),
    )
    .unwrap();
    let handle = client.start();

    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    gw.send_frame(make_data_frame(
        401,
        "om_demo_redact_msg",
        message_type::EVENT,
        1,
        0,
        sample_im_message_json("sensitive body"),
    ));
    let _ = gw.recv_ack(Duration::from_secs(3)).await;

    gw.send_frame(make_data_frame(
        402,
        "om_demo_redact_card",
        message_type::EVENT,
        1,
        0,
        sample_card_action_json(),
    ));
    let _ = gw.recv_ack(Duration::from_secs(3)).await;

    // Trigger an expired fragment warning log too.
    gw.send_frame(make_data_frame(
        403,
        "om_demo_redact_frag",
        message_type::EVENT,
        2,
        0,
        b"incomplete".to_vec(),
    ));
    tokio::time::sleep(Duration::from_millis(240)).await;

    handle.close().await.expect("clean shutdown");

    let logs = log_buf.slice_from(log_start);
    assert!(!logs.is_empty(), "expected tracing logs to be captured");
    assert!(
        logs.contains("feishu ws connected"),
        "expected lifecycle logs in buffer, got:\n{logs}"
    );
    assert!(
        logs.contains("fragment reassembly timed out"),
        "expected fragment timeout warning in logs, got:\n{logs}"
    );

    for forbidden in [
        TEST_APP_SECRET,
        TEST_APP_ID,
        TEST_TICKET,
        TEST_ACCESS_KEY,
        TEST_DEVICE_ID,
        TEST_EVENT_TOKEN,
        TEST_CALLBACK_TOKEN,
        TEST_PREVIEW_TOKEN,
        TEST_OPEN_ID,
        TEST_USER_ID,
        TEST_UNION_ID,
        TEST_USER_NAME,
    ] {
        assert!(
            !logs.contains(forbidden),
            "logs leaked sensitive value `{forbidden}`!\n--- captured logs ---\n{logs}"
        );
    }
}

#[tokio::test]
async fn ws_endpoint_auth_failed_is_terminal_without_retry_loop() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let body = serde_json::to_vec(&json!({
                "code": endpoint_code::AUTH_FAILED,
                "msg": format!("invalid app secret {TEST_APP_SECRET}"),
                "data": null
            }))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.write_all(&body).await;
            let _ = stream.shutdown().await;
        }
    });

    let client = FeishuWsClient::new(
        test_ws_config(format!("http://{addr}")),
        RecordingHandler::new(),
        Arc::new(NoopBackfillHook),
    )
    .unwrap();
    let handle = client.start();
    let result = tokio::time::timeout(Duration::from_secs(2), handle.join())
        .await
        .expect("terminal auth failure must exit promptly");

    server.abort();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    match result {
        Err(FeishuError::EndpointCode { code, msg }) => {
            assert_eq!(code, endpoint_code::AUTH_FAILED);
            assert!(
                !msg.contains(TEST_APP_SECRET),
                "terminal error message leaked secret: {msg}"
            );
        }
        other => panic!("expected terminal EndpointCode(514), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// S1 ingest end to end: live event → ut.db before ack; disconnect → backfill fills the gap;
// Feishu re-sending the same event after reconnect stores nothing twice.
// ---------------------------------------------------------------------------

fn owner_dm_event_json(event_id: &str, message_id: &str, text: &str, create_ms: i64) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(&sample_im_message_json(text)).unwrap();
    v["header"]["event_id"] = json!(event_id);
    let m = &mut v["event"]["message"];
    m["message_id"] = json!(message_id);
    m["chat_type"] = json!("p2p");
    m["chat_id"] = json!("oc_demo_dm_owner");
    m["create_time"] = json!(create_ms.to_string());
    m["mentions"] = json!([]);
    serde_json::to_vec(&v).unwrap()
}

#[tokio::test]
async fn ws_ingest_persists_before_ack_and_backfills_after_reconnect() {
    use crate::feishu::ingest::tests::{FakeHistory, history_item, open_store};
    use crate::store::{Store, StoreError};

    fn count(store: &Store, sql: &'static str) -> i64 {
        store
            .read_blocking(|c| Ok::<_, StoreError>(c.query_row(sql, [], |r| r.get(0))?))
            .unwrap()
    }

    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 2,
        reconnect_nonce_secs: 1,
        ping_interval_secs: 5,
    };
    let mut gw = FakeGateway::start(cfg.clone(), cfg, 0).await;

    let dir = tempfile::TempDir::new().unwrap();
    let store = open_store(&dir);
    let ingest = Arc::new(Ingest::new(
        store.clone(),
        IngestConfig {
            owner_open_id: Some(TEST_OPEN_ID.into()),
            ..IngestConfig::default()
        },
    ));
    let history = Arc::new(FakeHistory::default());
    let backfill = Arc::new(Backfiller::new(
        ingest.clone(),
        history.clone(),
        Redactor::default(),
    ));
    let handler = Arc::new(FeishuInbound::new(ingest, Arc::new(NoopCardSink)));
    let client =
        FeishuWsClient::new(test_ws_config(gw.http_url.clone()), handler, backfill).unwrap();
    let handle = client.start();
    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    let now = crate::store::now_ms();
    let live = owner_dm_event_json("ev_demo_live_1", "om_demo_live_1", "在吗", now);
    gw.send_frame(make_data_frame(
        201,
        "om_demo_live_1",
        message_type::EVENT,
        1,
        0,
        live.clone(),
    ));
    let ack = gw.recv_ack(Duration::from_secs(3)).await;
    let payload: AckPayload =
        serde_json::from_slice(ack.frame.payload.as_deref().unwrap()).unwrap();
    assert_eq!(payload.code, 200);
    // Ack means stored: the row and the main-lane input are already committed.
    assert_eq!(count(&store, "SELECT count(*) FROM messages"), 1);
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM inputs WHERE lane = 'console:main'"
        ),
        1
    );

    // Sent while we are down; Feishu will not redeliver it, only history has it.
    history.push(history_item(
        "om_demo_missed_1",
        "oc_demo_dm_owner",
        TEST_OPEN_ID,
        now + 50,
        "断线时问的",
    ));
    gw.force_disconnect();
    gw.wait_for_connections(2, Duration::from_secs(3)).await;

    let deadline = Instant::now() + Duration::from_secs(3);
    while count(&store, "SELECT count(*) FROM messages") < 2 {
        assert!(
            Instant::now() < deadline,
            "backfill did not store the missed message"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM inputs WHERE lane = 'console:main'"
        ),
        2
    );

    // Feishu re-sends the live event after the reconnect (late ack on the old socket).
    gw.send_frame(make_data_frame(
        202,
        "om_demo_live_1",
        message_type::EVENT,
        1,
        0,
        live,
    ));
    let ack = gw.recv_ack(Duration::from_secs(3)).await;
    let payload: AckPayload =
        serde_json::from_slice(ack.frame.payload.as_deref().unwrap()).unwrap();
    assert_eq!(payload.code, 200);
    assert_eq!(count(&store, "SELECT count(*) FROM messages"), 2);
    assert_eq!(
        count(&store, "SELECT count(*) FROM inputs WHERE kind = 'user'"),
        2
    );
    // Shown text has names, not ids.
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM messages WHERE text LIKE '%ou\\_%' ESCAPE '\\' OR text LIKE '%oc\\_%' ESCAPE '\\'"
        ),
        0
    );

    handle.close().await.expect("clean shutdown");
}

#[tokio::test]
async fn ws_card_click_on_an_approval_card_acks_under_3s_and_approves() {
    use crate::feishu::ack::BudgetedSink;
    use crate::feishu::ingest::tests::open_store;
    use crate::outbox::cards::ApprovalCards;
    use crate::outbox::tests::{FakePoster, request, seed};
    use crate::outbox::{Outbox, tag};
    use crate::store::StoreError;
    use ut_protocol::api::views::{Identity, OutboxStatus};

    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 5,
        reconnect_nonce_secs: 0,
        ping_interval_secs: 20,
    };
    let mut gw = FakeGateway::start(cfg.clone(), cfg, 0).await;
    let dir = tempfile::TempDir::new().unwrap();
    let store = open_store(&dir);
    seed(&store).await;
    let outbox = Outbox::new(store.clone());
    let rec = outbox
        .enqueue(request(Identity::Owner, true, "明天十点开会"))
        .await
        .unwrap();
    let cards = Arc::new(ApprovalCards::new(
        outbox.clone(),
        Arc::new(FakePoster::default()),
        Some(TEST_OPEN_ID.into()),
        None,
    ));
    // The card is posted first: a click only counts from the card message the hub posted.
    assert_eq!(cards.sync().await.unwrap(), (1, 0));
    let ingest = Arc::new(Ingest::new(
        store.clone(),
        IngestConfig {
            owner_open_id: Some(TEST_OPEN_ID.into()),
            ..IngestConfig::default()
        },
    ));
    let handler = Arc::new(FeishuInbound::new(
        ingest,
        Arc::new(BudgetedSink::new(cards)),
    ));
    let client = FeishuWsClient::new(
        test_ws_config(gw.http_url.clone()),
        handler,
        Arc::new(NoopBackfillHook),
    )
    .unwrap();
    let handle = client.start();
    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    let click = serde_json::to_vec(&json!({
        "schema": "2.0",
        "header": { "event_id": "ev_demo_card_approve", "event_type": "card.action.trigger",
                    "create_time": "1700000001000", "app_id": TEST_APP_ID },
        "event": {
            "operator": { "open_id": TEST_OPEN_ID },
            "action": { "tag": "button",
                        "value": { "ut": "ut_approval", "ap": rec.approval_id.clone().unwrap(), "v": 1, "d": "approve" } },
            "context": { "open_message_id": "om_card_1", "open_chat_id": "oc_demo_dm_owner" }
        }
    }))
    .unwrap();
    let sent_at = Instant::now();
    gw.send_frame(make_data_frame(
        301,
        "om_demo_card_msg_9",
        message_type::CARD,
        1,
        0,
        click,
    ));
    let ack = gw.recv_ack(Duration::from_secs(3)).await;
    let latency = ack.received_at.duration_since(sent_at);
    assert!(
        latency < Duration::from_secs(3),
        "card ack took {latency:?}"
    );
    eprintln!(
        "[s1-feishu] approval card ack={:.2}ms",
        latency.as_secs_f64() * 1000.0
    );
    let payload: AckPayload =
        serde_json::from_slice(ack.frame.payload.as_deref().unwrap()).unwrap();
    assert_eq!(payload.code, 200);
    let body: Value =
        serde_json::from_slice(&BASE64_STANDARD.decode(payload.data.unwrap()).unwrap()).unwrap();
    assert_eq!(body["toast"]["type"], "success");
    assert_eq!(body["card"]["type"], "raw");
    let id = rec.outbox_id.clone();
    let status: String = store
        .read_blocking(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT status FROM outbox WHERE id = ?1",
                [id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(status, tag(&OutboxStatus::Approved));
    handle.close().await.expect("clean shutdown");
}

/// Card clicks take the whole card budget, messages a store write; records the order per chat.
struct LoadHandler {
    card_delay: Duration,
    msg_delay: Duration,
    seen: Mutex<Vec<(String, String)>>,
}

impl EventHandler for LoadHandler {
    fn handle(
        &self,
        event: FeishuEvent,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Value>, FeishuError>> + Send + '_>> {
        Box::pin(async move {
            match &event {
                FeishuEvent::CardActionTrigger { .. } => tokio::time::sleep(self.card_delay).await,
                FeishuEvent::ImMessageReceiveV1 { event: e, .. } => {
                    tokio::time::sleep(self.msg_delay).await;
                    self.seen
                        .lock()
                        .unwrap()
                        .push((e.message.chat_id.clone(), e.message.message_id.clone()));
                }
                FeishuEvent::Unknown { .. } => {}
            }
            Ok(None)
        })
    }
}

fn im_message_in(chat: &str, message_id: &str) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(&sample_im_message_json("load")).unwrap();
    v["header"]["event_id"] = json!(format!("ev_{message_id}"));
    v["event"]["message"]["chat_id"] = json!(chat);
    v["event"]["message"]["message_id"] = json!(message_id);
    serde_json::to_vec(&v).unwrap()
}

/// #379 MF-3 load test: a burst of slow card clicks and messages across chats. Each frame is acked
/// within the budget counted from when it was sent (no head-of-line wait behind slower frames), pings
/// keep the connection up, and messages of one chat are still handled in the order they came.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_burst_of_slow_frames_acks_each_within_budget_and_keeps_chat_order() {
    let cfg = ServerClientConfig {
        reconnect_count: -1,
        reconnect_interval_secs: 5,
        reconnect_nonce_secs: 0,
        ping_interval_secs: 5, // 100 ms at the test timing unit
    };
    let mut gw = FakeGateway::start(cfg.clone(), cfg, 0).await;
    let handler = Arc::new(LoadHandler {
        card_delay: Duration::from_millis(1_000),
        msg_delay: Duration::from_millis(150),
        seen: Mutex::new(Vec::new()),
    });
    let client = FeishuWsClient::new(
        test_ws_config(gw.http_url.clone()),
        Arc::clone(&handler) as Arc<dyn EventHandler>,
        Arc::new(NoopBackfillHook),
    )
    .expect("build client");
    let handle = client.start();
    gw.wait_for_connections(1, Duration::from_secs(3)).await;

    let chats = ["oc_fake_c1", "oc_fake_c2", "oc_fake_c3"];
    let mut sent = std::collections::HashMap::new();
    let mut seq = 500u64;
    for round in 0..4 {
        for _ in 0..2 {
            seq += 1;
            sent.insert(seq, Instant::now());
            gw.send_frame(make_data_frame(
                seq,
                &format!("om_fake_card_{seq}"),
                message_type::CARD,
                1,
                0,
                sample_card_action_json(),
            ));
        }
        for chat in chats {
            seq += 1;
            sent.insert(seq, Instant::now());
            gw.send_frame(make_data_frame(
                seq,
                &format!("om_fake_frame_{seq}"),
                message_type::EVENT,
                1,
                0,
                im_message_in(chat, &format!("om_fake_{chat}_{round}")),
            ));
        }
    }
    let total = sent.len();
    let mut worst = Duration::ZERO;
    for _ in 0..total {
        let ack = gw.recv_ack(Duration::from_secs(5)).await;
        let lat = ack.received_at.duration_since(sent[&ack.frame.seq_id]);
        worst = worst.max(lat);
        let payload: AckPayload =
            serde_json::from_slice(ack.frame.payload.as_deref().unwrap()).unwrap();
        assert_eq!(payload.code, 200, "frame {} timed out", ack.frame.seq_id);
    }
    // Serial handling would be 8 × 1 s + 12 × 150 ms ≈ 9.8 s for the last ack. Each chat's four
    // messages in a row take ~600 ms; a card ~1 s.
    assert!(worst < Duration::from_millis(1_400), "worst ack {worst:?}");
    eprintln!(
        "[load] {total} frames, worst ack {:.0} ms",
        worst.as_secs_f64() * 1000.0
    );
    assert_eq!(handle.state(), ConnectionState::Connected);
    let seen = handler.seen.lock().unwrap().clone();
    for chat in chats {
        let order: Vec<&str> = seen
            .iter()
            .filter(|(c, _)| c == chat)
            .map(|(_, m)| m.as_str())
            .collect();
        let want: Vec<String> = (0..4).map(|r| format!("om_fake_{chat}_{r}")).collect();
        assert_eq!(order, want, "{chat} out of order");
    }
    handle.close().await.expect("clean shutdown");
}
