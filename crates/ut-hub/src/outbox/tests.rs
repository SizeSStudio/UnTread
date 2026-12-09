//! Outbox: enqueue / decide / edit semantics, what the card shows vs what is sent, the triggers, the
//! sender's claim-and-record loop and its auth rules, S14 (auth expired → renew → resend once) against a
//! fake `lark-cli` script, the MCP port, and the Feishu card path.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;
use tempfile::TempDir;
use ut_protocol::api::types::{Domain, Origin, RoleName};
use ut_protocol::api::views::ThreadKind;

use super::port::{EnqueueOutboxRequest, OutboxPort};
use super::sender::{PassReport, Sender, SenderConfig};
use super::transport::{AuthProblem, AuthState, OutboundMessage, SendError, Transport};
use super::*;
use crate::feishu::ingest::tests::{OWNER, open_store};
use crate::feishu::openapi::BoxFut;
use crate::lane::{LaneSpec, ensure_lane};

pub(crate) const LANE: &str = "th_fake_lane";
pub(crate) const GROUP: &str = "oc_fake_group";
pub(crate) const OTHER_GROUP: &str = "oc_fake_all_hands";
pub(crate) const ALEX: &str = "ou_fake_alex";
pub(crate) const GROUP_NAME: &str = "A 项目群";

pub(crate) fn request(identity: Identity, confirm: bool, body: &str) -> SendRequest {
    SendRequest {
        origin_lane: LANE.into(),
        origin_run: None,
        origin: Origin {
            kind: OriginKind::Owner,
            label: "desktop".into(),
        },
        project_id: None,
        outbound_id: None,
        channel: ChannelKind::FeishuChat,
        target_ref: GROUP.into(),
        identity,
        confirm,
        body: body.into(),
        meta: OutboxMeta::default(),
        send_by: None,
    }
}

/// The lane the sends come from, and the names the outbox looks targets up in.
pub(crate) async fn seed(store: &Store) {
    store
        .write(|tx| {
            ensure_lane(
                tx,
                &LaneSpec::new(LANE, ThreadKind::General, Domain::Work, RoleName::Main),
            )?;
            let now = tx.now();
            for (kind, r, name) in [
                ("chat", GROUP, GROUP_NAME),
                ("chat", OTHER_GROUP, "全员群"),
                ("person", ALEX, "Alex"),
            ] {
                crate::feishu::ingest::upsert_name(tx, kind, r, name, now)?;
            }
            Ok::<_, OutboxError>(())
        })
        .await
        .unwrap();
}

/// Scripted transport: pops one result per send (default `Ok`), records every send.
#[derive(Default)]
pub(crate) struct FakeTransport {
    pub script: Mutex<VecDeque<Result<String, SendError>>>,
    pub sent: Mutex<Vec<OutboundMessage>>,
    pub auth: Mutex<Option<AuthState>>,
    pub renews: Mutex<u32>,
    /// While set, every owner-identity send is refused with this auth problem and renew reports it
    /// (bot sends are unaffected: the tenant token renews itself).
    pub owner_auth_down: Mutex<Option<AuthProblem>>,
    /// Renew says ready although sends are still refused (a scope the login lacks, `auth status` ok).
    pub renew_lies: Mutex<bool>,
    /// Per-row results, taken before the global script (the model test plans failures per row).
    pub plan: Mutex<std::collections::HashMap<String, VecDeque<Result<String, SendError>>>>,
}

impl FakeTransport {
    pub(crate) fn push(&self, r: Result<String, SendError>) {
        self.script.lock().unwrap().push_back(r);
    }
    pub(crate) fn sends(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
}

impl Transport for FakeTransport {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async move {
            self.sent.lock().unwrap().push(msg.clone());
            if msg.identity == Identity::Owner
                && let Some(problem) = *self.owner_auth_down.lock().unwrap()
            {
                return Err(SendError::Auth {
                    problem,
                    detail: "refused".into(),
                });
            }
            if let Some(r) = self
                .plan
                .lock()
                .unwrap()
                .get_mut(&msg.outbox_id)
                .and_then(VecDeque::pop_front)
            {
                return r;
            }
            self.script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(format!("om_sent_{}", msg.outbox_id)))
        })
    }
    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        Box::pin(async move {
            *self.renews.lock().unwrap() += 1;
            if *self.renew_lies.lock().unwrap() {
                return AuthState::Ready;
            }
            if let Some(p) = *self.owner_auth_down.lock().unwrap() {
                return AuthState::NotReady(p);
            }
            self.auth.lock().unwrap().unwrap_or(AuthState::Ready)
        })
    }
}

pub(crate) fn fast_cfg() -> SenderConfig {
    SenderConfig {
        backoff: std::time::Duration::ZERO,
        auth_recheck: std::time::Duration::from_secs(3600),
        ..SenderConfig::default()
    }
}

struct Rig {
    _dir: TempDir,
    outbox: Outbox,
    transport: Arc<FakeTransport>,
    sender: Sender,
}

async fn rig_with(cfg: SenderConfig) -> Rig {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    seed(&store).await;
    let outbox = Outbox::new(store);
    let transport = Arc::new(FakeTransport::default());
    let sender = Sender::new(outbox.clone(), transport.clone(), cfg);
    Rig {
        _dir: dir,
        outbox,
        transport,
        sender,
    }
}

async fn rig() -> Rig {
    rig_with(fast_cfg()).await
}

pub(crate) fn click(ap: &str, key: &str, v: u32, decision: Decision) -> Click {
    Click {
        approval_id: ap.into(),
        surface: Surface::Desktop,
        actor_ref: "dev_fake_mac".into(),
        is_owner: true,
        event_key: key.into(),
        draft_version: v,
        decision,
    }
}

fn approve() -> Decision {
    Decision::Approve { text: None }
}

pub(crate) fn status(outbox: &Outbox, id: &str) -> String {
    one(outbox, "SELECT status FROM outbox WHERE id = ?1", id)
}

fn one<T: rusqlite::types::FromSql + Send + 'static>(
    outbox: &Outbox,
    sql: &'static str,
    arg: &str,
) -> T {
    let arg = arg.to_owned();
    outbox
        .store()
        .read_blocking(move |c| Ok::<_, StoreError>(c.query_row(sql, [arg], |r| r.get(0))?))
        .unwrap()
}

async fn exec(outbox: &Outbox, sql: &'static str, arg: &str) -> Result<usize, StoreError> {
    let arg = arg.to_owned();
    outbox
        .store()
        .write(move |tx| Ok::<_, StoreError>(tx.execute(sql, [arg])?))
        .await
}

/// `(source_msg_id, text)` of every outbox / approval event, in order.
fn events(outbox: &Outbox) -> Vec<String> {
    outbox
        .store()
        .read_blocking(|c| {
            let v = c
                .prepare("SELECT source_msg_id FROM inputs WHERE source = 'outbox' ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok::<_, StoreError>(v)
        })
        .unwrap()
}

async fn enqueue_approved(r: &Rig, body: &str) -> SendReceipt {
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, true, body))
        .await
        .unwrap();
    let ap = rec.approval_id.clone().unwrap();
    r.outbox
        .decide(click(&ap, &format!("k-{}", rec.outbox_id), 1, approve()))
        .await
        .unwrap();
    rec
}

#[tokio::test]
async fn send_returns_queued_unsent_and_owner_always_needs_a_card() {
    let r = rig().await;
    // Owner identity with confirm = false is still confirmed (底线 1).
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, false, "大家今天把表填一下"))
        .await
        .unwrap();
    assert_eq!(rec.status, OutboxStatus::QueuedUnsent);
    assert!(rec.approval_id.is_some());
    let tool = rec.tool_result();
    assert_eq!(tool["status"], "queued_unsent");
    assert!(tool["note"].as_str().unwrap().contains("还没发出"));

    // Nothing goes out before approval.
    assert_eq!(r.sender.pass().await.unwrap(), PassReport::default());
    assert_eq!(r.transport.sends(), 0);

    // Bot without confirm: no card, sent directly.
    let bot = r
        .outbox
        .enqueue(request(Identity::Bot, false, "构建好了"))
        .await
        .unwrap();
    assert!(bot.approval_id.is_none());
    let rep = r.sender.pass().await.unwrap();
    assert_eq!(rep.sent, 1);
    assert_eq!(status(&r.outbox, &bot.outbox_id), "sent");
    assert_eq!(status(&r.outbox, &rec.outbox_id), "queued_unsent");
}

#[tokio::test]
async fn triggers_refuse_a_confirmed_row_past_approved_without_its_approval() {
    let r = rig().await;
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, true, "未批"))
        .await
        .unwrap();
    // The old CHECK let this through (NULL lock compares as NULL); migration 3's trigger does not.
    let e = exec(
        &r.outbox,
        "UPDATE outbox SET status = 'approved' WHERE id = ?1",
        &rec.outbox_id,
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("needs an applied approval"), "{e}");
    // A matching hash alone is not enough either: there must be an applied approve on this version.
    let e = exec(
        &r.outbox,
        "UPDATE outbox SET status = 'sending', approved_hash = content_hash WHERE id = ?1",
        &rec.outbox_id,
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("needs an applied approval"), "{e}");
    // Insert path too.
    let e = exec(
        &r.outbox,
        "INSERT INTO outbox(id, origin_lane, origin_kind, origin_label, channel, target_ref, target_display,
                            identity, confirm_required, body, content_hash, approved_hash, approval_id, status,
                            idem_key, created_at, updated_at)
         VALUES (?1, 'l', 'owner', 'x', 'feishu_chat', 't', 'T', 'owner', 1, 'b', 'h', 'h', 'ap_x', 'sent', ?1, 0, 0)",
        "ob_forged",
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("needs an applied approval"), "{e}");
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
    assert_eq!(r.transport.sends(), 0);
}

#[tokio::test]
async fn target_name_is_looked_up_and_locked_never_taken_from_the_caller() {
    let r = rig().await;
    // Unknown target: refused (the card could not say where it goes).
    let mut q = request(Identity::Owner, true, "hi");
    q.target_ref = "oc_fake_unknown".into();
    assert!(matches!(
        r.outbox.enqueue(q).await,
        Err(OutboxError::Invalid(_))
    ));
    // The all-hands group shows as itself, whatever the agent would have liked to call it.
    let mut q = request(Identity::Owner, true, "hi");
    q.target_ref = OTHER_GROUP.into();
    let rec = r.outbox.enqueue(q).await.unwrap();
    let title: String = one(
        &r.outbox,
        "SELECT title FROM approvals WHERE id = ?1",
        rec.approval_id.as_deref().unwrap(),
    );
    assert_eq!(title, "以你的名义发到「全员群」");
    // The display name is in the hash: renaming the row's display after approval breaks the lock.
    let ap = rec.approval_id.clone().unwrap();
    r.outbox
        .decide(click(&ap, "k1", 1, approve()))
        .await
        .unwrap();
    let e = exec(
        &r.outbox,
        "UPDATE outbox SET target_display = 'A 项目群',
                content_hash = 'tampered' WHERE id = ?1",
        &rec.outbox_id,
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("needs an applied approval"), "{e}");
    // The stored hash is the v2 one, display name included.
    let hash: String = one(
        &r.outbox,
        "SELECT content_hash FROM outbox WHERE id = ?1",
        &rec.outbox_id,
    );
    let expected = content_hash(
        Identity::Owner,
        ChannelKind::FeishuChat,
        OTHER_GROUP,
        "全员群",
        &OutboxMeta::default(),
        "hi",
    );
    assert_eq!(hash, expected);
}

#[tokio::test]
async fn sender_refuses_a_row_whose_display_changed_under_the_lock() {
    let r = rig().await;
    let rec = enqueue_approved(&r, "到群里").await;
    // Simulate a write that bypassed the outbox (the trigger only guards status columns' row state, the
    // hash recomputation catches the rest).
    exec(
        &r.outbox,
        "UPDATE outbox SET target_display = '全员群' WHERE id = ?1",
        &rec.outbox_id,
    )
    .await
    .unwrap();
    let rep = r.sender.pass().await.unwrap();
    assert_eq!((rep.sent, rep.failed), (0, 1));
    assert_eq!(r.transport.sends(), 0);
}

#[tokio::test]
async fn rejects_bad_requests() {
    let r = rig().await;
    let mut q = request(Identity::Bot, true, "hi");
    q.channel = ChannelKind::Email;
    assert!(r.outbox.enqueue(q).await.is_err());
    assert!(
        r.outbox
            .enqueue(request(Identity::Owner, true, "  "))
            .await
            .is_err()
    );
    // Bare internal ids: the card would show a name while the id is what goes out.
    assert!(matches!(
        r.outbox
            .enqueue(request(Identity::Owner, true, "提醒 ou_fake_alex 交表"))
            .await,
        Err(OutboxError::Invalid(_))
    ));
    let mut q = request(Identity::Owner, true, "hi");
    q.meta.cc = vec!["ou_fake_alex".into()];
    assert!(r.outbox.enqueue(q).await.is_err());
}

async fn store_message(
    r: &Rig,
    msg_ref: &str,
    chat: &str,
    sender: &str,
    chat_type: &str,
    text: &str,
) {
    let (m, c, s, t, ct) = (
        msg_ref.to_owned(),
        chat.to_owned(),
        sender.to_owned(),
        text.to_owned(),
        chat_type.to_owned(),
    );
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, media_json)
                 VALUES ('feishu', ?1, ?2, ?3, 'known', 1, ?4, json_object('chat_type', ?5))",
                params![c, m, s, t, ct],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn reply_must_be_in_the_target_chat_and_the_card_quotes_it() {
    let r = rig().await;
    store_message(&r, "om_fake_in_group", GROUP, ALEX, "group", "周五能交吗？").await;
    store_message(
        &r,
        "om_fake_elsewhere",
        OTHER_GROUP,
        ALEX,
        "group",
        "全员通知",
    )
    .await;

    // Reply to a message in another chat while the card says A 项目群: refused.
    let mut q = request(Identity::Owner, true, "可以");
    q.meta.reply_to = Some("om_fake_elsewhere".into());
    assert!(matches!(
        r.outbox.enqueue(q).await,
        Err(OutboxError::Invalid(_))
    ));
    // Unknown message: refused.
    let mut q = request(Identity::Owner, true, "可以");
    q.meta.reply_to = Some("om_fake_missing".into());
    assert!(r.outbox.enqueue(q).await.is_err());

    // In the target chat: the card names the sender and quotes the message.
    let mut q = request(Identity::Owner, true, "可以");
    q.meta.reply_to = Some("om_fake_in_group".into());
    let rec = r.outbox.enqueue(q).await.unwrap();
    let detail: String = one(
        &r.outbox,
        "SELECT detail FROM approvals WHERE id = ?1",
        rec.approval_id.as_deref().unwrap(),
    );
    assert!(
        detail.contains("回复 Alex 的消息：「周五能交吗？」"),
        "{detail}"
    );
    assert!(detail.ends_with("可以"));
    // An edit keeps the context on the new card.
    let ed = r
        .outbox
        .edit(&rec.outbox_id, "可以，周五交".into(), EditBy::Agent, None)
        .await
        .unwrap();
    let detail: String = one(
        &r.outbox,
        "SELECT detail FROM approvals WHERE id = ?1",
        ed.approval_id.as_deref().unwrap(),
    );
    assert!(detail.contains("回复 Alex 的消息"), "{detail}");
}

#[tokio::test]
async fn enqueue_counts_the_side_effect_and_refuses_an_inactive_run() {
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                 VALUES ('r_fake_live', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0),
                        ('r_fake_done', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'done', 0)",
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let mut q = request(Identity::Owner, true, "hi");
    q.origin_run = Some("r_fake_live".into());
    r.outbox.enqueue(q).await.unwrap();
    let n: i64 = one(
        &r.outbox,
        "SELECT side_effects FROM runs WHERE id = ?1",
        "r_fake_live",
    );
    assert_eq!(n, 1);
    let mut q = request(Identity::Owner, true, "hi");
    q.origin_run = Some("r_fake_done".into());
    assert!(matches!(
        r.outbox.enqueue(q).await,
        Err(OutboxError::RunNotActive(_))
    ));
    let rows: i64 = one(
        &r.outbox,
        "SELECT count(*) FROM outbox WHERE origin_run = ?1",
        "r_fake_done",
    );
    assert_eq!(rows, 0, "nothing queued for an ended run");
}

#[tokio::test]
async fn one_click_takes_effect_and_the_sender_sends_once() {
    let r = rig().await;
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, true, "周五对一下进度"))
        .await
        .unwrap();
    let ap = rec.approval_id.clone().unwrap();

    // Not the owner: recorded, not applied.
    let mut stranger = click(&ap, "feishu:e0", 1, approve());
    stranger.is_owner = false;
    assert_eq!(
        r.outbox.decide(stranger).await.unwrap(),
        DecideOutcome::NotApplied(NotApplied::NotOwner)
    );
    // Stale version: recorded, not applied.
    assert_eq!(
        r.outbox
            .decide(click(&ap, "feishu:e1", 2, approve()))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::StaleVersion { current: 1 })
    );
    let first = r
        .outbox
        .decide(click(&ap, "feishu:e2", 1, approve()))
        .await
        .unwrap();
    assert_eq!(
        first,
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            outbox: Some((rec.outbox_id.clone(), OutboxStatus::Approved)),
        }
    );
    // Feishu re-delivers the same click; then a second, different click.
    assert_eq!(
        r.outbox
            .decide(click(&ap, "feishu:e2", 1, approve()))
            .await
            .unwrap(),
        DecideOutcome::Duplicate
    );
    assert_eq!(
        r.outbox
            .decide(click(
                &ap,
                "feishu:e3",
                1,
                Decision::Reject { reason: None }
            ))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::AlreadyDecided(ApprovalStatus::Approved))
    );

    let rep = r.sender.pass().await.unwrap();
    assert_eq!(rep.sent, 1);
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
    assert_eq!(r.transport.sends(), 1);
    let sent = r.transport.sent.lock().unwrap()[0].clone();
    assert_eq!(sent.body, "周五对一下进度");
    assert_eq!(sent.idem_key, rec.outbox_id);
    assert_eq!(status(&r.outbox, &rec.outbox_id), "sent");
    let id = &rec.outbox_id;
    assert_eq!(
        events(&r.outbox),
        [format!("{id}:v1:approved"), format!("{id}:v1:r0:sent")]
    );
    // Events are for people too: a sentence in `text`, the rest in `data`, kind outbox from the system.
    let (kind, origin, payload): (String, String, String) = r
        .outbox
        .store()
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT kind, origin_kind, payload_json FROM inputs WHERE source = 'outbox' ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!((kind.as_str(), origin.as_str()), ("outbox", "system"));
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["text"], "发到「A 项目群」的消息已发出");
    assert_eq!(payload["data"]["status"], "sent");
    let applied: i64 = one(
        &r.outbox,
        "SELECT count(*) FROM approval_actions WHERE approval_id = ?1 AND applied = 1",
        &ap,
    );
    assert_eq!(applied, 1);
}

#[tokio::test]
async fn edit_opens_a_new_card_and_voids_the_old_one() {
    let r = rig().await;
    let mut q = request(Identity::Owner, true, "v1");
    q.send_by = Some(i64::MAX);
    let rec = r.outbox.enqueue(q).await.unwrap();
    let ap1 = rec.approval_id.clone().unwrap();
    // Edit while pending: a new card all the same (one approval id = one text).
    let ed = r
        .outbox
        .edit(&rec.outbox_id, "v2".into(), EditBy::Agent, None)
        .await
        .unwrap();
    assert_eq!(ed.draft_version, 2);
    assert_eq!(ed.superseded.as_deref(), Some(ap1.as_str()));
    let ap2 = ed.approval_id.clone().unwrap();
    assert_ne!(ap2, ap1);
    // The old draft's deadline goes with it.
    let send_by: Option<i64> = one(
        &r.outbox,
        "SELECT send_by FROM outbox WHERE id = ?1",
        &rec.outbox_id,
    );
    assert_eq!(send_by, None);
    let expires: Option<i64> = one(
        &r.outbox,
        "SELECT expires_at FROM approvals WHERE id = ?1",
        &ap2,
    );
    assert_eq!(expires, None);
    assert_eq!(
        r.outbox
            .decide(click(&ap1, "k1", 1, approve()))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::AlreadyDecided(ApprovalStatus::Superseded))
    );
    // Approve v2, then edit again before the sender ran: back to queued, another new card.
    r.outbox
        .decide(click(&ap2, "k2", 2, approve()))
        .await
        .unwrap();
    let ed = r
        .outbox
        .edit(&rec.outbox_id, "v3".into(), EditBy::Agent, None)
        .await
        .unwrap();
    let ap3 = ed.approval_id.clone().unwrap();
    assert_eq!(status(&r.outbox, &rec.outbox_id), "queued_unsent");
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
    assert_eq!(
        r.outbox
            .decide(click(&ap2, "k3", 2, approve()))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::AlreadyDecided(ApprovalStatus::Superseded))
    );
    // Approve-with-edit: edit to v4 (new card) and approve v4 in one go.
    let out = r
        .outbox
        .decide(click(
            &ap3,
            "k4",
            3,
            Decision::Approve {
                text: Some("v4".into()),
            },
        ))
        .await
        .unwrap();
    assert!(matches!(out, DecideOutcome::Applied { .. }));
    let ap4: String = one(
        &r.outbox,
        "SELECT approval_id FROM outbox WHERE id = ?1",
        &rec.outbox_id,
    );
    let applied_on: String = one(
        &r.outbox,
        "SELECT approval_id FROM approval_actions WHERE event_key = ?1",
        "k4",
    );
    assert_eq!(applied_on, ap4);
    r.sender.pass().await.unwrap();
    let sent = r.transport.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body, "v4");
    let revs: i64 = one(
        &r.outbox,
        "SELECT count(*) FROM outbox_revisions WHERE outbox_id = ?1",
        &rec.outbox_id,
    );
    assert_eq!(revs, 4);
    // Sent text is history.
    assert!(matches!(
        r.outbox
            .edit(&rec.outbox_id, "v5".into(), EditBy::Owner, None)
            .await,
        Err(OutboxError::NotEditable { .. })
    ));
}

#[tokio::test]
async fn transient_failures_retry_then_fail_and_unknown_needs_the_owner() {
    let r = rig().await;
    let a = r
        .outbox
        .enqueue(request(Identity::Bot, false, "a"))
        .await
        .unwrap();
    for _ in 0..5 {
        r.transport
            .push(Err(SendError::Transient("connection refused".into())));
    }
    for _ in 0..4 {
        assert_eq!(r.sender.pass().await.unwrap().retry_later, 1);
    }
    assert_eq!(r.sender.pass().await.unwrap().failed, 1);
    assert_eq!(status(&r.outbox, &a.outbox_id), "failed");
    // The event says what class of failure, not the channel's own words.
    let err: String = one(
        &r.outbox,
        "SELECT error_json FROM outbox WHERE id = ?1",
        &a.outbox_id,
    );
    assert!(err.contains("send_transient") && !err.contains("connection refused"));
    // Manual retry puts it back with the same key; failing again reaches the lane again.
    r.outbox.retry(&a.outbox_id, false).await.unwrap();
    for _ in 0..5 {
        r.transport
            .push(Err(SendError::Permanent("chat not found".into())));
    }
    assert_eq!(r.sender.pass().await.unwrap().failed, 1);
    let id = &a.outbox_id;
    let ev = events(&r.outbox);
    assert!(ev.contains(&format!("{id}:v1:r0:failed")), "{ev:?}");
    assert!(ev.contains(&format!("{id}:v1:r1:failed")), "{ev:?}");
    r.outbox.retry(&a.outbox_id, false).await.unwrap();
    r.transport.script.lock().unwrap().clear();
    assert_eq!(r.sender.pass().await.unwrap().sent, 1);

    let b = r
        .outbox
        .enqueue(request(Identity::Bot, false, "b"))
        .await
        .unwrap();
    r.transport
        .push(Err(SendError::Unknown("timed out".into())));
    assert_eq!(r.sender.pass().await.unwrap().unknown, 1);
    assert_eq!(r.sender.pass().await.unwrap(), PassReport::default());
    assert_eq!(status(&r.outbox, &b.outbox_id), "unknown");
    // `unknown` only goes back when the owner confirms they checked it was not sent.
    assert!(r.outbox.retry(&b.outbox_id, false).await.is_err());
    assert_eq!(
        r.outbox.retry(&b.outbox_id, true).await.unwrap(),
        OutboxStatus::QueuedUnsent
    );
    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
}

#[tokio::test]
async fn crash_mid_send_becomes_unknown() {
    let r = rig().await;
    let a = r
        .outbox
        .enqueue(request(Identity::Bot, false, "a"))
        .await
        .unwrap();
    exec(
        &r.outbox,
        "UPDATE outbox SET status = 'sending' WHERE id = ?1",
        &a.outbox_id,
    )
    .await
    .unwrap();
    assert_eq!(r.sender.recover_after_restart().await.unwrap(), 1);
    assert_eq!(status(&r.outbox, &a.outbox_id), "unknown");
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
}

#[tokio::test]
async fn a_failed_record_does_not_strand_the_rest_of_the_batch() {
    let r = rig().await;
    let a = r
        .outbox
        .enqueue(request(Identity::Bot, false, "boom"))
        .await
        .unwrap();
    let b = r
        .outbox
        .enqueue(request(Identity::Bot, false, "fine"))
        .await
        .unwrap();
    // Recording row a's result fails (a stand-in for any write error after the send). TEMP triggers live
    // on one connection: install it on the writer.
    r.outbox
        .store()
        .write(|tx| {
            tx.execute_batch(
                "CREATE TEMP TRIGGER IF NOT EXISTS fail_a BEFORE UPDATE OF status ON outbox
                 WHEN NEW.status = 'sent' AND NEW.body = 'boom' BEGIN SELECT RAISE(ABORT, 'injected'); END",
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let rep = r.sender.pass().await.unwrap();
    assert_eq!((rep.sent, rep.record_errors), (1, 1));
    assert_eq!(r.transport.sends(), 2);
    assert_eq!(status(&r.outbox, &b.outbox_id), "sent");
    // a was handed over; its result is unknown to us, so it stays `sending` → `unknown` on restart.
    assert_eq!(status(&r.outbox, &a.outbox_id), "sending");
}

#[tokio::test]
async fn auth_wait_counts_separately_and_resumes_once() {
    let r = rig().await;
    let rec = enqueue_approved(&r, "到群里").await;
    r.transport.push(Err(SendError::Auth {
        problem: AuthProblem::Expired,
        detail: "token expired".into(),
    }));
    *r.transport.auth.lock().unwrap() = Some(AuthState::NotReady(AuthProblem::Expired));
    let rep = r.sender.pass().await.unwrap();
    assert_eq!(rep.awaiting_auth, 1);
    assert_eq!(status(&r.outbox, &rec.outbox_id), "awaiting_auth");
    let w = r.outbox.store().read_blocking(waiting_counts_e).unwrap();
    assert_eq!(
        w,
        WaitingCounts {
            approvals: 0,
            awaiting_auth: 1
        }
    );
    // Owner re-authorizes and says so.
    *r.transport.auth.lock().unwrap() = Some(AuthState::Ready);
    let rep = r.sender.auth_restored(Identity::Owner).await.unwrap();
    assert_eq!((rep.resumed_after_auth, rep.sent), (1, 1));
    assert_eq!(r.transport.sends(), 2);
    assert_eq!(status(&r.outbox, &rec.outbox_id), "sent");
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
}

#[tokio::test]
async fn renew_that_does_not_help_resends_once_per_pass_then_gives_up() {
    // `auth status --verify` says ready but sends keep getting 230027: the old loop re-sent twice per
    // pass forever. Now: one renew-and-resend per row per pass, and `failed` after max_auth_waits.
    let cfg = SenderConfig {
        auth_recheck: std::time::Duration::ZERO,
        max_auth_waits: 4,
        ..fast_cfg()
    };
    let r = rig_with(cfg).await;
    let rec = enqueue_approved(&r, "到群里").await;
    *r.transport.owner_auth_down.lock().unwrap() = Some(AuthProblem::Missing);
    *r.transport.renew_lies.lock().unwrap() = true;
    let rep = r.sender.pass().await.unwrap();
    assert_eq!(
        r.transport.sends(),
        2,
        "first send + one resend after renew"
    );
    assert_eq!(rep.awaiting_auth, 2);
    for _ in 0..3 {
        r.sender.pass().await.unwrap();
    }
    assert_eq!(status(&r.outbox, &rec.outbox_id), "failed");
    assert_eq!(r.transport.sends(), 4, "capped by max_auth_waits");
    assert_eq!(r.sender.pass().await.unwrap(), PassReport::default());
    assert_eq!(r.transport.sends(), 4);
    let err: String = one(
        &r.outbox,
        "SELECT error_json FROM outbox WHERE id = ?1",
        &rec.outbox_id,
    );
    assert!(err.contains("auth_waits_exhausted"), "{err}");
}

#[tokio::test]
async fn missing_scope_or_cli_waits_for_the_owner() {
    let cfg = SenderConfig {
        auth_recheck: std::time::Duration::ZERO,
        ..fast_cfg()
    };
    let r = rig_with(cfg).await;
    let rec = enqueue_approved(&r, "到群里").await;
    *r.transport.owner_auth_down.lock().unwrap() = Some(AuthProblem::ScopeMissing);
    r.sender.pass().await.unwrap();
    assert_eq!(status(&r.outbox, &rec.outbox_id), "awaiting_auth");
    assert_eq!(*r.transport.renews.lock().unwrap(), 0, "no automatic renew");
    for _ in 0..3 {
        r.sender.pass().await.unwrap();
    }
    assert_eq!(r.transport.sends(), 1, "parked until the owner says so");
    // The owner fixes the scope and says so.
    *r.transport.owner_auth_down.lock().unwrap() = None;
    let rep = r.sender.auth_restored(Identity::Owner).await.unwrap();
    assert_eq!(rep.sent, 1);
    assert_eq!(r.transport.sends(), 2);
}

fn waiting_counts_e(c: &rusqlite::Connection) -> Result<WaitingCounts, StoreError> {
    Ok(waiting_counts(c)?)
}

// ------------------------------------------------------------------ MCP port

#[tokio::test]
async fn port_keeps_the_callers_key_ignores_its_display_and_needs_a_live_run() {
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_fake_mcp', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0, 1),
                        ('r_fake_old', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'stopped', 0, 0)",
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let key = format!("mcp:{}", "a".repeat(64));
    let k0 = key.clone();
    let req = move |run: &str| EnqueueOutboxRequest {
        project_id: None,
        origin_lane: LaneId(LANE.into()),
        origin_run: RunId(run.into()),
        origin_kind: OriginKind::Owner,
        origin_label: "owner@client".into(),
        outbound_id: None,
        channel: ChannelKind::FeishuChat,
        target_ref: OTHER_GROUP.into(),
        // What an injected agent would like the card to say.
        target_display: GROUP_NAME.into(),
        identity: Identity::Owner,
        confirm_required: false,
        body: "全员注意".into(),
        meta: OutboxMeta::default(),
        send_by: None,
        idem_key: k0.clone(),
    };
    let ob = r.outbox.clone();
    let k = key.clone();
    let q = req("r_fake_mcp");
    let (first, again) = r
        .outbox
        .store()
        .write(move |tx| {
            let first = ob.enqueue_tx(tx, q)?;
            let again = ob.find_tx(tx, &k)?;
            Ok::<_, super::port::OutboxPortError>((first, again))
        })
        .await
        .unwrap();
    assert!(first.confirm_required, "owner identity is always confirmed");
    assert_eq!(again.as_ref(), Some(&first));
    let title: String = one(
        &r.outbox,
        "SELECT title FROM approvals WHERE id = ?1",
        &first.approval_id.as_ref().unwrap().0,
    );
    assert_eq!(
        title, "以你的名义发到「全员群」",
        "the caller's display is ignored"
    );
    // The stored key is the caller's; the channel sees a ≤ 50-char derivation.
    let stored: String = one(
        &r.outbox,
        "SELECT idem_key FROM outbox WHERE id = ?1",
        &first.outbox_id.0,
    );
    assert_eq!(stored, key);
    let ch = channel_idem_key(&key);
    assert!(ch.len() <= CHANNEL_IDEM_MAX && ch == channel_idem_key(&key));
    r.outbox
        .decide(click(
            &first.approval_id.as_ref().unwrap().0,
            "k",
            1,
            approve(),
        ))
        .await
        .unwrap();
    r.sender.pass().await.unwrap();
    assert_eq!(r.transport.sent.lock().unwrap()[0].idem_key, ch);
    // An ended run gets nothing queued.
    let ob = r.outbox.clone();
    let mut q = req("r_fake_old");
    q.idem_key = "mcp:other".into();
    let e = r
        .outbox
        .store()
        .write(move |tx| ob.enqueue_tx(tx, q))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("no longer active"), "{e}");
}

// ------------------------------------------------------------------ fake lark-cli

/// A shell script standing in for `lark-cli`: the first send answers 230027, `auth status` says ready, the
/// next send succeeds (or, with `NO_ID`, succeeds without a message id). It logs each call (args, stdin,
/// env names) to files in its dir.
#[cfg(unix)]
fn fake_lark_cli(dir: &std::path::Path, no_id: bool) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("lark-cli");
    let ok = if no_id {
        r#"{"ok":true,"data":{}}"#
    } else {
        r#"{"ok":true,"data":{"message_id":"om_fake_sent_1"}}"#
    };
    let script = format!(
        r#"#!/bin/sh
d="$(dirname "$0")"
echo "$*" >> "$d/calls.log"
env | cut -d= -f1 | sort >> "$d/env.log"
case "$1 $2" in
  "auth status")
    echo '{{"identities":{{"user":{{"status":"ready"}},"bot":{{"status":"ready"}}}}}}'
    exit 0 ;;
  "im +messages-send")
    cat > "$d/stdin.$(wc -l < "$d/calls.log" | tr -d ' ')"
    if [ ! -f "$d/sent_once_failed" ]; then
      touch "$d/sent_once_failed"
      echo 'Error: access denied code=230027 user_unauthorized (token t-fake-tenant-xyz, user ou_fake_owner)' >&2
      exit 1
    fi
    echo '{ok}'
    exit 0 ;;
esac
echo "unexpected: $*" >&2
exit 2
"#
    );
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[cfg(unix)]
async fn lark_rig(no_id: bool) -> (TempDir, std::path::PathBuf, Outbox, Sender) {
    use super::lark_cli::{LarkCli, LarkCliConfig};
    use super::transport::{BotTransport, Router};
    use crate::feishu::openapi::OpenApi;
    use crate::feishu::redact::{Redactor, SecretString};

    let dir = TempDir::new().unwrap();
    let cli_dir = dir.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let bin = fake_lark_cli(&cli_dir, no_id);
    let store = open_store(&dir);
    seed(&store).await;
    let outbox = Outbox::new(store);
    let lark = LarkCli::new(
        LarkCliConfig {
            bin,
            home: dir.path().join("lark-home"),
            timeout: std::time::Duration::from_secs(10),
        },
        Redactor::new(Vec::<String>::new()),
    );
    // The bot side is never hit here; point it at a closed port.
    let api = OpenApi::new(
        Some("http://127.0.0.1:9"),
        "cli_fake_app_001",
        SecretString::new("fake-secret"),
        std::time::Duration::from_secs(1),
    )
    .unwrap();
    let router = Router {
        owner: Arc::new(lark),
        bot: Arc::new(BotTransport::new(api)),
    };
    let sender = Sender::new(outbox.clone(), Arc::new(router), fast_cfg());
    (dir, cli_dir, outbox, sender)
}

#[cfg(unix)]
#[tokio::test]
async fn s14_auth_expired_renews_then_sends_exactly_once_via_lark_cli() {
    let (_dir, cli_dir, outbox, sender) = lark_rig(false).await;
    let rec = outbox
        .enqueue(request(Identity::Owner, true, "发一条消息到那个群"))
        .await
        .unwrap();
    let mut seen = vec![status(&outbox, &rec.outbox_id)];
    outbox
        .decide(click(
            rec.approval_id.as_deref().unwrap(),
            "k",
            1,
            approve(),
        ))
        .await
        .unwrap();
    let rep = sender.pass().await.unwrap();
    // Within one pass: 230027 → awaiting_auth → renew ok → resend → sent.
    assert_eq!(rep.awaiting_auth, 1);
    assert_eq!(rep.resumed_after_auth, 1);
    assert_eq!(rep.sent, 1);
    seen.push(status(&outbox, &rec.outbox_id));
    assert_eq!(seen, ["queued_unsent", "sent"]);
    let id = &rec.outbox_id;
    assert_eq!(
        events(&outbox),
        [
            format!("{id}:v1:approved"),
            format!("{id}:v1:r0:awaiting_auth:1"),
            format!("{id}:v1:r0:sent"),
        ],
        "the lane sees queued → awaiting_auth → sent"
    );
    let calls = std::fs::read_to_string(cli_dir.join("calls.log")).unwrap();
    let sends = calls
        .lines()
        .filter(|l| l.starts_with("im +messages-send"))
        .count();
    assert_eq!(sends, 2, "one refused, one delivered: {calls}");
    assert!(calls.contains("--as user"));
    // Plain text: `--markdown` would make the CLI fetch image links in the body.
    assert!(calls.contains("--text -") && !calls.contains("--markdown"));
    assert!(calls.contains(&format!("--idempotency-key {}", rec.outbox_id)));
    assert!(calls.contains("auth status --json --verify"));
    // Body over stdin, never argv.
    assert!(!calls.contains("发一条消息"));
    let stdin_files: Vec<_> = std::fs::read_dir(&cli_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("stdin."))
        .collect();
    assert!(!stdin_files.is_empty());
    for f in stdin_files {
        assert_eq!(
            std::fs::read_to_string(f.path()).unwrap(),
            "发一条消息到那个群"
        );
    }
    // Minimal environment: nothing of the hub's reaches the CLI.
    let env = std::fs::read_to_string(cli_dir.join("env.log")).unwrap();
    for name in env.lines() {
        assert!(
            matches!(
                name,
                "PATH" | "HOME" | "LANG" | "PWD" | "SHLVL" | "_" | "OLDPWD"
            ),
            "unexpected env var reached lark-cli: {name}"
        );
    }
    // The lane events never carried the CLI's own words.
    let payloads: String = outbox
        .store()
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT group_concat(payload_json) FROM inputs WHERE source = 'outbox'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(!payloads.contains("access denied"), "{payloads}");
    let err: Option<String> = one(
        &outbox,
        "SELECT error_json FROM outbox WHERE id = ?1",
        &rec.outbox_id,
    );
    assert!(err.is_none(), "cleared once sent");
}

#[cfg(unix)]
#[tokio::test]
async fn lark_cli_success_without_a_message_id_is_unknown_not_sent() {
    let (_dir, _cli, outbox, sender) = lark_rig(true).await;
    let rec = outbox
        .enqueue(request(Identity::Owner, true, "hi"))
        .await
        .unwrap();
    outbox
        .decide(click(
            rec.approval_id.as_deref().unwrap(),
            "k",
            1,
            approve(),
        ))
        .await
        .unwrap();
    let rep = sender.pass().await.unwrap();
    assert_eq!((rep.sent, rep.unknown), (0, 1));
    assert_eq!(status(&outbox, &rec.outbox_id), "unknown");
}

#[cfg(unix)]
#[tokio::test]
async fn lark_cli_errors_are_redacted() {
    use super::lark_cli::{LarkCli, LarkCliConfig, LarkCliError};
    use crate::feishu::redact::Redactor;
    let dir = TempDir::new().unwrap();
    let bin = fake_lark_cli(dir.path(), false);
    let lark = LarkCli::new(
        LarkCliConfig {
            bin,
            home: dir.path().join("h"),
            timeout: std::time::Duration::from_secs(10),
        },
        Redactor::new(["t-fake-tenant-xyz"]),
    );
    let e = lark
        .run(&["im", "+messages-send", "--chat-id", GROUP], Some("x"))
        .await
        .unwrap_err();
    let LarkCliError::Failed { output, .. } = e else {
        panic!("{e:?}")
    };
    assert!(output.contains("230027"));
    assert!(!output.contains("t-fake-tenant-xyz"), "{output}");
    assert!(!output.contains(OWNER), "{output}");
    let missing = LarkCli::new(
        LarkCliConfig {
            bin: dir.path().join("does-not-exist"),
            home: dir.path().join("h"),
            timeout: std::time::Duration::from_secs(1),
        },
        Redactor::new(Vec::<String>::new()),
    );
    assert_eq!(
        missing.user_auth(false).await,
        AuthState::NotReady(AuthProblem::CliMissing)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn lark_cli_that_never_reads_stdin_times_out() {
    use super::lark_cli::{LarkCli, LarkCliConfig, LarkCliError};
    use crate::feishu::redact::Redactor;
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let bin = dir.path().join("lark-cli");
    std::fs::write(&bin, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let lark = LarkCli::new(
        LarkCliConfig {
            bin,
            home: dir.path().join("h"),
            timeout: std::time::Duration::from_millis(300),
        },
        Redactor::new(Vec::<String>::new()),
    );
    // Bigger than any pipe buffer: the write itself would block forever without the timeout around it.
    let body = "x".repeat(1 << 20);
    let t = std::time::Instant::now();
    assert_eq!(
        lark.run(&["im", "+messages-send"], Some(&body))
            .await
            .unwrap_err(),
        LarkCliError::Timeout
    );
    assert!(t.elapsed() < std::time::Duration::from_secs(5));
}

// ------------------------------------------------------------------ Feishu card path

#[derive(Default)]
pub(crate) struct FakePoster {
    pub posted: Mutex<Vec<serde_json::Value>>,
    pub updated: Mutex<Vec<(String, serde_json::Value)>>,
}

impl cards::CardPoster for FakePoster {
    fn post<'a>(
        &'a self,
        card: &'a serde_json::Value,
    ) -> BoxFut<'a, Result<String, crate::feishu::ApiCallError>> {
        Box::pin(async move {
            let mut p = self.posted.lock().unwrap();
            p.push(card.clone());
            Ok(format!("om_card_{}", p.len()))
        })
    }
    fn update<'a>(
        &'a self,
        msg_ref: &'a str,
        card: &'a serde_json::Value,
    ) -> BoxFut<'a, Result<(), crate::feishu::ApiCallError>> {
        Box::pin(async move {
            self.updated
                .lock()
                .unwrap()
                .push((msg_ref.to_owned(), card.clone()));
            Ok(())
        })
    }
}

pub(crate) fn card_click(
    event_id: &str,
    operator: &str,
    card_msg: &str,
    value: serde_json::Value,
) -> (crate::feishu::EventHeader, crate::feishu::CardActionTrigger) {
    let header = serde_json::from_value(json!({
        "event_id": event_id, "event_type": "card.action.trigger"
    }))
    .unwrap();
    let action = serde_json::from_value(json!({
        "operator": { "open_id": operator },
        "action": { "tag": "button", "value": value },
        "context": { "open_message_id": card_msg, "open_chat_id": "oc_fake_dm" }
    }))
    .unwrap();
    (header, action)
}

fn card_rig(r: &Rig) -> (Arc<FakePoster>, cards::ApprovalCards) {
    let poster = Arc::new(FakePoster::default());
    let cards = cards::ApprovalCards::new(
        r.outbox.clone(),
        poster.clone(),
        Some(OWNER.into()),
        Some(r.sender.kicker()),
    );
    (poster, cards)
}

#[tokio::test]
async fn feishu_card_click_approves_and_sync_only_touches_changed_cards() {
    use crate::feishu::ingest::CardActionSink;
    let r = rig().await;
    let (poster, cards) = card_rig(&r);
    let a = r
        .outbox
        .enqueue(request(Identity::Owner, true, "提醒 Alex 交表"))
        .await
        .unwrap();
    let b = r
        .outbox
        .enqueue(request(Identity::Owner, true, "第二条"))
        .await
        .unwrap();
    assert_eq!(cards.sync().await.unwrap(), (2, 0));
    assert_eq!(cards.sync().await.unwrap(), (0, 0), "nothing changed");
    let posted = poster.posted.lock().unwrap().clone();
    let text = posted[0].to_string();
    // Exactly the text that will be sent, with the looked-up target name.
    assert!(text.contains("提醒 Alex 交表"), "{text}");
    assert!(text.contains("以你的名义发到「A 项目群」"), "{text}");

    let ap_a = a.approval_id.clone().unwrap();
    let value = json!({ "ut": "ut_approval", "ap": ap_a, "v": 1, "d": "approve" });
    // Someone else in the chat clicks: refused.
    let (h, act) = card_click("ev_1", ALEX, "om_card_1", value.clone());
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "error");
    // The owner clicks the button copied into a different message: refused, nothing recorded as applied.
    let (h, act) = card_click("ev_x", OWNER, "om_card_2", value.clone());
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "error");
    assert_eq!(status(&r.outbox, &a.outbox_id), "queued_unsent");
    // The owner clicks on the card itself; Feishu delivers it twice.
    let (h, act) = card_click("ev_2", OWNER, "om_card_1", value.clone());
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "success");
    assert!(resp["card"]["data"].to_string().contains("已批准"));
    assert!(!resp["card"]["data"].to_string().contains("\"action\""));
    let (h, act) = card_click("ev_2", OWNER, "om_card_1", value);
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["content"], "已收到");
    // Other cards' clicks are not ours.
    let (h, act) = card_click("ev_3", OWNER, "om_card_1", json!({ "foo": 1 }));
    assert!(cards.on_card_action(h, act).await.unwrap().is_none());

    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
    assert_eq!(status(&r.outbox, &a.outbox_id), "sent");
    // Sent: card a changed (status line), card b did not → one in-place update, no new messages.
    assert_eq!(cards.sync().await.unwrap(), (0, 1));
    let upd = poster.updated.lock().unwrap().clone();
    assert_eq!(upd.len(), 1);
    assert_eq!(upd[0].0, "om_card_1");
    assert!(upd[0].1.to_string().contains("已发出"));
    // Reconnect: nothing changed, nothing re-posted (no flood).
    assert_eq!(cards.sync().await.unwrap(), (0, 0));

    // Edit b: a new card is posted and the old one shows it was replaced.
    let ed = r
        .outbox
        .edit(&b.outbox_id, "第二条（改）".into(), EditBy::Agent, None)
        .await
        .unwrap();
    assert_eq!(cards.sync().await.unwrap(), (1, 1));
    let upd = poster.updated.lock().unwrap().clone();
    assert!(
        upd.iter()
            .any(|(m, c)| m == "om_card_2" && c.to_string().contains("已有新稿"))
    );
    let new_ref: String = one(
        &r.outbox,
        "SELECT card_msg_ref FROM approvals WHERE id = ?1",
        ed.approval_id.as_deref().unwrap(),
    );
    assert_eq!(new_ref, "om_card_3");
    // A click on the old card's button is refused (superseded).
    let old = json!({ "ut": "ut_approval", "ap": b.approval_id.clone().unwrap(), "v": 1, "d": "approve" });
    let (h, act) = card_click("ev_4", OWNER, "om_card_2", old);
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["content"], "这张卡已经处理过了");
}

#[tokio::test]
async fn a_body_too_long_for_the_card_cannot_be_approved_on_feishu() {
    use crate::feishu::ingest::CardActionSink;
    let r = rig().await;
    let (poster, cards) = card_rig(&r);
    let body = "长".repeat(3_500);
    let a = r
        .outbox
        .enqueue(request(Identity::Owner, true, &body))
        .await
        .unwrap();
    cards.sync().await.unwrap();
    let card = poster.posted.lock().unwrap()[0].to_string();
    assert!(
        card.contains("已截断，共 3500 字"),
        "the cut is said out loud"
    );
    assert!(
        !card.contains("批准并发出"),
        "no approve button on a cut card"
    );
    assert!(card.contains("不发"));
    // A forged approve on it is refused; rejecting still works.
    let ap = a.approval_id.clone().unwrap();
    let v = |d: &str| json!({ "ut": "ut_approval", "ap": ap, "v": 1, "d": d });
    let (h, act) = card_click("ev_1", OWNER, "om_card_1", v("approve"));
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "warning");
    assert_eq!(status(&r.outbox, &a.outbox_id), "queued_unsent");
    let (h, act) = card_click("ev_2", OWNER, "om_card_1", v("reject"));
    cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(status(&r.outbox, &a.outbox_id), "rejected");
}
