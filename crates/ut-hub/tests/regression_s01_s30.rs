//! Executable S01–S30 regression seam for the v0.30 hub.
//!
//! The scenario documents contain owner-facing workflow checks as well as deterministic hub
//! invariants. This target deliberately tests the latter with fake data only; the README matrix
//! names the existing package tests and the owner/manual gates separately.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;
use tempfile::TempDir;
use ut_hub::api::views::waiting;
use ut_hub::boot::jobs::{read_jobs, sync_jobs_in_tx};
use ut_hub::feishu::openapi::BoxFut;
use ut_hub::kb::{CaptureQueue, KbScope, LegacyKbBridge, evaluate_kb_scope};
use ut_hub::lane::{Lanes, close_session};
use ut_hub::node::seat::{self, NodeFact, SeatConfig, SeatOut, SlotAgents};
use ut_hub::outbox::sender::{Sender, SenderConfig};
use ut_hub::outbox::transport::{AuthState, OutboundMessage, SendError, Transport};
use ut_hub::outbox::{Click, Outbox, SendRequest, Surface, content_hash};
use ut_hub::store::{Store, StoreError, StoreOptions};
use ut_protocol::api::Decision;
use ut_protocol::api::types::{
    AgentCapabilities, AgentId, AgentProbe, AgentSlot, AgentSpec, DeviceId, Origin, OriginKind,
};
use ut_protocol::api::views::{
    ChannelKind, FeishuCardAction, FeishuCardField, FeishuCardSpec, Identity, OutboxMeta,
    WaitingKind,
};

fn store(dir: &TempDir) -> Store {
    Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap()
}

fn probe(agent: &str, ready: bool, headless: bool) -> AgentProbe {
    AgentProbe {
        agent: AgentId(agent.into()),
        version: Some("fixture-1".into()),
        ready,
        capabilities: AgentCapabilities {
            headless,
            ..Default::default()
        },
        reason: (!ready).then(|| "fixture unavailable".into()),
        models: Vec::new(),
    }
}

fn fact(id: &str, rank: u32, online_since: i64, probes: Vec<AgentProbe>) -> NodeFact {
    NodeFact {
        id: DeviceId(id.into()),
        online: true,
        last_heartbeat: 10_000,
        online_since: Some(online_since),
        seat_rank: Some(rank),
        probes,
    }
}

fn agents() -> SlotAgents {
    SlotAgents {
        primary: AgentSpec {
            agent: AgentId("agy".into()),
            model: None,
            thinking: None,
        },
        fallback: AgentSpec {
            agent: AgentId("claude-agent-acp".into()),
            model: None,
            thinking: None,
        },
    }
}

fn seat_cfg() -> SeatConfig {
    SeatConfig {
        takeover_ms: 60_000,
        return_stable_ms: 100,
        return_stable_cap_ms: 10_000,
        drain_wait_ms: 0,
        ..SeatConfig::default()
    }
}

#[tokio::test]
async fn s22_fallback_health_handoff_recovery_and_probe_state_are_deterministic() {
    let dir = TempDir::new().unwrap();
    let db = store(&dir);
    let lanes = Lanes::new(db.clone());
    lanes.ensure_main().await.unwrap();
    let cfg = seat_cfg();
    let agents = agents();
    let mac = fact(
        "node-mac",
        0,
        1_000,
        vec![
            probe("agy", true, false),
            probe("claude-agent-acp", true, false),
        ],
    );
    let vps = fact(
        "node-vps",
        1,
        1_000,
        vec![
            probe("agy", true, true),
            probe("claude-agent-acp", true, true),
        ],
    );

    let first = db
        .write({
            let agents = agents.clone();
            let cfg = cfg.clone();
            let mac = mac.clone();
            move |tx| {
                seat::tick(tx, 1_000, &[mac], &agents, &cfg)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
            }
        })
        .await
        .unwrap();
    assert!(first.iter().any(|o| matches!(o, SeatOut::Grant { node, grant } if node.0 == "node-mac" && grant.slot == AgentSlot::Primary)));

    db.write(|tx| {
        tx.execute("INSERT INTO agent_health(node_id, agent, state, since, last_probe_at, last_probe_ok, updated_at) VALUES ('node-mac','agy','unavailable',1,1,0,1)", [])?;
        Ok::<_, StoreError>(())
    }).await.unwrap();
    let fallback = db
        .write({
            let agents = agents.clone();
            let cfg = cfg.clone();
            let mac = mac.clone();
            let vps = vps.clone();
            move |tx| {
                seat::tick(tx, 2_000, &[mac, vps], &agents, &cfg)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
            }
        })
        .await
        .unwrap();
    assert!(
        fallback.iter().any(|o| matches!(o, SeatOut::Grant { node, grant } if node.0 == "node-mac" && grant.slot == AgentSlot::Fallback)),
        "same-node fallback transition output: {fallback:?}"
    );
    let state: (String, String, String) = db
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT phase, slot, holder_node FROM seat WHERE role='main'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        state,
        ("active".into(), "fallback".into(), "node-mac".into())
    );

    // When both primary and fallback on Mac are unavailable, the seat hands off to VPS.
    db.write(|tx| {
        tx.execute("INSERT INTO agent_health(node_id, agent, state, since, last_probe_at, last_probe_ok, updated_at) VALUES ('node-mac','claude-agent-acp','unavailable',2,2,0,2)", [])?;
        Ok::<_, StoreError>(())
    }).await.unwrap();
    let vps_takeover = db
        .write({
            let agents = agents.clone();
            let cfg = cfg.clone();
            let mac = mac.clone();
            let vps = vps.clone();
            move |tx| {
                seat::tick(tx, 2_500, &[mac, vps], &agents, &cfg)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
            }
        })
        .await
        .unwrap();
    assert!(
        vps_takeover
            .iter()
            .any(|o| matches!(o, SeatOut::Grant { node, .. } if node.0 == "node-vps")),
        "cross-node VPS takeover output: {vps_takeover:?}"
    );
    let state_vps: (String, String) = db
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT phase, holder_node FROM seat WHERE role='main'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(state_vps, ("active".into(), "node-vps".into()));

    db.write(|tx| {
        tx.execute("UPDATE agent_health SET state='ok', last_probe_ok=1, updated_at=3 WHERE node_id='node-mac' AND agent='agy'", [])?;
        Ok::<_, StoreError>(())
    }).await.unwrap();
    let recovered = db
        .write({
            let agents = agents.clone();
            let cfg = cfg.clone();
            let mac = mac.clone();
            let vps = vps.clone();
            move |tx| {
                seat::tick(tx, 3_000, &[mac, vps], &agents, &cfg)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
            }
        })
        .await
        .unwrap();
    assert!(recovered.iter().any(|o| matches!(o, SeatOut::Grant { node, grant } if node.0 == "node-mac" && grant.slot == AgentSlot::Primary)));
    let state: (String, String, String) = db
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT phase, slot, holder_node FROM seat WHERE role='main'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        state,
        ("active".into(), "primary".into(), "node-mac".into())
    );
}

fn send_request(
    body: &str,
    identity: Identity,
    channel: ChannelKind,
    target: &str,
    meta: OutboxMeta,
) -> SendRequest {
    SendRequest {
        origin_lane: "console:main".into(),
        origin_run: None,
        origin: Origin {
            kind: OriginKind::Owner,
            label: "fixture".into(),
        },
        project_id: None,
        outbound_id: None,
        channel,
        target_ref: target.into(),
        identity,
        confirm: false,
        body: body.into(),
        meta,
        send_by: None,
    }
}

#[tokio::test]
async fn s12_s13_card_hash_locks_original_payload_and_uninstalled_channels_fail_closed() {
    let dir = TempDir::new().unwrap();
    let db = store(&dir);
    let lanes = Lanes::new(db.clone());
    lanes.ensure_main().await.unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat','chat-fixture','Fixture room',1)", [])?;
        Ok::<_, StoreError>(())
    }).await.unwrap();
    let card = FeishuCardSpec {
        header: "Review request".into(),
        subtitle: None,
        tag: Some("fixture".into()),
        tone: Some("blue".into()),
        metrics: vec![],
        fields: vec![FeishuCardField {
            label: "Status".into(),
            value: "ready".into(),
        }],
        sections: vec![],
        note: Some("Approve only this exact draft".into()),
        actions: vec![FeishuCardAction {
            label: "Approve".into(),
            primary: true,
            url: None,
        }],
    };
    let meta = OutboxMeta {
        feishu_card: Some(Box::new(card)),
        ..Default::default()
    };
    let h1 = content_hash(
        Identity::Owner,
        ChannelKind::FeishuChat,
        "chat-fixture",
        "Fixture room",
        &meta,
        "exact body",
    );
    let h2 = content_hash(
        Identity::Owner,
        ChannelKind::FeishuChat,
        "chat-fixture",
        "Fixture room",
        &meta,
        "edited body",
    );
    assert_ne!(h1, h2, "body edits must invalidate the approval preimage");
    let outbox = Outbox::new(db.clone());
    let receipt = outbox
        .enqueue(send_request(
            "exact body",
            Identity::Owner,
            ChannelKind::FeishuChat,
            "chat-fixture",
            meta,
        ))
        .await
        .unwrap();
    let approval = receipt.approval_id.unwrap();
    let accepted = outbox
        .decide(Click {
            approval_id: approval.clone(),
            surface: Surface::Desktop,
            actor_ref: "fixture-device".into(),
            is_owner: true,
            event_key: "fixture-click".into(),
            draft_version: 1,
            decision: Decision::Approve { text: None },
        })
        .await
        .unwrap();
    assert!(matches!(
        accepted,
        ut_hub::outbox::DecideOutcome::Applied { .. }
    ));
    assert_eq!(
        outbox
            .decide(Click {
                approval_id: approval,
                surface: Surface::Desktop,
                actor_ref: "fixture-device".into(),
                is_owner: true,
                event_key: "fixture-click-2".into(),
                draft_version: 1,
                decision: Decision::Approve { text: None }
            })
            .await
            .unwrap(),
        ut_hub::outbox::DecideOutcome::NotApplied(ut_hub::outbox::NotApplied::AlreadyDecided(
            ut_protocol::api::views::ApprovalStatus::Approved
        ))
    );

    let bad_meta = OutboxMeta {
        feishu_card: Some(Box::new(FeishuCardSpec {
            header: "wrong channel".into(),
            ..Default::default()
        })),
        ..Default::default()
    };
    let err = outbox
        .enqueue(send_request(
            "must not enqueue",
            Identity::Owner,
            ChannelKind::Email,
            "ut@localhost",
            bad_meta,
        ))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("feishu_card is only supported"));
}

#[tokio::test]
async fn s10_session_replacement_voids_pending_approval_and_old_click_cannot_execute() {
    let dir = TempDir::new().unwrap();
    let db = store(&dir);
    let lanes = Lanes::new(db.clone());
    lanes.ensure_main().await.unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO runs(id,lane,attempt,origin_kind,origin_label,role,agent_json,status,started_at) VALUES ('run-replaced','console:main',1,'owner','fixture','main','{}','running',1)", [])?;
        tx.execute("INSERT INTO lane_sessions(lane,attempt,node_id,agent_json,slot,opened_at) VALUES ('console:main',1,'node-fixture','{}','primary',1)", [])?;
        tx.execute("INSERT INTO names(kind,ref,display,updated_at) VALUES ('chat','chat-replace','Replace room',1)", [])?;
        Ok::<_, StoreError>(())
    }).await.unwrap();
    let outbox = Outbox::new(db.clone());
    let receipt = outbox
        .enqueue(SendRequest {
            origin_run: Some("run-replaced".into()),
            ..send_request(
                "stale approval",
                Identity::Owner,
                ChannelKind::FeishuChat,
                "chat-replace",
                OutboxMeta::default(),
            )
        })
        .await
        .unwrap();
    let send_approval = receipt.approval_id.unwrap();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO approvals(id, kind, status, origin_lane, run_id, draft_version, attempt, title, detail, options_json, created_at)
             VALUES ('ap_ask_replaced', 'ask', 'pending', 'console:main', 'run-replaced', 1, 1, 'Need input', 'continue?', '[]', 1)",
            [],
        )?;
        Ok::<_, StoreError>(())
    })
    .await
    .unwrap();
    let changed = db
        .write(|tx| {
            close_session(tx, "console:main", 1, "session_replaced")
                .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
        })
        .await
        .unwrap();
    assert!(changed);
    // In-run `ask` approval tied to the replaced session must be voided and refuse late clicks.
    let ask_status: String = db
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT status FROM approvals WHERE id='ap_ask_replaced'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(ask_status, "voided");
    let click = outbox
        .decide(Click {
            approval_id: "ap_ask_replaced".into(),
            surface: Surface::Desktop,
            actor_ref: "fixture-device".into(),
            is_owner: true,
            event_key: "late-click".into(),
            draft_version: 1,
            decision: Decision::Approve { text: None },
        })
        .await
        .unwrap();
    assert!(matches!(
        click,
        ut_hub::outbox::DecideOutcome::NotApplied(ut_hub::outbox::NotApplied::AlreadyDecided(_))
    ));
    // Durable async `send` outbox confirmation survives session replacement so the owner can still decide.
    let send_status: String = db
        .read(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT status FROM approvals WHERE id=?1",
                [&send_approval],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(send_status, "pending");
}

#[derive(Default)]
struct FixtureTransport {
    sent: Mutex<Vec<OutboundMessage>>,
}
impl Transport for FixtureTransport {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async move {
            self.sent.lock().unwrap().push(msg.clone());
            Ok("fixture-message".into())
        })
    }
    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        Box::pin(async { AuthState::Ready })
    }
}

#[tokio::test]
async fn s14_outbox_sending_lease_recovery_is_explicit_unknown_not_an_automatic_resend() {
    let dir = TempDir::new().unwrap();
    let db = store(&dir);
    let lanes = Lanes::new(db.clone());
    lanes.ensure_main().await.unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO names(kind,ref,display,updated_at) VALUES ('chat','chat-lease','Lease room',1)", [])?;
        Ok::<_, StoreError>(())
    }).await.unwrap();
    let outbox = Outbox::new(db.clone());
    let rec = outbox
        .enqueue(send_request(
            "may have left hub",
            Identity::Bot,
            ChannelKind::FeishuChat,
            "chat-lease",
            OutboxMeta::default(),
        ))
        .await
        .unwrap();
    db.write({
        let id = rec.outbox_id.clone();
        move |tx| {
            tx.execute(
                "UPDATE outbox SET status='sending', updated_at=1 WHERE id=?1",
                [&id],
            )?;
            Ok::<_, StoreError>(())
        }
    })
    .await
    .unwrap();
    let transport = Arc::new(FixtureTransport::default());
    let sender = Sender::new(
        outbox.clone(),
        transport.clone(),
        SenderConfig {
            lease: Duration::from_millis(1),
            ..SenderConfig::default()
        },
    );
    let recovered = sender.recover_after_restart().await.unwrap();
    assert_eq!(recovered, 1);
    let outbox_for_read = rec.outbox_id.clone();
    let status: String = db
        .read(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT status FROM outbox WHERE id=?1",
                [&outbox_for_read],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(status, "unknown");
    assert!(
        transport.sent.lock().unwrap().is_empty(),
        "uncertain sends must not be replayed automatically"
    );
}

fn make_legacy_db(path: &Path) {
    let c = Connection::open(path).unwrap();
    c.execute_batch("CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT); CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, title TEXT, summary TEXT, uri TEXT, mtime INTEGER, parsed_chars INTEGER, headings_json TEXT, lifecycle_status TEXT, sensitivity TEXT, vault_status TEXT, blob_key TEXT, doc_class TEXT); CREATE TABLE chunks(cid INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ord INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER); CREATE VIRTUAL TABLE chunks_fts USING fts5(heading_tok, body_tok, content=''); CREATE TABLE events(id INTEGER, domain TEXT, sensitivity TEXT, ts TEXT); CREATE TABLE claims(id INTEGER, domain TEXT, entity_id TEXT, topic TEXT, text TEXT, status TEXT, doc_date TEXT, superseded_by TEXT, source_artifact TEXT, updated_at TEXT, sensitivity TEXT);") .unwrap();
    c.execute("INSERT INTO entities VALUES ('work-1','project','work:fixture','Fixture project','safe','[]','2026-12-13')", []).unwrap();
    c.execute("INSERT INTO artifacts VALUES ('public-1','markdown','repo_doc','work:fixture','work-1','Public note','safe','file:///fixture',1,4,'[]','canonical','public_work','none','','research_ref')", []).unwrap();
    c.execute("INSERT INTO artifacts VALUES ('private-1','markdown','repo_doc','study:personal','work-1','Private self','must not leak','file:///private',1,4,'[]','canonical','private_self','none','','research_ref')", []).unwrap();
}

#[test]
fn s27_legacy_kb_scopes_fail_closed_and_capture_is_idempotent_and_isolated() {
    let dir = TempDir::new().unwrap();
    let legacy = dir.path().join("legacy.sqlite");
    make_legacy_db(&legacy);
    let bridge = LegacyKbBridge::new(&legacy);
    assert_eq!(
        bridge.overview(KbScope::WorkOnly).unwrap()["data"]["artifacts"],
        1
    );
    assert!(
        !bridge
            .overview(KbScope::NonSensitive)
            .unwrap()
            .to_string()
            .contains("Private self")
    );
    assert!(evaluate_kb_scope("external", "work", "full").is_err());
    assert!(evaluate_kb_scope("job", "owner", "full").is_err());
    assert_eq!(
        bridge
            .evidence_bundle(KbScope::WorkOnly, "work-1", 10)
            .unwrap()["data"]["docs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        !bridge
            .evidence_bundle(KbScope::Owner, "work-1", 10)
            .unwrap()
            .to_string()
            .contains("must not leak")
    );

    let capture = CaptureQueue::from_home(dir.path()).unwrap();
    assert!(
        capture
            .append_payload(
                "capture-1",
                "fixture-file",
                "project_file",
                "node-fixture",
                1,
                "parser-1",
                "rust-v030",
                r#"{"ok":true}"#
            )
            .unwrap()
    );
    assert!(
        !capture
            .append_payload(
                "capture-1",
                "fixture-file",
                "project_file",
                "node-fixture",
                2,
                "parser-1",
                "rust-v030",
                r#"{"ok":true}"#
            )
            .unwrap()
    );
    assert_eq!(capture.stats().unwrap().total, 1);
    let broken = CaptureQueue::open(dir.path().join("missing").join("capture.sqlite"));
    assert!(
        broken.is_err(),
        "capture failure is returned and can be ignored by the main chain"
    );
}

#[test]
fn s16_waiting_includes_deliveries_and_s30_jobs_keep_structured_domains() {
    let dir = TempDir::new().unwrap();
    let db = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    db.write_blocking(|tx| {
        tx.execute("INSERT INTO lanes(id,kind,domain,role,created_at) VALUES ('console:main','main','personal','main',1)", [])?;
        tx.execute("INSERT INTO deliveries(title,commit_sha,components_json,status,created_at) VALUES ('Install fixture build','fixture-commit','[\"hub\"]','pending',2)", [])?;
        // Legacy triage digest rows accidentally written to `deliveries` must never surface as pending installs.
        tx.execute("INSERT INTO deliveries(title,commit_sha,components_json,status,created_at) VALUES ('分拣摘要','triage','{\"owner\":\"triage\"}','pending',3)", [])?;
        Ok::<_, StoreError>(())
    }).unwrap();
    let waiting_rows = db
        .read_blocking(|c| waiting(c).map_err(StoreError::from))
        .unwrap();
    assert!(
        waiting_rows
            .iter()
            .any(|w| w.kind == WaitingKind::NotInstalled && w.title == "Install fixture build")
    );
    assert!(
        !waiting_rows.iter().any(|w| w.title == "分拣摘要"),
        "legacy triage rows in deliveries must not pollute waiting list: {waiting_rows:?}"
    );

    let jobs_path = dir.path().join("jobs.yaml");
    std::fs::write(&jobs_path, "triage_digest: { every: day, at: \"07:00\", do: triage_digest }\npatrol_fixture: { every: week, weekday: 1, at: \"08:00\", do: patrol }\n").unwrap();
    let (jobs, problems) = read_jobs(&jobs_path);
    assert!(problems.is_empty());
    assert_eq!(jobs["triage_digest"].cron().unwrap(), "0 7 * * *");
    let clock = ut_hub::timers::TimerClock::default();
    db.write_blocking(move |tx| sync_jobs_in_tx(tx, &jobs, &clock))
        .unwrap();
    let routes: Vec<(String, String)> = db
        .read_blocking(|c| {
            let mut st =
                c.prepare("SELECT id,lane FROM timers WHERE status='active' ORDER BY id")?;
            Ok::<_, StoreError>(
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?,
            )
        })
        .unwrap();
    assert_eq!(
        routes,
        vec![
            ("job:patrol_fixture".into(), "console:main".into()),
            ("job:triage_digest".into(), "task:triage".into())
        ]
    );
}
