//! `OpenApi` against a tiny local HTTP fake: token caching and refresh, query shape, paging, and that
//! neither the app secret nor the tenant token shows up in errors.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

const APP_ID: &str = "cli_fake_app_001";
const APP_SECRET: &str = "fake-app-secret-never-log-424242";
const TOKEN_A: &str = "t-fake-tenant-token-aaaa";
const TOKEN_B: &str = "t-fake-tenant-token-bbbb";

#[derive(Debug, Clone)]
struct Req {
    method: String,
    target: String,
    auth: Option<String>,
    body: Value,
}

/// Responder gets (request, nth call of that path) and returns the JSON body.
type Responder = Arc<dyn Fn(&Req, usize) -> Value + Send + Sync>;

struct FakeOpenApi {
    url: String,
    reqs: Arc<Mutex<Vec<Req>>>,
}

async fn fake(responder: Responder) -> FakeOpenApi {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let reqs = Arc::new(Mutex::new(Vec::new()));
    let counts: Arc<Mutex<std::collections::HashMap<String, usize>>> = Arc::default();
    let reqs2 = reqs.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let reqs = reqs2.clone();
            let counts = counts.clone();
            let responder = responder.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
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
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_owned();
                let target = first.next().unwrap_or("").to_owned();
                let mut len = 0usize;
                let mut auth = None;
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            len = v.trim().parse().unwrap_or(0);
                        } else if k.eq_ignore_ascii_case("authorization") {
                            auth = Some(v.trim().to_owned());
                        }
                    }
                }
                while buf.len() < head_end + len {
                    let n = match s.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body =
                    serde_json::from_slice(&buf[head_end..head_end + len]).unwrap_or(Value::Null);
                let req = Req {
                    method,
                    target,
                    auth,
                    body,
                };
                let path = req.target.split('?').next().unwrap_or("").to_owned();
                let nth = {
                    let mut c = counts.lock().unwrap();
                    let e = c.entry(path).or_default();
                    *e += 1;
                    *e
                };
                let resp = responder(&req, nth).to_string();
                reqs.lock().unwrap().push(req);
                let out = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    FakeOpenApi { url, reqs }
}

fn api(url: &str) -> OpenApi {
    OpenApi::new(
        Some(url),
        APP_ID,
        SecretString::new(APP_SECRET),
        Duration::from_secs(5),
    )
    .unwrap()
}

fn token_resp(token: &str) -> Value {
    json!({ "code": 0, "msg": "ok", "tenant_access_token": token, "expire": 7200 })
}

fn query(target: &str) -> std::collections::HashMap<String, String> {
    url::Url::parse(&format!("http://x{target}"))
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

#[tokio::test]
async fn lists_messages_with_cached_token_and_paging() {
    let f = fake(Arc::new(|req: &Req, _| {
        if req.target.starts_with("/open-apis/auth/") {
            return token_resp(TOKEN_A);
        }
        let q = query(&req.target);
        let item = |id: &str| json!({
            "message_id": id, "msg_type": "text", "create_time": "1700000000000", "chat_id": "oc_fake_g",
            "sender": { "id": "ou_fake_s", "id_type": "open_id", "sender_type": "user" },
            "body": { "content": "{\"text\":\"hi\"}" }, "deleted": false, "updated": false
        });
        match q.get("page_token").map(String::as_str) {
            None => json!({ "code": 0, "data": { "has_more": true, "page_token": "p2", "items": [item("om_fake_1")] } }),
            Some(_) => json!({ "code": 0, "data": { "has_more": false, "page_token": "", "items": [item("om_fake_2")] } }),
        }
    }))
    .await;
    let api = api(&f.url);
    let p1 = api
        .list_messages("oc_fake_g", 100, 200, None)
        .await
        .unwrap();
    assert_eq!(p1.items[0].message_id, "om_fake_1");
    assert_eq!(p1.next.as_deref(), Some("p2"));
    let p2 = api
        .list_messages("oc_fake_g", 100, 200, Some("p2"))
        .await
        .unwrap();
    assert_eq!(p2.items[0].message_id, "om_fake_2");
    assert_eq!(
        p2.next, None,
        "has_more=false ends paging even with a token present"
    );

    let reqs = f.reqs.lock().unwrap().clone();
    let token_calls: Vec<_> = reqs
        .iter()
        .filter(|r| r.target.contains("tenant_access_token"))
        .collect();
    assert_eq!(token_calls.len(), 1, "token cached across calls");
    assert_eq!(token_calls[0].method, "POST");
    assert_eq!(token_calls[0].body["app_id"], APP_ID);
    let list = reqs
        .iter()
        .find(|r| r.target.starts_with("/open-apis/im/v1/messages"))
        .unwrap();
    assert_eq!(list.method, "GET");
    assert_eq!(
        list.auth.as_deref(),
        Some(format!("Bearer {TOKEN_A}").as_str())
    );
    let q = query(&list.target);
    assert_eq!(q["container_id_type"], "chat");
    assert_eq!(q["container_id"], "oc_fake_g");
    assert_eq!(q["start_time"], "100");
    assert_eq!(q["end_time"], "200");
    assert_eq!(q["sort_type"], "ByCreateTimeAsc");
    assert_eq!(q["page_size"], "50");
}

#[tokio::test]
async fn refreshes_token_once_when_rejected() {
    let token_n = Arc::new(AtomicUsize::new(0));
    let tn = token_n.clone();
    let f = fake(Arc::new(move |req: &Req, nth| {
        if req.target.starts_with("/open-apis/auth/") {
            let n = tn.fetch_add(1, Ordering::SeqCst);
            return token_resp(if n == 0 { TOKEN_A } else { TOKEN_B });
        }
        if nth == 1 {
            json!({ "code": 99991663, "msg": "invalid access token" })
        } else {
            json!({ "code": 0, "data": { "has_more": false, "items": [{ "chat_id": "oc_fake_g", "name": "项目群" }] } })
        }
    }))
    .await;
    let page = api(&f.url).list_chats(None).await.unwrap();
    assert_eq!(page.items[0].name, "项目群");
    assert_eq!(token_n.load(Ordering::SeqCst), 2);
    let last = f.reqs.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        last.auth.as_deref(),
        Some(format!("Bearer {TOKEN_B}").as_str())
    );
}

#[tokio::test]
async fn errors_never_carry_secret_or_token() {
    let f = fake(Arc::new(|req: &Req, _| {
        if req.target.starts_with("/open-apis/auth/") {
            return token_resp(TOKEN_A);
        }
        // A hostile / buggy server echoing credentials back in its message.
        json!({ "code": 230002, "msg": format!("bot not in chat {APP_SECRET} Bearer {TOKEN_A} {APP_ID}") })
    }))
    .await;
    let err = api(&f.url)
        .list_messages("oc_fake_g", 1, 2, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("230002"), "{err}");
    for s in [APP_SECRET, TOKEN_A, APP_ID] {
        assert!(!err.contains(s), "leaked {s}: {err}");
    }

    let f = fake(Arc::new(
        |_: &Req, _| json!({ "code": 10003, "msg": format!("bad app {APP_SECRET}") }),
    ))
    .await;
    let err = api(&f.url).list_chats(None).await.unwrap_err().to_string();
    assert!(err.contains("10003") && !err.contains(APP_SECRET), "{err}");
}

#[tokio::test]
async fn cardkit_calls_have_the_documented_shapes() {
    use crate::feishu::cardkit::{CardKitApi, CardTarget, STREAM_ELEMENT, streaming_card};
    let f = fake(Arc::new(|req: &Req, _| {
        if req.target.starts_with("/open-apis/auth/") {
            return token_resp(TOKEN_A);
        }
        match (
            req.method.as_str(),
            req.target.split('?').next().unwrap_or(""),
        ) {
            ("POST", "/open-apis/cardkit/v1/cards") => {
                json!({ "code": 0, "data": { "card_id": "card_fake_9" } })
            }
            ("POST", "/open-apis/im/v1/messages") => {
                json!({ "code": 0, "data": { "message_id": "om_fake_m" } })
            }
            ("PUT", _) | ("PATCH", _) => json!({ "code": 0, "data": {} }),
            _ => json!({ "code": 99_999, "msg": "unexpected" }),
        }
    }))
    .await;
    let api = api(&f.url);
    let card_id = api.create_card(&streaming_card(None, "…")).await.unwrap();
    assert_eq!(card_id, "card_fake_9");
    let m = api
        .send_card(
            &CardTarget::Chat {
                chat_id: "oc_fake_g".into(),
            },
            &card_id,
        )
        .await
        .unwrap();
    assert_eq!(m, "om_fake_m");
    api.update_text(&card_id, STREAM_ELEMENT, "abc", 7)
        .await
        .unwrap();
    api.close_streaming(&card_id, 8).await.unwrap();

    let reqs = f.reqs.lock().unwrap().clone();
    let body_of = |method: &str| reqs.iter().find(|r| r.method == method).unwrap().clone();
    let create = reqs
        .iter()
        .find(|r| r.target == "/open-apis/cardkit/v1/cards")
        .unwrap();
    assert_eq!(create.body["type"], "card_json");
    let data: Value = serde_json::from_str(create.body["data"].as_str().unwrap()).unwrap();
    assert_eq!(data["config"]["streaming_mode"], true);
    let send = reqs
        .iter()
        .find(|r| r.target.starts_with("/open-apis/im/v1/messages"))
        .unwrap();
    assert_eq!(query(&send.target)["receive_id_type"], "chat_id");
    assert_eq!(send.body["msg_type"], "interactive");
    let content: Value = serde_json::from_str(send.body["content"].as_str().unwrap()).unwrap();
    assert_eq!(content["data"]["card_id"], "card_fake_9");
    let put = body_of("PUT");
    assert_eq!(
        put.target,
        format!("/open-apis/cardkit/v1/cards/card_fake_9/elements/{STREAM_ELEMENT}/content")
    );
    assert_eq!(put.body, json!({ "content": "abc", "sequence": 7 }));
    let patch = body_of("PATCH");
    assert_eq!(
        patch.target,
        "/open-apis/cardkit/v1/cards/card_fake_9/settings"
    );
    assert_eq!(patch.body["sequence"], 8);
    let settings: Value = serde_json::from_str(patch.body["settings"].as_str().unwrap()).unwrap();
    assert_eq!(settings["config"]["streaming_mode"], false);
    assert_eq!(
        put.auth.as_deref(),
        Some(format!("Bearer {TOKEN_A}").as_str())
    );
}

#[tokio::test]
async fn reaction_calls_have_the_documented_shapes() {
    use crate::feishu::reaction::ReactionApi;
    let f = fake(Arc::new(|req: &Req, _| {
        if req.target.starts_with("/open-apis/auth/") {
            return token_resp(TOKEN_A);
        }
        match (req.method.as_str(), req.target.as_str()) {
            ("POST", "/open-apis/im/v1/messages/om_fake_dm/reactions") => {
                json!({ "code": 0, "data": { "reaction_id": "rc_fake_1", "reaction_type": { "emoji_type": "OnIt" } } })
            }
            ("DELETE", "/open-apis/im/v1/messages/om_fake_dm/reactions/rc_fake_1") => {
                json!({ "code": 0, "data": { "reaction_id": "rc_fake_1" } })
            }
            _ => json!({ "code": 99_999, "msg": "unexpected" }),
        }
    }))
    .await;
    let api = api(&f.url);
    let id = api.add_reaction("om_fake_dm", "OnIt").await.unwrap();
    assert_eq!(id, "rc_fake_1");
    api.delete_reaction("om_fake_dm", &id).await.unwrap();
    let reqs = f.reqs.lock().unwrap().clone();
    let add = reqs
        .iter()
        .find(|r| r.method == "POST" && r.target.contains("/reactions"))
        .unwrap();
    assert_eq!(
        add.body,
        json!({ "reaction_type": { "emoji_type": "OnIt" } })
    );
    assert_eq!(
        add.auth.as_deref(),
        Some(format!("Bearer {TOKEN_A}").as_str())
    );
    assert!(reqs.iter().any(|r| r.method == "DELETE"));
}

#[tokio::test]
async fn write_errors_say_whether_the_request_may_have_landed() {
    use crate::feishu::openapi::ApiCallError;
    let f = fake(Arc::new(|req: &Req, _| {
        if req.target.starts_with("/open-apis/auth/") {
            return token_resp(TOKEN_A);
        }
        json!({ "code": 230_001, "msg": "bot not in chat" })
    }))
    .await;
    let api = api(&f.url);
    let e = api
        .call::<Value>(
            reqwest::Method::POST,
            "/im/v1/messages",
            &[],
            Some(&json!({})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, ApiCallError::Code { code: 230_001, .. }),
        "{e:?}"
    );
    // Nothing listening: never reached Feishu.
    let closed = super::OpenApi::new(
        Some("http://127.0.0.1:9"),
        APP_ID,
        SecretString::new(APP_SECRET),
        Duration::from_secs(2),
    )
    .unwrap();
    let e = closed
        .call::<Value>(
            reqwest::Method::POST,
            "/im/v1/messages",
            &[],
            Some(&json!({})),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, ApiCallError::NotSent(_)), "{e:?}");
    assert!(!e.to_string().contains(APP_SECRET));
}

#[tokio::test]
async fn a_plain_text_429_is_rate_limited_not_uncertain() {
    use crate::feishu::openapi::ApiCallError;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let out = if head.contains("/open-apis/auth/") {
                    let body = token_resp(TOKEN_A).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: text/plain\r\nContent-Length: 12\r\nConnection: close\r\n\r\nslow down!!!".to_owned()
                };
                let _ = s.write_all(out.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    let e = api(&url)
        .call::<Value>(
            reqwest::Method::PUT,
            "/cardkit/v1/cards/c/elements/e/content",
            &[],
            Some(&json!({})),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, ApiCallError::Code { http: 429, .. }), "{e:?}");
    assert!(crate::feishu::cardkit::is_rate_limited(&e));
}
