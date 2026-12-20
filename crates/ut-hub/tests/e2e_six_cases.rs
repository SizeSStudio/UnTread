//! Wave 4 6-Scenario E2E Regression Suite (`docs/tech/12-rust-migration.md` §6 & Waves 1–4).
//!
//! Strictly fictional fixtures only (no instance data, IDs, hostnames, or real birth info):
//! 1. **Case 1 (Owner DM + Reconnect Backfill + No Internal IDs, 12 §6 #1/#2)**:
//!    Owner reply captured after reconnect closes the open event cleanly, and owner-facing
//!    summaries never leak raw internal `oc_`/`ou_`/`om_` identifiers.
//! 2. **Case 2 (Outbox Hash-Lock + Edit/Restore + Auth-Renewal Exact-Once Send, 12 §6 #5 / #464)**:
//!    Owner outbound always requires approval; editing increments `draft_version` & invalidates
//!    old hash; restoring revision 1 locks its hash cleanly; `awaiting_auth` renews & sends once.
//! 3. **Case 3 (Seat Failover Mac → VPS → Mac Recovery, 12 §1 / §4.2)**:
//!    Monotonic epoch takeover to VPS when Mac agents fail, then deterministic recovery back to Mac.
//! 4. **Case 4 (`self/` & Wave 3 Life Privacy Isolation Across Venues/Origins, 12 §3.2 / §读5.1)**:
//!    `self_scope` grants `Full` ONLY on owner-origin personal venues; work/group/others/job runs
//!    never see full `self/`; Wave 3 tables never leak into `events`, `change_log`, or `ut-kb`.
//! 5. **Case 5 (Nightly `dream` + Rollback Conflict Guard + Owner `forget` + Water Level, Wave 2)**:
//!    Nightly `dream` updates `TodayBriefing`; rollback restores files unless the owner edited
//!    afterwards; `MemoryForget` archives without 20% cap; `Rest` slims briefing & suppresses soft
//!    pushes while keeping urgent approvals visible.
//! 6. **Case 6 (Wave 3 Offline `liuyao` + Frozen Triggers + Revisits + `see_off`/`restore_after` + 12 §4.4 Delivery Closure)**:
//!    Offline `liuyao` + SQLite freeze trigger + append-only revisits + code-driven review sweep +
//!    bidirectional `see_off` / `restore_after` + `version_reports` automatically closing pending
//!    `"还没装上"` deliveries in「等你 N」.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::tz::{Offset, TimeZone};
use tempfile::TempDir;
use ut_hub::api::views::{today_briefing, today_briefing_in_tz, waiting};
use ut_hub::deliveries::{
    HUB_VERSION_DEVICE_ID, record_delivery_in_tx, record_version_and_settle_in_tx,
};
use ut_hub::feishu::openapi::BoxFut;
use ut_hub::kb::{KbScope, evaluate_kb_scope};
use ut_hub::lane::Lanes;
use ut_hub::life;
use ut_hub::mcp::redact::SecretRegistry;
use ut_hub::memory::MemoryRepo;
use ut_hub::memory::dream::{DreamLimits, DreamOp, DreamSource};
use ut_hub::node::seat::{self, NodeFact, SeatConfig, SeatOut, SlotAgents};
use ut_hub::outbox::sender::{Sender, SenderConfig};
use ut_hub::outbox::transport::{AuthProblem, AuthState, OutboundMessage, SendError, Transport};
use ut_hub::outbox::{Click, EditBy, Outbox, SendRequest, Surface};
use ut_hub::push::{PushCategory, PushDecision};
use ut_hub::soul;
use ut_hub::store::{Store, StoreError, StoreOptions};
use ut_protocol::api::Decision;
use ut_protocol::api::policy::{Venue, self_scope};
use ut_protocol::api::types::{
    AgentCapabilities, AgentId, AgentProbe, AgentSlot, AgentSpec, Component, DeviceId, Origin,
    OriginKind, SelfScope, VersionReport,
};
use ut_protocol::api::views::{
    ChannelKind, Identity, OutboxMeta, PersonalReviewKindView, PersonalReviewStatusView,
    RevisitFeelingView, SelfItemKindView, SelfItemPolarityView, SelfItemStatusView, WaitingKind,
    WaterLevelMode,
};

fn tz_cn() -> TimeZone {
    TimeZone::fixed(Offset::constant(8))
}

fn open_store(dir: &TempDir) -> Store {
    Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap()
}

/// Case 1 (12 §6 #1 / #2): real `triage::close_answered` owner-reply closure & real briefing ID scrubbing.
#[tokio::test]
async fn e2e_case1_owner_reply_closure_and_no_raw_internal_ids() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let now = 1_765_000_100_000i64;

    let msg_id = store
        .write(move |tx| -> Result<i64, StoreError> {
            tx.execute(
                "INSERT INTO projects(id, slug, name, root_path, created_at, updated_at)
                 VALUES ('proj_sched', 'proj-sched', '排班协调项目', '/tmp/fake-proj-sched', ?1, ?1)",
                [now],
            )?;
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_fake_room_01', '排班协调群', ?1)",
                [now],
            )?;
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES ('user', 'ou_fake_peer_01', '林工', ?1)",
                [now],
            )?;
            tx.execute(
                "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, triage_status)
                 VALUES ('feishu', 'oc_fake_room_01', 'om_fake_msg_01', 'ou_fake_peer_01', 'known', ?1,
                         '周三联调环境端口是否就绪？', 'done')",
                [now],
            )?;
            let mid = tx.last_insert_rowid();
            // Seed a risk blocker whose summary intentionally embeds raw internal IDs to verify
            // `today_briefing` actually renders the item AND scrubs every `oc_`/`ou_`/`om_` token.
            tx.execute(
                "INSERT INTO events(source, ref, project_id, chat_ref, actor_ref, kind, level, summary, domain, state, msg_ids_json, created_at)
                 VALUES ('feishu', 'om_fake_msg_01', 'proj_sched', 'oc_fake_room_01', 'ou_fake_peer_01', 'risk', 'fyi',
                         '联调阻断来自 ou_fake_peer_01 在 oc_fake_room_01 引用 om_fake_msg_01', 'work', 'open', ?1, ?2)",
                ut_hub::store::rusqlite::params![format!("[{mid}]"), now],
            )?;
            Ok(mid)
        })
        .await
        .unwrap();

    // Open blocker IS rendered inside `TodayBriefing`, with display title present and ZERO raw IDs.
    let before = store
        .read(|c| today_briefing(c).map_err(StoreError::from))
        .await
        .unwrap()
        .unwrap();
    let before_json = serde_json::to_string(&before).unwrap();
    assert!(
        before_json.contains("排班协调项目") && before_json.contains("联调阻断"),
        "briefing must actually render the seeded blocker: {before_json}"
    );
    assert!(
        !before_json.contains("oc_fake_room_01"),
        "raw chat id leaked: {before_json}"
    );
    assert!(
        !before_json.contains("ou_fake_peer_01"),
        "raw user id leaked: {before_json}"
    );
    assert!(
        !before_json.contains("om_fake_msg_01"),
        "raw msg id leaked: {before_json}"
    );

    // Owner replies elsewhere (captured live or via reconnect backfill) -> REAL `triage::close_answered`
    // closes the open event and records `done_by = 'owner@feishu'`.
    let closed = store
        .write(move |tx| -> Result<usize, StoreError> {
            tx.execute(
                "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, parent_ref, triage_status)
                 VALUES ('feishu', 'oc_fake_room_01', 'om_fake_owner_reply_02', 'ou_fake_owner_00', 'owner', ?1,
                         '端口已就绪，周三照常联调。', 'om_fake_msg_01', 'done')",
                [now + 60_000],
            )?;
            let n = ut_hub::triage::close_answered(tx)
                .map_err(|e| StoreError::Sqlite(ut_hub::store::rusqlite::Error::InvalidParameterName(e.to_string())))?;
            assert!(msg_id > 0);
            Ok(n)
        })
        .await
        .unwrap();
    assert_eq!(
        closed, 1,
        "triage::close_answered must close the answered open event"
    );

    let (state, done_by): (String, Option<String>) = store
        .read(|c| {
            c.query_row(
                "SELECT state, done_by FROM events WHERE ref = 'om_fake_msg_01'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert_eq!(state, "done");
    assert_eq!(done_by.as_deref(), Some("owner@feishu"));
}

struct RenewOnceTransport {
    /// `(auth_ready, renew_ready_on_next_attempt, sent_bodies)`
    state: Arc<Mutex<(bool, bool, Vec<String>)>>,
}

impl Transport for RenewOnceTransport {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        let state = self.state.clone();
        let body = msg.body.clone();
        Box::pin(async move {
            let mut g = state.lock().unwrap();
            if !g.0 {
                return Err(SendError::Auth {
                    problem: AuthProblem::Expired,
                    detail: "fixture token expired".into(),
                });
            }
            g.2.push(body);
            Ok("om_sent_once_01".into())
        })
    }

    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut g = state.lock().unwrap();
            if !g.1 {
                return AuthState::NotReady(AuthProblem::Expired);
            }
            g.0 = true;
            AuthState::Ready
        })
    }
}

/// Case 2 (12 §6 #5 & Issue #464): Outbox hash-lock, edit + restore revision, and exact-once send
/// across `awaiting_auth` renewal.
#[tokio::test]
async fn e2e_case2_outbox_hash_lock_revision_restore_and_auth_renewal_exact_once() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let lanes = Lanes::new(store.clone());
    lanes.ensure_main().await.unwrap();
    store
        .write(|tx| -> Result<(), StoreError> {
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_fake_ops', '运维通知群', 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let outbox = Outbox::new(store.clone());
    let receipt = outbox
        .enqueue(SendRequest {
            project_id: None,
            origin_lane: "console:main".into(),
            origin_run: None,
            origin: Origin {
                kind: OriginKind::Owner,
                label: "owner".into(),
            },
            outbound_id: None,
            channel: ChannelKind::FeishuChat,
            target_ref: "oc_fake_ops".into(),
            identity: Identity::Owner,
            confirm: false, // 底线 1: Owner identity MUST override confirm=false -> confirm_required=1!
            body: "初版通知：明早 10 点切换灰度。".into(),
            meta: OutboxMeta::default(),
            send_by: None,
        })
        .await
        .unwrap();
    assert!(
        receipt.approval_id.is_some(),
        "owner outbound must require approval card"
    );
    let approval_id = receipt.approval_id.unwrap();
    let ob_id = receipt.outbox_id.clone();

    // Edit draft (v1 -> v2), then restore v1 via real `Outbox::restore_revision` (v2 -> v3) and approve v3.
    let v2 = outbox
        .edit(
            &ob_id,
            "临时改写：推迟到周五。".into(),
            EditBy::Owner,
            Some("dev_mac".into()),
        )
        .await
        .unwrap();
    assert_eq!(v2.draft_version, 2);

    let v3 = outbox
        .restore_revision(&ob_id, 2, 1, Some("dev_mac".into()))
        .await
        .unwrap();
    assert_eq!(v3.draft_version, 3);
    let (h1, h3): (String, String) = store
        .read({
            let oid = ob_id.clone();
            move |c| {
                let h1: String = c.query_row(
                    "SELECT content_hash FROM outbox_revisions WHERE outbox_id = ?1 AND draft_version = 1",
                    [&oid],
                    |r| r.get(0),
                )?;
                let h3: String = c.query_row(
                    "SELECT content_hash FROM outbox WHERE id = ?1",
                    [&oid],
                    |r| r.get(0),
                )?;
                Ok::<_, StoreError>((h1, h3))
            }
        })
        .await
        .unwrap();
    assert_eq!(
        h1, h3,
        "restoring v1 body must produce identical content_hash"
    );
    let active_approval = v3.approval_id.clone().unwrap_or(approval_id.clone());

    // Stale approval click on version 1 must NOT apply.
    let stale_click = outbox
        .decide(Click {
            approval_id: active_approval.clone(),
            surface: Surface::Desktop,
            actor_ref: "dev_mac".into(),
            is_owner: true,
            event_key: "click-stale-v1".into(),
            draft_version: 1,
            decision: Decision::Approve { text: None },
        })
        .await
        .unwrap();
    assert!(matches!(
        stale_click,
        ut_hub::outbox::DecideOutcome::NotApplied(_)
    ));

    // Approve current v3!
    let approved = outbox
        .decide(Click {
            approval_id: active_approval,
            surface: Surface::Desktop,
            actor_ref: "dev_mac".into(),
            is_owner: true,
            event_key: "click-ok-v3".into(),
            draft_version: 3,
            decision: Decision::Approve { text: None },
        })
        .await
        .unwrap();
    assert!(matches!(
        approved,
        ut_hub::outbox::DecideOutcome::Applied { .. }
    ));

    // Pass 1: AuthExpired + renew NotReady -> parks row in `awaiting_auth` across passes.
    let sent_state = Arc::new(Mutex::new((false, false, Vec::<String>::new())));
    let sender = Sender::new(
        outbox,
        Arc::new(RenewOnceTransport {
            state: sent_state.clone(),
        }),
        SenderConfig {
            auth_recheck: Duration::from_millis(5),
            ..SenderConfig::default()
        },
    );
    let p1 = sender.pass().await.unwrap();
    assert_eq!(
        p1.sent, 0,
        "pass 1 must park in awaiting_auth instead of sending"
    );
    let parked_status: String = store
        .read({
            let oid = ob_id.clone();
            move |c| {
                c.query_row("SELECT status FROM outbox WHERE id = ?1", [&oid], |r| {
                    r.get(0)
                })
                .map_err(StoreError::from)
            }
        })
        .await
        .unwrap();
    assert_eq!(parked_status, "awaiting_auth");

    // Pass 2 after auth_recheck: renewal succeeds -> wakes `parked_due()` and sends EXACTLY ONCE.
    sent_state.lock().unwrap().1 = true;
    tokio::time::sleep(Duration::from_millis(15)).await;
    let p2 = sender.pass().await.unwrap();
    let p3 = sender.pass().await.unwrap();
    assert_eq!(
        p2.sent, 1,
        "pass 2 must wake parked awaiting_auth row and send once"
    );
    assert_eq!(p3.sent, 0, "pass 3 must not double-send");

    let sent_bodies = sent_state.lock().unwrap().2.clone();
    assert_eq!(
        sent_bodies,
        vec!["初版通知：明早 10 点切换灰度。".to_owned()],
        "must deliver approved restored revision exactly once"
    );
}

/// Case 3 (12 §1 / §4.2): Seat failover Mac -> VPS fallback -> Mac recovery with monotonic epochs.
#[tokio::test]
async fn e2e_case3_seat_failover_vps_and_mac_recovery_monotonic_epoch() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let lanes = Lanes::new(store.clone());
    lanes.ensure_main().await.unwrap();

    let agents = SlotAgents {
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
    };
    let cfg = SeatConfig {
        takeover_ms: 60_000,
        return_stable_ms: 100,
        return_stable_cap_ms: 10_000,
        drain_wait_ms: 0,
        ..SeatConfig::default()
    };
    let mk_probe = |a: &str, headless: bool| AgentProbe {
        agent: AgentId(a.into()),
        version: Some("1.0".into()),
        ready: true,
        capabilities: AgentCapabilities {
            headless,
            ..Default::default()
        },
        reason: None,
        models: vec![],
    };
    let mac = NodeFact {
        id: DeviceId("node-mac".into()),
        online: true,
        last_heartbeat: 1_000,
        online_since: Some(1_000),
        seat_rank: Some(0),
        probes: vec![mk_probe("agy", false), mk_probe("claude-agent-acp", false)],
    };
    let vps = NodeFact {
        id: DeviceId("node-vps".into()),
        online: true,
        last_heartbeat: 1_000,
        online_since: Some(1_000),
        seat_rank: Some(1),
        probes: vec![mk_probe("agy", true), mk_probe("claude-agent-acp", true)],
    };

    // Initial grant goes to Mac primary (epoch 1).
    let g1 = store
        .write({
            let (mac, vps, agents, cfg) = (mac.clone(), vps.clone(), agents.clone(), cfg.clone());
            move |tx| {
                seat::tick(tx, 1_000, &[mac, vps], &agents, &cfg)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
            }
        })
        .await
        .unwrap();
    assert!(g1.iter().any(|o| matches!(o, SeatOut::Grant { node, grant } if node.0 == "node-mac" && grant.slot == AgentSlot::Primary)));

    // Mac drops offline past takeover_ms -> VPS takes over with higher epoch.
    let mut mac_off = mac.clone();
    mac_off.online = false;
    let mut vps_later = vps.clone();
    vps_later.last_heartbeat = 70_000;
    let g2 = store
        .write({
            let (mac_off, vps_later, agents, cfg) = (
                mac_off.clone(),
                vps_later.clone(),
                agents.clone(),
                cfg.clone(),
            );
            move |tx| {
                seat::tick(tx, 70_000, &[mac_off, vps_later], &agents, &cfg)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
            }
        })
        .await
        .unwrap();
    assert!(
        g2.iter()
            .any(|o| matches!(o, SeatOut::Grant { node, .. } if node.0 == "node-vps"))
    );

    // Mac returns online stably -> seat returns to Mac primary with strictly larger epoch.
    let mut mac_back = mac.clone();
    mac_back.online = true;
    mac_back.online_since = Some(71_000);
    mac_back.last_heartbeat = 72_000;
    let mut vps_back = vps.clone();
    vps_back.last_heartbeat = 72_000;
    let g3 = store
        .write({
            let (mac_back, vps_back, agents, cfg) = (
                mac_back.clone(),
                vps_back.clone(),
                agents.clone(),
                cfg.clone(),
            );
            move |tx| {
                seat::tick(tx, 72_000, &[mac_back, vps_back], &agents, &cfg)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))
            }
        })
        .await
        .unwrap();
    assert!(g3.iter().any(|o| matches!(o, SeatOut::Grant { node, grant } if node.0 == "node-mac" && grant.slot == AgentSlot::Primary && grant.epoch >= 3)));
}

/// Case 4 (12 §3.2 & DESIGN §读5.1): Strict `self/` & Wave 3 personal privacy isolation across
/// venues, origins, KB scope, `events`, and `change_log`.
#[tokio::test]
async fn e2e_case4_self_and_wave3_privacy_isolation_invariants() {
    // 1. Policy matrix: Full ONLY for Owner + Personal (Client / Dm).
    assert_eq!(
        self_scope(OriginKind::Owner, Venue::Client),
        SelfScope::Full
    );
    assert_eq!(self_scope(OriginKind::Owner, Venue::Dm), SelfScope::Full);
    assert_ne!(
        self_scope(OriginKind::Owner, Venue::Workbench),
        SelfScope::Full
    );
    assert_ne!(self_scope(OriginKind::Job, Venue::Client), SelfScope::Full);
    assert_ne!(
        self_scope(OriginKind::System, Venue::Client),
        SelfScope::Full
    );
    assert_eq!(self_scope(OriginKind::Other, Venue::Dm), SelfScope::None);
    assert_eq!(self_scope(OriginKind::Other, Venue::Group), SelfScope::None);

    // 2. KB scope ceiling refuses personal/private leakage into non-owner or work lanes.
    assert_eq!(
        evaluate_kb_scope("job", "work", "none"),
        Ok(KbScope::WorkOnly)
    );
    assert!(evaluate_kb_scope("other", "personal", "full").is_err());

    // 3. Writing Wave 3 owner-personal data never leaks into `events` or `change_log`.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let tz = tz_cn();
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), StoreError> {
                life::add_life_note_in_tx(
                    tx,
                    "仅本人可见的私密随手记-ISOLATION-CHECK",
                    ut_protocol::api::views::LearningDomainView::Personal,
                    Some("desktop"),
                    None,
                )
                .unwrap();
                life::cast_liuyao_and_record_in_tx(
                    tx,
                    "仅本人可见的私密起卦-ISOLATION-CHECK",
                    "time",
                    None,
                    None,
                    None,
                    &tz,
                )
                .unwrap();
                let ev_cnt: i64 = tx.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
                let cl_cnt: i64 =
                    tx.query_row("SELECT COUNT(*) FROM change_log", [], |r| r.get(0))?;
                assert_eq!(ev_cnt, 0, "Wave 3 personal writes must never enter events");
                assert_eq!(
                    cl_cnt, 0,
                    "Wave 3 personal writes must never enter change_log"
                );
                Ok(())
            }
        })
        .await
        .unwrap();
}

/// Case 5 (Wave 2): Nightly `dream` + rollback conflict guard + owner `forget` + WaterLevel Rest.
#[tokio::test]
async fn e2e_case5_dream_rollback_conflict_forget_and_water_level() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let repo = MemoryRepo::open_or_init(
        dir.path().join("agent-home"),
        store.clone(),
        Arc::new(SecretRegistry::new()),
    )
    .unwrap();
    let tz = tz_cn();

    // Seed MEMORY.md and apply a nightly dream op.
    repo.write_page(
        "MEMORY.md",
        "# 长期记忆\n- [2026-12-01] 项目基线记录\n",
        "seed",
    )
    .await
    .unwrap();

    let run = soul::run_and_persist_dream_batch(
        &store,
        &repo,
        &[DreamOp::AddLine {
            path: "MEMORY.md".into(),
            line: "- 2026-12-15 每晚汇总前先检查未决外发卡".into(),
            source: DreamSource::OwnerMain,
        }],
        &DreamLimits::default(),
        &tz,
    )
    .await
    .unwrap();
    assert!(!run.files.is_empty());

    // Owner manually edits MEMORY.md after dream -> rollback MUST refuse (Conflict), never overwrite!
    repo.write_page(
        "MEMORY.md",
        "# 长期记忆\n- [2026-12-01] 本人手改后的记忆正文\n",
        "owner-edit",
    )
    .await
    .unwrap();
    let conflict = soul::rollback_dream_run(&store, &repo, &run.run_id).await;
    assert!(
        matches!(conflict, Err(soul::DreamRollbackError::Conflict(_))),
        "rollback must refuse after manual owner edit: {conflict:?}"
    );

    // Explicit owner `MemoryForget` archives to `.archive/` without 20% cap.
    let (_path, archive) = soul::owner_forget_line(
        &repo,
        "MEMORY.md",
        "- [2026-12-01] 本人手改后的记忆正文",
        "已过时",
        &tz,
    )
    .await
    .unwrap();
    assert!(archive.contains(".archive/"));

    // WaterLevel::Rest slims briefing and keeps soft pushes in client while delivering urgent cards.
    let wl = store
        .write({
            let tz = tz.clone();
            move |tx| soul::set_water_level_in_tx(tx, true, &tz)
        })
        .await
        .unwrap();
    assert_eq!(wl.mode, WaterLevelMode::Rest);

    // Verify `TodayBriefing` renders cleanly in Rest mode and reflects the Rest banner/dream state.
    let briefing = store
        .read({
            let tz = tz.clone();
            move |c| today_briefing_in_tz(c, &tz).map_err(StoreError::from)
        })
        .await
        .unwrap()
        .expect("briefing must synthesize in Rest mode");
    let briefing_json = serde_json::to_string(&briefing).unwrap();
    assert!(
        briefing_json.contains("省心"),
        "Rest-mode TodayBriefing must carry the Rest indicator: {briefing_json}"
    );

    // Pick a deterministic daytime timezone for the current wall clock (10:00 or 14:00 local)
    // so the test is immune to running late at night in any CI/local timezone.
    let (soft, urgent) = store
        .write(
            move |tx| -> Result<(PushDecision, PushDecision), StoreError> {
                let utc_hour = jiff::Timestamp::from_millisecond(tx.now())
                    .unwrap()
                    .to_zoned_datetime(TimeZone::UTC)
                    .hour() as i32;
                let offset_h: i8 = if utc_hour >= 14 {
                    (14 - utc_hour) as i8
                } else {
                    (10 - utc_hour) as i8
                };
                let day_tz = TimeZone::fixed(Offset::constant(offset_h));
                let (_, soft) = soul::evaluate_and_record_push_in_tx(
                    tx,
                    PushCategory::Notice,
                    Some("notice:demo"),
                    "一般动态",
                    "知道就好",
                    Some("console:main"),
                    None,
                    None,
                    false,
                    &day_tz,
                )?;
                let (_, urgent) = soul::evaluate_and_record_push_in_tx(
                    tx,
                    PushCategory::Approval,
                    Some("approval:demo_urgent"),
                    "紧急审批",
                    "请批示",
                    Some("console:main"),
                    None,
                    None,
                    false,
                    &day_tz,
                )?;
                Ok((soft, urgent))
            },
        )
        .await
        .unwrap();
    assert_eq!(
        soft,
        PushDecision::AppCountOnly,
        "daytime Rest mode without presence must deterministically yield AppCountOnly for Notice"
    );
    assert!(matches!(urgent, PushDecision::Deliver { .. }));
}

/// Case 6 (Wave 3 & Wave 4 / 12 §4.4): Offline `liuyao`, DB freeze trigger, append-only revisits,
/// `see_off`/`restore_after`, overdue review sweep, AND multi-component delivery auto-closure.
#[tokio::test]
async fn e2e_case6_wave3_life_and_wave4_delivery_auto_closure() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let tz = tz_cn();

    // Part A: Wave 3 offline liuyao + DB freeze + append-only revisits + review sweep + see_off/restore.
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), StoreError> {
                let (rd, cast) = life::cast_liuyao_and_record_in_tx(
                    tx,
                    "本月版本切换稳妥度",
                    "numbers",
                    Some(&[1, 8, 3]),
                    None,
                    None,
                    &tz,
                )
                .unwrap();
                assert_eq!(cast.lines.len(), 6);
                assert!(
                    tx.execute("UPDATE readings SET claim = 'bad' WHERE id = ?1", [&rd.id])
                        .is_err(),
                    "DB freeze trigger must hold"
                );
                let r1 = life::revisit_reading_in_tx(
                    tx,
                    &rd.id,
                    RevisitFeelingView::Neutral,
                    "第一次回看",
                )
                .unwrap();
                let r2 = life::revisit_reading_in_tx(
                    tx,
                    &rd.id,
                    RevisitFeelingView::Resonant,
                    "第二次回看",
                )
                .unwrap();
                assert_eq!(r1.revisits.len(), 1);
                assert_eq!(r2.revisits.len(), 2);

                let rev = life::submit_personal_review_in_tx(
                    tx,
                    None,
                    PersonalReviewKindView::Weekly,
                    "2026-W50",
                    Some("本周完成了 6 场景 E2E 回归"),
                    None,
                    Some(PersonalReviewStatusView::Drafted),
                )
                .unwrap();
                tx.execute(
                    "UPDATE personal_reviews SET deadline_at = 1 WHERE id = ?1",
                    [&rev.id],
                )?;
                assert_eq!(life::sweep_overdue_reviews_in_tx(tx)?, 1);
                assert_eq!(
                    life::get_personal_review(tx, &rev.id)?.unwrap().status,
                    PersonalReviewStatusView::NotDiscussed
                );

                let habit = life::save_self_item_in_tx(
                    tx,
                    None,
                    SelfItemKindView::Habit,
                    SelfItemPolarityView::Drain,
                    "上线前临时改范围容易引入回归",
                    "发布窗口前常见",
                    Some(SelfItemStatusView::Confirmed),
                    None,
                )
                .unwrap();
                let th = life::MeasureThresholds::default();
                for _ in 0..3 {
                    let _ = life::record_noticing_in_tx(
                        tx,
                        &habit.id,
                        true,
                        false,
                        false,
                        Some("这次我提前拦住了临时加项"),
                        None,
                        th,
                    )
                    .unwrap();
                }
                assert_eq!(
                    life::get_self_item(tx, &habit.id)?.unwrap().status,
                    SelfItemStatusView::SeeOff
                );
                for _ in 0..2 {
                    let _ = life::record_noticing_in_tx(
                        tx,
                        &habit.id,
                        false,
                        false,
                        false,
                        None,
                        Some("两次漏看"),
                        th,
                    )
                    .unwrap();
                }
                assert_eq!(
                    life::get_self_item(tx, &habit.id)?.unwrap().status,
                    SelfItemStatusView::Confirmed
                );
                Ok(())
            }
        })
        .await
        .unwrap();

    // Part B: 12 §4.4 Delivery "还没装上" auto-closure + real compile-time hub commit + change_log emits.
    let compiled_hub = ut_hub::api::hub_version();
    assert_ne!(
        compiled_hub.commit, "dev",
        "ut-hub/build.rs must inject compile-time commit SHA instead of static 'dev'"
    );
    let did = store
        .write(|tx| -> Result<i64, StoreError> {
            tx.execute(
                "INSERT INTO devices(id, public_key, name, platform, role, created_at)
                 VALUES ('dev_desktop_1', 'pk_d1', 'Owner Desktop', 'macos', 'client', ?1)",
                [tx.now()],
            )?;
            Ok(record_delivery_in_tx(
                tx,
                "9f8e7d6c5b4a3210",
                Some(100),
                "Wave 4 全链路修复包",
                &["hub", "desktop"],
                None,
                None,
            )?)
        })
        .await
        .unwrap();

    let entity_id = format!("delivery:{did}");
    let upsert_count: i64 = store
        .read({
            let eid = entity_id.clone();
            move |c| {
                c.query_row(
                    "SELECT COUNT(*) FROM change_log WHERE entity = 'waiting' AND ref = ?1 AND op = 'upsert'",
                    [&eid],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            }
        })
        .await
        .unwrap();
    assert_eq!(
        upsert_count, 1,
        "pending delivery must emit Waiting Upsert in change_log"
    );

    // Still pending in「等你 N」before both components report build_seq >= 100.
    let w_before = store
        .read(|c| waiting(c).map_err(StoreError::from))
        .await
        .unwrap();
    assert!(
        w_before
            .iter()
            .any(|w| { w.id == entity_id && w.kind == WaitingKind::NotInstalled })
    );

    // Hub boots on build 100, then desktop client connects on build 101 -> closes automatically!
    store
        .write(|tx| -> Result<(), StoreError> {
            let s1 = record_version_and_settle_in_tx(
                tx,
                HUB_VERSION_DEVICE_ID,
                &VersionReport {
                    component: Component::Hub,
                    commit: "9f8e7d6c5b4a3210".into(),
                    version: "0.30.0".into(),
                    build_seq: Some(100),
                    target: None,
                    built_at: None,
                    externals: vec![],
                },
            )?;
            assert_eq!(s1, 0, "must wait until desktop upgrades too");
            let s2 = record_version_and_settle_in_tx(
                tx,
                "dev_desktop_1",
                &VersionReport {
                    component: Component::Desktop,
                    commit: "9f8e7d6c5b4a3210".into(),
                    version: "0.30.0".into(),
                    build_seq: Some(101),
                    target: None,
                    built_at: None,
                    externals: vec![],
                },
            )?;
            assert_eq!(
                s2, 1,
                "must auto-settle delivery once all components upgrade"
            );
            Ok(())
        })
        .await
        .unwrap();

    let delete_count: i64 = store
        .read({
            let eid = entity_id.clone();
            move |c| {
                c.query_row(
                    "SELECT COUNT(*) FROM change_log WHERE entity = 'waiting' AND ref = ?1 AND op = 'delete'",
                    [&eid],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            }
        })
        .await
        .unwrap();
    assert_eq!(
        delete_count, 1,
        "settled delivery must emit Waiting Delete in change_log"
    );

    let w_after = store
        .read(|c| waiting(c).map_err(StoreError::from))
        .await
        .unwrap();
    assert!(
        !w_after.iter().any(|w| w.id == entity_id),
        "settled delivery must vanish from waiting list"
    );
}
