//! §3.2: the bridge token reaches `serve` over its own pipe; what the agent runs (`connect`) carries no token,
//! yet tool calls through it are bound to the token's lane/run. Expired tokens are refused.

mod common;

use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_client_protocol::v1::schema::McpServer;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use ut_node::bridge::{Bridge, TokenClaims, mint_token};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn call_whoami(server: &McpServer) -> Value {
    let McpServer::Stdio(s) = server else {
        panic!("stdio entry expected")
    };
    assert!(s.env.is_empty(), "mcpServers entry must carry no env");
    let mut child = Command::new(&s.command)
        .args(&s.args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ut_whoami","arguments":{}}}),
    ] {
        stdin
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
    }
    let mut last = Value::Null;
    for _ in 0..3 {
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        last = serde_json::from_str(&line).unwrap();
    }
    last
}

#[tokio::test]
async fn token_travels_by_pipe_only() {
    common::run_bounded("token_travels_by_pipe_only", async move {
        let claims = TokenClaims {
            lane: "lane-demo".into(),
            run: "run-42".into(),
            source: "job".into(),
            exp: now() + 600,
        };
        let token = mint_token(&claims, "fakesig");
        let bridge = Bridge::start(env!("CARGO_BIN_EXE_ut-node").as_ref(), &token)
            .await
            .unwrap();
        let server = bridge.mcp_server("untread");
        let text = serde_json::to_string(&server).unwrap();
        assert!(
            !text.contains(&token) && !text.contains("fakesig"),
            "token leaked into mcpServers: {text}"
        );

        let r = call_whoami(&server).await;
        let body: Value = serde_json::from_str(
            r.pointer("/result/content/0/text")
                .and_then(Value::as_str)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            body,
            json!({"lane": "lane-demo", "run": "run-42", "source": "job"})
        );
        assert_eq!(r.pointer("/result/isError"), Some(&json!(false)));
        bridge.stop().await;
    })
    .await;
}

#[tokio::test]
async fn expired_token_is_refused() {
    common::run_bounded("expired_token_is_refused", async move {
        let claims = TokenClaims {
            lane: "l".into(),
            run: "r".into(),
            source: "owner".into(),
            exp: now() - 1,
        };
        let bridge = Bridge::start(
            env!("CARGO_BIN_EXE_ut-node").as_ref(),
            &mint_token(&claims, "s"),
        )
        .await
        .unwrap();
        let r = call_whoami(&bridge.mcp_server("untread")).await;
        assert_eq!(r.pointer("/result/isError"), Some(&json!(true)));
        bridge.stop().await;
    })
    .await;
}
