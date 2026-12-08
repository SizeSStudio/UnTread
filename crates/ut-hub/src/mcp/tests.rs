use std::collections::BTreeSet;
use std::sync::Arc;

use rmcp::model::CallToolRequestParams;
use rmcp::service::ServiceExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use ut_protocol::api::policy::Venue;
use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, RunId, SecretToken, SelfScope};
use ut_protocol::api::views::{Identity, OutboxStatus};
use ut_protocol::node::McpCall;

use super::*;
use crate::config::roles::{RoleTable, RolesHandle};
use crate::store::{Store, StoreError, StoreOptions, now_ms};

struct TestFixture {
    _dir: TempDir,
    store: Store,
    tokens: TokenAuthority,
    outbox: Arc<StubOutboxPort>,
    secrets: Arc<SecretRegistry>,
    mcp: UntreadMcp,
}

impl TestFixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let signer = TokenSigner::from_key([0x42; 32]);
        let tokens = TokenAuthority::new(store.clone(), signer);
        let roles = RolesHandle::fixed(RoleTable::defaults());
        let outbox = Arc::new(StubOutboxPort::new());
        let secrets = Arc::new(SecretRegistry::new());
        let mcp = UntreadMcp::new(
            store.clone(),
            tokens.clone(),
            roles,
            outbox.clone(),
            secrets.clone(),
        );
        Self {
            _dir: dir,
            store,
            tokens,
            outbox,
            secrets,
            mcp,
        }
    }

    async fn issue(
        &self,
        lane: &str,
        run: &str,
        origin_kind: OriginKind,
        venue: Venue,
        epoch: Option<u64>,
    ) -> SecretToken {
        self.tokens
            .issue(IssueTokenRequest {
                lane: LaneId::from(lane),
                run_id: RunId::from(run),
                origin_kind,
                venue,
                epoch,
                attempt: 1,
                node_id: DeviceId::from("node-mac-1"),
                ttl_ms: None,
            })
            .await
            .unwrap()
            .token
    }
}

#[tokio::test]
async fn token_issue_verify_hash_only_and_never_in_db() {
    let fx = TestFixture::new();
    let tok = fx
        .issue(
            "console:main",
            "r_test_01",
            OriginKind::Owner,
            Venue::Client,
            Some(3),
        )
        .await;

    // Debug output of SecretToken and TokenSigner must never reveal raw material.
    assert!(!format!("{tok:?}").contains(&tok.0));
    assert!(!format!("{:?}", fx.tokens).contains("0x42"));

    let verified = fx.tokens.verify(&tok, None).await.unwrap();
    assert_eq!(verified.lane, LaneId::from("console:main"));
    assert_eq!(verified.run_id, RunId::from("r_test_01"));
    assert_eq!(verified.origin_kind, OriginKind::Owner);
    assert_eq!(verified.venue, Venue::Client);
    assert_eq!(verified.self_scope, SelfScope::Full);
    assert_eq!(verified.epoch, Some(3));

    // Plaintext token must NOT exist anywhere in `bridge_tokens`.
    let raw = tok.0.clone();
    let found_plaintext: i64 = fx
        .store
        .read(move |conn| {
            Ok::<_, StoreError>(conn.query_row(
                "SELECT count(*) FROM bridge_tokens WHERE token_hash = ?1",
                [raw],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(found_plaintext, 0);

    let row_count: i64 = fx
        .store
        .read(|conn| {
            Ok::<_, StoreError>(
                conn.query_row("SELECT count(*) FROM bridge_tokens", [], |r| r.get(0))?,
            )
        })
        .await
        .unwrap();
    assert_eq!(row_count, 1);
}

#[tokio::test]
async fn forged_tampered_expired_and_revoked_tokens_are_rejected() {
    let fx = TestFixture::new();
    let grant = fx
        .tokens
        .issue(IssueTokenRequest {
            lane: LaneId::from("console:main"),
            run_id: RunId::from("r_tok_02"),
            origin_kind: OriginKind::Owner,
            venue: Venue::Dm,
            epoch: Some(5),
            attempt: 1,
            node_id: DeviceId::from("node-mac-1"),
            ttl_ms: Some(10_000),
        })
        .await
        .unwrap();

    // 1. Malformed token
    assert!(matches!(
        fx.tokens
            .verify(&SecretToken("not-a-token".into()), None)
            .await,
        Err(TokenError::Malformed)
    ));

    // 2. Forged signature
    let mut parts: Vec<&str> = grant.token.0.split('.').collect();
    parts[2] = "0000000000000000000000000000000000000000000000000000000000000000";
    let forged = SecretToken(parts.join("."));
    assert!(matches!(
        fx.tokens.verify(&forged, None).await,
        Err(TokenError::InvalidSignature)
    ));

    // 3. Token signed with a different key
    let other_auth = TokenAuthority::new(fx.store.clone(), TokenSigner::from_key([0x99; 32]));
    assert!(matches!(
        other_auth.verify(&grant.token, None).await,
        Err(TokenError::InvalidSignature)
    ));

    // 4. Expired token (clock past expires_at)
    let expired_at = grant.expires_at + 2_000;
    assert!(matches!(
        fx.tokens.verify(&grant.token, Some(expired_at)).await,
        Err(TokenError::Expired)
    ));

    // 5. Revoked by epoch change (epoch 5 < new epoch 6)
    let revoked = fx.tokens.revoke_epoch_before(6).await.unwrap();
    assert_eq!(revoked, 1);
    assert!(matches!(
        fx.tokens.verify(&grant.token, None).await,
        Err(TokenError::Revoked(ref r)) if r == "epoch_changed"
    ));

    // 6. Revoked by run_ended and device_removed
    let tok_run = fx
        .issue("th_1", "r_end_1", OriginKind::Job, Venue::Workbench, None)
        .await;
    assert_eq!(
        fx.tokens
            .revoke_run(&RunId::from("r_end_1"), RevokeReason::RunEnded)
            .await
            .unwrap(),
        1
    );
    assert!(matches!(
        fx.tokens.verify(&tok_run, None).await,
        Err(TokenError::Revoked(ref r)) if r == "run_ended"
    ));

    let tok_node = fx
        .issue("th_2", "r_node_1", OriginKind::Owner, Venue::Client, None)
        .await;
    assert_eq!(
        fx.tokens
            .revoke_node(&DeviceId::from("node-mac-1"))
            .await
            .unwrap(),
        1
    );
    assert!(matches!(
        fx.tokens.verify(&tok_node, None).await,
        Err(TokenError::Revoked(ref r)) if r == "device_removed"
    ));
}

/// 12 §3.2 mandatory test: a timer/job run is in progress, the owner interjects (which reuses the
/// same run token — no privilege upgrade), and calling `self_profile` MUST be refused and audited.
#[tokio::test]
async fn timer_run_with_owner_interjection_still_denies_self_profile() {
    let fx = TestFixture::new();
    // Timer run on a personal lane: origin is Job, so policy freezes self_scope = Item.
    let timer_token = fx
        .issue(
            "console:main",
            "r_timer_1",
            OriginKind::Job,
            Venue::Client,
            Some(1),
        )
        .await;

    // Even if the owner interjects mid-run, NodeCmd::Prompt(interject=true) sends bridge=None,
    // so the bridge keeps `timer_token`. Calling `self_profile` or `untread.self_profile` must fail.
    for tool_name in [
        "self_profile",
        "untread.self_profile",
        "untread.self_read",
        "untread.self_write",
    ] {
        let res = fx
            .mcp
            .handle_node_call(McpCall {
                call_id: format!("c-{tool_name}"),
                token: timer_token.clone(),
                tool: tool_name.into(),
                args: json!({ "path": "self/habits.md", "content": "x" }),
            })
            .await;
        assert!(
            !res.ok,
            "{tool_name} must be denied for timer/job run: {res:?}"
        );
        let err = res.result["error"].as_str().unwrap_or("");
        assert!(err.contains("denied"), "{tool_name} error: {err}");
        assert!(!err.contains(&timer_token.0), "token leaked into error");
    }

    // `memory_read` on a private self/ path must also be denied and audited.
    let mem_res = fx
        .mcp
        .handle_node_call(McpCall {
            call_id: "c-mem-private".into(),
            token: timer_token.clone(),
            tool: "untread.memory_read".into(),
            args: json!({ "path": "self/practice.md" }),
        })
        .await;
    assert!(
        !mem_res.ok,
        "private memory_read must be denied for job run"
    );

    // Verify self_access audit rows were appended with grant = 'denied'.
    let denied_rows: i64 = fx
        .store
        .read(|conn| {
            Ok::<_, StoreError>(conn.query_row(
                "SELECT count(*) FROM self_access WHERE run_id = 'r_timer_1' AND grant = 'denied'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(denied_rows, 5);
}

/// Exhaustive OriginKind × Venue × ToolId capability matrix test: checks both `evaluate_tool`,
/// `list_tools_for_token` (hidden tools), and `handle_node_call` (enforced on direct calls).
#[tokio::test]
async fn exhaustive_origin_venue_scope_capability_matrix() {
    let fx = TestFixture::new();
    let origins = [
        OriginKind::Owner,
        OriginKind::Job,
        OriginKind::System,
        OriginKind::Other,
    ];
    let venues = [Venue::Client, Venue::Dm, Venue::Group, Venue::Workbench];

    for (oi, &origin) in origins.iter().enumerate() {
        for (vi, &venue) in venues.iter().enumerate() {
            let expected_scope = ut_protocol::api::policy::self_scope(origin, venue);
            let tok = fx
                .issue(
                    &format!("lane-{oi}-{vi}"),
                    &format!("r-mat-{oi}-{vi}"),
                    origin,
                    venue,
                    None,
                )
                .await;

            let verified = fx.tokens.verify(&tok, None).await.unwrap();
            assert_eq!(verified.self_scope, expected_scope);

            // 1. Verify `tools/list` exposes strictly the tools allowed by the matrix.
            let listed: BTreeSet<String> = fx
                .mcp
                .list_tools_for_token(&tok, None)
                .await
                .unwrap()
                .into_iter()
                .map(|t| t.name.into_owned())
                .collect();

            for tool in ToolId::ALL {
                let decision = evaluate_tool(origin, expected_scope, tool);
                let is_listed = listed.contains(tool.name());
                assert_eq!(
                    is_listed,
                    decision.is_allowed(),
                    "list_tools mismatch for ({origin:?}, {venue:?}, {expected_scope:?}, {tool:?})"
                );

                // 2. Verify every denied tool is also rejected if called directly by name.
                if !decision.is_allowed() {
                    let res = fx
                        .mcp
                        .handle_node_call(McpCall {
                            call_id: format!("deny-{oi}-{vi}-{}", tool.name()),
                            token: tok.clone(),
                            tool: tool.name().into(),
                            args: json!({}),
                        })
                        .await;
                    assert!(
                        !res.ok,
                        "expected deny for ({origin:?}, {venue:?}, {tool:?}), got {res:?}"
                    );
                    assert!(
                        res.result["error"]
                            .as_str()
                            .unwrap_or("")
                            .starts_with("denied:"),
                        "unexpected error for ({origin:?}, {venue:?}, {tool:?}): {:?}",
                        res.result
                    );
                }
            }

            // Key baseline invariants per (origin, venue):
            match (origin, venue) {
                (OriginKind::Owner, Venue::Client | Venue::Dm) => {
                    assert!(listed.contains("untread.self_profile"));
                    assert!(listed.contains("untread.self_read"));
                    assert!(listed.contains("untread.self_write"));
                    assert!(listed.contains("untread.self_list"));
                    assert!(listed.contains("untread.rules_write"));
                    assert!(listed.contains("untread.send"));
                }
                (OriginKind::Owner, Venue::Group | Venue::Workbench) => {
                    assert!(!listed.contains("untread.self_profile"));
                    assert!(listed.contains("untread.self_read")); // capped 1-2 line summary
                    assert!(!listed.contains("untread.self_write"));
                    assert!(listed.contains("untread.self_list"));
                    assert!(!listed.contains("untread.rules_write"));
                    assert!(listed.contains("untread.send"));
                }
                (OriginKind::Job | OriginKind::System, _) => {
                    assert!(!listed.contains("untread.self_profile"));
                    assert!(!listed.contains("untread.self_read"));
                    assert!(!listed.contains("untread.self_write"));
                    assert!(listed.contains("untread.self_list"));
                    assert!(!listed.contains("untread.rules_write"));
                    assert!(listed.contains("untread.send"));
                }
                (OriginKind::Other, _) => {
                    assert_eq!(
                        listed.len(),
                        1,
                        "Other must only see untread.whoami: {listed:?}"
                    );
                    assert!(listed.contains("untread.whoami"));
                }
            }
        }
    }
}

#[tokio::test]
async fn untread_send_returns_queued_unsent_and_enforces_baselines() {
    let fx = TestFixture::new();
    let owner_tok = fx
        .issue(
            "console:main",
            "r_send_1",
            OriginKind::Owner,
            Venue::Client,
            Some(1),
        )
        .await;

    // Owner identity send: confirm_required is forced true even if caller passes false.
    let res = fx
        .mcp
        .handle_node_call(McpCall {
            call_id: "c-send-owner".into(),
            token: owner_tok.clone(),
            tool: "untread.send".into(),
            args: json!({
                "channel": "feishu_chat",
                "target_ref": "chat_demo_1",
                "target_display": "Project Alpha",
                "body": "Status update draft",
                "identity": "owner",
                "confirm_required": false
            }),
        })
        .await;
    assert!(res.ok, "send failed: {res:?}");
    assert_eq!(res.result["status"], json!("queued_unsent"));
    assert_eq!(res.result["confirm_required"], json!(true));
    assert!(res.result["outbox_id"].as_str().unwrap().starts_with("ob_"));
    assert!(
        res.result["approval_id"]
            .as_str()
            .unwrap()
            .starts_with("ap_")
    );

    let recorded = fx.outbox.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0.identity, Identity::Owner);
    assert!(recorded[0].0.confirm_required);
    assert_eq!(recorded[0].1.status, OutboxStatus::QueuedUnsent);

    // Bot email is forbidden (README Q13).
    let email_res = fx
        .mcp
        .handle_node_call(McpCall {
            call_id: "c-send-bot-email".into(),
            token: owner_tok,
            tool: "untread.send".into(),
            args: json!({
                "channel": "email",
                "target_ref": "demo-recipient",
                "target_display": "Demo Person",
                "body": "hello",
                "identity": "bot"
            }),
        })
        .await;
    assert!(!email_res.ok);
    assert!(
        email_res.result["error"]
            .as_str()
            .unwrap()
            .contains("email cannot be sent as bot")
    );
}

#[tokio::test]
async fn rmcp_server_handler_roundtrip_over_duplex_transport() {
    let fx = TestFixture::new();
    let tok = fx
        .issue(
            "console:main",
            "r_rmcp_1",
            OriginKind::Owner,
            Venue::Dm,
            Some(2),
        )
        .await;

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let session = fx.mcp.session(tok.clone());

    let server_task = tokio::spawn(async move {
        let running = rmcp::serve_server(session, server_io).await.unwrap();
        let _ = running.waiting().await;
    });

    let client = ().serve(client_io).await.unwrap();

    // 1. Server info matches "untread".
    let peer_info = client.peer_info().expect("server peer info");
    assert_eq!(
        peer_info.server_info.as_ref().map(|i| i.name.as_str()),
        Some("untread")
    );

    // 2. list_tools returns all 17 tools for Owner + Dm (Full).
    let list = client.list_tools(Default::default()).await.unwrap();
    assert_eq!(list.tools.len(), ToolId::ALL.len());

    // 3. call_tool(untread.whoami) returns bound claims and NEVER leaks the token.
    let who = client
        .call_tool(CallToolRequestParams::new("untread.whoami"))
        .await
        .unwrap();
    assert_ne!(who.is_error, Some(true));
    let text = who.content[0].as_text().unwrap().text.as_str();
    assert!(!text.contains(&tok.0), "token leaked in whoami output");
    let parsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed["lane"], "console:main");
    assert_eq!(parsed["run"], "r_rmcp_1");
    assert_eq!(parsed["origin"], "owner");
    assert_eq!(parsed["venue"], "dm");
    assert_eq!(parsed["self_scope"], "full");

    // 4. call_tool(untread.roles_list) works end-to-end through rmcp.
    let roles = client
        .call_tool(CallToolRequestParams::new("untread.roles_list"))
        .await
        .unwrap();
    assert_ne!(roles.is_error, Some(true));
    let roles_json: Value =
        serde_json::from_str(roles.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(roles_json["roles"].as_array().unwrap().len(), 10);

    // 5. Revoking the run immediately causes subsequent calls on the same live rmcp session to fail
    //    and tools/list to drop to empty (no stale privilege).
    fx.tokens
        .revoke_run(&RunId::from("r_rmcp_1"), RevokeReason::RunEnded)
        .await
        .unwrap();
    let list_after = client.list_tools(Default::default()).await.unwrap();
    assert!(list_after.tools.is_empty());
    let call_after = client
        .call_tool(CallToolRequestParams::new("untread.whoami"))
        .await
        .unwrap();
    assert_eq!(call_after.is_error, Some(true));
    let err_txt = call_after.content[0].as_text().unwrap().text.as_str();
    assert!(!err_txt.contains(&tok.0));

    drop(client);
    let _ = server_task.await;
}

#[test]
fn redaction_scrubs_bridge_tokens_api_keys_pems_and_registered_secrets() {
    let reg = SecretRegistry::new();
    let custom_secret = "super_secret_hub_value_998877";
    reg.register(custom_secret);

    // Dynamically construct synthetic patterns so static leak-guard never mistakes test fixtures for live keys.
    let synth_bridge = format!(
        "ut1.{}.{}",
        "a1b2c3d4e5f60718", "0123456789abcdef0123456789abcdef"
    );
    let synth_sk = format!("{}{}{}", "sk-", "ant-", "syntheticKeyValue123456");
    let synth_pem = format!(
        "{}{}{}\nABCDEF123456\n{}{}{}",
        "-----BEGIN ", "RSA ", "PRIVATE KEY-----", "-----END ", "RSA ", "PRIVATE KEY-----"
    );
    let synth_jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.sigvalue123456";

    let raw = format!(
        "tok={synth_bridge} key={synth_sk} custom={custom_secret} jwt={synth_jwt} pem={synth_pem}"
    );
    assert!(reg.contains_secret(&raw));
    let scrubbed = reg.redact(&raw);
    assert!(!scrubbed.contains(&synth_bridge));
    assert!(!scrubbed.contains(&synth_sk));
    assert!(!scrubbed.contains(custom_secret));
    assert!(!scrubbed.contains(synth_jwt));
    assert!(!scrubbed.contains("ABCDEF123456"));
    assert!(scrubbed.contains(REDACTED_MASK));
    assert!(!reg.contains_secret("plain status note with no credentials"));

    // Deep JSON redaction
    let val = json!({ "nested": [{ "msg": format!("Bearer {custom_secret}") }] });
    let clean = reg.redact_json(&val);
    assert!(!clean.to_string().contains(custom_secret));
}

#[test]
fn summary_cap_and_private_path_checks() {
    assert!(is_private_memory_path("self/habits.md"));
    assert!(is_private_memory_path("VOICE.md"));
    assert!(is_private_memory_path("config/self.yaml"));
    assert!(is_private_memory_path("self/birth_chart.md"));
    assert!(is_private_memory_path("body/2026-12.md"));
    assert!(is_private_memory_path("studies/tradition.md"));
    assert!(is_private_memory_path("timeline.md"));
    assert!(!is_private_memory_path("work/project-a.md"));
    assert!(!is_private_memory_path("rules.md"));

    assert_eq!(normalize_rel_path("../etc/passwd"), None);
    assert_eq!(normalize_rel_path("/abs/path"), None);
    assert_eq!(normalize_rel_path(".git/config"), None);
    assert_eq!(
        normalize_rel_path("./self//habits.md"),
        Some("self/habits.md".into())
    );

    let text = "# Heading\n\nLine one\nLine two\nLine three\nLine four";
    let capped = cap_self_summary(&ToolAccess::Scoped, text);
    assert!(capped.contains("# Heading"));
    assert!(capped.contains("Line one"));
    assert!(!capped.contains("Line two"));
    assert!(capped.contains("只给一两句"));
    assert_eq!(cap_self_summary(&ToolAccess::Full, text), text);
    assert_eq!(cap_self_summary(&ToolAccess::Deny("no"), text), "");
    assert!(now_ms() > 0);
}

#[tokio::test]
async fn mcp_tool_errors_and_outputs_scrub_registered_secrets() {
    let fx = TestFixture::new();
    let secret = "hub_secret_credential_alpha_7788";
    fx.secrets.register(secret);
    let tok = fx
        .issue(
            "console:main",
            "r_sec_1",
            OriginKind::Owner,
            Venue::Client,
            None,
        )
        .await;

    // Even if a caller passes a registered secret inside an unknown tool name, the error must scrub it.
    let res = fx
        .mcp
        .handle_node_call(McpCall {
            call_id: "c-sec-err".into(),
            token: tok,
            tool: format!("unknown_tool_{secret}"),
            args: json!({}),
        })
        .await;
    assert!(!res.ok);
    let err = res.result["error"].as_str().unwrap();
    assert!(
        !err.contains(secret),
        "registered secret leaked into MCP error: {err}"
    );
    assert!(err.contains(REDACTED_MASK));
}
