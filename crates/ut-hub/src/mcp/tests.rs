use std::collections::BTreeSet;
use std::sync::Arc;

use rmcp::model::CallToolRequestParams;
use rmcp::service::ServiceExt;
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use ut_protocol::api::policy::{OWNER_DM_LANE_ID, Venue};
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

/// Lane id and `(kind, domain)` that make `policy::venue_for_lane` return `venue`. Only the
/// owner's own DM lane is a DM (#361 round 2), so every `Dm` run shares `feishu:dm:owner`.
pub(crate) fn lane_for(run: &str, venue: Venue) -> (String, &'static str, &'static str) {
    match venue {
        Venue::Client => (format!("th_c_{run}"), "general", "personal"),
        Venue::Dm => (OWNER_DM_LANE_ID.to_owned(), "feishu", "personal"),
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
        Self::with_secrets(Arc::new(SecretRegistry::new()))
    }

    /// With the given registry (the hub binary passes `Boot::load`'s).
    pub(crate) fn with_secrets(secrets: Arc<SecretRegistry>) -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let signer = TokenSigner::from_key([0x42; 32]);
        let tokens = TokenAuthority::new(store.clone(), signer);
        let roles = RolesHandle::fixed(RoleTable::defaults());
        let outbox = Arc::new(StubOutboxPort::new());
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
        if venue == Venue::Dm {
            // One live run per lane: the previous turn on the owner's DM has ended.
            self.sql(
                "UPDATE runs SET status = 'done'
                 WHERE lane = ?1 AND status IN ('starting', 'running')",
                vec![lane.clone().into()],
            )
            .await;
        }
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
    // Round 2 N11: written via temp file + link, so nothing but the finished key is left behind.
    let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["bridge.key".to_owned()]);
    // A stale temp file from a crashed start does not block or replace anything.
    let fresh_home = TempDir::new().unwrap();
    let fresh = TokenSigner::key_path(fresh_home.path());
    std::fs::create_dir_all(fresh.parent().unwrap()).unwrap();
    std::fs::write(fresh.with_extension("tmp-deadbeef"), b"").unwrap();
    TokenSigner::load_or_create(&fresh).unwrap();
    assert_eq!(std::fs::metadata(&fresh).unwrap().len(), 32);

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
/// events_query messages_search waiting_list roles_list project_event_add
/// projects_list project_create project_update thread_launch thread_list thread_read thread_send.
/// F = full, S = scoped, D = denied.
const MATRIX: [(OriginKind, Venue, &str); 16] = [
    (
        OriginKind::Owner,
        Venue::Client,
        "FFFFFFFFFFFFFFFFFFFFFFFFF",
    ),
    (OriginKind::Owner, Venue::Dm, "FFFFFFFFFFFFFFFFFFFFFFFFF"),
    (OriginKind::Owner, Venue::Group, "FFDSDSSSSFDFSSSSFSFFFSSSS"),
    (
        OriginKind::Owner,
        Venue::Workbench,
        "FFDSDSSSSFDFSSSSFSFFFSSSS",
    ),
    (OriginKind::Job, Venue::Client, "FFDDDSSSSFDFSSSSFSFDDDSSD"),
    (OriginKind::Job, Venue::Dm, "FFDDDSSSSFDFSSSSFSFDDDSSD"),
    (OriginKind::Job, Venue::Group, "FFDDDSSSSFDFSSSSFSFDDDSSD"),
    (
        OriginKind::Job,
        Venue::Workbench,
        "FFDDDSSSSFDFSSSSFSFDDDSSD",
    ),
    (
        OriginKind::System,
        Venue::Client,
        "FFDDDSSSSFDFSSSSFSFDDDSSD",
    ),
    (OriginKind::System, Venue::Dm, "FFDDDSSSSFDFSSSSFSFDDDSSD"),
    (
        OriginKind::System,
        Venue::Group,
        "FFDDDSSSSFDFSSSSFSFDDDSSD",
    ),
    (
        OriginKind::System,
        Venue::Workbench,
        "FFDDDSSSSFDFSSSSFSFDDDSSD",
    ),
    (
        OriginKind::Other,
        Venue::Client,
        "FDDDDDDDDDDDDDDDDDDDDDDDD",
    ),
    (OriginKind::Other, Venue::Dm, "FDDDDDDDDDDDDDDDDDDDDDDDD"),
    (OriginKind::Other, Venue::Group, "FDDDDDDDDDDDDDDDDDDDDDDDD"),
    (
        OriginKind::Other,
        Venue::Workbench,
        "FDDDDDDDDDDDDDDDDDDDDDDDD",
    ),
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
/// JSON Schemas (`untread.send` takes `target` / `body`).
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
    assert!(names.contains(&"send"));
    assert!(names.contains(&"self_list"));
    assert!(!names.contains(&"self_profile"));
    assert!(!names.contains(&"self_read"));
    let send = list.tools.iter().find(|t| t.name == "send").unwrap();
    assert_eq!(send.input_schema, ToolId::Send.input_schema());
    let props = send.input_schema["properties"].as_object().unwrap();
    assert!(props.contains_key("target") && props.contains_key("body"));

    let other = fx
        .issue("r_tl_other", OriginKind::Other, Venue::Group, None)
        .await;
    let res = fx.call(&other, "tools/list", json!({})).await;
    let list: ToolsListResult = serde_json::from_value(res.result).unwrap();
    assert_eq!(list.tools.len(), 1);
    assert_eq!(list.tools[0].name, "whoami");

    let bad = fx
        .call(&SecretToken("ut1.00.00".into()), "tools/list", json!({}))
        .await;
    assert!(!bad.ok);
}

const DEMO_YAML: &str = r#"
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
  - as: bot
    id: demo-strict
    channel: { kind: feishu_chat, chat: Demo Group }
    confirm: true
"#;

async fn set_project_file(fx: &TestFixture, yaml: &str) {
    let parsed = crate::config::project::parse_project(yaml).unwrap();
    let json = serde_json::to_string(&parsed.file).unwrap();
    fx.sql(
        "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
         VALUES ('pj_demo', 'demo', 'Demo', '/x', ?1, 0, 0)
         ON CONFLICT(id) DO UPDATE SET config_json = excluded.config_json",
        vec![json.into()],
    )
    .await;
}

/// A project with bot outbounds (one `confirm: false`, one `confirm: true`) and one owner
/// outbound, plus the chat binding and a name the outbox can resolve.
async fn seed_project(fx: &TestFixture) {
    set_project_file(fx, DEMO_YAML).await;
    fx.sql(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES ('pj_demo', 'chat', 'Demo Group', 'chat_ref_demo', 0)",
        Vec::new(),
    )
    .await;
    seed_names(fx).await;
}

/// Names the (stub) outbox resolves unregistered targets with.
async fn seed_names(fx: &TestFixture) {
    fx.sql(
        "INSERT OR IGNORE INTO names(kind, ref, display, updated_at) VALUES
           ('chat', 'chat_ref_alpha', 'Project Alpha', 0),
           ('chat', 'chat_ref_x', 'Chat X', 0)",
        Vec::new(),
    )
    .await;
}

/// The owner confirms `outbound_id` as the file currently writes it (what approving the
/// 「看一眼」 card does).
async fn owner_confirms(fx: &TestFixture, outbound_id: &str) {
    let hash = current_hash(fx, outbound_id)
        .await
        .expect("a relaxation to confirm");
    assert_eq!(
        confirm_with(fx, outbound_id, &hash).await,
        ConfirmOutcome::Confirmed
    );
}

/// The hash a 「看一眼」 card for `outbound_id` would carry right now.
async fn current_hash(fx: &TestFixture, outbound_id: &str) -> Option<String> {
    let id = outbound_id.to_owned();
    fx.store
        .read(move |c| {
            Ok::<_, StoreError>(
                outbound::current_relaxation(
                    c,
                    &ut_protocol::api::types::ProjectId("pj_demo".into()),
                    &ut_protocol::api::types::OutboundId(id),
                )
                .unwrap()
                .map(|r| r.spec_hash),
            )
        })
        .await
        .unwrap()
}

/// What the approval handler calls with the hash from the card the owner approved.
async fn confirm_with(fx: &TestFixture, outbound_id: &str, hash: &str) -> ConfirmOutcome {
    let (id, hash) = (outbound_id.to_owned(), hash.to_owned());
    fx.store
        .write(move |tx| {
            confirm_outbound(
                tx,
                &ut_protocol::api::types::ProjectId("pj_demo".into()),
                &ut_protocol::api::types::OutboundId(id),
                &hash,
            )
        })
        .await
        .unwrap()
}

/// Pending 「看一眼」 cards: `(id, title, detail)`.
async fn glance_cards(fx: &TestFixture, status: &'static str) -> Vec<(String, String, Value)> {
    fx.store
        .read(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, title, detail FROM approvals WHERE kind = 'glance' AND status = ?1
                 ORDER BY created_at, rowid",
            )?;
            let rows = stmt
                .query_map([status], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, StoreError>(
                rows.into_iter()
                    .map(|(i, t, d)| (i, t, serde_json::from_str(&d).unwrap()))
                    .collect(),
            )
        })
        .await
        .unwrap()
}

/// Issues a token on a lane that belongs to `pj_demo` (work-domain project thread).
async fn issue_in_demo_project(fx: &TestFixture, run: &str, origin: OriginKind) -> SecretToken {
    let lane = format!("th_p_{run}");
    fx.seed_run(&lane, "general", "work", run, origin, None)
        .await;
    fx.sql(
        "UPDATE lanes SET project_id = 'pj_demo' WHERE id = ?1",
        vec![lane.clone().into()],
    )
    .await;
    fx.issue_on(&lane, run, origin, None).await
}

fn send(outbound: &str, body: &str) -> Value {
    json!({ "channel": "feishu_chat", "outbound_id": outbound, "body": body })
}

#[tokio::test]
async fn untread_send_returns_queued_unsent_and_enforces_baselines() {
    let fx = TestFixture::new();
    seed_names(&fx).await;
    let owner_tok = fx
        .issue("r_send_1", OriginKind::Owner, Venue::Client, Some(1))
        .await;

    let res = fx
        .call(
            &owner_tok,
            "untread.send",
            json!({
                "channel": "feishu_chat",
                "target": "Project Alpha",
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
    assert_eq!(recorded[0].0.req.identity, Identity::Owner);
    assert!(recorded[0].0.req.confirm_required);
    assert_eq!(recorded[0].1.status, OutboxStatus::QueuedUnsent);

    let email_res = fx
        .call(
            &owner_tok,
            "untread.send",
            json!({
                "channel": "email",
                "target": "demo-recipient",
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

/// Round 2 N3: the agent gives a name, never a display name or an internal id. The name goes to the
/// outbox as a name (not stored as `target_ref` by MCP); the display on the card is the outbox's.
#[tokio::test]
async fn send_passes_a_name_and_the_outbox_resolves_display() {
    let fx = TestFixture::new();
    seed_names(&fx).await;
    let tok = fx
        .issue("r_name", OriginKind::Job, Venue::Workbench, None)
        .await;

    // An agent-supplied display name is no longer a parameter at all.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "target": "Chat X", "target_display": "张三", "body": "a" }),
        )
        .await;
    assert!(!r.ok, "{r:?}");
    assert!(
        r.result["error"]
            .as_str()
            .unwrap()
            .contains("invalid arguments")
    );

    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "target": "Chat X", "body": "a" }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let rec = fx.outbox.recorded().pop().unwrap().0;
    assert_eq!(rec.req.target, OutboxTarget::Name("Chat X".into()));
    assert_eq!(rec.target_ref, "chat_ref_x");
    assert_eq!(rec.target_display, "Chat X");

    // A name the outbox cannot resolve queues nothing.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "target": "Nobody", "body": "a" }),
        )
        .await;
    assert!(!r.ok);
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 1);
}

/// Live test r1 (F3): on a fresh database the owner is addressable, and a target nobody knows is refused
/// with the names this run may use, so the agent stops guessing. Real outbox, not the stub.
#[tokio::test]
async fn send_with_the_real_outbox_resolves_the_owner_and_lists_known_names() {
    let mut fx = TestFixture::new();
    seed_project(&fx).await;
    fx.sql(
        "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_fake_family', '家人群', 0)",
        Vec::new(),
    )
    .await;
    fx.store
        .write(|tx| {
            crate::outbox::seed_owner_name(tx, "ou_fake_owner", Some("Fake Owner"))
                .map_err(StoreError::from)
        })
        .await
        .unwrap();
    fx.mcp = UntreadMcp::new(
        fx.store.clone(),
        fx.tokens.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        Arc::new(
            crate::outbox::Outbox::new(fx.store.clone()).with_owner(Some("ou_fake_owner".into())),
        ),
        fx.secrets.clone(),
    );

    let client = fx
        .issue("r_real_c", OriginKind::Owner, Venue::Client, None)
        .await;
    let r = fx
        .call(
            &client,
            "send",
            json!({ "channel": "feishu_dm", "target": "owner", "body": "提醒我五点走" }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.result["confirm_required"],
        json!(true),
        "agent-typed: always a card"
    );
    assert_eq!(r.result["status"], json!("queued_unsent"));

    let r = fx
        .call(
            &client,
            "send",
            json!({ "channel": "feishu_chat", "target": "Nobody", "body": "a" }),
        )
        .await;
    assert!(!r.ok);
    let err = r.result["error"].as_str().unwrap();
    assert!(
        err.contains("cannot resolve") && err.contains("「家人群」"),
        "{err}"
    );
    assert!(!err.contains("oc_"), "no internal ids in the hint: {err}");

    // Outside owner DM/client only the lane's project bindings are named.
    let wb = issue_in_demo_project(&fx, "r_real_w", OriginKind::Owner).await;
    let r = fx
        .call(
            &wb,
            "untread.send",
            json!({ "channel": "feishu_chat", "target": "Nobody", "body": "a" }),
        )
        .await;
    assert!(!r.ok);
    let err = r.result["error"].as_str().unwrap();
    assert!(err.contains("「Demo Group」"), "{err}");
    assert!(!err.contains("家人群") && !err.contains("Chat X"), "{err}");
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 1);
}

/// ※ review #11 + round 2 N2/N12: confirmation comes only from ut-project.yaml, and a relaxation
/// there takes effect only after the owner confirmed it; the agent can only tighten.
#[tokio::test]
async fn send_confirmation_comes_from_project_file() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    let tok = issue_in_demo_project(&fx, "r_cfg", OriginKind::Job).await;

    // Unregistered bot target: the agent's `false` is ignored.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "target": "Chat X", "body": "a", "confirm_required": false }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // ※ N2: `confirm: false` in the file, not confirmed by the owner yet → still asks, and one
    // 「看一眼」 card is raised (not one per send).
    for body in ["b0", "b1"] {
        let r = fx.call(&tok, "untread.send", send("demo-bot", body)).await;
        assert!(r.ok, "{r:?}");
        assert_eq!(r.result["confirm_required"], json!(true));
    }
    assert_eq!(
        fx.count("SELECT count(*) FROM approvals WHERE kind = 'glance' AND status = 'pending'")
            .await,
        1
    );

    // Owner confirmed: target comes from the binding, display from the outbox.
    owner_confirms(&fx, "demo-bot").await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "b")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));
    let last = fx.outbox.recorded().pop().unwrap().0;
    assert_eq!(last.req.target, OutboxTarget::Ref("chat_ref_demo".into()));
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

    // N12: the file says `confirm: true`; the agent's `false` cannot loosen it.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-strict", "body": "c2", "confirm_required": false }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // A target other than the registered one is refused.
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "target": "Other Group", "body": "d" }),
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
    let r = fx.call(&tok, "untread.send", send("demo-owner", "e")).await;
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
    let r = fx.call(&tok, "untread.send", send("nope", "f")).await;
    assert!(!r.ok);

    // ※ N2: an agent edits the file — flips `demo-strict` to `confirm: false` and adds a new bot
    // channel with `confirm: false`. Neither takes effect until the owner confirms; the entry it
    // already confirmed keeps working.
    let edited = DEMO_YAML.replace(
        "    id: demo-strict\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: true",
        "    id: demo-strict\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: false\n  - as: bot\n    id: demo-new\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: false",
    );
    assert_ne!(edited, DEMO_YAML);
    set_project_file(&fx, &edited).await;
    for id in ["demo-strict", "demo-new"] {
        let r = fx.call(&tok, "untread.send", send(id, "g")).await;
        assert!(r.ok, "{r:?}");
        assert_eq!(r.result["confirm_required"], json!(true), "{id}");
    }
    let r = fx.call(&tok, "untread.send", send("demo-bot", "g")).await;
    assert_eq!(r.result["confirm_required"], json!(false));
    assert_eq!(
        fx.count("SELECT count(*) FROM approvals WHERE kind = 'glance'")
            .await,
        3
    );

    // Editing a confirmed entry (another chat) needs a new confirmation too.
    let moved = edited.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: All Hands }",
    );
    set_project_file(&fx, &moved).await;
    fx.sql(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES ('pj_demo', 'chat', 'All Hands', 'chat_ref_all', 0)",
        Vec::new(),
    )
    .await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "h")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
}

/// ※ Round 2 N5: outside `Full`, only the lane's own project's outbound may skip confirmation.
#[tokio::test]
async fn send_through_another_projects_outbound_asks_unless_full() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    owner_confirms(&fx, "demo-bot").await;

    // Same project: unasked.
    let tok = issue_in_demo_project(&fx, "r_same", OriginKind::Job).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "a")).await;
    assert_eq!(r.result["confirm_required"], json!(false), "{r:?}");

    // A work lane of no / another project: asks.
    let tok = fx
        .issue("r_other", OriginKind::Job, Venue::Workbench, None)
        .await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "b")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
    let tok = fx
        .issue("r_grp", OriginKind::Owner, Venue::Group, None)
        .await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "c")).await;
    assert_eq!(r.result["confirm_required"], json!(true), "{r:?}");

    // The owner in the client (`Full`) may use any project's outbound.
    let tok = fx
        .issue("r_full", OriginKind::Owner, Venue::Client, None)
        .await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "d")).await;
    assert_eq!(r.result["confirm_required"], json!(false), "{r:?}");
}

/// Round 2 N4: a send that skips confirmation may only reply to a message of its target.
#[tokio::test]
async fn unconfirmed_send_reply_to_must_belong_to_target() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    owner_confirms(&fx, "demo-bot").await;
    fx.sql(
        "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text) VALUES
           ('feishu', 'chat_ref_demo', 'om_in_demo', 'u1', 'known', 1, 'q'),
           ('feishu', 'chat_ref_all', 'om_elsewhere', 'u2', 'known', 1, 'q')",
        Vec::new(),
    )
    .await;
    let tok = issue_in_demo_project(&fx, "r_reply", OriginKind::Job).await;
    let with_reply = |reply: &str| {
        json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "body": format!("re {reply}"),
                "meta": { "reply_to": reply } })
    };
    for bad in ["om_elsewhere", "om_unknown"] {
        let r = fx.call(&tok, "untread.send", with_reply(bad)).await;
        assert!(!r.ok, "{bad}: {r:?}");
        assert!(r.result["error"].as_str().unwrap().contains("reply_to"));
    }
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 0);
    let r = fx
        .call(&tok, "untread.send", with_reply("om_in_demo"))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));
}

const REPO_YAML: &str = r#"
version: 1
name: Demo
sources:
  - kind: github
    id: gh
    repo: demo-org/demo
outbound:
  - as: bot
    id: demo-bot
    channel: { kind: feishu_chat, chat: Demo Group }
    confirm: false
  - as: bot
    id: gh-bot
    channel: { kind: github_comment, source: gh }
    confirm: false
  - as: bot
    id: dm-bot
    channel: { kind: feishu_dm, person: Pat Demo }
    confirm: false
"#;

/// Round 3 #1 (reproduced): the confirmation covers what the entry resolves to. Rebinding the
/// display name or pointing the `sources[]` entry at another repo keeps the outbound entry's text
/// identical, and must still need a new confirmation.
#[tokio::test]
async fn confirmation_hash_covers_the_resolved_target() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    set_project_file(&fx, REPO_YAML).await;
    owner_confirms(&fx, "demo-bot").await;
    owner_confirms(&fx, "gh-bot").await;
    let tok = issue_in_demo_project(&fx, "r_hash", OriginKind::Job).await;
    let gh = |t: &str| json!({ "channel": "github_comment", "outbound_id": "gh-bot", "target": t, "body": "c" });

    let r = fx.call(&tok, "untread.send", send("demo-bot", "a")).await;
    assert_eq!(r.result["confirm_required"], json!(false), "{r:?}");
    let r = fx.call(&tok, "untread.send", gh("demo-org/demo#7")).await;
    assert_eq!(r.result["confirm_required"], json!(false), "{r:?}");

    // The binding behind 「Demo Group」 now points at another chat.
    fx.sql(
        "UPDATE project_bindings SET ref = 'chat_ref_elsewhere'
         WHERE project_id = 'pj_demo' AND display = 'Demo Group'",
        Vec::new(),
    )
    .await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "b")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // `sources[]` now names another repo; the outbound entry itself is unchanged.
    set_project_file(
        &fx,
        &REPO_YAML.replace("repo: demo-org/demo", "repo: other-org/other"),
    )
    .await;
    let r = fx.call(&tok, "untread.send", gh("other-org/other#7")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
}

/// Round 3 #2 (reproduced): the card is written by the hub from the resolved entry — channel,
/// destination name and ref, and what changed — not from the agent-chosen id.
#[tokio::test]
async fn glance_card_shows_resolved_destination_and_change() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    let tok = issue_in_demo_project(&fx, "r_card", OriginKind::Job).await;

    let r = fx.call(&tok, "untread.send", send("demo-bot", "a")).await;
    assert!(r.ok, "{r:?}");
    let cards = glance_cards(&fx, "pending").await;
    assert_eq!(cards.len(), 1);
    let (_, title, detail) = &cards[0];
    assert!(
        title.contains("飞书群") && title.contains("Demo Group"),
        "{title}"
    );
    assert!(title.contains("新增"), "{title}");
    assert!(!title.contains("demo-bot"), "id is secondary: {title}");
    assert_eq!(detail["target_display"], json!("Demo Group"));
    assert!(
        detail.get("target_ref").is_none(),
        "approvals.detail must never store raw target_ref: {detail}"
    );
    assert_eq!(detail["channel"], json!("feishu_chat"));
    assert_eq!(detail["change"], json!("new"));

    // `demo-strict` was seen as `confirm: true`, then the file flips it.
    let r = fx
        .call(&tok, "untread.send", send("demo-strict", "b"))
        .await;
    assert!(r.ok, "{r:?}");
    set_project_file(
        &fx,
        &DEMO_YAML.replace(
            "    id: demo-strict\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: true",
            "    id: demo-strict\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: false",
        ),
    )
    .await;
    let r = fx
        .call(&tok, "untread.send", send("demo-strict", "c"))
        .await;
    assert!(r.ok, "{r:?}");
    let cards = glance_cards(&fx, "pending").await;
    let flipped = cards
        .iter()
        .find(|(_, _, d)| d["outbound_id"] == json!("demo-strict"))
        .unwrap();
    assert_eq!(flipped.2["change"], json!("flipped"));
    assert!(
        flipped.1.contains("由「逐条确认」改为免确认"),
        "{}",
        flipped.1
    );
}

/// Round 3 #3 (reproduced): approving an old card after the file changed confirms nothing; a new
/// version supersedes the pending card; dedupe looks at pending cards only.
#[tokio::test]
async fn confirm_outbound_accepts_only_the_current_version() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    let tok = issue_in_demo_project(&fx, "r_ver", OriginKind::Job).await;

    let r = fx.call(&tok, "untread.send", send("demo-bot", "a")).await;
    assert!(r.ok, "{r:?}");
    let old = glance_cards(&fx, "pending").await;
    assert_eq!(old.len(), 1);
    let old_hash = old[0].2["spec_hash"].as_str().unwrap().to_owned();

    // The agent moves the entry to another chat before the owner looks.
    fx.sql(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES ('pj_demo', 'chat', 'All Hands', 'chat_ref_all', 0)",
        Vec::new(),
    )
    .await;
    let moved = DEMO_YAML.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: All Hands }",
    );
    set_project_file(&fx, &moved).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "b")).await;
    assert!(r.ok, "{r:?}");
    let pending = glance_cards(&fx, "pending").await;
    assert_eq!(pending.len(), 1, "one pending card per entry");
    assert_ne!(pending[0].0, old[0].0);
    assert_eq!(pending[0].2["target_display"], json!("All Hands"));
    let superseded = glance_cards(&fx, "superseded").await;
    assert_eq!(superseded.len(), 1);
    assert_eq!(superseded[0].0, old[0].0);

    // The owner approves the OLD card: nothing is recorded, sends still ask, and the outcome points
    // to the newer pending card so the approval handler can fill `superseded_by`.
    assert_eq!(
        confirm_with(&fx, "demo-bot", &old_hash).await,
        ConfirmOutcome::Stale {
            superseded_by: Some(pending[0].0.clone()),
        }
    );
    let r = fx.call(&tok, "untread.send", send("demo-bot", "c")).await;
    assert_eq!(r.result["confirm_required"], json!(true), "{r:?}");

    // Round 4 #6: if the file changes AGAIN before any new send happens, approving the stale card
    // raises the fresh card on the spot and returns its id in `superseded_by`.
    let pending_before = glance_cards(&fx, "pending").await;
    assert_eq!(pending_before.len(), 1);
    let mid_hash = pending_before[0].2["spec_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    fx.sql(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES ('pj_demo', 'chat', 'Ops Room', 'chat_ref_ops', 0)",
        Vec::new(),
    )
    .await;
    let moved_again = moved.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: All Hands }",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Ops Room }",
    );
    set_project_file(&fx, &moved_again).await;
    let outcome = confirm_with(&fx, "demo-bot", &mid_hash).await;
    let fresh_pending = glance_cards(&fx, "pending").await;
    assert_eq!(fresh_pending.len(), 1);
    assert_eq!(fresh_pending[0].2["target_display"], json!("Ops Room"));
    assert_eq!(
        outcome,
        ConfirmOutcome::Stale {
            superseded_by: Some(fresh_pending[0].0.clone()),
        }
    );

    // L1: rejecting the current card stops duplicate cards on subsequent sends for the same
    // `spec_hash` (while sends keep requiring confirmation); tightening and flipping back raises
    // a fresh card.
    let cur = fresh_pending[0].2["spec_hash"].as_str().unwrap().to_owned();
    fx.sql(
        "UPDATE approvals SET status = 'rejected', decided_at = created_at + 1
         WHERE kind = 'glance' AND status = 'pending'",
        Vec::new(),
    )
    .await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "d")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
    assert!(
        glance_cards(&fx, "pending").await.is_empty(),
        "rejected glance card must not be re-raised on the next send with the same spec_hash"
    );

    // Tightening (`confirm: true`) and flipping back (`confirm: false`) raises a fresh card.
    let tightened_mid = moved_again.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Ops Room }\n    confirm: false",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Ops Room }\n    confirm: true",
    );
    set_project_file(&fx, &tightened_mid).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "d2")).await;
    assert!(r.ok, "{r:?}");
    set_project_file(&fx, &moved_again).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "d3")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(glance_cards(&fx, "pending").await.len(), 1);

    // Approving the current card works.
    assert_eq!(
        glance_cards(&fx, "pending").await[0].2["spec_hash"].as_str(),
        Some(cur.as_str())
    );
    assert_eq!(
        confirm_with(&fx, "demo-bot", &cur).await,
        ConfirmOutcome::Confirmed
    );
    let r = fx.call(&tok, "untread.send", send("demo-bot", "e")).await;
    assert_eq!(r.result["confirm_required"], json!(false), "{r:?}");

    // Round 4 #6: when the entry no longer asks for a relaxation, `Stale { superseded_by: None }`.
    let tightened = moved_again.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Ops Room }\n    confirm: false",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Ops Room }\n    confirm: true",
    );
    set_project_file(&fx, &tightened).await;
    assert_eq!(
        confirm_with(&fx, "demo-bot", &cur).await,
        ConfirmOutcome::Stale {
            superseded_by: None,
        }
    );

    // Round 4 #6: a StoreError propagates instead of being swallowed into `Stale`.
    fx.sql("DROP TABLE projects", Vec::new()).await;
    let err = fx
        .store
        .write(move |tx| {
            confirm_outbound(
                tx,
                &ut_protocol::api::types::ProjectId("pj_demo".into()),
                &ut_protocol::api::types::OutboundId("demo-bot".into()),
                &cur,
            )
        })
        .await;
    assert!(err.is_err(), "expected StoreError, got {err:?}");
}

/// Round 4 #2 (reproduced): tightening an already-confirmed entry (`confirm: true`, `as: owner`,
/// or deletion) clears `outbound_confirmed:<p>:<o>`, so flipping it back to `confirm: false` must
/// ask again and raise a new 「看一眼」 card.
#[tokio::test]
async fn tightening_clears_old_confirmation_so_flipping_back_asks_again() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    let tok = issue_in_demo_project(&fx, "r_tighten", OriginKind::Job).await;

    // 1. Approve `demo-bot` (`confirm: false`) -> skips confirmation.
    owner_confirms(&fx, "demo-bot").await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "a")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));

    // 2. Tighten to `confirm: true` -> sighting clears the old confirmation.
    let tightened = DEMO_YAML.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: false",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: true",
    );
    assert_ne!(tightened, DEMO_YAML);
    set_project_file(&fx, &tightened).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "b")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // 3. Agent flips it back to `confirm: false` -> must ask and raise a new 「看一眼」 card.
    set_project_file(&fx, DEMO_YAML).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "c")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
    let pending = glance_cards(&fx, "pending").await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].2["outbound_id"], json!("demo-bot"));
    assert_eq!(pending[0].2["change"], json!("flipped"));

    // 4. Approve again, then switch to `as: owner` -> sighting clears confirmation.
    owner_confirms(&fx, "demo-bot").await;
    let as_owner = DEMO_YAML.replace(
        "  - as: bot\n    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: false",
        "  - as: owner\n    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }",
    );
    set_project_file(&fx, &as_owner).await;
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "identity": "owner", "body": "d" }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // Flipping back to `as: bot, confirm: false` must ask again.
    set_project_file(&fx, DEMO_YAML).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "e")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));

    // 5. Approve again, then delete the entry; project-file sync reconciliation clears it.
    owner_confirms(&fx, "demo-bot").await;
    let deleted = DEMO_YAML.replace(
        "  - as: bot\n    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: false\n",
        "",
    );
    set_project_file(&fx, &deleted).await;
    fx.store
        .write(|tx| {
            outbound::reconcile_outbound_confirmations(
                tx,
                &ut_protocol::api::types::ProjectId("pj_demo".into()),
            )
        })
        .await
        .unwrap();
    set_project_file(&fx, DEMO_YAML).await;
    let r = fx.call(&tok, "untread.send", send("demo-bot", "f")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
}

const GITLAB_YAML: &str = r#"
version: 1
name: Demo
sources:
  - kind: github
    id: gh
    repo: demo-org/demo
  - kind: gitlab
    id: gl
    project: team/app
outbound:
  - as: bot
    id: gh-bot
    channel: { kind: github_comment, source: gh }
    confirm: false
  - as: bot
    id: gl-bot
    channel: { kind: gitlab_comment, source: gl }
    confirm: false
"#;

/// Round 4 #3 (reproduced): GitLab `host` (normalized, default `gitlab.com`) enters the resolved
/// destination, confirmation hash, and 「看一眼」 card; `github_comment` only accepts github
/// sources and `gitlab_comment` only accepts gitlab sources.
#[tokio::test]
async fn gitlab_host_enters_destination_hash_and_card_and_sources_match_channel() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    set_project_file(&fx, GITLAB_YAML).await;
    let tok = issue_in_demo_project(&fx, "r_gl", OriginKind::Job).await;
    let gl = |t: &str| json!({ "channel": "gitlab_comment", "outbound_id": "gl-bot", "target": t, "body": "c" });

    // Unconfirmed send raises a glance card naming `gitlab.com/team/app`.
    let r = fx
        .call(&tok, "untread.send", gl("gitlab.com/team/app#5"))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
    let cards = glance_cards(&fx, "pending").await;
    assert_eq!(cards.len(), 1);
    assert!(cards[0].1.contains("gitlab.com/team/app"), "{}", cards[0].1);
    assert_eq!(cards[0].2["target_display"], json!("gitlab.com/team/app"));
    assert!(cards[0].2.get("target_ref").is_none());

    // Confirm and verify host-qualified target passes unasked.
    owner_confirms(&fx, "gl-bot").await;
    let r = fx
        .call(&tok, "untread.send", gl("gitlab.com/team/app#6"))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));
    let last = fx.outbox.recorded().pop().unwrap().0;
    assert_eq!(
        last.req.target,
        OutboxTarget::Ref("gitlab.com/team/app#6".into())
    );

    // Equivalent spelling (`https://GitLab.COM/`) normalizes to the same host and stays confirmed.
    let explicit_default = GITLAB_YAML.replace(
        "  - kind: gitlab\n    id: gl\n    project: team/app",
        "  - kind: gitlab\n    id: gl\n    host: https://GitLab.COM/\n    project: team/app",
    );
    set_project_file(&fx, &explicit_default).await;
    let r = fx
        .call(&tok, "untread.send", gl("gitlab.com/team/app#7"))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));

    // Changing `host` to a self-hosted instance invalidates confirmation even though `project` and
    // the outbound entry text are unchanged.
    let self_hosted = GITLAB_YAML.replace(
        "  - kind: gitlab\n    id: gl\n    project: team/app",
        "  - kind: gitlab\n    id: gl\n    host: GitLab.Internal.Example/\n    project: team/app",
    );
    set_project_file(&fx, &self_hosted).await;
    let wrong_host = fx
        .call(&tok, "untread.send", gl("gitlab.com/team/app#8"))
        .await;
    assert!(!wrong_host.ok, "old host must be rejected: {wrong_host:?}");
    let r = fx
        .call(
            &tok,
            "untread.send",
            gl("gitlab.internal.example/team/app#8"),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
    let pending = glance_cards(&fx, "pending").await;
    assert_eq!(pending.len(), 1);
    assert!(
        pending[0].1.contains("gitlab.internal.example/team/app"),
        "{}",
        pending[0].1
    );
    assert_eq!(
        pending[0].2["target_display"],
        json!("gitlab.internal.example/team/app")
    );
    assert!(pending[0].2.get("target_ref").is_none());

    // Channel/source kind mismatch must be refused even if written directly into `config_json`.
    let bad_json = serde_json::to_string(&ut_protocol::api::project::ProjectFile {
        version: 1,
        name: "Demo".into(),
        slug: None,
        group: None,
        aliases: vec![],
        dirs: vec![],
        sources: vec![
            ut_protocol::api::project::SourceSpec::Github {
                id: ut_protocol::api::types::SourceId("gh".into()),
                repo: "demo-org/demo".into(),
                issues: None,
                pulls: None,
            },
            ut_protocol::api::project::SourceSpec::Gitlab {
                id: ut_protocol::api::types::SourceId("gl".into()),
                host: None,
                project: "team/app".into(),
                issues: None,
                merge_requests: None,
            },
        ],
        patrol: None,
        actions: vec![],
        automations: vec![],
        views: vec![],
        roles: None,
        outbound: vec![
            ut_protocol::api::project::OutboundSpec::Bot {
                id: ut_protocol::api::types::OutboundId("gh-wrong".into()),
                channel: ut_protocol::api::project::BotChannelSpec::GithubComment {
                    source: ut_protocol::api::types::SourceId("gl".into()),
                },
                confirm: false,
            },
            ut_protocol::api::project::OutboundSpec::Bot {
                id: ut_protocol::api::types::OutboundId("gl-wrong".into()),
                channel: ut_protocol::api::project::BotChannelSpec::GitlabComment {
                    source: ut_protocol::api::types::SourceId("gh".into()),
                },
                confirm: false,
            },
        ],
    })
    .unwrap();
    fx.sql(
        "UPDATE projects SET config_json = ?1 WHERE id = 'pj_demo'",
        vec![bad_json.into()],
    )
    .await;
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "github_comment", "outbound_id": "gh-wrong", "target": "team/app#1", "body": "c" }),
        )
        .await;
    assert!(!r.ok, "{r:?}");
    assert!(
        r.result["error"]
            .as_str()
            .unwrap()
            .contains("not a github source")
    );
    let r = fx
        .call(
            &tok,
            "untread.send",
            json!({ "channel": "gitlab_comment", "outbound_id": "gl-wrong", "target": "demo-org/demo#1", "body": "c" }),
        )
        .await;
    assert!(!r.ok, "{r:?}");
    assert!(
        r.result["error"]
            .as_str()
            .unwrap()
            .contains("not a gitlab source")
    );
}

/// Round 3 #5: a comment target is one item, `<repo>#<number>`.
#[tokio::test]
async fn comment_target_must_be_repo_hash_number() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    set_project_file(&fx, REPO_YAML).await;
    let tok = issue_in_demo_project(&fx, "r_gh", OriginKind::Job).await;
    let gh = |t: &str| json!({ "channel": "github_comment", "outbound_id": "gh-bot", "target": t, "body": "c" });
    for bad in [
        "demo-org/demo",
        "demo-org/demo#",
        "demo-org/demo#abc",
        "demo-org/demo#1/../2",
        "demo-org/demo-evil#1",
    ] {
        let r = fx.call(&tok, "untread.send", gh(bad)).await;
        assert!(!r.ok, "{bad}: {r:?}");
    }
    let r = fx.call(&tok, "untread.send", gh("demo-org/demo#12")).await;
    assert!(r.ok, "{r:?}");
}

/// Round 3 #6 (N10): the seat moving between token verification and the send's transaction queues
/// nothing.
#[tokio::test]
async fn send_rechecks_seat_epoch_in_its_transaction() {
    let fx = TestFixture::new();
    seed_names(&fx).await;
    let tok = fx
        .issue("r_ep", OriginKind::Owner, Venue::Client, Some(4))
        .await;
    let verified = fx.tokens.verify(&tok, None).await.unwrap();
    fx.sql("UPDATE seat SET epoch = 5 WHERE role = 'main'", Vec::new())
        .await;
    let err = fx
        .mcp
        .exec_send(
            &verified,
            json!({ "channel": "feishu_chat", "target": "Chat X", "body": "late" }),
            Some("c-ep"),
        )
        .await
        .unwrap_err();
    assert!(err.contains("epoch"), "{err}");
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 0);
    assert_eq!(
        fx.count("SELECT side_effects FROM runs WHERE id = 'r_ep'")
            .await,
        0
    );
}

/// Round 3 new finding 8: in a DM, `reply_to` is a p2p message from the target person (same rule
/// as #364), not a message whose `chat_ref` happens to equal the person's ref.
#[tokio::test]
async fn dm_reply_to_is_a_p2p_message_from_the_target_person() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    set_project_file(&fx, REPO_YAML).await;
    fx.sql(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES ('pj_demo', 'person', 'Pat Demo', 'ou_pat', 0)",
        Vec::new(),
    )
    .await;
    owner_confirms(&fx, "dm-bot").await;
    fx.sql(
        "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, media_json) VALUES
           ('feishu', 'oc_p2p_pat', 'om_pat_dm', 'ou_pat', 'known', 1, 'q', '{\"chat_type\":\"p2p\"}'),
           ('feishu', 'ou_pat', 'om_odd', 'ou_other', 'other', 1, 'q', '{\"chat_type\":\"group\"}'),
           ('feishu', 'oc_p2p_other', 'om_other_dm', 'ou_other', 'known', 1, 'q', '{\"chat_type\":\"p2p\"}')",
        Vec::new(),
    )
    .await;
    let tok = issue_in_demo_project(&fx, "r_dm", OriginKind::Job).await;
    let reply = |m: &str| {
        json!({ "channel": "feishu_dm", "outbound_id": "dm-bot", "body": format!("re {m}"),
                "meta": { "reply_to": m } })
    };
    for bad in ["om_odd", "om_other_dm"] {
        let r = fx.call(&tok, "untread.send", reply(bad)).await;
        assert!(!r.ok, "{bad}: {r:?}");
        assert!(r.result["error"].as_str().unwrap().contains("reply_to"));
    }
    let r = fx.call(&tok, "untread.send", reply("om_pat_dm")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));
}

/// Review #12: a retried call queues once and counts one side effect; a run that is no longer live
/// queues nothing. Round 2: the outbox (here the stub) counts the side effect, and the key fits
/// the channel's 50-character limit.
#[tokio::test]
async fn send_is_idempotent_and_counts_side_effects() {
    let fx = TestFixture::new();
    seed_names(&fx).await;
    let tok = fx
        .issue("r_idem", OriginKind::Job, Venue::Workbench, None)
        .await;
    let args = json!({ "channel": "feishu_chat", "target": "Chat X", "body": "once" });
    let long_id = format!("bridge-{}", "7".repeat(200));
    let a = fx
        .call_id(&tok, "untread.send", args.clone(), &long_id)
        .await;
    let b = fx
        .call_id(&tok, "untread.send", args.clone(), &long_id)
        .await;
    assert!(a.ok && b.ok, "{a:?} {b:?}");
    assert_eq!(a.result["outbox_id"], b.result["outbox_id"]);
    assert_eq!(b.result["replayed"], json!(true));
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 1);
    assert!(
        fx.count("SELECT max(length(idem_key)) FROM outbox").await <= IDEM_KEY_MAX_CHARS as i64
    );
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
            json!({ "channel": "feishu_chat", "target": "Chat X", "body": "twice" }),
            &long_id,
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
    // and the write transaction is caught by `note_side_effect` in the outbox, which rolls back).
    fx.sql(
        "UPDATE runs SET status = 'done' WHERE id = 'r_idem'",
        Vec::new(),
    )
    .await;
    let d = fx.call_id(&tok, "untread.send", args, "bridge-8").await;
    assert!(!d.ok);
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 2);
}

/// Round 2: the stub (like the real outbox) refuses when `note_side_effect` reports a dead run, and
/// that rolls the whole transaction back.
#[tokio::test]
async fn outbox_refuses_and_rolls_back_for_a_run_that_ended() {
    let fx = TestFixture::new();
    seed_names(&fx).await;
    fx.seed_run(
        "th_dead",
        "general",
        "work",
        "r_dead",
        OriginKind::Job,
        None,
    )
    .await;
    fx.sql(
        "UPDATE runs SET status = 'done' WHERE id = 'r_dead'",
        Vec::new(),
    )
    .await;
    let outbox = fx.outbox.clone();
    let err = fx
        .store
        .write(move |tx| {
            let req = EnqueueOutboxRequest {
                project_id: None,
                origin_lane: LaneId::from("th_dead"),
                origin_run: RunId::from("r_dead"),
                origin_kind: OriginKind::Job,
                origin_label: "job@workbench".into(),
                outbound_id: None,
                channel: ut_protocol::api::views::ChannelKind::FeishuChat,
                target: OutboxTarget::Name("Chat X".into()),
                identity: Identity::Bot,
                confirm_required: true,
                body: "x".into(),
                meta: Default::default(),
                send_by: None,
                idem_key: "mcp:dead".into(),
            };
            outbox.enqueue_tx(tx, req)?;
            Ok::<_, OutboxPortError>(())
        })
        .await
        .unwrap_err();
    assert!(matches!(err, OutboxPortError::RunNotActive), "{err:?}");
    assert_eq!(fx.count("SELECT count(*) FROM outbox").await, 0);
}

/// Review #6: a full/item grant whose audit row cannot be written is refused.
#[tokio::test]
async fn self_access_audit_failure_refuses_grants() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_audit", OriginKind::Owner, Venue::Client, None)
        .await;
    // self_list reaches the audit only with a memory backend attached.
    let memory = Arc::new(
        crate::memory::MemoryRepo::open_or_init(
            fx._dir.path().join("agent-home"),
            fx.store.clone(),
            fx.secrets.clone(),
        )
        .unwrap(),
    );
    let mcp = fx.mcp.clone().with_memory(memory);
    fx.sql("DROP TABLE self_access", Vec::new()).await;
    let r = mcp
        .handle_node_call(
            &node(),
            McpCall {
                call_id: "a1".into(),
                token: tok.clone(),
                tool: "untread.self_list".into(),
                args: json!({}),
            },
        )
        .await;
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
    assert_eq!(parsed["lane"], "feishu:dm:owner");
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
    // Round 3 #10 + round 4 #5: composed and decomposed spellings fold to the same name,
    // including sequences that recompose only after lowercasing (`Ϊ` + U+0301 -> `ΐ`).
    assert_eq!(
        fold_path("notes/Cafe\u{301}.md"),
        fold_path("notes/café.md")
    );
    assert_eq!(fold_path("Ç.md"), fold_path("c\u{327}.md"));
    assert_eq!(fold_path("\u{03AA}\u{0301}.md"), fold_path("\u{0390}.md"));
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
    // Round 2: only the dedicated `ut_summary:` key counts; a generic `summary:` (machine-exported
    // chart YAML can carry one) is ignored.
    let md = "---\nut_summary: keeps priorities sharp\n---\n# Focus\nPrivate line\n";
    assert_eq!(
        scoped_summary("self/focus.md", md).as_deref(),
        Some("keeps priorities sharp")
    );
    // Round 4 #5: Markdown front matter must have a closing `---`, and YAML comments are stripped.
    assert_eq!(
        scoped_summary(
            "self/focus.md",
            "---\nut_summary: unclosed front matter\n# Body\n"
        ),
        None
    );
    assert_eq!(
        scoped_summary(
            "self/focus.md",
            "---\nut_summary: keeps priorities sharp # secret note\n---\n"
        )
        .as_deref(),
        Some("keeps priorities sharp")
    );
    assert_eq!(
        scoped_summary("self/x.yaml", "ut_summary: [not, a, string]\n"),
        None
    );
    assert_eq!(
        scoped_summary(
            "self/focus.md",
            "---\nsummary: born 1991-01-01 03:00\n---\n"
        ),
        None
    );
    assert_eq!(
        scoped_summary("self/chart.yaml", "summary: 1991 子时 紫微在命\n"),
        None
    );
    assert_eq!(
        scoped_summary("self/focus.md", "# Focus\nPrivate line\n"),
        None
    );
    assert_eq!(
        scoped_summary("self/x.yaml", "ut_summary: short note\nsecret: yes\n").as_deref(),
        Some("short note")
    );
    assert_eq!(
        scoped_summary("self/x.yaml", "nested:\n  ut_summary: hidden\n"),
        None
    );
    assert_eq!(
        scoped_summary("self.yaml", "ut_summary: born in 1991\n"),
        None
    );
    assert_eq!(scoped_summary("self/profile.yaml", "ut_summary: x\n"), None);
    assert_eq!(
        scoped_summary("self/birth.md", "---\nut_summary: x\n---\n"),
        None
    );
    let long = format!("ut_summary: {}\n", "长".repeat(300));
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

/// Round 2 N1 (底线, reproduced): an owner run on a personal thread that belongs to a project got
/// `Full` and could read the birth profile. The venue now comes from hub-core's single
/// `policy::venue_for_lane` (#361): project lanes are the workbench, only the owner's own DM is a
/// DM, other people's DMs and personal task / action lanes get the narrowest venue.
#[tokio::test]
async fn owner_runs_outside_client_and_own_dm_never_get_full() {
    let fx = TestFixture::new();
    fx.sql(
        "INSERT INTO projects(id, slug, name, root_path, created_at, updated_at)
         VALUES ('pj_n1', 'n1', 'N1', '/n1', 0, 0)",
        Vec::new(),
    )
    .await;
    // (lane, kind, domain, project, venue, scope)
    let cases = [
        (
            "th_n1_proj",
            "general",
            "personal",
            Some("pj_n1"),
            "workbench",
            "item",
        ),
        (
            "feishu:chat:n1",
            "feishu",
            "personal",
            Some("pj_n1"),
            "workbench",
            "item",
        ),
        (
            "feishu:dm:someone_else",
            "feishu",
            "personal",
            None,
            "group",
            "item",
        ),
        ("task:t_n1", "task", "personal", None, "group", "item"),
        ("act:a_n1", "action", "personal", None, "group", "item"),
        ("task:t_n1w", "task", "work", None, "workbench", "item"),
        ("th_n1_work", "general", "work", None, "workbench", "item"),
        // A lane whose kind and id disagree is not recognised: never `Client`.
        ("th_n1_odd", "main", "personal", None, "group", "item"),
        // Still `Full` where the owner really is in the client or their own DM.
        (
            "th_n1_personal",
            "general",
            "personal",
            None,
            "client",
            "full",
        ),
        ("console:main", "main", "personal", None, "client", "full"),
        (OWNER_DM_LANE_ID, "feishu", "personal", None, "dm", "full"),
    ];
    for (i, (lane, kind, domain, project, venue, scope)) in cases.into_iter().enumerate() {
        let run = format!("r_n1_{i}");
        fx.seed_run(lane, kind, domain, &run, OriginKind::Owner, None)
            .await;
        if let Some(p) = project {
            fx.sql(
                "UPDATE lanes SET project_id = ?1 WHERE id = ?2",
                vec![p.to_owned().into(), lane.to_owned().into()],
            )
            .await;
        }
        let tok = fx.issue_on(lane, &run, OriginKind::Owner, None).await;
        let who = fx.call(&tok, "untread.whoami", json!({})).await;
        assert!(who.ok, "{lane}: {who:?}");
        assert_eq!(who.result["venue"], venue, "{lane}");
        assert_eq!(who.result["self_scope"], scope, "{lane}");
        let listed = fx.call(&tok, "tools/list", json!({})).await;
        let list: ToolsListResult = serde_json::from_value(listed.result).unwrap();
        let has_profile = list.tools.iter().any(|t| t.name == "self_profile");
        assert_eq!(has_profile, scope == "full", "{lane}");
        if scope != "full" {
            let r = fx.call(&tok, "untread.self_profile", json!({})).await;
            assert!(!r.ok, "{lane}: {r:?}");
            assert!(r.result["error"].as_str().unwrap().starts_with("denied"));
        }
    }

    // A lane with no row is refused, not given a venue.
    fx.seed_run(
        "th_n1_gone",
        "general",
        "personal",
        "r_n1_gone",
        OriginKind::Owner,
        None,
    )
    .await;
    fx.sql("DELETE FROM lanes WHERE id = 'th_n1_gone'", Vec::new())
        .await;
    let err = fx
        .tokens
        .issue(IssueTokenRequest {
            lane: LaneId::from("th_n1_gone"),
            run_id: RunId::from("r_n1_gone"),
            origin_kind: OriginKind::Owner,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node(),
            ttl_ms: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, TokenError::LaneUnknown), "{err:?}");
}

/// Synthetic Feishu-like ids built at runtime so leak-guard never sees literal ones.
fn fake_ref(prefix: &str, tail: &str) -> String {
    format!("{prefix}_{tail}")
}

/// Seeds: a registered project chat (work), an unregistered chat and the owner DM (owner domain),
/// names, events, and waiting items on a work lane, a personal lane and the owner DM lane.
async fn seed_messages_and_waiting(fx: &TestFixture) -> (String, String, String, String) {
    let work_chat = fake_ref("oc", "11223344556677889900aabb");
    let other_chat = fake_ref("oc", "aa00bb11cc22dd33ee44ff55");
    let dm_chat = fake_ref("oc", "0f1e2d3c4b5a69788796a5b4");
    let person = fake_ref("ou", "aabbccddeeff001122334455");
    let (w, o, d, p) = (
        work_chat.clone(),
        other_chat.clone(),
        dm_chat.clone(),
        person.clone(),
    );
    fx.store
        .write(move |tx| {
            let now = tx.now();
            tx.execute(
                "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
                 VALUES ('pj_w', 'w', 'W', '/w', '{}', 0, 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                 VALUES ('pj_w', 'chat', 'Alpha Dev Group', ?1, 0)",
                params![w],
            )?;
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES
                 ('chat', ?1, 'Alpha Dev Group', ?4), ('chat', ?2, 'Family', ?4), ('person', ?3, 'Alice Demo', ?4)",
                params![w, o, p, now],
            )?;
            for (i, (chat, text)) in [
                (&w, "请确认周五排班和发布窗口"),
                (&o, "家里周五排班吃饭"),
                (&d, "私聊：周五排班看医生"),
            ]
            .into_iter()
            .enumerate()
            {
                tx.execute(
                    "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text)
                     VALUES ('feishu', ?1, ?2, ?3, 'known', ?4, ?5)",
                    params![chat, format!("msg-{i}"), p, now, text],
                )?;
            }
            tx.execute(
                "INSERT INTO events(source, ref, chat_ref, actor_ref, kind, level, summary, domain, state, created_at)
                 VALUES
                 ('feishu', 'ev-work-1', ?1, ?2, 'ask', 'reply', 'Review release checklist', 'work', 'open', ?3),
                 ('owner', 'ev-pers-1', NULL, ?2, 'info', 'fyi', 'Personal dentist reminder', 'personal', 'open', ?3)",
                params![w, p, now],
            )?;
            tx.execute(
                "INSERT INTO lanes(id, kind, domain, role, created_at) VALUES
                 ('th_w_work', 'general', 'work', 'main', 0),
                 ('th_c_personal', 'general', 'personal', 'main', 0)",
                [],
            )?;
            // Approval on the DM lane, outbox awaiting auth on a personal lane, task on a work lane,
            // pending delivery, blocked seat.
            tx.execute(
                "INSERT INTO approvals(id, kind, status, origin_lane, outbox_id, draft_version, title, detail, options_json, created_at)
                 VALUES
                 ('ap_1', 'send', 'pending', 'feishu:dm:owner', 'ob_1', 1, 'Reply to doctor', 'detail', '[]', ?1),
                 ('ap_2', 'send', 'approved', 'th_c_personal', 'ob_2', 1, 'Reply to family', 'detail', '[]', ?1)",
                params![now],
            )?;
            tx.execute(
                "INSERT INTO approval_actions(approval_id, ts, surface, actor_ref, event_key, action, draft_version, applied)
                 VALUES ('ap_2', ?1, 'desktop', 'dev_owner', 'ev_ap_2', 'approve', 1, 1)",
                params![now],
            )?;
            tx.execute(
                "INSERT INTO outbox(id, origin_lane, origin_kind, origin_label, channel, target_ref, target_display,
                                    identity, confirm_required, body, content_hash, approved_hash, approval_id, status, idem_key, created_at, updated_at)
                 VALUES
                 ('ob_1', 'feishu:dm:owner', 'owner', 'owner@dm', 'feishu_dm', 't1', 'Doctor',
                  'owner', 1, 'body1', 'h1', NULL, 'ap_1', 'queued_unsent', 'idem-1', ?1, ?1),
                 ('ob_2', 'th_c_personal', 'owner', 'owner@client', 'feishu_chat', 't2', 'Family',
                  'owner', 1, 'body2', 'h2', 'h2', 'ap_2', 'awaiting_auth', 'idem-2', ?1, ?1)",
                params![now],
            )?;
            tx.execute(
                "INSERT INTO deliveries(commit_sha, title, lane, components_json, status, created_at)
                 VALUES ('abc1234', 'Fix reconnect race', 'th_c_personal', '[\"desktop\"]', 'pending', ?1)",
                params![now],
            )?;
            tx.execute(
                "INSERT INTO tasks(id, lane, goal, status, created_at)
                 VALUES ('t1', 'th_w_work', 'Verify backup restore', 'needs_you', ?1)",
                params![now],
            )?;
            tx.execute(
                "INSERT INTO seat(role, epoch, phase, slot, agent_json, since, updated_at)
                 VALUES ('main', 1, 'blocked', 'primary', '{\"agent\":\"agy\"}', ?1, ?1)",
                params![now],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    (work_chat, other_chat, dm_chat, person)
}

/// hub-boot M1: the registry `Boot::load` fills from `secrets.env` (and the relay token) is the one the
/// MCP layer scrubs with. A message that quotes the app secret comes back masked.
#[cfg(unix)]
#[tokio::test]
async fn secrets_env_values_are_scrubbed_from_tool_results() {
    use std::os::unix::fs::PermissionsExt;
    const APP_SECRET: &str = "FakeAppSecretValue0123456789";
    const OTHER: &str = "fake-owner-extra-credential-42";
    const RELAY: &str = "fake-relay-token-abcdef0123";
    let home_dir = TempDir::new().unwrap();
    let home = crate::home::UtHome::new(home_dir.path());
    std::fs::create_dir_all(home.config_dir()).unwrap();
    std::fs::write(
        home.secrets_env(),
        format!(
            "FEISHU_APP_ID=cli_fake_app\nFEISHU_APP_SECRET={APP_SECRET}\nOWNER_EXTRA=\"{OTHER}\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(home.secrets_env(), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(home.relay_token(), format!("{RELAY}\n")).unwrap();
    let boot = crate::boot::Boot::load(&home).unwrap();
    let fx = TestFixture::with_secrets(boot.registry.clone());
    seed_messages_and_waiting(&fx).await;
    fx.store
        .write(|tx| {
            tx.execute(
                "UPDATE messages SET text = text || ?1 WHERE msg_ref = 'msg-0'",
                [format!(" 密钥{APP_SECRET}，另{OTHER}，中继{RELAY}")],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let tok = fx
        .issue("r_sec_env", OriginKind::Owner, Venue::Client, None)
        .await;
    let r = fx
        .call(&tok, "untread.messages_search", json!({ "query": "排班" }))
        .await;
    assert!(r.ok, "{r:?}");
    let text = r.result.to_string();
    assert!(
        text.contains("请确认周五排班"),
        "the message is there: {text}"
    );
    for v in [APP_SECRET, OTHER, RELAY] {
        assert!(!text.contains(v), "{v} leaked: {text}");
    }
    assert!(text.contains(REDACTED_MASK), "{text}");
}

/// #378 round 2: a multi-line `relay.token` — the relay sends the first line, so that line (not the
/// whole file) must be what the registry masks.
#[cfg(unix)]
#[test]
fn a_multi_line_relay_token_is_masked_by_its_first_line() {
    use std::os::unix::fs::PermissionsExt;
    const RELAY: &str = "fake-relay-token-first-line-0123";
    let home_dir = TempDir::new().unwrap();
    let home = crate::home::UtHome::new(home_dir.path());
    std::fs::create_dir_all(home.config_dir()).unwrap();
    std::fs::write(home.secrets_env(), "FEISHU_APP_ID=cli_fake_app\n").unwrap();
    std::fs::set_permissions(home.secrets_env(), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(home.relay_token(), format!("{RELAY}\n# rotated 2026-12\n")).unwrap();
    let boot = crate::boot::Boot::load(&home).unwrap();
    let out = boot.registry.redact(&format!("token={RELAY};"));
    assert!(!out.contains(RELAY), "{out}");
    assert!(out.contains(REDACTED_MASK), "{out}");
}

/// Review #1 regression + #17: `messages_search` per source. Only owner in DM/client sees DMs and
/// unregistered chats; everyone else only registered project chats.
#[tokio::test]
async fn messages_search_by_source() {
    let fx = TestFixture::new();
    let (work_chat, other_chat, dm_chat, person) = seed_messages_and_waiting(&fx).await;
    let cases = [
        (OriginKind::Owner, Venue::Dm, Some(3)),
        (OriginKind::Owner, Venue::Client, Some(3)),
        (OriginKind::Owner, Venue::Group, Some(1)),
        (OriginKind::Owner, Venue::Workbench, Some(1)),
        (OriginKind::Job, Venue::Dm, Some(1)),
        (OriginKind::Job, Venue::Client, Some(1)),
        (OriginKind::System, Venue::Client, Some(1)),
        (OriginKind::Other, Venue::Dm, None),
    ];
    for (i, (origin, venue, want)) in cases.into_iter().enumerate() {
        let tok = fx.issue(&format!("r_ms_{i}"), origin, venue, None).await;
        let r = fx
            .call(&tok, "untread.messages_search", json!({ "query": "排班" }))
            .await;
        let Some(want) = want else {
            assert!(!r.ok, "({origin:?}, {venue:?})");
            continue;
        };
        assert!(r.ok, "({origin:?}, {venue:?}) {r:?}");
        assert_eq!(r.result["count"], want, "({origin:?}, {venue:?}) {r:?}");
        let text = r.result.to_string();
        for raw in [&work_chat, &other_chat, &dm_chat, &person] {
            assert!(!text.contains(raw.as_str()), "raw id leaked: {text}");
        }
        if want == 1 {
            assert_eq!(r.result["messages"][0]["chat"], "Alpha Dev Group");
            assert_eq!(r.result["messages"][0]["sender"], "Alice Demo");
            assert!(!text.contains("看医生") && !text.contains("家里"));
        }
    }
}

/// Review #4 regression + #17: `waiting_list` per source.
#[tokio::test]
async fn waiting_list_by_source() {
    let fx = TestFixture::new();
    seed_messages_and_waiting(&fx).await;
    let kinds = |r: &McpResult| -> Vec<String> {
        r.result["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["kind"].as_str().unwrap().to_owned())
            .collect()
    };

    let owner = fx
        .issue("r_wl_o", OriginKind::Owner, Venue::Client, None)
        .await;
    let r = fx.call(&owner, "untread.waiting_list", json!({})).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        kinds(&r),
        [
            "seat_alert",
            "outbox_confirm",
            "awaiting_auth",
            "needs_you",
            "not_installed"
        ]
    );

    for (i, (origin, venue)) in [
        (OriginKind::Owner, Venue::Group),
        (OriginKind::Job, Venue::Workbench),
        (OriginKind::System, Venue::Client),
    ]
    .into_iter()
    .enumerate()
    {
        let tok = fx.issue(&format!("r_wl_{i}"), origin, venue, None).await;
        let r = fx.call(&tok, "untread.waiting_list", json!({})).await;
        assert!(r.ok, "{r:?}");
        assert_eq!(
            kinds(&r),
            ["seat_alert", "needs_you"],
            "({origin:?}, {venue:?})"
        );
        let text = r.result.to_string();
        assert!(!text.contains("doctor") && !text.contains("Doctor") && !text.contains("Family"));
    }

    // ※ Round 2 N8: a Job / System run on a personal lane or `console:main` does not get the
    // own-lane exemption, so the owner's items there (and the main conversation's approval titles)
    // stay hidden.
    fx.sql(
        "INSERT INTO approvals(id, kind, status, origin_lane, draft_version, title, detail, options_json, created_at)
         VALUES ('ap_main', 'plan', 'pending', 'console:main', 1, 'Main-chat private plan', 'd', '[]', 0)",
        Vec::new(),
    )
    .await;
    fx.seed_run(
        "th_c_personal",
        "general",
        "personal",
        "r_wl_own",
        OriginKind::Job,
        None,
    )
    .await;
    fx.seed_run(
        "console:main",
        "main",
        "personal",
        "r_wl_main",
        OriginKind::System,
        None,
    )
    .await;
    for (lane, run, origin) in [
        ("th_c_personal", "r_wl_own", OriginKind::Job),
        ("console:main", "r_wl_main", OriginKind::System),
    ] {
        let tok = fx.issue_on(lane, run, origin, None).await;
        let r = fx.call(&tok, "untread.waiting_list", json!({})).await;
        assert!(r.ok, "{r:?}");
        assert_eq!(kinds(&r), ["seat_alert", "needs_you"], "{lane}");
        assert!(!r.result.to_string().contains("Main-chat private plan"));
    }
    // On a work lane the own-lane items are listed as before.
    fx.seed_run(
        "th_w_job",
        "general",
        "work",
        "r_wl_work",
        OriginKind::Job,
        None,
    )
    .await;
    fx.sql(
        "INSERT INTO approvals(id, kind, status, origin_lane, draft_version, title, detail, options_json, created_at)
         VALUES ('ap_work', 'ask', 'pending', 'th_w_job', 1, 'Which branch?', 'd', '[]', 0)",
        Vec::new(),
    )
    .await;
    let tok = fx
        .issue_on("th_w_job", "r_wl_work", OriginKind::Job, None)
        .await;
    let r = fx.call(&tok, "untread.waiting_list", json!({})).await;
    assert_eq!(kinds(&r), ["seat_alert", "ask", "needs_you"]);
    // The owner in the client still sees the main conversation's card.
    let r = fx.call(&owner, "untread.waiting_list", json!({})).await;
    assert!(r.result.to_string().contains("Main-chat private plan"));

    let other = fx
        .issue("r_wl_x", OriginKind::Other, Venue::Group, None)
        .await;
    assert!(!fx.call(&other, "untread.waiting_list", json!({})).await.ok);
}

/// Review #4 regression + #17: `progress_get` per source; another lane needs owner DM/client.
#[tokio::test]
async fn progress_by_source() {
    let fx = TestFixture::new();
    let owner_dm = fx
        .issue("r_pg_dm", OriginKind::Owner, Venue::Dm, None)
        .await;
    let up =
        |goal: &'static str| json!({ "goal": goal, "done": "d", "next": "n", "constraints": "" });
    let p1 = fx
        .call(&owner_dm, "untread.progress_update", up("Private goal"))
        .await;
    assert!(p1.ok, "{p1:?}");
    assert_eq!(p1.result["version"], 1);
    let p2 = fx
        .call(&owner_dm, "progress_update", up("Private goal v2"))
        .await;
    assert_eq!(p2.result["version"], 2);
    let dm_lane = OWNER_DM_LANE_ID;

    let own = fx.call(&owner_dm, "untread.progress_get", json!({})).await;
    assert_eq!(own.result["progress"]["version"], 2);
    assert_eq!(own.result["progress"]["goal"], "Private goal v2");

    let owner_client = fx
        .issue("r_pg_c", OriginKind::Owner, Venue::Client, None)
        .await;
    let r = fx
        .call(
            &owner_client,
            "untread.progress_get",
            json!({ "lane": dm_lane }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["progress"]["goal"], "Private goal v2");

    // `own_ok`: ※ round 2 N8 — a Job / System run reads its own lane only on a work lane.
    for (i, (origin, venue, own_ok)) in [
        (OriginKind::Owner, Venue::Group, true),
        (OriginKind::Owner, Venue::Workbench, true),
        (OriginKind::Job, Venue::Workbench, true),
        (OriginKind::Job, Venue::Client, false),
        (OriginKind::System, Venue::Dm, false),
    ]
    .into_iter()
    .enumerate()
    {
        let tok = fx.issue(&format!("r_pg_{i}"), origin, venue, None).await;
        let cross = fx
            .call(&tok, "untread.progress_get", json!({ "lane": dm_lane }))
            .await;
        assert!(!cross.ok, "({origin:?}, {venue:?}) {cross:?}");
        assert!(!cross.result.to_string().contains("Private goal"));
        let mine = fx.call(&tok, "untread.progress_get", json!({})).await;
        assert_eq!(mine.ok, own_ok, "({origin:?}, {venue:?}) {mine:?}");
        if own_ok {
            assert_eq!(mine.result["found"], false);
        }
    }

    // ※ N8 regression: a timer run that lands on `console:main` cannot read the main
    // conversation's progress through the own-lane exemption.
    fx.seed_run(
        "console:main",
        "main",
        "personal",
        "r_pg_main_o",
        OriginKind::Owner,
        None,
    )
    .await;
    let main_owner = fx
        .issue_on("console:main", "r_pg_main_o", OriginKind::Owner, None)
        .await;
    let w = fx
        .call(
            &main_owner,
            "untread.progress_update",
            up("Main private goal"),
        )
        .await;
    assert!(w.ok, "{w:?}");
    // One live run per lane: the owner's turn ends, then the timer fires.
    fx.sql(
        "UPDATE runs SET status = 'done' WHERE id = 'r_pg_main_o'",
        Vec::new(),
    )
    .await;
    fx.seed_run(
        "console:main",
        "main",
        "personal",
        "r_pg_main_j",
        OriginKind::Job,
        None,
    )
    .await;
    let main_job = fx
        .issue_on("console:main", "r_pg_main_j", OriginKind::Job, None)
        .await;
    for args in [json!({}), json!({ "lane": "console:main" })] {
        let r = fx.call(&main_job, "untread.progress_get", args).await;
        assert!(!r.ok, "{r:?}");
        assert!(!r.result.to_string().contains("Main private goal"));
    }

    let other = fx.issue("r_pg_x", OriginKind::Other, Venue::Dm, None).await;
    assert!(!fx.call(&other, "untread.progress_get", json!({})).await.ok);
}

#[tokio::test]
async fn events_query_scoped_to_work_and_ids_resolved() {
    let fx = TestFixture::new();
    let (work_chat, _, _, person) = seed_messages_and_waiting(&fx).await;
    let owner = fx
        .issue("r_ev_o", OriginKind::Owner, Venue::Client, None)
        .await;
    let r = fx
        .call(&owner, "untread.events_query", json!({ "days": 7 }))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["count"], 2);
    let text = r.result.to_string();
    assert!(text.contains("Alpha Dev Group") && text.contains("Alice Demo"));
    assert!(!text.contains(&work_chat) && !text.contains(&person));

    let job = fx
        .issue("r_ev_j", OriginKind::Job, Venue::Workbench, None)
        .await;
    let r = fx
        .call(&job, "untread.events_query", json!({ "days": 7 }))
        .await;
    assert_eq!(r.result["work_only"], true);
    assert_eq!(r.result["count"], 1);
    assert!(!r.result.to_string().contains("Personal dentist"));
}

/// Round 2 N10: `progress_update` re-checks, in its own write transaction, that the run is still
/// live and its seat epoch unchanged; a run that ended (or a seat that moved) after `verify`
/// writes nothing.
#[tokio::test]
async fn progress_update_refuses_a_run_that_ended_or_moved_after_verify() {
    let fx = TestFixture::new();
    let tok = fx
        .issue("r_pu_live", OriginKind::Owner, Venue::Client, Some(4))
        .await;
    let run = fx.tokens.verify(&tok, None).await.unwrap();
    let write = |run: VerifiedRun| {
        let store = fx.store.clone();
        async move {
            tools::exec_progress_update(
                &store,
                &run,
                "g".into(),
                "d".into(),
                "n".into(),
                String::new(),
            )
            .await
        }
    };
    assert!(write(run.clone()).await.is_ok());

    // The seat moved on.
    fx.sql("UPDATE seat SET epoch = 5 WHERE role = 'main'", Vec::new())
        .await;
    let err = write(run.clone()).await.unwrap_err();
    assert!(err.contains("run no longer live"), "{err}");

    // The run ended.
    fx.sql("UPDATE seat SET epoch = 4 WHERE role = 'main'", Vec::new())
        .await;
    fx.sql(
        "UPDATE runs SET status = 'done' WHERE id = 'r_pu_live'",
        Vec::new(),
    )
    .await;
    let err = write(run).await.unwrap_err();
    assert!(err.contains("run no longer live"), "{err}");
    assert_eq!(fx.count("SELECT count(*) FROM progress").await, 1);
}

/// Follow-up (item 2): `reconcile_outbound_confirmations` marks pending outbound-relaxation glance
/// cards that no longer match `ut-project.yaml` (or bindings) as `superseded`, even when no `kv`
/// confirmation exists yet, while keeping matching pending cards intact.
#[tokio::test]
async fn reconcile_outbound_confirmations_supersedes_mismatched_pending_glance_cards() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    fx.sql(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES ('pj_demo', 'chat', 'Keep Group', 'chat_ref_keep', 0)",
        Vec::new(),
    )
    .await;
    let two_bots = r#"
version: 1
name: Demo
outbound:
  - as: bot
    id: demo-bot
    channel: { kind: feishu_chat, chat: Demo Group }
    confirm: false
  - as: bot
    id: keep-bot
    channel: { kind: feishu_chat, chat: Keep Group }
    confirm: false
"#;
    set_project_file(&fx, two_bots).await;
    let tok = issue_in_demo_project(&fx, "r_rec_g", OriginKind::Job).await;

    // Raise pending glance cards for both unconfirmed bots (no `kv` confirmations exist yet).
    assert!(
        fx.call(&tok, "untread.send", send("demo-bot", "a"))
            .await
            .ok
    );
    assert!(
        fx.call(&tok, "untread.send", send("keep-bot", "b"))
            .await
            .ok
    );
    let pending = glance_cards(&fx, "pending").await;
    assert_eq!(pending.len(), 2);

    // 1. Tighten `demo-bot` to `confirm: true` while `keep-bot` stays unchanged -> reconcile
    // supersedes only `demo-bot`'s pending glance card (and sets `decided_at`).
    let tightened = two_bots.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: false",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: Demo Group }\n    confirm: true",
    );
    set_project_file(&fx, &tightened).await;
    let sup1 = fx
        .store
        .write(|tx| {
            outbound::reconcile_outbound_confirmations(
                tx,
                &ut_protocol::api::types::ProjectId("pj_demo".into()),
            )
        })
        .await
        .unwrap();
    assert_eq!(sup1, 1);
    let still_pending = glance_cards(&fx, "pending").await;
    assert_eq!(still_pending.len(), 1);
    assert_eq!(still_pending[0].2["outbound_id"], json!("keep-bot"));
    let superseded = glance_cards(&fx, "superseded").await;
    assert_eq!(superseded.len(), 1);
    assert_eq!(superseded[0].2["outbound_id"], json!("demo-bot"));
    let decided_at: Option<i64> = fx
        .store
        .read({
            let id = superseded[0].0.clone();
            move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT decided_at FROM approvals WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )?)
            }
        })
        .await
        .unwrap();
    assert!(
        decided_at.is_some(),
        "reconcile must stamp decided_at for card sync"
    );

    // 2. Rebinding `Keep Group` to a different ref changes its resolved hash -> reconcile
    // supersedes `keep-bot`'s pending glance card too.
    fx.sql(
        "UPDATE project_bindings SET ref = 'chat_ref_keep_v2'
         WHERE project_id = 'pj_demo' AND kind = 'chat' AND display = 'Keep Group'",
        Vec::new(),
    )
    .await;
    let sup2 = fx
        .store
        .write(|tx| {
            outbound::reconcile_outbound_confirmations(
                tx,
                &ut_protocol::api::types::ProjectId("pj_demo".into()),
            )
        })
        .await
        .unwrap();
    assert_eq!(sup2, 1);
    assert!(glance_cards(&fx, "pending").await.is_empty());
    assert_eq!(glance_cards(&fx, "superseded").await.len(), 2);
}

/// Follow-up (item 3): GitLab `host` accepts only `host[:port]` (no `/?#@` or whitespace),
/// preventing `host`/`project` collision in `{host}/{project}` even if written directly to
/// `projects.config_json`.
#[tokio::test]
async fn gitlab_host_rejects_path_query_fragment_userinfo_whitespace_and_checks_port() {
    let fx = TestFixture::new();
    seed_project(&fx).await;
    let tok = issue_in_demo_project(&fx, "r_gl_host", OriginKind::Job).await;
    let gl = |t: &str| json!({ "channel": "gitlab_comment", "outbound_id": "gl-bot", "target": t, "body": "c" });

    // Valid `host:port` works, enters the destination and confirmation hash, and changing port
    // invalidates confirmation.
    let with_port = GITLAB_YAML.replace(
        "  - kind: gitlab\n    id: gl\n    project: team/app",
        "  - kind: gitlab\n    id: gl\n    host: https://Git.Example.Local:8443/\n    project: team/app",
    );
    set_project_file(&fx, &with_port).await;
    let r = fx
        .call(
            &tok,
            "untread.send",
            gl("git.example.local:8443/team/app#1"),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(true));
    owner_confirms(&fx, "gl-bot").await;
    let r = fx
        .call(
            &tok,
            "untread.send",
            gl("git.example.local:8443/team/app#2"),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.result["confirm_required"], json!(false));

    let other_port = with_port.replace(":8443", ":9443");
    set_project_file(&fx, &other_port).await;
    let r = fx
        .call(
            &tok,
            "untread.send",
            gl("git.example.local:9443/team/app#3"),
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.result["confirm_required"],
        json!(true),
        "changing port must invalidate prior confirmation"
    );

    // Every disallowed `host` form is rejected even when written directly into `config_json`.
    for bad_host in [
        "gitlab.com/team",
        "https://gitlab.com/team/",
        "gitlab.com//",
        "gitlab.com?x=1",
        "gitlab.com#frag",
        "user@localhost",
        "gitlab.com extra",
        "gitlab.com:0",
        "gitlab.com:99999",
        "gitlab.com:abc",
        "https://",
        "/",
    ] {
        let bad_file = ut_protocol::api::project::ProjectFile {
            version: 1,
            name: "Demo".into(),
            slug: None,
            group: None,
            aliases: vec![],
            dirs: vec![],
            sources: vec![ut_protocol::api::project::SourceSpec::Gitlab {
                id: ut_protocol::api::types::SourceId("gl".into()),
                host: Some(bad_host.into()),
                project: "app".into(),
                issues: None,
                merge_requests: None,
            }],
            patrol: None,
            actions: vec![],
            automations: vec![],
            views: vec![],
            roles: None,
            outbound: vec![ut_protocol::api::project::OutboundSpec::Bot {
                id: ut_protocol::api::types::OutboundId("gl-bot".into()),
                channel: ut_protocol::api::project::BotChannelSpec::GitlabComment {
                    source: ut_protocol::api::types::SourceId("gl".into()),
                },
                confirm: false,
            }],
        };
        fx.sql(
            "UPDATE projects SET config_json = ?1 WHERE id = 'pj_demo'",
            vec![serde_json::to_string(&bad_file).unwrap().into()],
        )
        .await;
        let r = fx
            .call(&tok, "untread.send", gl("gitlab.com/team/app#9"))
            .await;
        assert!(
            !r.ok,
            "bad gitlab host `{bad_host}` must be rejected: {r:?}"
        );
    }

    // L4: invalid gitlab `project` forms are also rejected symmetrically in `source_repo`.
    for bad_proj in [
        "app",
        "team/",
        "/team",
        "team//app",
        "team/app?x=1",
        "team/app#frag",
        "team/../app",
        "team/app\n",
    ] {
        let bad_file = ut_protocol::api::project::ProjectFile {
            version: 1,
            name: "Demo".into(),
            slug: None,
            group: None,
            aliases: vec![],
            dirs: vec![],
            sources: vec![ut_protocol::api::project::SourceSpec::Gitlab {
                id: ut_protocol::api::types::SourceId("gl".into()),
                host: None,
                project: bad_proj.into(),
                issues: None,
                merge_requests: None,
            }],
            patrol: None,
            actions: vec![],
            automations: vec![],
            views: vec![],
            roles: None,
            outbound: vec![ut_protocol::api::project::OutboundSpec::Bot {
                id: ut_protocol::api::types::OutboundId("gl-bot".into()),
                channel: ut_protocol::api::project::BotChannelSpec::GitlabComment {
                    source: ut_protocol::api::types::SourceId("gl".into()),
                },
                confirm: false,
            }],
        };
        fx.sql(
            "UPDATE projects SET config_json = ?1 WHERE id = 'pj_demo'",
            vec![serde_json::to_string(&bad_file).unwrap().into()],
        )
        .await;
        let r = fx
            .call(&tok, "untread.send", gl("gitlab.com/team/app#9"))
            .await;
        assert!(
            !r.ok,
            "bad gitlab project `{bad_proj}` must be rejected: {r:?}"
        );
    }

    // Round-3 L3: `load_entry` / `source_repo` also reject control chars and internal-id shapes
    // in `outbound[].id`, `sources[].id`, and `github.repo` even when written directly to db.
    for (oid, sid, repo) in [
        ("bad\nid", "gh", "demo-org/demo"),
        ("oc_0123456789abcdef", "gh", "demo-org/demo"),
        ("gh-bot", "src\nid", "demo-org/demo"),
        ("gh-bot", "ou_0123456789abcdef", "demo-org/demo"),
        ("gh-bot", "gh", "demo-org/demo\nextra"),
        ("gh-bot", "gh", "demo-org/oc_0123456789abcdef"),
    ] {
        let bad_file = ut_protocol::api::project::ProjectFile {
            version: 1,
            name: "Demo".into(),
            slug: None,
            group: None,
            aliases: vec![],
            dirs: vec![],
            sources: vec![ut_protocol::api::project::SourceSpec::Github {
                id: ut_protocol::api::types::SourceId(sid.into()),
                repo: repo.into(),
                issues: None,
                pulls: None,
            }],
            patrol: None,
            actions: vec![],
            automations: vec![],
            views: vec![],
            roles: None,
            outbound: vec![ut_protocol::api::project::OutboundSpec::Bot {
                id: ut_protocol::api::types::OutboundId(oid.into()),
                channel: ut_protocol::api::project::BotChannelSpec::GithubComment {
                    source: ut_protocol::api::types::SourceId(sid.into()),
                },
                confirm: false,
            }],
        };
        fx.sql(
            "UPDATE projects SET config_json = ?1 WHERE id = 'pj_demo'",
            vec![serde_json::to_string(&bad_file).unwrap().into()],
        )
        .await;
        let r = fx
            .call(
                &tok,
                "untread.send",
                json!({
                    "channel": "github_comment",
                    "outbound_id": oid,
                    "target": format!("{repo}#1"),
                    "body": "hi",
                }),
            )
            .await;
        assert!(
            !r.ok,
            "bad config ({oid:?}, {sid:?}, {repo:?}) must be rejected by load_entry: {r:?}"
        );
    }
}

/// A warm session's token (`node::warm`): lists the owner's tools on its lane while its session
/// generation is the lane's current, open one on that node and epoch; calls nothing; dies when a run
/// binds the session (revoked), the lane opens a newer generation, or the seat moves.
#[tokio::test]
async fn warm_token_lists_only_while_its_session_is_current_and_calls_nothing() {
    let fx = TestFixture::new();
    let lane = "console:main";
    fx.store
        .write(move |tx| {
            let now = tx.now();
            tx.execute(
                "INSERT OR IGNORE INTO lanes(id, kind, domain, role, created_at)
                 VALUES (?1, 'main', 'personal', 'main', ?2)",
                params![lane, now],
            )?;
            tx.execute(
                "INSERT INTO seat(role, epoch, phase, slot, agent_json, since, updated_at)
                 VALUES ('main', 3, 'active', 'primary', '{}', ?1, ?1)
                 ON CONFLICT(role) DO UPDATE SET epoch = excluded.epoch",
                params![now],
            )?;
            tx.execute(
                "INSERT INTO lane_sessions(lane, attempt, epoch, node_id, agent_json, slot, opened_at)
                 VALUES (?1, 1, 3, ?2, '{}', 'primary', ?3)",
                params![lane, NODE, now],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let lane_id = LaneId::from(lane);
    let run = RunId::from("warm:1");
    let signed = fx
        .tokens
        .sign(
            &RunTokenFacts {
                lane: &lane_id,
                run: &run,
                origin_kind: OriginKind::Owner,
                venue: Venue::Client,
                epoch: Some(3),
                attempt: 1,
                node: &node(),
            },
            crate::store::now_ms(),
            60_000,
        )
        .unwrap();
    let (hash, exp) = (signed.token_hash.clone(), signed.expires_at);
    fx.store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO bridge_tokens(token_hash, lane, run_id, origin_kind, venue, self_scope, epoch,
                                           attempt, node_id, issued_at, expires_at)
                 VALUES (?1, 'console:main', 'warm:1', 'owner', 'client', 'full', 3, 1, ?2, ?3, ?4)",
                params![hash, NODE, tx.now(), exp],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let warm = signed.token;

    let res = fx.call(&warm, "tools/list", json!({})).await;
    assert!(res.ok, "{res:?}");
    let list: ToolsListResult = serde_json::from_value(res.result).unwrap();
    let names: Vec<&str> = list.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.contains(&"self_profile") && names.contains(&"send"),
        "an owner run on console:main lists these: {names:?}"
    );
    for tool in ["whoami", "send", "self_profile"] {
        let res = fx.call(&warm, tool, json!({})).await;
        assert!(!res.ok, "{tool} must be refused for a warm token: {res:?}");
    }
    // Another node presenting it is refused.
    let other = fx
        .mcp
        .handle_node_call(
            &DeviceId::from("node-other"),
            McpCall {
                call_id: "c-other".into(),
                token: warm.clone(),
                tool: "tools/list".into(),
                args: json!({}),
            },
        )
        .await;
    assert!(!other.ok, "{other:?}");

    // The lane moved on to a newer generation: no longer listed.
    fx.sql(
        "UPDATE lane_sessions SET closed_at = 1, close_reason = 'released' WHERE lane = 'console:main'",
        vec![],
    )
    .await;
    fx.sql(
        "INSERT INTO lane_sessions(lane, attempt, epoch, node_id, agent_json, slot, opened_at)
         VALUES ('console:main', 2, 3, ?1, '{}', 'primary', 1)",
        vec![NODE.to_owned().into()],
    )
    .await;
    assert!(!fx.call(&warm, "tools/list", json!({})).await.ok);

    // Back on its generation but revoked at bind: refused too.
    fx.sql(
        "DELETE FROM lane_sessions WHERE lane = 'console:main' AND attempt = 2",
        vec![],
    )
    .await;
    fx.sql(
        "UPDATE lane_sessions SET closed_at = NULL WHERE lane = 'console:main'",
        vec![],
    )
    .await;
    assert!(fx.call(&warm, "tools/list", json!({})).await.ok);
    fx.sql(
        "UPDATE bridge_tokens SET revoked_at = 1, revoke_reason = 'bound' WHERE run_id = 'warm:1'",
        vec![],
    )
    .await;
    assert!(!fx.call(&warm, "tools/list", json!({})).await.ok);
}

/// `project_event_add`: an agent's timeline entry lands in `project_events` (source `agent`, its
/// thread linked), shows in the project's timeline at once and marks the project changed. A scoped
/// run writes only its own project from a work thread; categories and projects are checked.
#[tokio::test]
async fn project_event_add_persists_and_shows_on_the_timeline() {
    let fx = TestFixture::new();
    fx.sql(
        "INSERT INTO projects(id, slug, name, root_path, created_at, updated_at) VALUES
           ('pj_demo', 'demo', 'Demo', '/x', 0, 0),
           ('pj_other', 'other', 'Other', '/y', 0, 0)",
        Vec::new(),
    )
    .await;
    let job = issue_in_demo_project(&fx, "r_pe_job", OriginKind::Job).await;
    let before = fx
        .count("SELECT COALESCE(MAX(seq), 0) FROM change_log")
        .await;
    let res = fx
        .call(
            &job,
            "untread.project_event_add",
            json!({
                "project_id": "pj_demo",
                "category": "Milestone",
                "title": "Beta build shipped to testers",
                "summary": "Beta build shipped; feedback form is open.",
                "quote": "beta is out",
                "occurred_at": 1765000000000i64
            }),
        )
        .await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.result["project_id"], "pj_demo");
    assert_eq!(res.result["category"], "milestone");
    let id = res.result["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("pe_"), "{id}");

    let events = fx
        .store
        .read(|c| {
            crate::api::views::project_events(c, Some("pj_demo"), 10).map_err(StoreError::from)
        })
        .await
        .unwrap();
    let ev = events.iter().find(|e| e.id == id).expect("on the timeline");
    assert_eq!(
        ev.category,
        ut_protocol::api::views::ProjectEventCategory::Milestone
    );
    assert_eq!(ev.source, "agent");
    assert_eq!(ev.title, "Beta build shipped to testers");
    assert_eq!(ev.occurred_at, 1_765_000_000_000);
    assert_eq!(
        ev.thread_id.as_ref().map(|l| l.0.as_str()),
        Some("th_p_r_pe_job")
    );
    assert_eq!(ev.quote.as_deref(), Some("beta is out"));
    assert!(
        fx.count("SELECT COUNT(*) FROM change_log WHERE entity = 'project' AND ref = 'pj_demo'")
            .await
            >= 1
    );
    assert!(
        fx.count("SELECT COALESCE(MAX(seq), 0) FROM change_log")
            .await
            > before
    );

    // Checked: category, project, and (scoped) the thread's own project.
    let bad = fx
        .call(
            &job,
            "project_event_add",
            json!({ "project_id": "pj_demo", "category": "gossip", "title": "x" }),
        )
        .await;
    assert!(!bad.ok);
    assert!(
        bad.result.to_string().contains("invalid category"),
        "{bad:?}"
    );
    let unknown = fx
        .call(
            &job,
            "project_event_add",
            json!({ "project_id": "pj_nope", "category": "note", "title": "x" }),
        )
        .await;
    assert!(!unknown.ok);
    assert!(
        unknown.result.to_string().contains("unknown project"),
        "{unknown:?}"
    );
    let foreign = fx
        .call(
            &job,
            "project_event_add",
            json!({ "project_id": "pj_other", "category": "note", "title": "x" }),
        )
        .await;
    assert!(!foreign.ok);
    assert!(foreign.result.to_string().contains("denied"), "{foreign:?}");

    // A job on a personal thread can't write work timelines; the owner in the client can.
    let personal = fx
        .issue("r_pe_personal", OriginKind::Job, Venue::Client, None)
        .await;
    let denied = fx
        .call(
            &personal,
            "project_event_add",
            json!({ "project_id": "pj_demo", "category": "note", "title": "x" }),
        )
        .await;
    assert!(!denied.ok);
    assert!(
        denied.result.to_string().contains("work-domain"),
        "{denied:?}"
    );
    let owner = fx
        .issue("r_pe_owner", OriginKind::Owner, Venue::Client, None)
        .await;
    let ok = fx
        .call(
            &owner,
            "project_event_add",
            json!({ "project_id": "pj_other", "category": "decision", "title": "Pick the vendor" }),
        )
        .await;
    assert!(ok.ok, "{ok:?}");
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM project_events WHERE source = 'agent'")
            .await,
        2
    );
}

#[tokio::test]
async fn projects_list_and_thread_launch_list_read_send_enforce_scope_and_idempotency() {
    let fx = TestFixture::new();
    fx.store
        .write(|tx| {
            let now = tx.now();
            tx.execute(
                "INSERT INTO projects(id, slug, name, group_name, node_id, root_path, default_role, config_json, created_at, updated_at)
                 VALUES
                   ('pj_star', 'star-runtime', 'Star Runtime v2', 'Core', 'dev_a', '/tmp/star', 'main', '{\"version\":1,\"name\":\"Star Runtime v2\",\"dirs\":[{\"path\":\".\",\"branch\":\"dev/v2\"}]}', ?1, ?1),
                   ('pj_harbor', 'harbor-ops', 'Harbor Ops', 'Ops', 'dev_a', '/tmp/harbor', 'review', NULL, ?1, ?1),
                   ('pj_old', 'old-proj', 'Archived Proj', 'Ops', 'dev_a', '/tmp/old', 'main', NULL, ?1, ?1)",
                [now],
            )?;
            tx.execute(
                "UPDATE projects SET archived_at = ?1 WHERE id = 'pj_old'",
                [now],
            )?;
            tx.execute(
                "INSERT INTO lanes(id, kind, domain, title, project_id, role, created_at)
                 VALUES
                   ('th_wb_caller', 'general', 'work', 'Caller work thread', 'pj_harbor', 'main', ?1),
                   ('th_personal_secret', 'general', 'personal', 'Private journal', NULL, 'main', ?1),
                   ('feishu:chat:oc_mirror', 'feishu', 'work', 'Group mirror', 'pj_harbor', 'main', ?1)",
                [now],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // Owner on a workbench lane (`SelfScope::Item`) can list active projects and launch a cross-project
    // ACP thread under another active work project by display name.
    let wb_owner = fx
        .issue("r_tl_wb", OriginKind::Owner, Venue::Workbench, None)
        .await;

    let listed = fx.call(&wb_owner, "projects_list", json!({})).await;
    assert!(listed.ok, "{listed:?}");
    assert_eq!(listed.result["count"], 2);

    let launch = fx
        .call(
            &wb_owner,
            "thread_launch",
            json!({
                "project": "Star Runtime v2",
                "title": "Fix mail timeline blocker",
                "message": "Please inspect mail_lifecycle.rs and add a regression test.",
                "worktree": true,
                "agent": { "agent": "claude", "model": "claude-sonnet-4-6" },
                "client_request_id": "req-fix-1"
            }),
        )
        .await;
    assert!(launch.ok, "{launch:?}");
    let new_lane = launch.result["lane"].as_str().unwrap().to_owned();
    assert!(new_lane.starts_with("th_req_"), "{new_lane}");
    assert_eq!(launch.result["project_id"], "pj_star");
    assert_eq!(launch.result["domain"], "work");
    assert_eq!(launch.result["started"], true);
    assert_eq!(launch.result["deduplicated"], false);
    assert_eq!(launch.result["workdir"]["branch"], "dev/v2");
    assert_eq!(launch.result["workdir"]["worktree"], true);
    assert!(launch.result["input_id"].as_str().is_some());

    // Retrying with the same `client_request_id` returns the exact same lane and does not duplicate input.
    let retry = fx
        .call(
            &wb_owner,
            "thread_launch",
            json!({
                "project": "Star Runtime v2",
                "title": "Fix mail timeline blocker",
                "message": "Please inspect mail_lifecycle.rs and add a regression test.",
                "worktree": true,
                "client_request_id": "req-fix-1"
            }),
        )
        .await;
    assert!(retry.ok, "{retry:?}");
    assert_eq!(retry.result["lane"], new_lane);
    assert_eq!(retry.result["deduplicated"], true);
    assert_eq!(retry.result["input_id"], launch.result["input_id"]);
    let lane_c = new_lane.clone();
    let count1: i64 = fx
        .store
        .read(move |c| {
            c.query_row(
                "SELECT COUNT(*) FROM inputs WHERE lane = ?1",
                [&lane_c],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert_eq!(count1, 1);

    // One-shot roles cannot hold an interactive thread.
    let bad_role = fx
        .call(
            &wb_owner,
            "thread_launch",
            json!({
                "project": "pj_star",
                "title": "Bad role",
                "role": "triage"
            }),
        )
        .await;
    assert!(!bad_role.ok);
    assert!(
        bad_role.result.to_string().contains("cannot hold a thread"),
        "{bad_role:?}"
    );

    // Scoped `thread_list` hides personal threads; `thread_read` reads the launched work thread
    // and refuses personal threads.
    let list_res = fx.call(&wb_owner, "thread_list", json!({})).await;
    assert!(list_res.ok, "{list_res:?}");
    assert_eq!(list_res.result["work_only"], true);
    let lanes: Vec<&str> = list_res.result["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["lane"].as_str())
        .collect();
    assert!(lanes.contains(&new_lane.as_str()), "{lanes:?}");
    assert!(!lanes.contains(&"th_personal_secret"), "{lanes:?}");

    let read_ok = fx
        .call(&wb_owner, "thread_read", json!({ "lane": new_lane }))
        .await;
    assert!(read_ok.ok, "{read_ok:?}");
    assert_eq!(read_ok.result["count"], 1);
    assert_eq!(read_ok.result["thread"]["project_id"], "pj_star");
    let persisted_thread = {
        let lane_c = new_lane.clone();
        fx.store
            .read(move |c| crate::api::views::thread(c, &lane_c).map_err(StoreError::from))
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        persisted_thread
            .agent_override
            .as_ref()
            .map(|a| a.agent.0.as_str()),
        Some("claude")
    );

    let read_priv = fx
        .call(
            &wb_owner,
            "thread_read",
            json!({ "lane": "th_personal_secret" }),
        )
        .await;
    assert!(!read_priv.ok);
    assert!(
        read_priv.result.to_string().contains("denied"),
        "{read_priv:?}"
    );

    // `thread_send` posts a follow-up to the work thread, refuses personal/main/feishu mirrors.
    let send_ok = fx
        .call(
            &wb_owner,
            "thread_send",
            json!({
                "lane": new_lane,
                "message": "Also run clippy before opening PR.",
                "client_request_id": "send-1"
            }),
        )
        .await;
    assert!(send_ok.ok, "{send_ok:?}");
    assert_eq!(send_ok.result["deduplicated"], false);

    let send_dup = fx
        .call(
            &wb_owner,
            "thread_send",
            json!({
                "lane": new_lane,
                "message": "Also run clippy before opening PR.",
                "client_request_id": "send-1"
            }),
        )
        .await;
    assert!(send_dup.ok, "{send_dup:?}");
    assert_eq!(send_dup.result["deduplicated"], true);
    let lane_c2 = new_lane.clone();
    let count2: i64 = fx
        .store
        .read(move |c| {
            c.query_row(
                "SELECT COUNT(*) FROM inputs WHERE lane = ?1",
                [&lane_c2],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert_eq!(count2, 2);

    for (target, needle) in [
        ("th_personal_secret", "work-domain"),
        ("console:main", "console:main"),
        ("feishu:chat:oc_mirror", "read-only"),
    ] {
        let denied = fx
            .call(
                &wb_owner,
                "thread_send",
                json!({ "lane": target, "message": "hi" }),
            )
            .await;
        assert!(!denied.ok, "expected refusal for {target}: {denied:?}");
        assert!(
            denied.result.to_string().contains(needle),
            "target={target}, res={denied:?}"
        );
    }

    // Background job / system runs cannot call `thread_launch` or `thread_send`.
    let job_tok = fx
        .issue("r_tl_job", OriginKind::Job, Venue::Workbench, None)
        .await;
    let job_launch = fx
        .call(
            &job_tok,
            "thread_launch",
            json!({ "project": "pj_star", "title": "Nope" }),
        )
        .await;
    assert!(!job_launch.ok);
    assert!(
        job_launch.result.to_string().contains("denied"),
        "{job_launch:?}"
    );
}

#[tokio::test]
async fn project_create_and_update_crud_yaml_validation_and_owner_only() {
    let fx = TestFixture::new();
    let owner_client = fx
        .issue("r_proj_owner_c", OriginKind::Owner, Venue::Client, None)
        .await;
    let owner_wb = fx
        .issue("r_proj_owner_wb", OriginKind::Owner, Venue::Workbench, None)
        .await;

    // 1. Virtual project (no root_path) with name, group, summary, aliases (deduped case-insensitively).
    let created = fx
        .call(
            &owner_client,
            "project_create",
            json!({
                "name": "Harbor Dispatch",
                "group": "Core Ops",
                "summary": "Port crane & berth scheduling.",
                "aliases": ["Harbor", "harbor", "港口调度", "  "]
            }),
        )
        .await;
    assert!(created.ok, "{created:?}");
    let pid = created.result["id"].as_str().unwrap().to_owned();
    assert!(pid.starts_with("pj_"), "{pid}");
    assert_eq!(created.result["slug"], "harbor-dispatch");
    assert_eq!(created.result["name"], "Harbor Dispatch");
    assert_eq!(created.result["group"], "Core Ops");
    assert_eq!(created.result["summary"], "Port crane & berth scheduling.");
    assert_eq!(created.result["root_path"], "");
    assert_eq!(created.result["aliases"], json!(["Harbor", "港口调度"]));

    // Visible in `projects_list` (including aliases), `views::project`, and emitted to `change_log`.
    let listed = fx.call(&owner_client, "projects_list", json!({})).await;
    assert!(listed.ok, "{listed:?}");
    let item = listed.result["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == pid)
        .unwrap();
    assert_eq!(item["aliases"], json!(["Harbor", "港口调度"]));
    assert_eq!(item["group"], "Core Ops");

    let view = fx
        .store
        .read({
            let id = pid.clone();
            move |c| Ok::<_, StoreError>(crate::api::views::project(c, &id)?.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(view.name, "Harbor Dispatch");
    assert_eq!(view.group.as_deref(), Some("Core Ops"));
    assert_eq!(
        view.summary.as_deref(),
        Some("Port crane & berth scheduling.")
    );

    let change_count: i64 = fx
        .store
        .read({
            let id = pid.clone();
            move |c| {
                c.query_row(
                    "SELECT count(*) FROM change_log WHERE entity = 'project' AND ref = ?1",
                    [&id],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            }
        })
        .await
        .unwrap();
    assert_eq!(change_count, 1);

    // Duplicate display name gets a unique slug (`harbor-dispatch-2`).
    let dup = fx
        .call(
            &owner_wb,
            "project_create",
            json!({ "name": "Harbor Dispatch" }),
        )
        .await;
    assert!(dup.ok, "{dup:?}");
    assert_eq!(dup.result["slug"], "harbor-dispatch-2");
    assert_ne!(dup.result["id"], pid);

    // 2. Project backed by `root_path` with `ut-project.yaml` reuses hooks YAML loader.
    let yaml_dir = fx._dir.path().join("dock-repo");
    std::fs::create_dir_all(&yaml_dir).unwrap();
    std::fs::write(
        yaml_dir.join("ut-project.yaml"),
        r#"
version: 1
name: Dock Ledger
group: Infra
aliases:
  - Dock-Alpha
roles:
  default: review
"#,
    )
    .unwrap();
    let from_yaml = fx
        .call(
            &owner_client,
            "project_create",
            json!({
                "root_path": yaml_dir.to_string_lossy(),
                "summary": "Loaded from ut-project.yaml"
            }),
        )
        .await;
    assert!(from_yaml.ok, "{from_yaml:?}");
    let yaml_pid = from_yaml.result["id"].as_str().unwrap().to_owned();
    assert_eq!(from_yaml.result["name"], "Dock Ledger");
    assert_eq!(from_yaml.result["slug"], "dock-ledger");
    assert_eq!(from_yaml.result["group"], "Infra");
    assert_eq!(from_yaml.result["default_role"], "review");
    assert_eq!(from_yaml.result["aliases"], json!(["Dock-Alpha"]));
    assert!(from_yaml.result["config_path"].as_str().is_some());
    assert!(from_yaml.result["config_error"].is_null());

    // 3. `project_update` by slug: partial update keeps untouched fields, clears group/summary/aliases,
    //    and reloads `ut-project.yaml` when `root_path` is updated.
    let upd_partial = fx
        .call(
            &owner_wb,
            "project_update",
            json!({
                "project": "harbor-dispatch",
                "name": "Harbor Dispatch v2",
                "summary": "Updated berth scheduling."
            }),
        )
        .await;
    assert!(upd_partial.ok, "{upd_partial:?}");
    assert_eq!(upd_partial.result["id"], pid);
    assert_eq!(upd_partial.result["slug"], "harbor-dispatch");
    assert_eq!(upd_partial.result["name"], "Harbor Dispatch v2");
    assert_eq!(upd_partial.result["group"], "Core Ops");
    assert_eq!(upd_partial.result["summary"], "Updated berth scheduling.");
    assert_eq!(upd_partial.result["aliases"], json!(["Harbor", "港口调度"]));

    // Attach `root_path` with YAML & replace aliases + clear group (verify `views::project` sees None!).
    let upd_clear = fx
        .call(
            &owner_client,
            "project_update",
            json!({
                "project": pid,
                "group": "",
                "summary": "   ",
                "root_path": yaml_dir.to_string_lossy(),
                "aliases": ["Berth-1", "泊位调度"]
            }),
        )
        .await;
    assert!(upd_clear.ok, "{upd_clear:?}");
    assert_eq!(upd_clear.result["group"], Value::Null);
    assert_eq!(upd_clear.result["summary"], Value::Null);
    assert_eq!(
        upd_clear.result["root_path"],
        yaml_dir.to_string_lossy().as_ref()
    );
    assert_eq!(upd_clear.result["default_role"], "review");
    assert_eq!(upd_clear.result["aliases"], json!(["Berth-1", "泊位调度"]));

    let cleared_view = fx
        .store
        .read({
            let id = pid.clone();
            move |c| Ok::<_, StoreError>(crate::api::views::project(c, &id)?.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(cleared_view.group, None);
    assert_eq!(cleared_view.summary, None);

    // Clear aliases and root_path explicitly, and toggle `pinned`.
    let upd_clear_more = fx
        .call(
            &owner_client,
            "project_update",
            json!({
                "project": "Harbor Dispatch v2",
                "root_path": "",
                "aliases": [],
                "pinned": true
            }),
        )
        .await;
    assert!(upd_clear_more.ok, "{upd_clear_more:?}");
    assert_eq!(upd_clear_more.result["root_path"], "");
    assert_eq!(upd_clear_more.result["aliases"], json!([]));
    assert_eq!(upd_clear_more.result["pinned"], true);
    assert!(upd_clear_more.result["config_path"].is_null());

    // `projects_list` puts pinned projects first and exposes `pinned`.
    let listed_after_pin = fx.call(&owner_client, "projects_list", json!({})).await;
    assert!(listed_after_pin.ok, "{listed_after_pin:?}");
    let first = &listed_after_pin.result["projects"].as_array().unwrap()[0];
    assert_eq!(first["id"], pid);
    assert_eq!(first["pinned"], true);

    // 4. Validation rejections.
    for (tool, args, needle) in [
        ("project_create", json!({}), "name or root_path"),
        (
            "project_create",
            json!({ "name": "oc_0123456789abcdef" }),
            "internal id",
        ),
        (
            "project_create",
            json!({ "name": "Good", "aliases": ["ou_0123456789abcdef"] }),
            "internal id",
        ),
        (
            "project_create",
            json!({ "name": "Bad\nName" }),
            "control characters",
        ),
        (
            "project_update",
            json!({ "project": yaml_pid }),
            "at least one field",
        ),
        (
            "project_update",
            json!({ "project": yaml_pid, "name": "   " }),
            "cannot be empty",
        ),
        (
            "project_update",
            json!({ "project": yaml_pid, "aliases": ["om_0123456789abcdef"] }),
            "internal id",
        ),
        (
            "project_update",
            json!({ "project": "pj_nonexistent", "name": "X" }),
            "unknown project",
        ),
        (
            "project_create",
            json!({ "name": "UnknownField", "bogus": 1 }),
            "invalid arguments",
        ),
    ] {
        let bad = fx.call(&owner_client, tool, args).await;
        assert!(!bad.ok, "expected refusal for {tool}: {bad:?}");
        assert!(
            bad.result.to_string().contains(needle),
            "tool={tool}, expected `{needle}`, got {bad:?}"
        );
    }

    // 5. Non-owner sessions (`Job`, `System`, `Other`) are denied and do not see the tools in `tools/list`.
    for (run_id, origin, venue) in [
        ("r_proj_job", OriginKind::Job, Venue::Workbench),
        ("r_proj_sys", OriginKind::System, Venue::Client),
        ("r_proj_other", OriginKind::Other, Venue::Group),
    ] {
        let tok = fx.issue(run_id, origin, venue, None).await;
        let tl = fx.call(&tok, "tools/list", json!({})).await;
        assert!(tl.ok, "{tl:?}");
        let list: ToolsListResult = serde_json::from_value(tl.result).unwrap();
        let names: Vec<&str> = list.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(!names.contains(&"project_create"), "{origin:?}: {names:?}");
        assert!(!names.contains(&"project_update"), "{origin:?}: {names:?}");

        let c_res = fx
            .call(&tok, "project_create", json!({ "name": "Denied" }))
            .await;
        assert!(!c_res.ok);
        assert!(
            c_res.result["error"]
                .as_str()
                .unwrap_or("")
                .starts_with("denied:"),
            "{origin:?} create: {c_res:?}"
        );
        let u_res = fx
            .call(
                &tok,
                "project_update",
                json!({ "project": yaml_pid, "name": "Denied" }),
            )
            .await;
        assert!(!u_res.ok);
        assert!(
            u_res.result["error"]
                .as_str()
                .unwrap_or("")
                .starts_with("denied:"),
            "{origin:?} update: {u_res:?}"
        );
    }
}

#[tokio::test]
async fn companion_life_and_followup_mcp_tools_end_to_end_and_strict_privacy() {
    let mut fx = TestFixture::new();
    let mem = Arc::new(
        crate::memory::MemoryRepo::open_or_init(
            fx._dir.path().join("agent-home"),
            fx.store.clone(),
            fx.secrets.clone(),
        )
        .unwrap(),
    );
    fx.mcp = fx.mcp.clone().with_memory(mem);
    let owner_client = fx
        .issue("r_life_owner", OriginKind::Owner, Venue::Client, None)
        .await;

    // 1. Owner+Full sees every five-ring tool and followup_set in `tools/list`.
    let tl = fx.call(&owner_client, "tools/list", json!({})).await;
    assert!(tl.ok, "{tl:?}");
    let list: ToolsListResult = serde_json::from_value(tl.result).unwrap();
    let names: Vec<&str> = list.tools.iter().map(|t| t.name.as_str()).collect();
    for expected in [
        "life_workbench_get",
        "life_note_add",
        "body_log_add",
        "outlook_submit",
        "outlook_revisit",
        "review_submit",
        "self_item_save",
        "noticing_record",
        "lens_cast",
        "reading_revisit",
        "crosscheck_create",
        "crosscheck_revisit",
        "followup_set",
    ] {
        assert!(
            names.contains(&expected),
            "owner client missing `{expected}` in {names:?}"
        );
    }

    // 2. Drive the entire five-ring lifecycle from conversation tools.
    let note = fx
        .call(
            &owner_client,
            "life_note_add",
            json!({ "text": "午后散步后脑子清楚很多", "domain": "personal" }),
        )
        .await;
    assert!(note.ok, "{note:?}");
    assert_eq!(note.result["text"], "午后散步后脑子清楚很多");

    let body = fx
        .call(
            &owner_client,
            "body_log_add",
            json!({
                "kind": "daily_summary",
                "summary": "睡得踏实",
                "sleep_minutes": 450,
                "energy_level": 4
            }),
        )
        .await;
    assert!(body.ok, "{body:?}");
    assert_eq!(body.result["sleep_minutes"], 450);

    let cast = fx
        .call(
            &owner_client,
            "lens_cast",
            json!({
                "question": "本周节奏留意什么",
                "method": "numbers",
                "numbers": [5, 7, 3]
            }),
        )
        .await;
    assert!(cast.ok, "{cast:?}");
    let reading_id = cast.result["reading"]["id"].as_str().unwrap().to_owned();

    let rr = fx
        .call(
            &owner_client,
            "reading_revisit",
            json!({
                "id": reading_id,
                "feeling": "resonant",
                "owner_words": "确实前半周急了一点，停下来就好很多"
            }),
        )
        .await;
    assert!(rr.ok, "{rr:?}");

    let xc = fx
        .call(
            &owner_client,
            "crosscheck_create",
            json!({
                "kind": "outlook",
                "question": "节奏为何容易拉满",
                "sources": {
                    "facts": "本周连续四天晚上十点后还在回消息",
                    "reading_ids": [reading_id],
                    "owner_words": "一看到未读就想马上清零"
                },
                "agreements": "事实与本人感受一致指向晚间收口偏晚",
                "divergences": "白天精力尚可，但晚上惯性续做",
                "blind_spots": "缺少本周睡眠客观对比数据",
                "suggestion": "晚十点后把非紧急事项留给早报"
            }),
        )
        .await;
    assert!(xc.ok, "{xc:?}");
    let xc_id = xc.result["id"].as_str().unwrap().to_owned();
    let xcr = fx
        .call(
            &owner_client,
            "crosscheck_revisit",
            json!({
                "id": xc_id,
                "feeling": "resonant",
                "owner_words": "十点后不再开新线程，第二天轻松不少"
            }),
        )
        .await;
    assert!(xcr.ok, "{xcr:?}");

    // OutlookSubmit mirrors week outlook into `self/outlooks/current-week.md`.
    let ol = fx
        .call(
            &owner_client,
            "outlook_submit",
            json!({
                "horizon": "week",
                "period": "2026-W51",
                "intention_words": "少抢先手，重要回复先停三秒",
                "items": [{
                    "text": "周三前收口一件积压的小事",
                    "why_refs": ["事实"],
                    "look_for": "是否又在夜里加开新任务"
                }]
            }),
        )
        .await;
    assert!(ol.ok, "{ol:?}");
    let ol_id = ol.result["id"].as_str().unwrap().to_owned();
    let mirrored = fx
        .mcp
        .memory()
        .expect("memory attached")
        .read_page(crate::memory::anchors::OUTLOOK_WEEK_PATH)
        .await
        .unwrap()
        .expect("week outlook mirrored into agent-home");
    assert!(mirrored.content.contains("周三前收口一件积压的小事"));

    let olr = fx
        .call(
            &owner_client,
            "outlook_revisit",
            json!({
                "id": ol_id,
                "item_index": 0,
                "feeling": "resonant",
                "owner_words": "周二下午收口了"
            }),
        )
        .await;
    assert!(olr.ok, "{olr:?}");

    let rev = fx
        .call(
            &owner_client,
            "review_submit",
            json!({
                "kind": "weekly",
                "period": "2026-W51",
                "draft_facts": "本周处理 3 条外发",
                "owner_reflection": "周四那次先停了一下再回，舒服很多"
            }),
        )
        .await;
    assert!(rev.ok, "{rev:?}");
    assert_eq!(rev.result["status"], "done");

    let item = fx
        .call(
            &owner_client,
            "self_item_save",
            json!({
                "kind": "habit",
                "polarity": "drain",
                "title": "看到未读立刻想清零",
                "detail": "晚间更容易发生",
                "status": "confirmed",
                "owner_words": "确实是这样"
            }),
        )
        .await;
    assert!(item.ok, "{item:?}");
    let item_id = item.result["id"].as_str().unwrap().to_owned();

    // 3 consecutive owner-first noticings auto-promote to `see_off` (送一程, §寸3).
    for idx in 1..=3 {
        let nr = fx
            .call(
                &owner_client,
                "noticing_record",
                json!({
                    "self_item_id": item_id,
                    "first_by_owner": true,
                    "owner_words": format!("第 {idx} 次我自己先停住了")
                }),
            )
            .await;
        assert!(nr.ok, "{nr:?}");
        if idx == 3 {
            assert_eq!(nr.result["item_status"], "see_off");
        }
    }

    let wb = fx
        .call(&owner_client, "life_workbench_get", json!({ "limit": 10 }))
        .await;
    assert!(wb.ok, "{wb:?}");
    assert_eq!(wb.result["life_notes"].as_array().unwrap().len(), 1);
    assert_eq!(wb.result["body_entries"].as_array().unwrap().len(), 1);
    assert_eq!(wb.result["readings"].as_array().unwrap().len(), 1);
    assert_eq!(wb.result["crosschecks"].as_array().unwrap().len(), 1);
    assert_eq!(wb.result["outlooks"].as_array().unwrap().len(), 1);
    assert_eq!(wb.result["personal_reviews"].as_array().unwrap().len(), 1);
    assert_eq!(wb.result["self_items"].as_array().unwrap().len(), 1);
    assert_eq!(wb.result["noticings_month_owner_first"], 3);

    // FollowupSet schedules a real TimerKind::Followup row.
    let fu = fx
        .call(
            &owner_client,
            "followup_set",
            json!({ "text": "周三看对方是否确认排期", "after_minutes": 45 }),
        )
        .await;
    assert!(fu.ok, "{fu:?}");
    let timer_id = fu.result["timer_id"].as_str().unwrap().to_owned();
    let timer_count: i64 = fx
        .store
        .read(move |c| {
            c.query_row(
                "SELECT count(*) FROM timers WHERE id = ?1 AND kind = 'followup' AND status = 'active'",
                [&timer_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert_eq!(timer_count, 1);

    // Every life tool call is audited into `self_access`, and targets contain zero raw private text.
    let audits: Vec<(String, String, String)> = fx
        .store
        .read(|c| {
            let mut st = c.prepare("SELECT tool, target, grant FROM self_access")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, StoreError>(rows)
        })
        .await
        .unwrap();
    assert!(audits.len() >= 12, "audits: {audits:?}");
    for (_, target, _) in &audits {
        assert!(
            !target.contains("午后散步"),
            "raw note leaked into audit target: {target}"
        );
        assert!(
            !target.contains("睡得踏实"),
            "raw body leaked into audit target: {target}"
        );
    }

    // 3. Privacy guardrail (DESIGN §读5.1): Owner+Item (Group/Workbench), Job, System, Other
    //    NEVER see life tools in `tools/list` and are hard-denied on `tools/call`.
    for (run_id, origin, venue) in [
        ("r_life_group", OriginKind::Owner, Venue::Group),
        ("r_life_wb", OriginKind::Owner, Venue::Workbench),
        ("r_life_job", OriginKind::Job, Venue::Client),
        ("r_life_sys", OriginKind::System, Venue::Client),
        ("r_life_other", OriginKind::Other, Venue::Group),
    ] {
        let tok = fx.issue(run_id, origin, venue, None).await;
        let tl = fx.call(&tok, "tools/list", json!({})).await;
        assert!(tl.ok, "{tl:?}");
        let list: ToolsListResult = serde_json::from_value(tl.result).unwrap();
        let names: Vec<&str> = list.tools.iter().map(|t| t.name.as_str()).collect();
        for forbidden in [
            "life_workbench_get",
            "life_note_add",
            "body_log_add",
            "outlook_submit",
            "review_submit",
            "self_item_save",
            "noticing_record",
            "lens_cast",
            "crosscheck_create",
        ] {
            assert!(
                !names.contains(&forbidden),
                "{origin:?}/{venue:?} must not see `{forbidden}`"
            );
            let denied = fx.call(&tok, forbidden, json!({})).await;
            assert!(!denied.ok, "{origin:?}/{venue:?} must deny `{forbidden}`");
            assert!(
                denied.result["error"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("denied:"),
                "{origin:?}/{venue:?} `{forbidden}`: {denied:?}"
            );
        }
        // Scoped owner cannot schedule cross-lane followups; Job/System/Other cannot schedule at all.
        let fu_denied = fx
            .call(
                &tok,
                "followup_set",
                json!({ "text": "test", "after_minutes": 10, "lane": "console:main" }),
            )
            .await;
        assert!(
            !fu_denied.ok,
            "{origin:?}/{venue:?} must deny cross-lane or non-owner followup_set: {fu_denied:?}"
        );
    }
}

#[tokio::test]
async fn delegate_launch_replays_creation_and_projects_real_runs() {
    use crate::api::views;
    use crate::lane::{Action, RunEnd, end_run, tick};
    use ut_protocol::api::views::{RunStatus, TaskStatus, ThreadRelation, ThreadStatus};

    let fx = TestFixture::new();
    let owner = fx
        .issue("r_parent", OriginKind::Owner, Venue::Client, None)
        .await;
    const PARENT: &str = "th_c_r_parent";
    const REFRESH: &str = "SELECT count(*) FROM change_log WHERE entity = 'thread' AND ref = 'th_c_r_parent' AND op = 'upsert'";
    let before = fx.count(REFRESH).await;
    let args = json!({"delegate":true,"title":"Verify", "message":"Check changes", "client_request_id":"one"});
    let launch = fx.call(&owner, "thread_launch", args.clone()).await;
    assert!(launch.ok, "{launch:?}");
    let result = launch.result;
    assert_eq!(result["status"], "queued");
    assert_eq!(result["parent_lane"], PARENT);
    assert_eq!(result["parent_run"], "r_parent");
    assert_eq!(result["task_id"], "t1");
    assert_eq!(result["lane"], "task:t1");
    assert!(fx.count(REFRESH).await > before);
    fx.store
        .write(|tx| end_run(tx, &RunId::from("r_parent"), &RunEnd::new(RunStatus::Done)))
        .await
        .unwrap();
    assert!(!fx.call(&owner, "thread_launch", args.clone()).await.ok);
    fx.seed_run(
        PARENT,
        "general",
        "personal",
        "r_retry",
        OriginKind::Owner,
        None,
    )
    .await;
    let retry = fx
        .issue_on(PARENT, "r_retry", OriginKind::Owner, None)
        .await;
    let replay = fx.call(&retry, "thread_launch", args.clone()).await;
    assert!(replay.ok, "{replay:?}");
    for key in ["lane", "task_id", "input_id", "parent_lane", "parent_run"] {
        assert_eq!(result[key], replay.result[key]);
    }
    assert_eq!(replay.result["deduplicated"], true);
    assert_eq!(fx.count("SELECT count(*) FROM inputs").await, 1);
    assert_eq!(fx.count("SELECT count(*) FROM tasks").await, 1);
    fx.store
        .read(|c| {
            let parent = views::thread(c, PARENT)?.unwrap();
            assert_eq!(parent.children_summary.unwrap().queued, 1);
            assert_eq!(parent.last_item_at, None);
            let task = views::task(c, "t1", &RoleTable::defaults())?.unwrap();
            assert!(task.origin_lane.is_none() && task.parent_task.is_none());
            assert_eq!(task.parent_lane, Some(parent.id.clone()));
            assert_eq!(task.parent_run, Some(RunId::from("r_parent")));
            assert_eq!(task.relation, Some(ThreadRelation::Delegate));
            assert_eq!(task.status, TaskStatus::Queued);
            let child = views::thread(c, "task:t1")?.unwrap();
            assert_eq!(child.task_id, Some(task.id));
            assert_eq!(child.parent_run, task.parent_run);
            assert_eq!(child.status, ThreadStatus::Queued);
            let (first, cursor) = views::threads(c, None, None, None, 1)?;
            let (second, end) = views::threads(c, None, None, Some(&cursor.unwrap()), 1)?;
            assert!(end.is_none());
            assert_ne!(first[0].id, second[0].id);
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    for (i, status) in [RunStatus::Failed, RunStatus::Stopped, RunStatus::Done]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            let mut another = args.clone();
            another["client_request_id"] = json!(format!("next-{i}"));
            assert!(fx.call(&retry, "thread_launch", another).await.ok);
        }
        let before = fx.count(REFRESH).await;
        let mut ticked = fx
            .store
            .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
            .await
            .unwrap();
        let Action::Start(start) = ticked.actions.pop().unwrap() else {
            panic!("expected start")
        };
        assert_eq!(start.origin.kind, OriginKind::System);
        assert_eq!(start.origin.label, "system@task");
        assert_eq!(
            ut_protocol::api::policy::self_scope(start.origin.kind, start.venue),
            SelfScope::Item
        );
        assert!(fx.count(REFRESH).await > before);
        let parent = fx.call(&retry, "thread_read", json!({"lane":PARENT})).await;
        assert_eq!(parent.result["thread"]["children_summary"]["running"], 1);
        if i == 0 {
            fx.sql("INSERT INTO approvals(id,kind,status,origin_lane,run_id,title,detail,options_json,created_at)
                    VALUES ('ap_test','ask','pending','task:t1',?1,'test','test','[]',1)", vec![start.run.0.clone().into()]).await;
            let waiting = fx.call(&retry, "thread_read", json!({"lane":PARENT})).await;
            assert_eq!(waiting.result["thread"]["children_summary"]["waiting"], 1);
        }
        if i == 0 {
            assert_eq!(
                fx.call(&retry, "thread_launch", args.clone()).await.result["status"],
                "waiting"
            );
        }
        let before = fx.count(REFRESH).await;
        fx.store
            .write(move |tx| end_run(tx, &start.run, &RunEnd::new(status)))
            .await
            .unwrap();
        assert!(fx.count(REFRESH).await > before);
    }
    assert_eq!(
        fx.call(&retry, "thread_launch", args).await.result["status"],
        "failed"
    );
    fx.store
        .read(|c| {
            let (rows, _) = views::threads(c, None, None, None, 20)?;
            let parent = rows.iter().find(|t| t.id.0 == PARENT).unwrap();
            let summary = parent.children_summary.unwrap();
            assert_eq!(
                (
                    summary.total,
                    summary.failed,
                    summary.stopped,
                    summary.done,
                    summary.active()
                ),
                (3, 1, 1, 1, 0)
            );
            assert!(parent.last_item_at.is_none());
            let first = rows.iter().find(|t| t.id.0 == "task:t1").unwrap();
            assert_eq!(first.status, ThreadStatus::Idle);
            assert_eq!(first.last_run_status, Some(RunStatus::Failed));
            let roles = RoleTable::defaults();
            let failed = views::task(c, "t1", &roles)?.unwrap();
            assert_eq!(failed.status, TaskStatus::Failed);
            assert!(failed.ended_at.is_some());
            assert_eq!(first.delegate_status, Some(failed.status));
            for (status, id) in [
                (TaskStatus::Failed, "t1"),
                (TaskStatus::NeedsYou, "t2"),
                (TaskStatus::Done, "t3"),
            ] {
                let (tasks, _) = views::tasks(c, &roles, Some(status), false, None, 20)?;
                assert_eq!(tasks.len(), 1);
                assert_eq!(tasks[0].id.0, id);
                assert_eq!(tasks[0].status, status);
            }
            let (open, _) = views::tasks(c, &roles, None, true, None, 20)?;
            assert_eq!(open.len(), 1);
            assert_eq!(open[0].id.0, "t2");
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn delegate_denies_forged_scope_and_rolls_back_failed_input() {
    let fx = TestFixture::new();
    let args = json!({"delegate":true,"title":"Review", "message":"Review changes"});
    for (id, origin) in [
        ("r_job_d", OriginKind::Job),
        ("r_sys_d", OriginKind::System),
        ("r_other_d", OriginKind::Other),
    ] {
        let token = fx.issue(id, origin, Venue::Client, None).await;
        assert!(!fx.call(&token, "thread_launch", args.clone()).await.ok);
    }
    let owner = fx
        .issue("r_test_d", OriginKind::Owner, Venue::Client, None)
        .await;
    fx.sql("INSERT INTO projects(id,slug,name,root_path,default_role,created_at,updated_at) VALUES ('pj_test','test','Test','/tmp/test','main',1,1)", vec![]).await;
    for extra in [
        json!({"parent_lane":"forged"}),
        json!({"parent_run":"forged"}),
        json!({"message":" "}),
        json!({"project":"pj_test"}),
    ] {
        let mut attempt = args.clone();
        attempt
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(!fx.call(&owner, "thread_launch", attempt).await.ok);
    }
    fx.sql("CREATE TRIGGER reject_input BEFORE INSERT ON inputs BEGIN SELECT RAISE(ABORT, 'test rollback'); END", vec![]).await;
    assert!(!fx.call(&owner, "thread_launch", args).await.ok);
    assert_eq!(
        fx.count("SELECT count(*) FROM lanes WHERE relationship='delegate'")
            .await,
        0
    );
    assert_eq!(fx.count("SELECT count(*) FROM tasks").await, 0);
    assert_eq!(fx.count("SELECT count(*) FROM inputs").await, 0);
    assert_eq!(
        fx.count("SELECT side_effects FROM runs WHERE id='r_test_d'")
            .await,
        0
    );
}

#[tokio::test]
async fn delegate_passive_return_and_steward_digest_loop() {
    use crate::api::views;
    use crate::lane::{
        Action, InputKind, InputPayload, LaneEvent, RunEnd, end_run,
        notify_delegate_parent_approval_in_tx, post_in_tx, tick,
    };
    use crate::node::launch::load_live_delegates_block;
    use ut_protocol::api::policy::MAIN_LANE_ID;
    use ut_protocol::api::views::RunStatus;

    let fx = TestFixture::new();
    fx.sql(
        "INSERT OR REPLACE INTO seat(role, epoch, phase, holder_node, slot, agent_json, since, updated_at)
         VALUES ('main', 1, 'active', ?1, 'primary', '{\"agent\":\"agy\"}', 1, 1)",
        vec![node().0.into()],
    )
    .await;
    fx.seed_run(
        MAIN_LANE_ID,
        "main",
        "personal",
        "r_main_1",
        OriginKind::Owner,
        None,
    )
    .await;
    let owner = fx
        .issue_on(MAIN_LANE_ID, "r_main_1", OriginKind::Owner, None)
        .await;

    let launch = fx
        .call(
            &owner,
            "thread_launch",
            json!({
                "delegate": true,
                "title": "重构解析器",
                "message": "检查并重构协议解析逻辑",
                "client_request_id": "wave-b-1"
            }),
        )
        .await;
    assert!(launch.ok, "{launch:?}");
    let child_lane = launch.result["lane"].as_str().unwrap().to_owned();

    // Finish the parent owner run so console:main is idle.
    fx.store
        .write(|tx| end_run(tx, &RunId::from("r_main_1"), &RunEnd::new(RunStatus::Done)))
        .await
        .unwrap();

    // Start the delegated child run.
    let mut ticked = fx
        .store
        .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
        .await
        .unwrap();
    let Action::Start(child_start) = ticked.actions.pop().expect("expected child run start") else {
        panic!("expected Action::Start for child");
    };
    assert_eq!(child_start.lane.id.0, child_lane);

    // Record progress on the child lane so both thread_read and steward digest pick it up.
    let child_tok = fx
        .tokens
        .issue(IssueTokenRequest {
            lane: LaneId(child_lane.clone()),
            run_id: child_start.run.clone(),
            origin_kind: OriginKind::System,
            venue: None,
            epoch: None,
            attempt: child_start.attempt,
            node_id: node(),
            ttl_ms: None,
        })
        .await
        .unwrap()
        .token;
    let prog = fx
        .call(
            &child_tok,
            "progress_update",
            json!({
                "goal": "重构解析器",
                "done": "已完成词法切分模块",
                "next": "等待确认边界行为"
            }),
        )
        .await;
    assert!(prog.ok, "{prog:?}");

    // Child enters waiting approval: posts passive waiting return to console:main.
    let child_for_ap = child_lane.clone();
    let child_run_for_ap = child_start.run.0.clone();
    fx.store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO approvals(id,kind,status,origin_lane,run_id,title,detail,options_json,created_at)
                 VALUES ('ap_wait_1','ask','pending',?1,?2,'确认接口变更','是否兼容旧参数','[]',100)",
                rusqlite::params![&child_for_ap, &child_run_for_ap],
            )?;
            notify_delegate_parent_approval_in_tx(tx, &child_for_ap, "ap_wait_1", "确认接口变更")?;
            Ok::<_, crate::lane::LaneError>(())
        })
        .await
        .unwrap();

    // Steward digest includes the waiting delegate and its progress hint.
    let digest = fx
        .store
        .read(|c| {
            Ok::<_, StoreError>(load_live_delegates_block(
                c,
                MAIN_LANE_ID,
                crate::store::now_ms(),
            ))
        })
        .await
        .unwrap()
        .expect("expected live delegates digest");
    assert!(digest.contains("重构解析器"), "digest: {digest}");
    assert!(digest.contains("等你确认"), "digest: {digest}");
    assert!(digest.contains("已完成词法切分模块"), "digest: {digest}");

    // End the child run as Done: posts passive TaskDone return + OwnerTaskTerminal push_queue row,
    // without advancing parent last_item_at or waking a System run on console:main.
    fx.store
        .write(move |tx| end_run(tx, &child_start.run, &RunEnd::new(RunStatus::Done)))
        .await
        .unwrap();

    // Ticking after passive returns MUST NOT start a System run on console:main.
    let after_return = fx
        .store
        .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
        .await
        .unwrap();
    assert!(
        after_return.actions.is_empty(),
        "passive return must not wake a System run on console:main: {:?}",
        after_return.actions
    );

    let child_for_check = child_lane.clone();
    fx.store
        .read(move |c| {
            let parent = views::thread(c, MAIN_LANE_ID)?.unwrap();
            assert_eq!(parent.last_item_at, None);
            let (items, _) = views::thread_items(c, MAIN_LANE_ID, None, 20)?;
            let waiting_item = items
                .iter()
                .find(|i| i.linked_status.as_deref() == Some("waiting"))
                .expect("expected passive waiting return item");
            assert_eq!(
                waiting_item.linked_lane.as_ref().map(|l| l.0.as_str()),
                Some(child_for_check.as_str())
            );
            let done_item = items
                .iter()
                .find(|i| i.linked_status.as_deref() == Some("done"))
                .expect("expected passive done return item");
            assert_eq!(
                done_item.linked_lane.as_ref().map(|l| l.0.as_str()),
                Some(child_for_check.as_str())
            );
            assert!(
                done_item
                    .text
                    .as_deref()
                    .unwrap_or("")
                    .contains("已完成词法切分模块"),
                "done item text: {:?}",
                done_item.text
            );
            let pushes: i64 = c.query_row(
                "SELECT count(*) FROM push_queue WHERE category = 'owner_task_terminal'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(pushes, 1);
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // When the owner next messages console:main, the passive returns ride along inside the Owner run!
    fx.store
        .write(|tx| {
            let ev = LaneEvent {
                lane: ut_protocol::api::types::LaneId(MAIN_LANE_ID.into()),
                kind: InputKind::User,
                source: "client".into(),
                source_msg_id: "owner-followup-1".into(),
                origin: ut_protocol::api::types::Origin {
                    kind: OriginKind::Owner,
                    label: "owner".into(),
                },
                device: None,
                payload: InputPayload {
                    text: "汇总一下刚才的子任务结果".into(),
                    ..Default::default()
                },
                not_before: None,
            };
            post_in_tx(tx, &ev)?;
            Ok::<_, crate::lane::LaneError>(())
        })
        .await
        .unwrap();
    let mut owner_tick = fx
        .store
        .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
        .await
        .unwrap();
    let Action::Start(main_start) = owner_tick
        .actions
        .pop()
        .expect("expected owner run on console:main")
    else {
        panic!("expected Action::Start");
    };
    assert_eq!(main_start.origin.kind, OriginKind::Owner);
    assert!(
        main_start.inputs.len() >= 3,
        "passive waiting + done returns should ride along with owner turn: {:?}",
        main_start.inputs
    );

    // thread_read exposes child's progress directly.
    let main_tok = fx
        .tokens
        .issue(IssueTokenRequest {
            lane: LaneId::from(MAIN_LANE_ID),
            run_id: main_start.run.clone(),
            origin_kind: OriginKind::Owner,
            venue: None,
            epoch: main_start.epoch,
            attempt: main_start.attempt,
            node_id: main_start.node.unwrap_or_else(node),
            ttl_ms: None,
        })
        .await
        .unwrap()
        .token;
    let read = fx
        .call(&main_tok, "thread_read", json!({ "lane": child_lane }))
        .await;
    assert!(read.ok, "{read:?}");
    assert_eq!(
        read.result["thread"]["progress"]["done"],
        "已完成词法切分模块"
    );
}
