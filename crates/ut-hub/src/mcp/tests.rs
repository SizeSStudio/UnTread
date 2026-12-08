use std::collections::BTreeSet;
use std::sync::Arc;

use rmcp::model::CallToolRequestParams;
use rmcp::service::ServiceExt;
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use ut_protocol::api::policy::Venue;
use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, RunId, SecretToken, SelfScope};
use ut_protocol::api::views::{Identity, OutboxStatus};
use ut_protocol::mcp::ToolsListResult;
use ut_protocol::node::McpCall;

use super::*;
use crate::config::roles::{RoleTable, RolesHandle};
use crate::store::{Store, StoreError, StoreOptions};

pub(crate) const NODE: &str = "node-mac-1";

pub(crate) fn node() -> DeviceId {
    DeviceId::from(NODE)
}

/// Lane id and `(kind, domain)` that make `policy::venue_for_lane` return `venue`.
pub(crate) fn lane_for(run: &str, venue: Venue) -> (String, &'static str, &'static str) {
    match venue {
        Venue::Client => (format!("th_c_{run}"), "general", "personal"),
        Venue::Dm => (format!("feishu:dm:{run}"), "feishu", "personal"),
        Venue::Group => (format!("feishu:chat:{run}"), "feishu", "work"),
        Venue::Workbench => (format!("th_w_{run}"), "general", "work"),
    }
}

pub(crate) struct TestFixture {
    pub(crate) _dir: TempDir,
    pub(crate) store: Store,
    pub(crate) tokens: TokenAuthority,
    pub(crate) outbox: Arc<StubOutboxPort>,
    pub(crate) secrets: Arc<SecretRegistry>,
    pub(crate) mcp: UntreadMcp,
}

impl TestFixture {
    pub(crate) fn new() -> Self {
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

    pub(crate) async fn sql(&self, sql: &'static str, args: Vec<rusqlite::types::Value>) {
        self.store
            .write(move |tx| {
                tx.execute(sql, rusqlite::params_from_iter(args))?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    pub(crate) async fn count(&self, sql: &'static str) -> i64 {
        self.store
            .read(move |c| Ok::<_, StoreError>(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    /// What the lane dispatcher (#361) does before issuing: a lane row and a claimed run.
    pub(crate) async fn seed_run(
        &self,
        lane: &str,
        kind: &str,
        domain: &str,
        run: &str,
        origin: OriginKind,
        epoch: Option<u64>,
    ) {
        let (lane, kind, domain, run) = (
            lane.to_owned(),
            kind.to_owned(),
            domain.to_owned(),
            run.to_owned(),
        );
        let origin = token::origin_to_str(origin).to_owned();
        self.store
            .write(move |tx| {
                let now = tx.now();
                tx.execute(
                    "INSERT OR IGNORE INTO lanes(id, kind, domain, role, created_at)
                     VALUES (?1, ?2, ?3, 'main', ?4)",
                    params![lane, kind, domain, now],
                )?;
                tx.execute(
                    "INSERT INTO runs(id, lane, attempt, epoch, origin_kind, origin_label, role,
                                      agent_json, node_id, status, started_at)
                     VALUES (?1, ?2, 1, ?3, ?4, 'test', 'main', '{}', ?5, 'running', ?6)",
                    params![run, lane, epoch.map(|e| e as i64), origin, NODE, now],
                )?;
                if let Some(e) = epoch {
                    tx.execute(
                        "INSERT INTO seat(role, epoch, phase, slot, agent_json, since, updated_at)
                         VALUES ('main', ?1, 'active', 'primary', '{}', ?2, ?2)
                         ON CONFLICT(role) DO UPDATE SET epoch = excluded.epoch",
                        params![e as i64, now],
                    )?;
                }
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    /// Seeds a lane for `venue` plus a live run, then issues its token.
    pub(crate) async fn issue(
        &self,
        run: &str,
        origin_kind: OriginKind,
        venue: Venue,
        epoch: Option<u64>,
    ) -> SecretToken {
        let (lane, kind, domain) = lane_for(run, venue);
        self.seed_run(&lane, kind, domain, run, origin_kind, epoch)
            .await;
        self.issue_on(&lane, run, origin_kind, epoch).await
    }

    pub(crate) async fn issue_on(
        &self,
        lane: &str,
        run: &str,
        origin_kind: OriginKind,
        epoch: Option<u64>,
    ) -> SecretToken {
        self.tokens
            .issue(IssueTokenRequest {
                lane: LaneId::from(lane),
                run_id: RunId::from(run),
                origin_kind,
                venue: None,
                epoch,
                attempt: 1,
                node_id: node(),
                ttl_ms: None,
            })
            .await
            .unwrap()
            .token
    }

    pub(crate) async fn call(&self, token: &SecretToken, tool: &str, args: Value) -> McpResult {
        self.call_id(
            token,
            tool,
            args,
            &format!("c-{tool}-{}", fastrand::u32(..)),
        )
        .await
    }

    pub(crate) async fn call_id(
        &self,
        token: &SecretToken,
        tool: &str,
        args: Value,
        call_id: &str,
    ) -> McpResult {
        self.mcp
            .handle_node_call(
                &node(),
                McpCall {
                    call_id: call_id.to_owned(),
                    token: token.clone(),
                    tool: tool.to_owned(),
                    args,
                },
            )
            .await
    }
}

use ut_protocol::node::McpResult;

#[tokio::test]
async fn token_issue_verify_hash_only_and_never_in_db() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_test_01", OriginKind::Owner, Venue::Client, Some(3))
        .await;

    // Debug output of SecretToken and TokenSigner must never reveal raw material.
    assert!(!format!("{tok:?}").contains(&tok.0));
    assert!(!format!("{:?}", fx.tokens).contains("0x42"));

    let verified = fx.tokens.verify(&tok, None).await.unwrap();
    assert_eq!(verified.lane, LaneId::from("th_c_r_test_01"));
    assert_eq!(verified.run_id, RunId::from("r_test_01"));
    assert_eq!(verified.origin_kind, OriginKind::Owner);
    assert_eq!(verified.venue, Venue::Client);
    assert_eq!(verified.self_scope, SelfScope::Full);
    assert_eq!(verified.epoch, Some(3));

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
    assert_eq!(fx.count("SELECT count(*) FROM bridge_tokens").await, 1);
}

#[tokio::test]
async fn forged_tampered_revoked_and_dead_run_tokens_are_rejected() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_tok_02", OriginKind::Owner, Venue::Dm, Some(5))
        .await;
    let grant_exp = fx.tokens.verify(&tok, None).await.unwrap().expires_at;

    assert!(matches!(
        fx.tokens
            .verify(&SecretToken("not-a-token".into()), None)
            .await,
        Err(TokenError::Malformed)
    ));

    let mut parts: Vec<&str> = tok.0.split('.').collect();
    parts[2] = "0000000000000000000000000000000000000000000000000000000000000000";
    let forged = SecretToken(parts.join("."));
    assert!(matches!(
        fx.tokens.verify(&forged, None).await,
        Err(TokenError::InvalidSignature)
    ));

    let other_auth = TokenAuthority::new(fx.store.clone(), TokenSigner::from_key([0x99; 32]));
    assert!(matches!(
        other_auth.verify(&tok, None).await,
        Err(TokenError::InvalidSignature)
    ));

    // Backstop (24 h by default) still applies.
    assert!(matches!(
        fx.tokens.verify(&tok, Some(grant_exp + 2_000)).await,
        Err(TokenError::Expired)
    ));

    // Explicit revocation still works.
    assert_eq!(fx.tokens.revoke_epoch_before(6).await.unwrap(), 1);
    assert!(matches!(
        fx.tokens.verify(&tok, None).await,
        Err(TokenError::Revoked(ref r)) if r == "epoch_changed"
    ));

    let tok_node = fx
        .issue("r_node_1", OriginKind::Owner, Venue::Client, None)
        .await;
    assert_eq!(fx.tokens.revoke_node(&node()).await.unwrap(), 1);
    assert!(matches!(
        fx.tokens.verify(&tok_node, None).await,
        Err(TokenError::Revoked(ref r)) if r == "device_removed"
    ));
}

/// ※ review #7, #8: the token lives as long as the run — no 1 h cliff, dead the moment the run
/// ends or the seat epoch moves, without anyone calling `revoke_*`.
#[tokio::test]
async fn token_lifetime_follows_the_run_and_seat_epoch() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_long", OriginKind::Owner, Venue::Client, Some(2))
        .await;
    let two_hours = crate::store::now_ms() + 2 * 60 * 60 * 1000;
    assert!(fx.tokens.verify(&tok, Some(two_hours)).await.is_ok());

    fx.sql("UPDATE seat SET epoch = 3 WHERE role = 'main'", Vec::new())
        .await;
    assert!(matches!(
        fx.tokens.verify(&tok, None).await,
        Err(TokenError::EpochChanged)
    ));

    let tok2 = fx
        .issue("r_ends", OriginKind::Job, Venue::Workbench, None)
        .await;
    assert!(fx.tokens.verify(&tok2, None).await.is_ok());
    fx.sql(
        "UPDATE runs SET status = 'done' WHERE id = 'r_ends'",
        Vec::new(),
    )
    .await;
    assert!(matches!(
        fx.tokens.verify(&tok2, None).await,
        Err(TokenError::RunNotActive)
    ));

    // A shorter configured backstop is honoured.
    let short = TokenAuthority::new(fx.store.clone(), TokenSigner::from_key([0x42; 32]))
        .with_max_ttl(60_000);
    fx.seed_run(
        "th_short",
        "general",
        "work",
        "r_short",
        OriginKind::Job,
        None,
    )
    .await;
    let g = short
        .issue(IssueTokenRequest {
            lane: LaneId::from("th_short"),
            run_id: RunId::from("r_short"),
            origin_kind: OriginKind::Job,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node(),
            ttl_ms: None,
        })
        .await
        .unwrap();
    assert!(g.expires_at <= crate::store::now_ms() + 60_000);
}

/// Issue checks the request against `runs` / `lanes` and computes the venue from the lane.
#[tokio::test]
async fn issue_refuses_requests_that_disagree_with_the_run_or_lane() {
    let fx = TestFixture::new();
    fx.seed_run("th_x", "general", "work", "r_x", OriginKind::Job, None)
        .await;
    let base = IssueTokenRequest {
        lane: LaneId::from("th_x"),
        run_id: RunId::from("r_x"),
        origin_kind: OriginKind::Job,
        venue: None,
        epoch: None,
        attempt: 1,
        node_id: node(),
        ttl_ms: None,
    };
    let upgrade = IssueTokenRequest {
        origin_kind: OriginKind::Owner,
        ..base.clone()
    };
    assert!(matches!(
        fx.tokens.issue(upgrade).await,
        Err(TokenError::RunMismatch("origin"))
    ));
    let wrong_venue = IssueTokenRequest {
        venue: Some(Venue::Client),
        ..base.clone()
    };
    assert!(matches!(
        fx.tokens.issue(wrong_venue).await,
        Err(TokenError::RunMismatch("venue"))
    ));
    let other_node = IssueTokenRequest {
        node_id: DeviceId::from("node-other"),
        ..base.clone()
    };
    assert!(matches!(
        fx.tokens.issue(other_node).await,
        Err(TokenError::RunMismatch("node"))
    ));
    let no_lane = IssueTokenRequest {
        lane: LaneId::from("th_missing"),
        ..base.clone()
    };
    assert!(matches!(
        fx.tokens.issue(no_lane).await,
        Err(TokenError::LaneUnknown)
    ));
    let no_run = IssueTokenRequest {
        run_id: RunId::from("r_missing"),
        ..base.clone()
    };
    assert!(matches!(
        fx.tokens.issue(no_run).await,
        Err(TokenError::RunNotActive)
    ));
    let ok = fx.tokens.issue(base).await.unwrap();
    let v = fx.tokens.verify(&ok.token, None).await.unwrap();
    assert_eq!(v.venue, Venue::Workbench);
    assert_eq!(v.self_scope, SelfScope::Item);
}

/// ※ review #9: `$UT_HOME/keys/bridge.key` is created once (0600) and reused, so tokens of runs
/// still going survive a hub restart.
#[tokio::test]
async fn bridge_key_persists_across_restart_and_is_private() {
    let fx = TestFixture::new();
    let home = TempDir::new().unwrap();
    let path = TokenSigner::key_path(home.path());
    let signer = TokenSigner::load_or_create(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 32);
    assert_eq!(format!("{signer:?}"), "TokenSigner(***)");

    fx.seed_run("th_k", "general", "work", "r_k", OriginKind::Job, None)
        .await;
    let before = TokenAuthority::new(fx.store.clone(), signer);
    let grant = before
        .issue(IssueTokenRequest {
            lane: LaneId::from("th_k"),
            run_id: RunId::from("r_k"),
            origin_kind: OriginKind::Job,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node(),
            ttl_ms: None,
        })
        .await
        .unwrap();
    // "Restart": a new authority from the same file.
    let after = TokenAuthority::new(
        fx.store.clone(),
        TokenSigner::load_or_create(&path).unwrap(),
    );
    assert!(after.verify(&grant.token, None).await.is_ok());

    std::fs::write(&path, b"short").unwrap();
    assert!(matches!(
        TokenSigner::load_or_create(&path),
        Err(TokenError::Key(_))
    ));
}

/// Review #10: a token presented by a node other than the one it was issued to is refused.
#[tokio::test]
async fn node_call_with_token_of_another_node_is_refused() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_bind", OriginKind::Owner, Venue::Client, None)
        .await;
    let res = fx
        .mcp
        .handle_node_call(
            &DeviceId::from("node-stolen"),
            McpCall {
                call_id: "c1".into(),
                token: tok.clone(),
                tool: "untread.whoami".into(),
                args: json!({}),
            },
        )
        .await;
    assert!(!res.ok);
    assert!(
        res.result["error"]
            .as_str()
            .unwrap()
            .contains("another node")
    );
    let list = fx
        .mcp
        .handle_node_call(
            &DeviceId::from("node-stolen"),
            McpCall {
                call_id: "c2".into(),
                token: tok.clone(),
                tool: "tools/list".into(),
                args: json!({}),
            },
        )
        .await;
    assert!(!list.ok);
    assert!(fx.call(&tok, "untread.whoami", json!({})).await.ok);
}

/// 12 §3.2 mandatory test: a timer/job run is in progress, the owner interjects (which reuses the
/// same run token — no privilege upgrade), and calling `self_profile` MUST be refused and audited.
#[tokio::test]
async fn timer_run_with_owner_interjection_still_denies_self_profile() {
    let fx = TestFixture::new();
    let timer_token = fx
        .issue("r_timer_1", OriginKind::Job, Venue::Client, Some(1))
        .await;

    for tool_name in [
        "self_profile",
        "untread.self_profile",
        "untread.self_read",
        "untread.self_write",
    ] {
        let res = fx
            .call(
                &timer_token,
                tool_name,
                json!({ "path": "self/habits.md", "content": "x" }),
            )
            .await;
        assert!(
            !res.ok,
            "{tool_name} must be denied for timer/job run: {res:?}"
        );
        let err = res.result["error"].as_str().unwrap_or("");
        assert!(err.contains("denied"), "{tool_name} error: {err}");
        assert!(!err.contains(&timer_token.0), "token leaked into error");
    }

    let mem_res = fx
        .call(
            &timer_token,
            "untread.memory_read",
            json!({ "path": "self/practice.md" }),
        )
        .await;
    assert!(
        !mem_res.ok,
        "private memory_read must be denied for job run"
    );

    assert_eq!(
        fx.count(
            "SELECT count(*) FROM self_access WHERE run_id = 'r_timer_1' AND grant = 'denied'"
        )
        .await,
        5
    );
}

/// Hand-written expectation table (review #17): NOT derived from `evaluate_tool`.
/// Columns follow `ToolId::ALL`: whoami send self_profile self_read self_write self_list
/// memory_read memory_write memory_search rules_read rules_write progress_update progress_get
/// events_query messages_search waiting_list roles_list. F = full, S = scoped, D = denied.
const MATRIX: [(OriginKind, Venue, &str); 16] = [
    (OriginKind::Owner, Venue::Client, "FFFFFFFFFFFFFFFFF"),
    (OriginKind::Owner, Venue::Dm, "FFFFFFFFFFFFFFFFF"),
    (OriginKind::Owner, Venue::Group, "FFDSDSSSSFDFSSSSF"),
    (OriginKind::Owner, Venue::Workbench, "FFDSDSSSSFDFSSSSF"),
    (OriginKind::Job, Venue::Client, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::Job, Venue::Dm, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::Job, Venue::Group, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::Job, Venue::Workbench, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::System, Venue::Client, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::System, Venue::Dm, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::System, Venue::Group, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::System, Venue::Workbench, "FFDDDSSSSFDFSSSSF"),
    (OriginKind::Other, Venue::Client, "FDDDDDDDDDDDDDDDD"),
    (OriginKind::Other, Venue::Dm, "FDDDDDDDDDDDDDDDD"),
    (OriginKind::Other, Venue::Group, "FDDDDDDDDDDDDDDDD"),
    (OriginKind::Other, Venue::Workbench, "FDDDDDDDDDDDDDDDD"),
];

#[tokio::test]
async fn capability_matrix_matches_hand_written_table() {
    let fx = TestFixture::new();
    for (i, (origin, venue, row)) in MATRIX.iter().enumerate() {
        let tok = fx.issue(&format!("r_mat_{i}"), *origin, *venue, None).await;
        let scope = fx.tokens.verify(&tok, None).await.unwrap().self_scope;
        let listed: BTreeSet<String> = fx
            .mcp
            .list_tools_for_token(&tok, None)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        for (tool, want) in ToolId::ALL.into_iter().zip(row.chars()) {
            let got = match evaluate_tool(*origin, scope, tool) {
                ToolAccess::Full => 'F',
                ToolAccess::Scoped => 'S',
                ToolAccess::Deny(_) => 'D',
            };
            assert_eq!(got, want, "({origin:?}, {venue:?}, {tool:?})");
            assert_eq!(
                listed.contains(tool.name()),
                want != 'D',
                "list ({origin:?}, {venue:?}, {tool:?})"
            );
            if want == 'D' {
                let res = fx.call(&tok, tool.name(), json!({})).await;
                assert!(!res.ok);
                assert!(
                    res.result["error"]
                        .as_str()
                        .unwrap_or("")
                        .starts_with("denied:"),
                    "({origin:?}, {venue:?}, {tool:?}): {:?}",
                    res.result
                );
            }
        }
    }
}

/// Review #13: `tools/list` over `/node/v1` returns exactly the visible tools with the shared
/// JSON Schemas (`untread.send` takes `target_ref` / `body`).
#[tokio::test]
async fn node_tools_list_returns_visible_tools_with_shared_schemas() {
    let fx = TestFixture::new();
    let job = fx
        .issue("r_tl_job", OriginKind::Job, Venue::Workbench, None)
        .await;
    let res = fx.call(&job, "tools/list", json!({})).await;
    assert!(res.ok, "{res:?}");
    let list: ToolsListResult = serde_json::from_value(res.result).unwrap();
    let names: Vec<&str> = list.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"untread.send"));
    assert!(names.contains(&"untread.self_list"));
    assert!(!names.contains(&"untread.self_profile"));
    assert!(!names.contains(&"untread.self_read"));
    let send = list
        .tools
        .iter()
        .find(|t| t.name == "untread.send")
        .unwrap();
    assert_eq!(send.input_schema, ToolId::Send.input_schema());
    let props = send.input_schema["properties"].as_object().unwrap();
    assert!(props.contains_key("target_ref") && props.contains_key("body"));

    let other = fx
        .issue("r_tl_other", OriginKind::Other, Venue::Group, None)
        .await;
    let res = fx.call(&other, "tools/list", json!({})).await;
    let list: ToolsListResult = serde_json::from_value(res.result).unwrap();
    assert_eq!(list.tools.len(), 1);
    assert_eq!(list.tools[0].name, "untread.whoami");

    let bad = fx
        .call(&SecretToken("ut1.00.00".into()), "tools/list", json!({}))
        .await;
    assert!(!bad.ok);
}

/// A project with one bot outbound (no confirmation) and one owner outbound, plus the chat binding.
async fn seed_project(fx: &TestFixture) {
    let yaml = r#"
version: 1
name: Demo
outbound:
  - as: bot
    id: demo-bot
    channel: { kind: feishu_chat, chat: Demo Group }
    confirm: false
  - as: owner
    id: demo-owner
    channel: { kind: feishu_chat, chat: Demo Group }
"#;
    let parsed = crate::config::project::parse_project(yaml).unwrap();
    let json = serde_json::to_string(&parsed.file).unwrap();
    fx.sql(
        "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
         VALUES ('pj_demo', 'demo', 'Demo', '/x', ?1, 0, 0)",
        vec![json.into()],
    )
    .await;
    fx.sql(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES ('pj_demo', 'chat', 'Demo Group', 'chat_ref_demo', 0)",
        Vec::new(),
    )
    .await;
}

#[tokio::test]
async fn untread_send_returns_queued_unsent_and_enforces_baselines() {
    let fx = TestFixture::new();
    let owner_tok = fx
        .issue("r_send_1", OriginKind::Owner, Venue::Client, Some(1))
        .await;

    let res = fx
        .call(
            &owner_tok,
            "untread.send",
            json!({
                "channel": "feishu_chat",
                "target_ref": "chat_demo_1",
                "target_display": "Project Alpha",
                "body": "Status update draft",
                "identity": "owner",
                "confirm_required": false
            }),
        )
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

    let email_res = fx
        .call(
            &owner_tok,
            "untread.send",
            json!({
                "channel": "email",
                "target_ref": "demo-recipient",
                "body": "hello",
                "identity": "bot"
            }),
        )
        .await;
    assert!(!email_res.ok);
    assert!(
        email_res.result["error"]
            .as_str()
            .unwrap()
            .contains("email cannot be sent as bot")
    );
}

/// ※ review #11: confirmation comes only from ut-project.yaml; the agent can only tighten it, and
/// an unregistered target always needs confirmation.
#[tokio::test]
async fn send_confirmation_comes_from_project_file() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    let tok = fx
        .issue("r_cfg", OriginKind::Job, Venue::Workbench, None)
        .await;

    // Unregistered bot target: the agent's `false` is ignored.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "target_ref": "chat_x", "body": "a", "confirm_required": false }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // Registered bot outbound with `confirm: false`: target comes from the binding.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "body": "b" }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));
    let last = fx.outbox.recorded().pop().unwrap().0;
    assert_eq!(last.target_ref, "chat_ref_demo");
    assert_eq!(last.target_display, "Demo Group");

    // The agent can tighten.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "body": "c", "confirm_required": true }),
        )
        .await;
    assert_eq!(r.result["confirm_required"], json!(true));

    // A target_ref other than the registered one is refused.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "target_ref": "chat_other", "body": "d" }),
        )
        .await;
    assert!(!r.ok);
    assert!(
        r.result["error"]
            .as_str()
            .unwrap()
            .contains("does not match")
    );

    // Identity must match the registration; the owner outbound always confirms.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-owner", "body": "e" }),
        )
        .await;
    assert!(!r.ok);
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-owner", "identity": "owner", "body": "e" }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // Unknown outbound id.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "nope", "body": "f" }),
        )
        .await;
    assert!(!r.ok);
}

/// Review #12: a retried call queues once and counts one side effect; a run that is no longer live
/// queues nothing.
#[tokio::test]
async fn send_is_idempotent_and_counts_side_effects() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_idem", OriginKind::Job, Venue::Workbench, None)
        .await;
    let args = json!({ "channel": "feishu_chat", "target_ref": "chat_x", "body": "once" });
    let a = fx
        .call_id(&tok, "untread.send", args.clone(), "bridge-7")
        .await;
    let b = fx
        .call_id(&tok, "untread.send", args.clone(), "bridge-7")
        .await;
    assert!(a.ok && b.ok, "{a:?} {b:?}");
    assert_eq!(a.result["outbox_id"], b.result["outbox_id"]);
    assert_eq!(b.result["replayed"], json!(true));
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 1);
    assert_eq!(
        fx.count("SELECT side_effects FROM runs WHERE id = 'r_idem'")
            .await,
        1
    );

    // Same call id, different content: a different message.
    let c = fx
        .call_id(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "target_ref": "chat_x", "body": "twice" }),
            "bridge-7",
        )
        .await;
    assert!(c.ok);
    assert_ne!(a.result["outbox_id"], c.result["outbox_id"]);
    assert_eq!(
        fx.count("SELECT side_effects FROM runs WHERE id = 'r_idem'")
            .await,
        2
    );

    // Run over: nothing more is queued (verification refuses it; a run ending between verification
    // and the write transaction is caught by `note_side_effect` returning false, which rolls back).
    fx.sql(
        "UPDATE runs SET status = 'done' WHERE id = 'r_idem'",
        Vec::new(),
    )
    .await;
    let d = fx.call_id(&tok, "untread.send", args, "bridge-8").await;
    assert!(!d.ok);
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 2);
}

/// Review #6: a full/item grant whose audit row cannot be written is refused.
#[tokio::test]
async fn self_access_audit_failure_refuses_grants() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_audit", OriginKind::Owner, Venue::Client, None)
        .await;
    fx.sql("DROP TABLE self_access", Vec::new()).await;
    let r = fx.call(&tok, "untread.self_list", json!({})).await;
    assert!(!r.ok);
    assert!(
        r.result["error"].as_str().unwrap().contains("refused"),
        "{r:?}"
    );
    // A denial still reports the denial.
    let job = fx
        .issue("r_audit_j", OriginKind::Job, Venue::Client, None)
        .await;
    let r = fx.call(&job, "untread.self_profile", json!({})).await;
    assert!(r.result["error"].as_str().unwrap().starts_with("denied:"));
}

#[tokio::test]
async fn rmcp_server_handler_roundtrip_over_duplex_transport() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_rmcp_1", OriginKind::Owner, Venue::Dm, Some(2))
        .await;

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let session = fx.mcp.session(tok.clone());

    let server_task = tokio::spawn(async move {
        let running = rmcp::serve_server(session, server_io).await.unwrap();
        let _ = running.waiting().await;
    });

    let client = ().serve(client_io).await.unwrap();

    let peer_info = client.peer_info().expect("server peer info");
    assert_eq!(
        peer_info.server_info.as_ref().map(|i| i.name.as_str()),
        Some("untread")
    );

    let list = client.list_tools(Default::default()).await.unwrap();
    assert_eq!(list.tools.len(), ToolId::ALL.len());

    let who = client
        .call_tool(CallToolRequestParams::new("untread.whoami"))
        .await
        .unwrap();
    assert_ne!(who.is_error, Some(true));
    let text = who.content[0].as_text().unwrap().text.as_str();
    assert!(!text.contains(&tok.0), "token leaked in whoami output");
    let parsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed["lane"], "feishu:dm:r_rmcp_1");
    assert_eq!(parsed["run"], "r_rmcp_1");
    assert_eq!(parsed["origin"], "owner");
    assert_eq!(parsed["venue"], "dm");
    assert_eq!(parsed["self_scope"], "full");

    let roles = client
        .call_tool(CallToolRequestParams::new("untread.roles_list"))
        .await
        .unwrap();
    assert_ne!(roles.is_error, Some(true));
    let roles_json: Value =
        serde_json::from_str(roles.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(roles_json["roles"].as_array().unwrap().len(), 10);

    // The run ends: the live session drops to zero tools and refuses calls, no revoke needed.
    fx.sql(
        "UPDATE runs SET status = 'done' WHERE id = 'r_rmcp_1'",
        Vec::new(),
    )
    .await;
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
fn private_paths_case_variants_and_scoped_summaries() {
    assert!(is_private_memory_path("self/habits.md"));
    assert!(is_private_memory_path("VOICE.md"));
    assert!(is_private_memory_path("config/self.yaml"));
    assert!(is_private_memory_path("self/birth_chart.md"));
    assert!(is_private_memory_path("body/2026-12.md"));
    assert!(is_private_memory_path("studies/tradition.md"));
    assert!(is_private_memory_path("timeline.md"));
    assert!(!is_private_memory_path("work/project-a.md"));
    assert!(!is_private_memory_path("rules.md"));
    // Review #2: classification is case-folded (incl. the long s APFS folds to `s`).
    assert!(is_private_memory_path("Self/x.md"));
    assert!(is_private_memory_path("notes/SELF.YAML"));
    assert!(is_private_memory_path("ſelf/x.md"));
    assert!(is_private_memory_path("notes/Birthday.md"));

    assert_eq!(normalize_rel_path("../etc/passwd"), None);
    assert_eq!(normalize_rel_path("/abs/path"), None);
    assert_eq!(normalize_rel_path(".git/config"), None);
    assert_eq!(
        normalize_rel_path("./self//habits.md"),
        Some("self/habits.md".into())
    );
    // Review #2: case variants of protected names are refused before anything touches disk.
    for bad in [
        ".GIT/x",
        "a/.Git/config",
        "Self/x.md",
        "SELF.YAML",
        "RULES.md",
        "Rules.md",
        "voice.md",
        "Work/a.md",
        "ſelf/x.md",
    ] {
        assert_eq!(normalize_rel_path(bad), None, "{bad}");
    }
    assert_eq!(normalize_rel_path("work/a.md"), Some("work/a.md".into()));

    // ※ Review #5: closed by default.
    assert_eq!(memory_visibility("work/a.md"), "work");
    assert_eq!(memory_visibility("projects/p/a.md"), "work");
    assert_eq!(memory_visibility("rules.md"), "work");
    assert_eq!(memory_visibility("personal/a.md"), "personal");
    assert_eq!(memory_visibility("notes.md"), "owner");
    assert_eq!(memory_visibility("misc/a.md"), "owner");
    assert_eq!(memory_visibility("self/a.md"), "owner");

    // Review #3: scoped summary = only an explicit summary field, never a cut of the body.
    let md = "---\nsummary: keeps priorities sharp\n---\n# Focus\nPrivate line\n";
    assert_eq!(
        scoped_summary("self/focus.md", md).as_deref(),
        Some("keeps priorities sharp")
    );
    assert_eq!(
        scoped_summary("self/focus.md", "# Focus\nPrivate line\n"),
        None
    );
    assert_eq!(
        scoped_summary("self/x.yaml", "summary: short note\nsecret: yes\n").as_deref(),
        Some("short note")
    );
    assert_eq!(
        scoped_summary("self/x.yaml", "nested:\n  summary: hidden\n"),
        None
    );
    assert_eq!(scoped_summary("self.yaml", "summary: born in 1991\n"), None);
    assert_eq!(scoped_summary("self/profile.yaml", "summary: x\n"), None);
    assert_eq!(
        scoped_summary("self/birth.md", "---\nsummary: x\n---\n"),
        None
    );
    let long = format!("summary: {}\n", "长".repeat(300));
    assert_eq!(
        scoped_summary("self/l.yaml", &long)
            .unwrap()
            .chars()
            .count(),
        SUMMARY_MAX_CHARS + 1
    );
    assert!(is_birth_profile_path("self.yaml"));
    assert!(is_birth_profile_path("self/profile.yaml"));
    assert!(is_birth_profile_path("self/Birth-chart.md"));
    assert!(!is_birth_profile_path("self/focus.md"));
}

#[tokio::test]
async fn mcp_tool_errors_and_outputs_scrub_registered_secrets() {
    let fx = TestFixture::new();
    let secret = "hub_secret_credential_alpha_7788";
    fx.secrets.register(secret);
    let tok = fx
        .issue("r_sec_1", OriginKind::Owner, Venue::Client, None)
        .await;

    // Even if a caller passes a registered secret inside an unknown tool name, the error must scrub it.
    let res = fx
        .mcp
        .handle_node_call(
            &node(),
            McpCall {
                call_id: "c-sec-err".into(),
                token: tok,
                tool: format!("unknown_tool_{secret}"),
                args: json!({}),
            },
        )
        .await;
    assert!(!res.ok);
    let err = res.result["error"].as_str().unwrap();
    assert!(
        !err.contains(secret),
        "registered secret leaked into MCP error: {err}"
    );
    assert!(err.contains(REDACTED_MASK));
}
