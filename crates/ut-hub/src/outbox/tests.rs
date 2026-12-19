//! Outbox: enqueue / decide / edit semantics, what the card shows vs what is sent, the triggers, the
//! sender's claim-and-record loop and its auth rules, S14 (auth expired → renew → resend once) against a
//! fake `lark-cli` script, the MCP port, and the Feishu card path.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;
use tempfile::TempDir;
use ut_protocol::api::types::{Domain, Origin, RoleName};
use ut_protocol::api::views::ThreadKind;

use super::port::{EnqueueOutboxRequest, OutboxPort, OutboxPortError, OutboxTarget};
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
        .write(move |tx| {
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
    assert_eq!(title, "以你的名义发到群「全员群」");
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
    assert!(e.to_string().contains("outbox:"), "{e}");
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
async fn a_queued_rows_target_and_identity_cannot_change_under_it() {
    let r = rig().await;
    let rec = enqueue_approved(&r, "到群里").await;
    // Writes that bypass the outbox: migration 3 refuses each (the sender's hash recomputation would
    // catch the display one too, but nothing should get that far).
    for sql in [
        "UPDATE outbox SET target_display = '全员群' WHERE id = ?1",
        "UPDATE outbox SET target_ref = 'oc_fake_all_hands' WHERE id = ?1",
        "UPDATE outbox SET identity = 'bot' WHERE id = ?1",
        "UPDATE outbox SET meta_json = '{\"reply_to\":\"om_x\"}' WHERE id = ?1",
        "UPDATE outbox SET channel = 'feishu_dm' WHERE id = ?1",
    ] {
        let e = exec(&r.outbox, sql, &rec.outbox_id).await.unwrap_err();
        assert!(e.to_string().contains("fixed once queued"), "{sql}: {e}");
    }
    let rep = r.sender.pass().await.unwrap();
    assert_eq!(rep.sent, 1);
    assert_eq!(r.transport.sent.lock().unwrap()[0].target_ref, GROUP);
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
    q.channel = ChannelKind::Email;
    q.target_ref = "bob@localhost".into();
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

/// `(text, passive)` of every outbox event on the lane, in order.
fn event_flags(outbox: &Outbox) -> Vec<(String, bool)> {
    outbox
        .store()
        .read_blocking(|c| {
            let v = c
                .prepare(
                    "SELECT json_extract(payload_json, '$.data.status'),
                            COALESCE(json_extract(payload_json, '$.passive'), 0)
                     FROM inputs WHERE source = 'outbox' ORDER BY id",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(String, bool)>>>()?;
            Ok::<_, StoreError>(v)
        })
        .unwrap()
}

/// One dispatcher pass with the main seat active: the inputs of each run it starts.
async fn dispatch_once(outbox: &Outbox) -> Vec<Vec<String>> {
    outbox
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT INTO seat(role, epoch, phase, holder_node, slot, agent_json, since, updated_at)
                 VALUES ('main', 1, 'active', 'dev_fake_mac', 'primary', '{\"agent\":\"agy\"}', ?1, ?1)
                 ON CONFLICT(role) DO NOTHING",
                [tx.now()],
            )?;
            let roles = crate::config::roles::RoleTable::defaults();
            let out = crate::lane::tick(tx, tx.now(), &roles, &|_| true)
                .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
            Ok::<_, StoreError>(
                out.actions
                    .into_iter()
                    .filter_map(|a| match a {
                        crate::lane::Action::Start(r) => Some(
                            r.inputs
                                .iter()
                                .map(|i| i.payload.data["status"].as_str().unwrap_or("").to_owned())
                                .collect(),
                        ),
                        crate::lane::Action::Interject(_) => None,
                    })
                    .collect(),
            )
        })
        .await
        .unwrap()
}

/// Live 12-10: "approved" and "sent" each woke a full agent turn (~16 s) on the main lane that only
/// re-read the waiting list. Routine progress is now a passive note: recorded, starts nothing, and rides
/// along with the next run; a failure still wakes the agent (12 §3.3).
#[tokio::test]
async fn routine_status_is_recorded_without_waking_the_agent() {
    let r = rig().await;
    enqueue_approved(&r, "周五对一下进度").await;
    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
    assert_eq!(
        event_flags(&r.outbox),
        [("approved".into(), true), ("sent".into(), true)]
    );
    assert!(
        dispatch_once(&r.outbox).await.is_empty(),
        "approved / sent start no run"
    );

    r.transport.push(Err(SendError::Permanent(
        "code=230002 bot not in chat".into(),
    )));
    let rec = enqueue_approved(&r, "第二条").await;
    r.sender.pass().await.unwrap();
    assert_eq!(status(&r.outbox, &rec.outbox_id), "failed");
    assert_eq!(
        event_flags(&r.outbox).last(),
        Some(&("failed".into(), false))
    );
    // The failure starts one run, and the routine notes before it ride along, in order.
    assert_eq!(
        dispatch_once(&r.outbox).await,
        [vec!["approved", "sent", "approved", "failed"]]
    );
}

/// A rejection that says why is something to act on; a bare "no" is only recorded.
#[tokio::test]
async fn rejection_wakes_the_agent_only_with_a_reason() {
    let r = rig().await;
    let mut bare = None;
    for (i, reason) in [
        None,
        Some("换个说法，别提截止日期".to_owned()),
        Some("  ".into()),
    ]
    .into_iter()
    .enumerate()
    {
        let rec = r
            .outbox
            .enqueue(request(Identity::Owner, true, &format!("草稿 {i}")))
            .await
            .unwrap();
        let ap = rec.approval_id.clone().unwrap();
        r.outbox
            .decide(click(
                &ap,
                &format!("rej-{i}"),
                1,
                Decision::Reject { reason },
            ))
            .await
            .unwrap();
        bare.get_or_insert(rec.outbox_id);
    }
    assert_eq!(
        event_flags(&r.outbox),
        [
            ("rejected".into(), true),
            ("rejected".into(), false),
            ("rejected".into(), true),
        ]
    );
    assert_eq!(status(&r.outbox, &bare.unwrap()), "rejected");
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
    r.outbox.retry(&a.outbox_id, Some(1), false).await.unwrap();
    for _ in 0..5 {
        r.transport
            .push(Err(SendError::Permanent("chat not found".into())));
    }
    assert_eq!(r.sender.pass().await.unwrap().failed, 1);
    let id = &a.outbox_id;
    let ev = events(&r.outbox);
    assert!(ev.contains(&format!("{id}:v1:r0:failed")), "{ev:?}");
    assert!(ev.contains(&format!("{id}:v1:r1:failed")), "{ev:?}");
    r.outbox.retry(&a.outbox_id, Some(1), false).await.unwrap();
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
    assert!(r.outbox.retry(&b.outbox_id, Some(1), false).await.is_err());
    assert_eq!(
        r.outbox.retry(&b.outbox_id, Some(1), true).await.unwrap(),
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

fn side_effects(outbox: &Outbox, run: &str) -> i64 {
    one(outbox, "SELECT side_effects FROM runs WHERE id = ?1", run)
}

#[tokio::test]
async fn port_resolves_names_counts_the_side_effect_once_and_needs_a_live_run() {
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_fake_mcp', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0, 0),
                        ('r_fake_old', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'stopped', 0, 0)",
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    // `mcp:` + 40 hex, the shape #357 hands over.
    let key = format!("mcp:{}", "a".repeat(40));
    let k0 = key.clone();
    let req = move |run: &str, target: OutboxTarget| EnqueueOutboxRequest {
        project_id: None,
        origin_lane: LaneId(LANE.into()),
        origin_run: RunId(run.into()),
        origin_kind: OriginKind::Owner,
        origin_label: "owner@client".into(),
        outbound_id: None,
        channel: ChannelKind::FeishuChat,
        target,
        identity: Identity::Owner,
        confirm_required: false,
        body: "全员注意".into(),
        meta: OutboxMeta::default(),
        send_by: None,
        idem_key: k0.clone(),
    };
    let enqueue = |q: EnqueueOutboxRequest| {
        let ob = r.outbox.clone();
        async move {
            ob.store()
                .write({
                    let ob = ob.clone();
                    move |tx| ob.enqueue_tx(tx, q)
                })
                .await
        }
    };
    let ob = r.outbox.clone();
    let k = key.clone();
    let q = req("r_fake_mcp", OutboxTarget::Name("全员群".into()));
    let (first, again) = r
        .outbox
        .store()
        .write(move |tx| {
            let first = ob.enqueue_tx(tx, q)?;
            let again = ob.find_tx(tx, &k)?;
            Ok::<_, OutboxPortError>((first, again))
        })
        .await
        .unwrap();
    assert!(first.confirm_required, "owner identity is always confirmed");
    assert_eq!(again.as_ref(), Some(&first));
    assert_eq!(
        side_effects(&r.outbox, "r_fake_mcp"),
        1,
        "the port counts it, once"
    );
    let (target_ref, title): (String, String) = {
        let id = first.outbox_id.0.clone();
        r.outbox
            .store()
            .read_blocking(move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT o.target_ref, a.title FROM outbox o JOIN approvals a ON a.id = o.approval_id
                     WHERE o.id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap()
    };
    assert_eq!(
        target_ref, OTHER_GROUP,
        "the name was resolved by the outbox"
    );
    assert_eq!(title, "以你的名义发到群「全员群」");
    // The returned hash is the stored v2 hash.
    assert_eq!(
        first.content_hash,
        content_hash(
            Identity::Owner,
            ChannelKind::FeishuChat,
            OTHER_GROUP,
            "全员群",
            &OutboxMeta::default(),
            "全员注意",
        )
    );
    // The stored key is the caller's; v1 goes to the channel as is.
    let stored: String = one(
        &r.outbox,
        "SELECT idem_key FROM outbox WHERE id = ?1",
        &first.outbox_id.0,
    );
    assert_eq!(stored, key);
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
    assert_eq!(
        r.transport.sent.lock().unwrap()[0].idem_key,
        channel_idem_key(&key, 1)
    );

    // Refusals roll back the side effect with the caller's transaction.
    let mut q = req("r_fake_mcp", OutboxTarget::Name("没有这个群".into()));
    q.idem_key = "mcp:unknown".into();
    assert!(matches!(
        enqueue(q).await,
        Err(OutboxPortError::UnknownTarget(_))
    ));
    let mut q = req("r_fake_mcp", OutboxTarget::Ref(GROUP.into()));
    q.idem_key = "k".repeat(51);
    assert!(matches!(enqueue(q).await, Err(OutboxPortError::Invalid(_))));
    assert_eq!(side_effects(&r.outbox, "r_fake_mcp"), 1);
    // An ended run gets nothing queued.
    let mut q = req("r_fake_old", OutboxTarget::Ref(GROUP.into()));
    q.idem_key = "mcp:other".into();
    assert!(matches!(
        enqueue(q).await,
        Err(OutboxPortError::RunNotActive)
    ));
    let n: i64 = one(
        &r.outbox,
        "SELECT count(*) FROM outbox WHERE idem_key = ?1",
        "mcp:other",
    );
    assert_eq!(n, 0);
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
        git_comment: None,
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
    /// Card messages the owner deleted: updates on them fail as Feishu does.
    pub gone: Mutex<std::collections::BTreeSet<String>>,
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
            if self.gone.lock().unwrap().contains(msg_ref) {
                return Err(crate::feishu::ApiCallError::Code {
                    http: 400,
                    code: 230_011,
                    msg: "message recalled".into(),
                });
            }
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
    assert!(text.contains("以你的名义发到群「A 项目群」"), "{text}");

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

// ------------------------------------------------------------------ round 3 (#364)

/// Regression (round 3 #1): two groups under one name gave two identical cards for different targets.
#[tokio::test]
async fn a_name_shared_by_two_targets_is_refused_and_the_title_says_group_or_dm() {
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            let now = tx.now();
            crate::feishu::ingest::upsert_name(tx, "chat", "oc_fake_twin", GROUP_NAME, now)?;
            // A person may share a group's name: the title tells them apart.
            crate::feishu::ingest::upsert_name(tx, "person", "ou_fake_namesake", "全员群", now)?;
            Ok::<_, OutboxError>(())
        })
        .await
        .unwrap();
    let e = r
        .outbox
        .enqueue(request(Identity::Owner, true, "hi"))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("more than one chat"), "{e}");
    let mut q = request(Identity::Owner, true, "hi");
    q.target_ref = OTHER_GROUP.into();
    let group = r.outbox.enqueue(q).await.unwrap();
    let mut q = request(Identity::Bot, true, "hi");
    q.channel = ChannelKind::FeishuDm;
    q.target_ref = "ou_fake_namesake".into();
    let dm = r.outbox.enqueue(q).await.unwrap();
    let title =
        |ap: &str| -> String { one(&r.outbox, "SELECT title FROM approvals WHERE id = ?1", ap) };
    assert_eq!(
        title(group.approval_id.as_deref().unwrap()),
        "以你的名义发到群「全员群」"
    );
    assert_eq!(
        title(dm.approval_id.as_deref().unwrap()),
        "以机器人名义私聊发给「全员群」"
    );
}

/// Regression (round 3 #4): `<at user_id="all">` went into the queue and would have pinged everyone
/// while the card showed a tag.
#[tokio::test]
async fn at_tags_are_refused_in_new_and_edited_text() {
    let r = rig().await;
    for body in [
        "<at user_id=\"all\">所有人</at> 开会",
        "<AT user_id=\"ou_x\"></AT>",
        "<at>",
        "末尾 <at",
    ] {
        let e = r
            .outbox
            .enqueue(request(Identity::Owner, true, body))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("<at> tag"), "{body}: {e}");
    }
    // Not a tag.
    let ok = r
        .outbox
        .enqueue(request(Identity::Owner, true, "<atlas> 和 a<b"))
        .await
        .unwrap();
    let e = r
        .outbox
        .edit(
            &ok.outbox_id,
            "<at user_id=\"all\"></at>".into(),
            EditBy::Agent,
            None,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("<at> tag"), "{e}");
    assert!(contains_at_tag("x <at\tid=1>"));
    assert!(!contains_at_tag("chat <attach>"));
}

/// Regression (round 3 #2, already reproduced): retrying an expired row nobody approved left it queued
/// behind an expired card that could never be clicked.
#[tokio::test]
async fn retry_needs_the_shown_version_and_an_approved_current_version() {
    let r = rig().await;
    let mut q = request(Identity::Owner, true, "过期没批");
    q.send_by = Some(0);
    let rec = r.outbox.enqueue(q).await.unwrap();
    r.sender.pass().await.unwrap();
    assert_eq!(status(&r.outbox, &rec.outbox_id), "expired");
    let e = r
        .outbox
        .retry(&rec.outbox_id, Some(1), false)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("never approved"), "{e}");
    assert_eq!(status(&r.outbox, &rec.outbox_id), "expired");
    // Editing is the way back: a new card for the new version.
    let ed = r
        .outbox
        .edit(&rec.outbox_id, "改过的".into(), EditBy::Owner, None)
        .await
        .unwrap();
    assert_eq!(status(&r.outbox, &rec.outbox_id), "queued_unsent");
    let card: String = one(
        &r.outbox,
        "SELECT status FROM approvals WHERE id = ?1",
        ed.approval_id.as_deref().unwrap(),
    );
    assert_eq!(card, "pending");

    // An approved row that expired goes back as approved, but only with the version the client showed.
    let mut q = request(Identity::Owner, true, "批了但过期");
    q.send_by = Some(i64::MAX);
    let rec = r.outbox.enqueue(q).await.unwrap();
    r.outbox
        .decide(click(
            rec.approval_id.as_deref().unwrap(),
            "k-exp",
            1,
            approve(),
        ))
        .await
        .unwrap();
    exec(
        &r.outbox,
        "UPDATE outbox SET status = 'expired' WHERE id = ?1",
        &rec.outbox_id,
    )
    .await
    .unwrap();
    assert!(matches!(
        r.outbox.retry(&rec.outbox_id, None, false).await,
        Err(OutboxError::Invalid(_))
    ));
    assert!(matches!(
        r.outbox.retry(&rec.outbox_id, Some(2), false).await,
        Err(OutboxError::StaleVersion { current: 1, .. })
    ));
    assert_eq!(
        r.outbox
            .retry(&rec.outbox_id, Some(1), false)
            .await
            .unwrap(),
        OutboxStatus::Approved
    );
    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
    // Not retryable states are refused.
    assert!(matches!(
        r.outbox.retry(&rec.outbox_id, Some(1), true).await,
        Err(OutboxError::NotEditable { .. })
    ));
}

/// Wiring #378: `/api/v1` `OutboxRetry` reaches the outbox through its hook, with the same refusals
/// (never-approved version, shown version) as `Outbox::retry`.
#[tokio::test]
async fn api_outbox_retry_goes_through_the_outbox_rules() {
    use crate::api::{CommandHooks, WriteCtx};
    use ut_protocol::api::types::{ClientOpId, DeviceId, OutboxId};
    use ut_protocol::api::{Command, ErrorCode, WriteResult};

    let r = rig().await;
    let hook = |id: String, v: Option<u32>| {
        let store = r.outbox.store().clone();
        async move {
            store
                .write(move |tx| {
                    let ctx = WriteCtx {
                        device: DeviceId("dev_t".into()),
                        client_op_id: ClientOpId("op".into()),
                        surface: "desktop".into(),
                    };
                    let cmd = Command::OutboxRetry {
                        outbox: OutboxId(id),
                        draft_version: v,
                        confirm_maybe_sent: None,
                    };
                    Ok::<_, StoreError>(OutboxHooks::default().write_in_tx(tx, &ctx, &cmd))
                })
                .await
                .unwrap()
        }
    };
    // An expired row nobody approved: refused, still expired.
    let mut q = request(Identity::Owner, true, "过期没批");
    q.send_by = Some(0);
    let rec = r.outbox.enqueue(q).await.unwrap();
    r.sender.pass().await.unwrap();
    let e = hook(rec.outbox_id.clone(), Some(1))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(e.message.contains("never approved"), "{}", e.message);
    assert_eq!(status(&r.outbox, &rec.outbox_id), "expired");

    // Approved, then expired: back as approved with the shown version only.
    let mut q = request(Identity::Owner, true, "批了但过期");
    q.send_by = Some(i64::MAX);
    let rec = r.outbox.enqueue(q).await.unwrap();
    r.outbox
        .decide(click(
            rec.approval_id.as_deref().unwrap(),
            "k-api",
            1,
            approve(),
        ))
        .await
        .unwrap();
    exec(
        &r.outbox,
        "UPDATE outbox SET status = 'expired' WHERE id = ?1",
        &rec.outbox_id,
    )
    .await
    .unwrap();
    let e = hook(rec.outbox_id.clone(), Some(2))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    assert!(matches!(
        hook(rec.outbox_id.clone(), Some(1)).await,
        Some(Ok(WriteResult::Done))
    ));
    assert_eq!(status(&r.outbox, &rec.outbox_id), "approved");
    // Other commands are not the outbox's.
    let store = r.outbox.store().clone();
    let other = store
        .write(|tx| {
            let ctx = WriteCtx {
                device: DeviceId("dev_t".into()),
                client_op_id: ClientOpId("op2".into()),
                surface: "desktop".into(),
            };
            let cmd = Command::ProjectPatrolNow {
                project: ut_protocol::api::types::ProjectId("pj".into()),
            };
            Ok::<_, StoreError>(OutboxHooks::default().write_in_tx(tx, &ctx, &cmd).is_none())
        })
        .await
        .unwrap();
    assert!(other);
}

#[tokio::test]
async fn api_outbox_discard_closes_unsent_rows_and_refuses_sent() {
    use crate::api::{CommandHooks, WriteCtx};
    use ut_protocol::api::types::{ClientOpId, DeviceId, OutboxId};
    use ut_protocol::api::views::EntityView;
    use ut_protocol::api::{Command, ErrorCode, WriteResult};

    let r = rig().await;
    let discard = |id: String| {
        let store = r.outbox.store().clone();
        async move {
            store
                .write(move |tx| {
                    let ctx = WriteCtx {
                        device: DeviceId("dev_t".into()),
                        client_op_id: ClientOpId("op_discard".into()),
                        surface: "desktop".into(),
                    };
                    let cmd = Command::OutboxDiscard {
                        outbox: OutboxId(id),
                    };
                    Ok::<_, StoreError>(OutboxHooks::default().write_in_tx(tx, &ctx, &cmd))
                })
                .await
                .unwrap()
        }
    };

    // 1. QueuedUnsent with linked pending approval (even if drafting run is done) -> rejected + approval closed + waiting delete emitted.
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, true, "待删草稿"))
        .await
        .unwrap();
    let ap_id = rec.approval_id.clone().unwrap();
    let res = discard(rec.outbox_id.clone()).await.unwrap();
    assert!(matches!(res, Ok(WriteResult::Done)));
    assert_eq!(status(&r.outbox, &rec.outbox_id), "rejected");
    let ap_status: String = r
        .outbox
        .store()
        .read_blocking({
            let ap = ap_id.clone();
            move |c| {
                c.query_row("SELECT status FROM approvals WHERE id = ?1", [&ap], |row| {
                    row.get(0)
                })
                .map_err(StoreError::from)
            }
        })
        .unwrap();
    assert_eq!(ap_status, "rejected");
    let waiting_deletes: i64 = r
        .outbox
        .store()
        .read_blocking({
            let w_ap = format!("approval:{ap_id}");
            move |c| {
                c.query_row(
                    "SELECT count(*) FROM change_log WHERE entity = 'waiting' AND ref = ?1 AND op = 'delete'",
                    [&w_ap],
                    |row| row.get(0),
                )
                .map_err(StoreError::from)
            }
        })
        .unwrap();
    assert!(waiting_deletes >= 1);

    // Idempotent second discard succeeds cleanly.
    assert!(matches!(
        discard(rec.outbox_id.clone()).await,
        Some(Ok(WriteResult::Done))
    ));

    // 2. Failed, AwaitingAuth, and Unknown rows can all be discarded cleanly.
    for (state, sql) in [
        ("failed", "UPDATE outbox SET status = 'failed' WHERE id = ?1"),
        (
            "awaiting_auth",
            "UPDATE outbox SET status = 'awaiting_auth' WHERE id = ?1",
        ),
        (
            "unknown",
            "UPDATE outbox SET status = 'unknown' WHERE id = ?1",
        ),
    ] {
        let a = enqueue_approved(&r, &format!("待删-{state}")).await;
        exec(&r.outbox, sql, &a.outbox_id).await.unwrap();
        assert!(matches!(
            discard(a.outbox_id.clone()).await,
            Some(Ok(WriteResult::Done))
        ));
        assert_eq!(status(&r.outbox, &a.outbox_id), "rejected");
    }

    // 3. Already Sent row is refused with Conflict carrying latest OutboxView.
    let sent = enqueue_approved(&r, "已发消息").await;
    r.sender.pass().await.unwrap();
    assert_eq!(status(&r.outbox, &sent.outbox_id), "sent");
    let err = discard(sent.outbox_id.clone())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(matches!(err.latest, Some(EntityView::Outbox(_))));
    assert_eq!(status(&r.outbox, &sent.outbox_id), "sent");
}

/// Round 3 #5: the paths migration 3 used to leave open.
#[tokio::test]
async fn lock_triggers_close_the_remaining_paths() {
    let r = rig().await;
    let a = enqueue_approved(&r, "a").await;
    let b = r
        .outbox
        .enqueue(request(Identity::Owner, true, "b"))
        .await
        .unwrap();
    // Status whitelist: an unknown status is refused, and on a confirmed row it would need the lock anyway.
    let e = exec(
        &r.outbox,
        "UPDATE outbox SET status = 'sendingish' WHERE id = ?1",
        &a.outbox_id,
    )
    .await
    .unwrap_err();
    assert!(e.to_string().contains("outbox:"), "{e}");
    // Approved text cannot be swapped without the edit path (version bump + lock cleared).
    for sql in [
        "UPDATE outbox SET body = '换了' WHERE id = ?1",
        "UPDATE outbox SET body = '换了', content_hash = 'h2', approved_hash = 'h2' WHERE id = ?1",
        "UPDATE outbox SET body = '换了', approved_hash = NULL WHERE id = ?1",
    ] {
        let e = exec(&r.outbox, sql, &a.outbox_id).await.unwrap_err();
        assert!(e.to_string().contains("outbox:"), "{sql}: {e}");
    }
    // Confirmation cannot be dropped, on an approved row or a pending one.
    for id in [&a.outbox_id, &b.outbox_id] {
        let e = exec(
            &r.outbox,
            "UPDATE outbox SET confirm_required = 0 WHERE id = ?1",
            id,
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("fixed once queued"), "{e}");
    }
    // Row b borrowing row a's approved card (applied approve, matching version) is refused: the card
    // must be b's own, of kind send, approved, on b's version.
    let a_ap = a.approval_id.clone().unwrap();
    let b_id = b.outbox_id.clone();
    let e = r
        .outbox
        .store()
        .write(move |tx| {
            Ok::<_, StoreError>(tx.execute(
                "UPDATE outbox SET approval_id = ?2, approved_hash = content_hash, status = 'approved'
                 WHERE id = ?1",
                params![b_id, a_ap],
            )?)
        })
        .await
        .unwrap_err();
    assert!(e.to_string().contains("needs an applied approval"), "{e}");
    // A superseded card no longer carries the lock even though its approve click was applied.
    let ed = r
        .outbox
        .edit(&a.outbox_id, "a2".into(), EditBy::Agent, None)
        .await
        .unwrap();
    let a_old = a.approval_id.clone().unwrap();
    let a_id = a.outbox_id.clone();
    let e = r
        .outbox
        .store()
        .write(move |tx| {
            Ok::<_, StoreError>(tx.execute(
                "UPDATE outbox SET approval_id = ?2, draft_version = 1, status = 'approved',
                        approved_hash = content_hash
                 WHERE id = ?1",
                params![a_id, a_old],
            )?)
        })
        .await
        .unwrap_err();
    assert!(e.to_string().contains("outbox:"), "{e}");
    assert!(ed.approval_id.is_some());
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
}

/// Round 3 #6: v2 must not reuse v1's channel key (Feishu would drop it as a repeat); retries of one
/// version keep one key.
#[tokio::test]
async fn each_draft_version_gets_its_own_channel_key() {
    let r = rig().await;
    let rec = r
        .outbox
        .enqueue(request(Identity::Bot, false, "v1"))
        .await
        .unwrap();
    r.transport
        .push(Err(SendError::Permanent("chat not found".into())));
    r.sender.pass().await.unwrap();
    assert_eq!(status(&r.outbox, &rec.outbox_id), "failed");
    r.outbox
        .edit(&rec.outbox_id, "v2".into(), EditBy::Agent, None)
        .await
        .unwrap();
    r.transport
        .push(Err(SendError::Permanent("chat not found".into())));
    r.sender.pass().await.unwrap();
    r.outbox
        .retry(&rec.outbox_id, Some(2), false)
        .await
        .unwrap();
    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
    let keys: Vec<String> = r
        .transport
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|m| m.idem_key.clone())
        .collect();
    assert_eq!(keys.len(), 3);
    assert_ne!(keys[0], keys[1], "v2 has its own key");
    assert_eq!(keys[1], keys[2], "a retry of v2 keeps v2's key");
    assert_eq!(keys[0], channel_idem_key(&rec.outbox_id, 1));
    assert!(keys.iter().all(|k| k.len() <= CHANNEL_IDEM_MAX));
    let long = format!("mcp:{}", "f".repeat(46));
    assert!(channel_idem_key(&long, 7).len() <= CHANNEL_IDEM_MAX);
    assert_ne!(channel_idem_key(&long, 2), channel_idem_key(&long, 3));
}

/// Retry × unknown on a confirmed row: refused without the owner's check, then back to `approved` with
/// the same channel key (the channel dedups if the first try did land).
#[tokio::test]
async fn an_unknown_confirmed_row_goes_back_only_after_the_owner_checked() {
    let r = rig().await;
    let rec = enqueue_approved(&r, "可能已发").await;
    r.transport
        .push(Err(SendError::Unknown("timed out".into())));
    assert_eq!(r.sender.pass().await.unwrap().unknown, 1);
    assert!(matches!(
        r.outbox.retry(&rec.outbox_id, Some(1), false).await,
        Err(OutboxError::Invalid(_))
    ));
    assert_eq!(status(&r.outbox, &rec.outbox_id), "unknown");
    assert_eq!(
        r.outbox.retry(&rec.outbox_id, Some(1), true).await.unwrap(),
        OutboxStatus::Approved
    );
    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
    let sent = r.transport.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].idem_key, sent[1].idem_key);
}

// ------------------------------------------------------------------ round 4 (#364)

/// Regression (round 4 N1): `OutboxPort::enqueue_tx` forces confirmation for `OutboxTarget::Name`
/// even when the caller passes `Identity::Bot` and `confirm_required: false` (#357 `bfabbbd`).
#[tokio::test]
async fn bot_name_target_always_requires_confirmation_n1() {
    use ut_protocol::api::types::{LaneId, OriginKind, RunId};
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_fake_n1', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0, 0)",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let req = EnqueueOutboxRequest {
        project_id: None,
        origin_lane: LaneId(LANE.into()),
        origin_run: RunId("r_fake_n1".into()),
        origin_kind: OriginKind::Owner,
        origin_label: "owner@client".into(),
        outbound_id: None,
        channel: ChannelKind::FeishuChat,
        target: OutboxTarget::Name("全员群".into()),
        identity: Identity::Bot,
        confirm_required: false,
        body: "机器人按名字发".into(),
        meta: OutboxMeta::default(),
        send_by: None,
        idem_key: "mcp:n1-bot-name".into(),
    };
    let ob = r.outbox.clone();
    let res = r
        .outbox
        .store()
        .write(move |tx| ob.enqueue_tx(tx, req))
        .await
        .unwrap();
    assert!(
        res.confirm_required,
        "OutboxTarget::Name must force confirm_required = true"
    );
    let ap_id = res
        .approval_id
        .as_ref()
        .expect("an approval card must be created for Name targets");
    let card_status: String = one(
        &r.outbox,
        "SELECT status FROM approvals WHERE id = ?1",
        &ap_id.0,
    );
    assert_eq!(card_status, "pending");
    let confirm: i64 = one(
        &r.outbox,
        "SELECT confirm_required FROM outbox WHERE id = ?1",
        &res.outbox_id.0,
    );
    assert_eq!(confirm, 1);
    assert_eq!(
        r.sender.pass().await.unwrap().sent,
        0,
        "must not send without approval"
    );
}

/// Regression (round 4 N2): `resolve_target_display` prefers the live name in `names`, shows
/// `实时名（绑定名）` when `project_bindings` differs, falls back to `project_bindings` when
/// `names` is absent, and checks `project_bindings` even when `project_id` is `None`.
#[tokio::test]
async fn renamed_group_shows_live_name_and_binding_fallback_works_without_project_id_n2() {
    use ut_protocol::api::types::{LaneId, OriginKind, RunId};
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_fake_n2', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0, 0);
                 INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                 VALUES ('proj_alpha', 'chat', '旧项目群', 'oc_fake_group', 100),
                        ('proj_alpha', 'chat', '仅绑定群', 'oc_fake_bound_only', 100);",
            )?;
            // Group was renamed on Feishu so `names` now has the new live name.
            crate::feishu::ingest::upsert_name(tx, "chat", GROUP, "新项目大群", 200)?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // 1. With project_id: live name comes first, bound name alongside.
    let mut q = request(Identity::Owner, true, "群改名后发消息");
    q.project_id = Some("proj_alpha".into());
    let rec = r.outbox.enqueue(q).await.unwrap();
    let title: String = one(
        &r.outbox,
        "SELECT title FROM approvals WHERE id = ?1",
        rec.approval_id.as_deref().unwrap(),
    );
    assert_eq!(title, "以你的名义发到群「新项目大群（旧项目群）」");

    // 2. Without project_id: still consults project_bindings and shows live + bound.
    let rec_none = r
        .outbox
        .enqueue(request(Identity::Owner, true, "无项目发改名群"))
        .await
        .unwrap();
    let title_none: String = one(
        &r.outbox,
        "SELECT title FROM approvals WHERE id = ?1",
        rec_none.approval_id.as_deref().unwrap(),
    );
    assert_eq!(title_none, "以你的名义发到群「新项目大群（旧项目群）」");

    // 3. When `names` matches the binding name, no duplicate parentheses.
    r.outbox
        .store()
        .write(|tx| {
            crate::feishu::ingest::upsert_name(tx, "chat", GROUP, "旧项目群", 300)?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let mut q_same = request(Identity::Owner, true, "同名不重复");
    q_same.project_id = Some("proj_alpha".into());
    let rec_same = r.outbox.enqueue(q_same).await.unwrap();
    let title_same: String = one(
        &r.outbox,
        "SELECT title FROM approvals WHERE id = ?1",
        rec_same.approval_id.as_deref().unwrap(),
    );
    assert_eq!(title_same, "以你的名义发到群「旧项目群」");

    // 4. When `names` has no entry and `project_id = None`, `OutboxTarget::Name` resolved via
    // `project_bindings` falls back to `project_bindings` symmetrically.
    let port_req = EnqueueOutboxRequest {
        project_id: None,
        origin_lane: LaneId(LANE.into()),
        origin_run: RunId("r_fake_n2".into()),
        origin_kind: OriginKind::Owner,
        origin_label: "owner@client".into(),
        outbound_id: None,
        channel: ChannelKind::FeishuChat,
        target: OutboxTarget::Name("仅绑定群".into()),
        identity: Identity::Owner,
        confirm_required: true,
        body: "发给仅在绑定表里的群".into(),
        meta: OutboxMeta::default(),
        send_by: None,
        idem_key: "mcp:n2-bound-only".into(),
    };
    let ob = r.outbox.clone();
    let res = r
        .outbox
        .store()
        .write(move |tx| ob.enqueue_tx(tx, port_req))
        .await
        .unwrap();
    let title_bound: String = one(
        &r.outbox,
        "SELECT title FROM approvals WHERE id = ?1",
        &res.approval_id.unwrap().0,
    );
    assert_eq!(title_bound, "以你的名义发到群「仅绑定群」");
}

// ------------------------------------------------------------------ round 5 (#364)

/// Regression (round 5 F5-1): non-email channels refuse `meta.subject` and non-empty `meta.cc` in
/// both `outbox::validate` and `EnqueueOutboxRequest::validate`, so the card never displays a
/// subject or cc that the channel does not send.
#[tokio::test]
async fn non_email_channels_refuse_subject_and_cc_f5_1() {
    use ut_protocol::api::types::{LaneId, OriginKind, RunId};
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_fake_f5_1', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0, 0)",
                [],
            )?;
            crate::feishu::ingest::upsert_name(tx, "person", "ou_fake_peer", "小王", tx.now())?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let non_email = [
        (
            ChannelKind::FeishuChat,
            GROUP,
            OutboxTarget::Ref(GROUP.into()),
        ),
        (
            ChannelKind::FeishuDm,
            "ou_fake_peer",
            OutboxTarget::Ref("ou_fake_peer".into()),
        ),
        (
            ChannelKind::GithubComment,
            "org/repo#1",
            OutboxTarget::Ref("org/repo#1".into()),
        ),
        (
            ChannelKind::GitlabComment,
            "org/repo#2",
            OutboxTarget::Ref("org/repo#2".into()),
        ),
    ];

    for (channel, target_ref, target) in non_email {
        for (label, meta) in [
            (
                "subject",
                OutboxMeta {
                    subject: Some("周报标题".into()),
                    ..OutboxMeta::default()
                },
            ),
            (
                "empty-subject",
                OutboxMeta {
                    subject: Some(String::new()),
                    ..OutboxMeta::default()
                },
            ),
            (
                "cc",
                OutboxMeta {
                    cc: vec!["alice@localhost".into()],
                    ..OutboxMeta::default()
                },
            ),
        ] {
            let mut q = request(Identity::Owner, true, "正文内容");
            q.channel = channel;
            q.target_ref = target_ref.into();
            q.meta = meta.clone();
            let err = r.outbox.enqueue(q).await.unwrap_err();
            assert!(
                matches!(err, OutboxError::Invalid(_)),
                "{channel:?} + {label}: expected Invalid from Outbox::enqueue, got {err:?}"
            );

            let port_req = EnqueueOutboxRequest {
                project_id: None,
                origin_lane: LaneId(LANE.into()),
                origin_run: RunId("r_fake_f5_1".into()),
                origin_kind: OriginKind::Owner,
                origin_label: "owner@client".into(),
                outbound_id: None,
                channel,
                target: target.clone(),
                identity: Identity::Owner,
                confirm_required: true,
                body: "正文内容".into(),
                meta,
                send_by: None,
                idem_key: format!("mcp:f5-1-{channel:?}-{label}"),
            };
            assert!(
                matches!(port_req.validate(), Err(OutboxPortError::Invalid(_))),
                "{channel:?} + {label}: expected Invalid from EnqueueOutboxRequest::validate"
            );
            let ob = r.outbox.clone();
            let res = r
                .outbox
                .store()
                .write(move |tx| ob.enqueue_tx(tx, port_req))
                .await;
            assert!(
                matches!(res, Err(OutboxPortError::Invalid(_))),
                "{channel:?} + {label}: expected Invalid from OutboxPort::enqueue_tx"
            );
        }
    }

    // Email still accepts subject + cc and renders both on the approval card.
    let mut email = request(Identity::Owner, true, "邮件正文");
    email.channel = ChannelKind::Email;
    email.target_ref = "bob@localhost".into();
    email.meta.subject = Some("周报标题".into());
    email.meta.cc = vec!["alice@localhost".into()];
    let rec = r.outbox.enqueue(email).await.unwrap();
    let detail: String = one(
        &r.outbox,
        "SELECT detail FROM approvals WHERE id = ?1",
        rec.approval_id.as_deref().unwrap(),
    );
    assert!(detail.contains("主题：周报标题"), "{detail}");
    assert!(detail.contains("抄送：alice@localhost"), "{detail}");

    let email_port = EnqueueOutboxRequest {
        project_id: None,
        origin_lane: LaneId(LANE.into()),
        origin_run: RunId("r_fake_f5_1".into()),
        origin_kind: OriginKind::Owner,
        origin_label: "owner@client".into(),
        outbound_id: None,
        channel: ChannelKind::Email,
        target: OutboxTarget::Ref("bob@localhost".into()),
        identity: Identity::Owner,
        confirm_required: true,
        body: "邮件正文".into(),
        meta: OutboxMeta {
            subject: Some("周报标题".into()),
            cc: vec!["alice@localhost".into()],
            ..OutboxMeta::default()
        },
        send_by: None,
        idem_key: "mcp:f5-1-email-ok".into(),
    };
    email_port.validate().unwrap();
}

/// Regression (round 5 F5-2): display names are trimmed consistently in `upsert_name`,
/// `refs_named`, `resolve_target_display` and `port::resolve_target` so names differing only by
/// surrounding whitespace are rejected as ambiguous and padded names still resolve cleanly.
#[tokio::test]
async fn display_name_whitespace_is_normalized_for_storage_ambiguity_and_lookup_f5_2() {
    use ut_protocol::api::types::{LaneId, OriginKind, RunId};
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            let now = tx.now();
            tx.execute_batch(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_fake_f5_2', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0, 0);
                 -- A binding with a trailing space that collides with `全员群` in `names`.
                 INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                 VALUES ('proj_ws', 'chat', '全员群 ', 'oc_fake_twin_space', 100),
                        ('proj_ws', 'chat', '  研发群\t', 'oc_fake_rd', 100);",
            )?;
            // `upsert_name` trims before storing; whitespace-only names are ignored.
            crate::feishu::ingest::upsert_name(tx, "chat", "oc_fake_spaced", "  项目群  ", now)?;
            crate::feishu::ingest::upsert_name(tx, "chat", "oc_fake_blank", "   \t ", now)?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // 1. `upsert_name` stored the trimmed name and skipped the whitespace-only one.
    let stored: String = one(
        &r.outbox,
        "SELECT display FROM names WHERE kind = 'chat' AND ref = ?1",
        "oc_fake_spaced",
    );
    assert_eq!(stored, "项目群");
    let blank_count: i64 = one(
        &r.outbox,
        "SELECT count(*) FROM names WHERE kind = 'chat' AND ref = ?1",
        "oc_fake_blank",
    );
    assert_eq!(blank_count, 0);

    // 2. 「全员群」and「全员群 」are treated as duplicates and rejected on both direct and Name paths.
    for target_ref in [OTHER_GROUP, "oc_fake_twin_space"] {
        let mut q = request(Identity::Owner, true, "重名测试");
        q.target_ref = target_ref.into();
        let err = r.outbox.enqueue(q).await.unwrap_err();
        assert!(
            err.to_string().contains("more than one chat"),
            "{target_ref}: {err}"
        );
    }
    for name in ["全员群", "全员群 ", " 全员群 "] {
        let port_req = EnqueueOutboxRequest {
            project_id: None,
            origin_lane: LaneId(LANE.into()),
            origin_run: RunId("r_fake_f5_2".into()),
            origin_kind: OriginKind::Owner,
            origin_label: "owner@client".into(),
            outbound_id: None,
            channel: ChannelKind::FeishuChat,
            target: OutboxTarget::Name(name.into()),
            identity: Identity::Owner,
            confirm_required: true,
            body: "重名测试".into(),
            meta: OutboxMeta::default(),
            send_by: None,
            idem_key: format!("mcp:f5-2-ambig-{}", name.len()),
        };
        let ob = r.outbox.clone();
        let err = r
            .outbox
            .store()
            .write(move |tx| ob.enqueue_tx(tx, port_req))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("names several chats"),
            "{name:?}: {err}"
        );
    }

    // 3. Padded names in `names` or `project_bindings` still resolve by name (padded or not) and
    // display trimmed on the card.
    for (idx, (lookup, expected_title)) in [
        ("  项目群 ", "以你的名义发到群「项目群」"),
        ("研发群", "以你的名义发到群「研发群」"),
        (" 研发群 ", "以你的名义发到群「研发群」"),
    ]
    .into_iter()
    .enumerate()
    {
        let port_req = EnqueueOutboxRequest {
            project_id: None,
            origin_lane: LaneId(LANE.into()),
            origin_run: RunId("r_fake_f5_2".into()),
            origin_kind: OriginKind::Owner,
            origin_label: "owner@client".into(),
            outbound_id: None,
            channel: ChannelKind::FeishuChat,
            target: OutboxTarget::Name(lookup.into()),
            identity: Identity::Owner,
            confirm_required: true,
            body: "带空格名字解析".into(),
            meta: OutboxMeta::default(),
            send_by: None,
            idem_key: format!("mcp:f5-2-ok-{idx}"),
        };
        let ob = r.outbox.clone();
        let res = r
            .outbox
            .store()
            .write(move |tx| ob.enqueue_tx(tx, port_req))
            .await
            .unwrap();
        let title: String = one(
            &r.outbox,
            "SELECT title FROM approvals WHERE id = ?1",
            &res.approval_id.unwrap().0,
        );
        assert_eq!(title, expected_title);
    }
}

#[tokio::test]
async fn a_click_that_failed_after_the_ack_shows_the_card_again_with_a_note() {
    use crate::feishu::ingest::{CardActionSink, LateCard};
    let r = rig().await;
    let (_poster, cards) = card_rig(&r);
    let a = r
        .outbox
        .enqueue(request(Identity::Owner, true, "hi"))
        .await
        .unwrap();
    cards.sync().await.unwrap();
    let value = json!({ "ut": "ut_approval", "ap": a.approval_id.clone().unwrap(), "v": 1, "d": "approve" });
    let (_h, act) = card_click("ev_1", OWNER, "om_card_1", value.clone());
    let LateCard::Show(card) = cards.late_card(&act, true).await else {
        panic!("our own card message gets the note");
    };
    let card = card.to_string();
    assert!(card.contains("没处理成功，请再点一次"), "{card}");
    // Still pending: the buttons are there to click again.
    assert!(card.contains("批准并发出"), "{card}");
    // Round 3 #13: the same button value from another message is not ours to overwrite.
    let (_h, act) = card_click("ev_2", OWNER, "om_someone_elses", value);
    assert_eq!(cards.late_card(&act, true).await, LateCard::Leave);
}

/// Round 3 #12: a late success re-renders the card from the store, not from the (possibly stale) response.
#[tokio::test]
async fn a_late_success_shows_the_card_as_stored_now() {
    use crate::feishu::ingest::{CardActionSink, LateCard};
    let r = rig().await;
    let (_poster, cards) = card_rig(&r);
    let a = r
        .outbox
        .enqueue(request(Identity::Owner, true, "第一版"))
        .await
        .unwrap();
    cards.sync().await.unwrap();
    let ap1 = a.approval_id.clone().unwrap();
    // Approve-with-edit from the desktop moved the message to the new card in the meantime.
    r.outbox
        .decide(click(
            &ap1,
            "k-edit",
            1,
            Decision::Approve {
                text: Some("第二版".into()),
            },
        ))
        .await
        .unwrap();
    let value = json!({ "ut": "ut_approval", "ap": ap1, "v": 1, "d": "approve" });
    let (_h, act) = card_click("ev_1", OWNER, "om_card_1", value);
    let LateCard::Show(card) = cards.late_card(&act, false).await else {
        panic!("the message now belongs to the card that replaced the clicked one");
    };
    let card = card.to_string();
    assert!(
        card.contains("第二版") && !card.contains("第一版"),
        "{card}"
    );
    assert!(!card.contains("批准并发出"), "decided: no buttons: {card}");
}

/// Follow-up (item 5a): non-Feishu channels (`email`, `github_comment`, `gitlab_comment`) reject
/// bare internal ids and `<at>` tags in `target_ref`, and trim `target_ref` before hashing and
/// storing so `outbox.target_ref`, `outbox.target_display`, and `content_hash` agree.
#[tokio::test]
async fn non_feishu_target_ref_runs_check_text_and_trims_before_insert() {
    use ut_protocol::api::types::{LaneId, OriginKind, RunId};
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_fake_nonfs', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0, 0)",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let non_feishu = [
        (
            ChannelKind::Email,
            Identity::Owner,
            "  bob@localhost  ",
            "bob@localhost",
        ),
        (
            ChannelKind::GithubComment,
            Identity::Bot,
            "  demo-org/demo#42\t",
            "demo-org/demo#42",
        ),
        (
            ChannelKind::GitlabComment,
            Identity::Bot,
            " gitlab.com/team/app#7 ",
            "gitlab.com/team/app#7",
        ),
    ];

    for (channel, identity, padded, trimmed) in non_feishu {
        // 1. Bare internal IDs, `<at>` tags, and control characters in `target_ref` are rejected on
        // both direct and port paths (including `OutboxTarget::Name`).
        for bad_target in [
            "ou_0123456789abcdef",
            "oc_0123456789abcdef@localhost",
            "demo/repo#1 om_0123456789abcdef",
            "<at user_id=\"all\">所有人</at>",
            "bob+<AT>@localhost",
            "bob@localhost\r\nBcc: evil@localhost",
            "bob@localhost\n",
            "demo/repo#1\x00extra",
        ] {
            let mut q = request(identity, true, "正文");
            q.channel = channel;
            q.target_ref = bad_target.into();
            let err = r.outbox.enqueue(q).await.unwrap_err();
            assert!(
                matches!(err, OutboxError::Invalid(_)),
                "{channel:?} + {bad_target:?}: {err}"
            );

            for target_kind in [
                OutboxTarget::Ref(bad_target.into()),
                OutboxTarget::Name(bad_target.into()),
            ] {
                let is_name = matches!(target_kind, OutboxTarget::Name(_));
                let port_req = EnqueueOutboxRequest {
                    project_id: None,
                    origin_lane: LaneId(LANE.into()),
                    origin_run: RunId("r_fake_nonfs".into()),
                    origin_kind: OriginKind::Owner,
                    origin_label: "owner@client".into(),
                    outbound_id: None,
                    channel,
                    target: target_kind,
                    identity,
                    confirm_required: true,
                    body: "正文".into(),
                    meta: OutboxMeta::default(),
                    send_by: None,
                    idem_key: format!("mcp:bad-{}-{is_name}-{:?}", bad_target.len(), channel),
                };
                let ob = r.outbox.clone();
                let err = r
                    .outbox
                    .store()
                    .write(move |tx| ob.enqueue_tx(tx, port_req))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(err, OutboxPortError::Invalid(_)),
                    "{channel:?} + {bad_target:?} (name={is_name}) via port: {err}"
                );
            }
        }

        // 2. Surrounding whitespace is trimmed before insert and before computing content_hash.
        let mut q = request(identity, true, "正文");
        q.channel = channel;
        q.target_ref = padded.into();
        let rec = r.outbox.enqueue(q).await.unwrap();
        let (stored_ref, stored_display, stored_hash): (String, String, String) = r
            .outbox
            .store()
            .read({
                let id = rec.outbox_id.clone();
                move |c| {
                    Ok::<_, StoreError>(c.query_row(
                        "SELECT target_ref, target_display, content_hash FROM outbox WHERE id = ?1",
                        [id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )?)
                }
            })
            .await
            .unwrap();
        assert_eq!(stored_ref, trimmed);
        assert_eq!(stored_display, trimmed);
        assert_eq!(
            stored_hash,
            content_hash(
                identity,
                channel,
                trimmed,
                trimmed,
                &OutboxMeta::default(),
                "正文"
            )
        );
    }

    // L4: email subject and cc also reject control characters.
    let mut bad_subj = request(Identity::Owner, true, "正文");
    bad_subj.channel = ChannelKind::Email;
    bad_subj.target_ref = "bob@localhost".into();
    bad_subj.meta.subject = Some("Hello\r\nBcc: evil@localhost".into());
    assert!(matches!(
        r.outbox.enqueue(bad_subj).await.unwrap_err(),
        OutboxError::Invalid(_)
    ));

    let mut bad_cc = request(Identity::Owner, true, "正文");
    bad_cc.channel = ChannelKind::Email;
    bad_cc.target_ref = "bob@localhost".into();
    bad_cc.meta.cc = vec!["cc@localhost\nX-Injected: 1".into()];
    assert!(matches!(
        r.outbox.enqueue(bad_cc).await.unwrap_err(),
        OutboxError::Invalid(_)
    ));
}

/// Follow-up (item 1): Feishu approval path wires `confirm_outbound` for `outbound_relaxation`
/// glance cards, including `push_pending` for `kind='glance'`, safe default until confirmed,
/// `Stale { superseded_by: Some(_) }` and `Stale { superseded_by: None }` handling + `cards_changed()`,
/// and confirmation hash covering bound ref and `sources[]` repo.
#[tokio::test]
async fn feishu_glance_card_wires_confirm_outbound_and_handles_stale() {
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::feishu::ingest::CardActionSink;
    use crate::mcp::{IssueTokenRequest, SecretRegistry, TokenAuthority, TokenSigner, UntreadMcp};
    use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, RunId};
    use ut_protocol::node::McpCall;

    let r = rig().await;
    let (poster, cards) = card_rig(&r);

    let yaml = r#"
version: 1
name: Demo
sources:
  - kind: github
    id: gh
    repo: demo-org/demo
outbound:
  - as: bot
    id: demo-bot
    channel: { kind: feishu_chat, chat: A 项目群 }
    confirm: false
  - as: bot
    id: gh-bot
    channel: { kind: github_comment, source: gh }
    confirm: false
"#;
    let parsed = crate::config::project::parse_project(yaml).unwrap();
    let config_json = serde_json::to_string(&parsed.file).unwrap();
    r.outbox
        .store()
        .write({
            let config_json = config_json.clone();
            move |tx| {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
                     VALUES ('pj_w', 'demo', 'Demo', '/demo', ?1, 0, 0)",
                    [config_json],
                )?;
                tx.execute(
                    "UPDATE lanes SET project_id = 'pj_w' WHERE id = ?1",
                    [LANE],
                )?;
                tx.execute(
                    "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                     VALUES ('pj_w', 'chat', ?1, ?2, 0)",
                    params![GROUP_NAME, GROUP],
                )?;
                tx.execute(
                    "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                     VALUES ('r_wire', ?1, 1, 'job', 'job@workbench', 'main', '{}', 'running', 0, 0)",
                    [LANE],
                )?;
                Ok::<_, StoreError>(())
            }
        })
        .await
        .unwrap();

    let node_id = DeviceId("nd_fake".into());
    let tokens = TokenAuthority::new(r.outbox.store().clone(), TokenSigner::from_key([0x55; 32]));
    let issued = tokens
        .issue(IssueTokenRequest {
            lane: LaneId(LANE.into()),
            run_id: RunId("r_wire".into()),
            origin_kind: OriginKind::Job,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node_id.clone(),
            ttl_ms: None,
        })
        .await
        .unwrap();
    let mcp = UntreadMcp::new(
        r.outbox.store().clone(),
        tokens,
        RolesHandle::fixed(RoleTable::defaults()),
        Arc::new(r.outbox.clone()),
        Arc::new(SecretRegistry::new()),
    );

    let send_demo = |body: &str| {
        let mcp = mcp.clone();
        let tok = issued.token.clone();
        let node = node_id.clone();
        let body = body.to_owned();
        async move {
            mcp.handle_node_call(
                &node,
                McpCall {
                    call_id: format!("c-demo-{}", fastrand::u32(..)),
                    token: tok,
                    tool: "untread.send".into(),
                    args: json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "body": body }),
                },
            )
            .await
        }
    };

    // 1. Safe default: unconfirmed relaxation still asks and raises a pending glance card.
    let res = send_demo("first").await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.result["confirm_required"], json!(true));

    // `push_pending` posts BOTH the send card and the glance card.
    assert_eq!(cards.push_pending().await.unwrap(), 2);
    let (glance_id, glance_msg): (String, String) = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id, card_msg_ref FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    let posted = poster.posted.lock().unwrap().clone();
    let glance_card_json = posted
        .iter()
        .find(|c| c.to_string().contains("允许免确认"))
        .expect("glance card posted with approve label")
        .to_string();
    assert!(
        !glance_card_json.contains("\"spec_hash\""),
        "glance card renders human-readable text, not raw metadata JSON: {glance_card_json}"
    );
    assert!(
        !contains_internal_id(&glance_card_json),
        "M1: glance card must never contain raw internal ids: {glance_card_json}"
    );
    let raw_detail: String = one(
        &r.outbox,
        "SELECT detail FROM approvals WHERE id = ?1",
        &glance_id,
    );
    assert!(
        !contains_internal_id(&raw_detail),
        "M1: approvals.detail must never store raw internal ids: {raw_detail}"
    );
    let view = r
        .outbox
        .store()
        .read({
            let gid = glance_id.clone();
            move |c| Ok::<_, StoreError>(crate::api::views::approval(c, &gid)?)
        })
        .await
        .unwrap()
        .expect("approval view");
    assert!(
        !view.detail.contains("\"spec_hash\"") && !contains_internal_id(&view.detail),
        "M1: ApprovalView.detail must unwrap text and hide internal ids: {}",
        view.detail
    );

    // 2. Non-owner click on the glance card is refused and leaves relaxation unconfirmed.
    let approve_val = json!({ "ut": "ut_approval", "ap": glance_id, "v": 1, "d": "approve" });
    let (h, act) = card_click("ev_g_stranger", ALEX, &glance_msg, approve_val.clone());
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "error");
    assert_eq!(
        send_demo("still-asks").await.result["confirm_required"],
        json!(true)
    );

    // 3. Rebind `A 项目群` to a different internal ref behind the same display name -> clicking
    // approve on the old glance card hits `ConfirmOutcome::Stale { superseded_by: Some(new_id) }`,
    // supersedes the old card with `superseded_by` + `decided_at`, notifies `cards_changed()`,
    // and keeps the relaxation unconfirmed.
    r.outbox
        .store()
        .write(|tx| {
            tx.execute(
                "UPDATE project_bindings SET ref = ?1 WHERE project_id = 'pj_w' AND kind = 'chat' AND display = ?2",
                params![OTHER_GROUP, GROUP_NAME],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let signal = r.outbox.card_signal();
    let waiter = tokio::spawn(async move {
        signal.notified().await;
    });
    tokio::task::yield_now().await;
    let (h, act) = card_click("ev_g_stale_1", OWNER, &glance_msg, approve_val);
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "warning");
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .is_ok(),
        "Stale branch must call cards_changed()"
    );
    let (old_status, superseded_by, decided_at): (String, Option<String>, Option<i64>) = r
        .outbox
        .store()
        .read({
            let gid = glance_id.clone();
            move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT status, superseded_by, decided_at FROM approvals WHERE id = ?1",
                    [gid],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            }
        })
        .await
        .unwrap();
    assert_eq!(old_status, "superseded");
    let new_glance_id = superseded_by.expect("newer pending glance card id");
    assert!(decided_at.is_some());
    assert_eq!(
        send_demo("still-asks-after-stale").await.result["confirm_required"],
        json!(true)
    );

    // Sync posts the new glance card (`new_glance_id`), which must surface the live name `全员群（A 项目群）`
    // and never leak `oc_fake_all_hands`.
    cards.sync().await.unwrap();
    let new_glance_msg: String = one(
        &r.outbox,
        "SELECT card_msg_ref FROM approvals WHERE id = ?1",
        &new_glance_id,
    );
    let posted_after_rebind = poster.posted.lock().unwrap().last().unwrap().to_string();
    assert!(
        posted_after_rebind.contains("全员群（A 项目群）"),
        "M1: rebound glance card must show live name alongside bound name: {posted_after_rebind}"
    );
    assert!(
        !contains_internal_id(&posted_after_rebind),
        "M1: rebound glance card must never expose internal id: {posted_after_rebind}"
    );

    // 4. Tighten `demo-bot` to `confirm: true` -> clicking approve on `new_glance_id` hits
    // `ConfirmOutcome::Stale { superseded_by: None }`, marks it superseded with `superseded_by = NULL`
    // and `decided_at IS NOT NULL`, and notifies `cards_changed()`.
    let tightened_yaml = yaml.replace(
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: A 项目群 }\n    confirm: false",
        "    id: demo-bot\n    channel: { kind: feishu_chat, chat: A 项目群 }\n    confirm: true",
    );
    let tightened_json = serde_json::to_string(
        &crate::config::project::parse_project(&tightened_yaml)
            .unwrap()
            .file,
    )
    .unwrap();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE projects SET config_json = ?1 WHERE id = 'pj_w'",
                [tightened_json],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let signal = r.outbox.card_signal();
    let waiter = tokio::spawn(async move {
        signal.notified().await;
    });
    tokio::task::yield_now().await;
    let val2 = json!({ "ut": "ut_approval", "ap": new_glance_id, "v": 1, "d": "approve" });
    let (h, act) = card_click("ev_g_stale_none", OWNER, &new_glance_msg, val2);
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "warning");
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .is_ok(),
        "Stale(None) branch must also call cards_changed()"
    );
    let (st2, sup2, dec2): (String, Option<String>, Option<i64>) = r
        .outbox
        .store()
        .read({
            let gid = new_glance_id.clone();
            move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT status, superseded_by, decided_at FROM approvals WHERE id = ?1",
                    [gid],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            }
        })
        .await
        .unwrap();
    assert_eq!(st2, "superseded");
    assert_eq!(sup2, None);
    assert!(dec2.is_some());

    // 5. Restore original `confirm: false` and binding, raise a fresh glance card, approve via
    // Feishu -> `Confirmed`! Subsequent `untread.send` skips confirmation.
    r.outbox
        .store()
        .write({
            let config_json = config_json.clone();
            move |tx| {
                tx.execute(
                    "UPDATE projects SET config_json = ?1 WHERE id = 'pj_w'",
                    [config_json],
                )?;
                tx.execute(
                    "UPDATE project_bindings SET ref = ?1 WHERE project_id = 'pj_w' AND kind = 'chat' AND display = ?2",
                    params![GROUP, GROUP_NAME],
                )?;
                Ok::<_, StoreError>(())
            }
        })
        .await
        .unwrap();
    let res = send_demo("raise-fresh").await;
    assert_eq!(res.result["confirm_required"], json!(true));
    cards.sync().await.unwrap();
    let (fresh_id, fresh_msg): (String, String) = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id, card_msg_ref FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    let val3 = json!({ "ut": "ut_approval", "ap": fresh_id, "v": 1, "d": "approve" });
    let (h, act) = card_click("ev_g_confirm", OWNER, &fresh_msg, val3);
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "success");
    assert_eq!(
        one::<String>(
            &r.outbox,
            "SELECT status FROM approvals WHERE id = ?1",
            &fresh_id
        ),
        "approved"
    );
    let res = send_demo("after-confirm").await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.result["confirm_required"], json!(false));

    // 6. Changing a `sources[]` repo invalidates confirmation for `gh-bot` too.
    let gh_res = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-gh-1".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "github_comment", "outbound_id": "gh-bot", "target": "demo-org/demo#1", "body": "c" }),
            },
        )
        .await;
    assert_eq!(gh_res.result["confirm_required"], json!(true));
    cards.sync().await.unwrap();
    let (gh_gid, gh_msg): (String, String) = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id, card_msg_ref FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    let (h, act) = card_click(
        "ev_g_gh_ok",
        OWNER,
        &gh_msg,
        json!({ "ut": "ut_approval", "ap": gh_gid, "v": 1, "d": "approve" }),
    );
    assert_eq!(
        cards.on_card_action(h, act).await.unwrap().unwrap()["toast"]["type"],
        "success"
    );
    let gh_ok = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-gh-2".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "github_comment", "outbound_id": "gh-bot", "target": "demo-org/demo#2", "body": "c" }),
            },
        )
        .await;
    assert_eq!(gh_ok.result["confirm_required"], json!(false));

    let moved_repo_yaml = yaml.replace("repo: demo-org/demo", "repo: other-org/other");
    let moved_repo_json = serde_json::to_string(
        &crate::config::project::parse_project(&moved_repo_yaml)
            .unwrap()
            .file,
    )
    .unwrap();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE projects SET config_json = ?1 WHERE id = 'pj_w'",
                [moved_repo_json],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let gh_after_move = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-gh-3".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "github_comment", "outbound_id": "gh-bot", "target": "other-org/other#3", "body": "c" }),
            },
        )
        .await;
    assert_eq!(gh_after_move.result["confirm_required"], json!(true));
}

/// Regression (round-2 M1 + L2): glance cards resolve live display names from `names`, never emit
/// raw Feishu internal IDs (`oc_`/`ou_`) into card JSON / `approvals.detail` / `ApprovalView`,
/// invalidate the confirmation hash when the live group name changes, and stamp `decided_at` when
/// superseding an older (> 3 day) pending glance card so `ApprovalCards::sync()` refreshes it.
#[tokio::test]
async fn m1_l2_glance_live_name_rename_invalidates_and_old_superseded_card_syncs() {
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::mcp::{IssueTokenRequest, SecretRegistry, TokenAuthority, TokenSigner, UntreadMcp};
    use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, RunId};
    use ut_protocol::node::McpCall;

    let r = rig().await;
    let (poster, cards) = card_rig(&r);

    let yaml = r#"
version: 1
name: Demo
outbound:
  - as: bot
    id: demo-bot
    channel: { kind: feishu_chat, chat: A 项目群 }
    confirm: false
"#;
    let config_json =
        serde_json::to_string(&crate::config::project::parse_project(yaml).unwrap().file).unwrap();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
                 VALUES ('pj_m1', 'demo', 'Demo', '/demo', ?1, 0, 0)",
                [config_json],
            )?;
            tx.execute(
                "UPDATE lanes SET project_id = 'pj_m1' WHERE id = ?1",
                [LANE],
            )?;
            tx.execute(
                "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                 VALUES ('pj_m1', 'chat', ?1, ?2, 0)",
                params![GROUP_NAME, GROUP],
            )?;
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_m1', ?1, 1, 'job', 'job@workbench', 'main', '{}', 'running', 0, 0)",
                [LANE],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let node_id = DeviceId("nd_fake".into());
    let tokens = TokenAuthority::new(r.outbox.store().clone(), TokenSigner::from_key([0x66; 32]));
    let issued = tokens
        .issue(IssueTokenRequest {
            lane: LaneId(LANE.into()),
            run_id: RunId("r_m1".into()),
            origin_kind: OriginKind::Job,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node_id.clone(),
            ttl_ms: None,
        })
        .await
        .unwrap();
    let mcp = UntreadMcp::new(
        r.outbox.store().clone(),
        tokens,
        RolesHandle::fixed(RoleTable::defaults()),
        Arc::new(r.outbox.clone()),
        Arc::new(SecretRegistry::new()),
    );
    let send_demo = |body: &str, target: Option<&str>| {
        let mcp = mcp.clone();
        let tok = issued.token.clone();
        let node = node_id.clone();
        let mut args = json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "body": body });
        if let Some(t) = target {
            args["target"] = json!(t);
        }
        async move {
            mcp.handle_node_call(
                &node,
                McpCall {
                    call_id: format!("c-m1-{}", fastrand::u32(..)),
                    token: tok,
                    tool: "untread.send".into(),
                    args,
                },
            )
            .await
        }
    };

    // 1. Raise a pending glance card, backdate its `created_at` to > 3 days ago, and push it.
    let res = send_demo("first", None).await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.result["confirm_required"], json!(true));
    assert_eq!(cards.push_pending().await.unwrap(), 2);
    let old_glance_id: String = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    let five_days_ago = crate::store::now_ms() - 5 * 24 * 3600 * 1000;
    r.outbox
        .store()
        .write({
            let gid = old_glance_id.clone();
            move |tx| {
                tx.execute(
                    "UPDATE approvals SET created_at = ?2 WHERE id = ?1",
                    params![gid, five_days_ago],
                )?;
                Ok::<_, StoreError>(())
            }
        })
        .await
        .unwrap();

    // 2. Rename the group in `names` (same `oc_fake_group` ref!) -> triggers a new glance card
    // and supersedes the 5-day-old pending card WITH `decided_at` stamped so `sync()` updates it.
    r.outbox
        .store()
        .write(|tx| {
            let now = tx.now();
            crate::feishu::ingest::upsert_name(tx, "chat", GROUP, "全员广播群", now)?;
            Ok::<_, OutboxError>(())
        })
        .await
        .unwrap();
    let res2 = send_demo("after-rename", Some(GROUP_NAME)).await;
    assert!(res2.ok, "{res2:?}");
    assert_eq!(res2.result["confirm_required"], json!(true));

    let (old_status, old_decided_at): (String, Option<i64>) = r
        .outbox
        .store()
        .read({
            let gid = old_glance_id.clone();
            move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT status, decided_at FROM approvals WHERE id = ?1",
                    [gid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            }
        })
        .await
        .unwrap();
    assert_eq!(old_status, "superseded");
    assert!(
        old_decided_at.is_some(),
        "L2: superseding an older pending glance card must stamp decided_at"
    );

    let (_posted, updated) = cards.sync().await.unwrap();
    assert!(
        updated >= 1,
        "L2: sync() must refresh the 5-day-old superseded glance card in place"
    );
    let updated_cards = poster.updated.lock().unwrap().clone();
    assert!(
        updated_cards
            .iter()
            .any(|(_, c)| c.to_string().contains("配置已变动")),
        "old glance card must re-render as superseded: {updated_cards:?}"
    );

    // 3. The new glance card shows `全员广播群（A 项目群）`, hides `oc_fake_group`, and approving
    // it via desktop `Decision::Choose` confirms only the new live-name hash.
    let (new_gid, new_title, new_detail): (String, String, String) = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id, title, detail FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .await
        .unwrap();
    assert!(
        new_title.contains("全员广播群（A 项目群）"),
        "title={new_title}"
    );
    assert!(
        !contains_internal_id(&new_title) && !contains_internal_id(&new_detail),
        "M1: no internal id in title/detail: {new_title} / {new_detail}"
    );
    let posted_all = poster.posted.lock().unwrap().clone();
    for card in &posted_all {
        let s = card.to_string();
        assert!(
            !contains_internal_id(&s),
            "M1: posted card must never contain raw internal id: {s}"
        );
    }

    // Confirm under `全员广播群（A 项目群）`.
    let d_ok = r
        .outbox
        .decide(Click {
            approval_id: new_gid.clone(),
            surface: Surface::Desktop,
            actor_ref: "dev_desktop".into(),
            is_owner: true,
            event_key: "desktop:m1-approve".into(),
            draft_version: 1,
            decision: Decision::Choose {
                option: "approve".into(),
            },
        })
        .await
        .unwrap();
    assert_eq!(
        d_ok,
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            outbox: None,
        }
    );
    assert_eq!(
        send_demo("now-confirmed", None).await.result["confirm_required"],
        json!(false)
    );

    // 4. Rename the group AGAIN in `names` -> prior confirmation hash is immediately invalidated!
    r.outbox
        .store()
        .write(|tx| {
            let now = tx.now();
            crate::feishu::ingest::upsert_name(tx, "chat", GROUP, "对外公告群", now)?;
            Ok::<_, OutboxError>(())
        })
        .await
        .unwrap();
    let after_second_rename = send_demo("after-rename-2", None).await;
    assert!(after_second_rename.ok, "{after_second_rename:?}");
    assert_eq!(
        after_second_rename.result["confirm_required"],
        json!(true),
        "M1: renaming a group in `names` must invalidate the prior confirmation hash"
    );
}

/// Regression (round-2 M2 + L1): desktop client sends `Decision::Choose { option }` for
/// `ApprovalKind::Glance`. `outbound_relaxation` accepts `Choose("approve")` and `Choose("reject")`,
/// refuses unknown / non-approve options, and on EVERY glance card `Choose("reject")` or any
/// non-approve option can never count as `Approved`.
#[tokio::test]
async fn m2_l1_desktop_choose_on_glance_cards_maps_options_explicitly_and_never_misapproves() {
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::mcp::{IssueTokenRequest, SecretRegistry, TokenAuthority, TokenSigner, UntreadMcp};
    use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, RunId};
    use ut_protocol::node::McpCall;

    let r = rig().await;

    let yaml = r#"
version: 1
name: Demo
sources:
  - kind: github
    id: gh
    repo: demo-org/demo
outbound:
  - as: bot
    id: demo-bot
    channel: { kind: feishu_chat, chat: A 项目群 }
    confirm: false
  - as: bot
    id: gh-bot
    channel: { kind: github_comment, source: gh }
    confirm: false
"#;
    let config_json =
        serde_json::to_string(&crate::config::project::parse_project(yaml).unwrap().file).unwrap();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
                 VALUES ('pj_m2', 'demo', 'Demo', '/demo', ?1, 0, 0)",
                [config_json],
            )?;
            tx.execute(
                "UPDATE lanes SET project_id = 'pj_m2' WHERE id = ?1",
                [LANE],
            )?;
            tx.execute(
                "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                 VALUES ('pj_m2', 'chat', ?1, ?2, 0)",
                params![GROUP_NAME, GROUP],
            )?;
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_m2', ?1, 1, 'job', 'job@workbench', 'main', '{}', 'running', 0, 0)",
                [LANE],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let node_id = DeviceId("nd_fake".into());
    let tokens = TokenAuthority::new(r.outbox.store().clone(), TokenSigner::from_key([0x77; 32]));
    let issued = tokens
        .issue(IssueTokenRequest {
            lane: LaneId(LANE.into()),
            run_id: RunId("r_m2".into()),
            origin_kind: OriginKind::Job,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node_id.clone(),
            ttl_ms: None,
        })
        .await
        .unwrap();
    let mcp = UntreadMcp::new(
        r.outbox.store().clone(),
        tokens,
        RolesHandle::fixed(RoleTable::defaults()),
        Arc::new(r.outbox.clone()),
        Arc::new(SecretRegistry::new()),
    );
    let desktop_click = |ap_id: &str, key: &str, decision: Decision| Click {
        approval_id: ap_id.into(),
        surface: Surface::Desktop,
        actor_ref: "dev_desktop".into(),
        is_owner: true,
        event_key: key.into(),
        draft_version: 1,
        decision,
    };

    // 1. Raise outbound_relaxation glance card for `demo-bot`.
    let res = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-m2-1".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "body": "a" }),
            },
        )
        .await;
    assert!(res.ok, "{res:?}");
    let demo_gid: String = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();

    // Unknown option, Ack, and Reply are refused on outbound_relaxation.
    for (k, d) in [
        (
            "m2-unk",
            Decision::Choose {
                option: "bogus".into(),
            },
        ),
        ("m2-ack", Decision::Ack),
        ("m2-rep", Decision::Reply { text: "ok".into() }),
    ] {
        assert_eq!(
            r.outbox
                .decide(desktop_click(&demo_gid, k, d))
                .await
                .unwrap(),
            DecideOutcome::NotApplied(NotApplied::Unsupported),
            "{k}"
        );
    }

    // `Choose("reject")` rejects cleanly and does NOT confirm relaxation.
    assert_eq!(
        r.outbox
            .decide(desktop_click(
                &demo_gid,
                "m2-rej",
                Decision::Choose {
                    option: "reject".into(),
                },
            ))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Rejected,
            outbox: None,
        }
    );
    assert_eq!(
        one::<String>(
            &r.outbox,
            "SELECT status FROM approvals WHERE id = ?1",
            &demo_gid
        ),
        "rejected"
    );

    // L1: next send for the same rejected `spec_hash` still asks and does NOT re-raise the card.
    let res2 = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-m2-2".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "feishu_chat", "outbound_id": "demo-bot", "body": "b" }),
            },
        )
        .await;
    assert_eq!(res2.result["confirm_required"], json!(true));
    let pending_glance_count: i64 = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT COUNT(*) FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(pending_glance_count, 0);

    // 2. `Choose("approve")` on `gh-bot`'s outbound_relaxation card confirms it!
    let gh1 = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-m2-gh1".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "github_comment", "outbound_id": "gh-bot", "target": "demo-org/demo#1", "body": "c" }),
            },
        )
        .await;
    assert_eq!(gh1.result["confirm_required"], json!(true));
    let gh_gid: String = r
        .outbox
        .store()
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        r.outbox
            .decide(desktop_click(
                &gh_gid,
                "m2-gh-ok",
                Decision::Choose {
                    option: "approve".into(),
                },
            ))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            outbox: None,
        }
    );
    let gh2 = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-m2-gh2".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "github_comment", "outbound_id": "gh-bot", "target": "demo-org/demo#2", "body": "d" }),
            },
        )
        .await;
    assert_eq!(gh2.result["confirm_required"], json!(false));

    // 3. Generic (`GlancePayload::Other`) glance cards: `Choose("reject")` -> `Rejected` (NEVER
    // `Approved`), `Choose("ack")` / `Choose("unknown")` / `Decision::Ack` -> `Unsupported`, and
    // `Choose("allow_once")` -> `Approved`.
    let opts = serde_json::to_string(&[
        ApprovalOption {
            id: "allow_once".into(),
            label: "允许本次".into(),
            kind: ApprovalOptionKind::AllowOnce,
        },
        ApprovalOption {
            id: "reject".into(),
            label: "拒绝".into(),
            kind: ApprovalOptionKind::Reject,
        },
        ApprovalOption {
            id: "ack".into(),
            label: "知道了".into(),
            kind: ApprovalOptionKind::Ack,
        },
    ])
    .unwrap();
    r.outbox
        .store()
        .write({
            let opts = opts.clone();
            move |tx| {
                for id in ["ap_other_rej", "ap_other_allow"] {
                    tx.execute(
                        "INSERT INTO approvals(id, kind, status, origin_lane, title, detail, options_json, created_at)
                         VALUES (?1, 'glance', 'pending', ?2, '权限确认', '执行命令？', ?3, ?4)",
                        params![id, LANE, opts, tx.now()],
                    )?;
                }
                Ok::<_, StoreError>(())
            }
        })
        .await
        .unwrap();

    assert_eq!(
        r.outbox
            .decide(desktop_click(
                "ap_other_rej",
                "m2-other-unk",
                Decision::Choose {
                    option: "nope".into(),
                },
            ))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::Unsupported)
    );
    assert_eq!(
        r.outbox
            .decide(desktop_click(
                "ap_other_rej",
                "m2-other-ack",
                Decision::Choose {
                    option: "ack".into(),
                },
            ))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::Unsupported)
    );
    assert_eq!(
        r.outbox
            .decide(desktop_click(
                "ap_other_rej",
                "m2-other-dack",
                Decision::Ack
            ))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::Unsupported)
    );
    assert_eq!(
        r.outbox
            .decide(desktop_click(
                "ap_other_rej",
                "m2-other-rej",
                Decision::Choose {
                    option: "reject".into(),
                },
            ))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Rejected,
            outbox: None,
        }
    );
    assert_eq!(
        one::<String>(
            &r.outbox,
            "SELECT status FROM approvals WHERE id = ?1",
            "ap_other_rej"
        ),
        "rejected"
    );
    assert_eq!(
        r.outbox
            .decide(desktop_click(
                "ap_other_allow",
                "m2-other-allow",
                Decision::Choose {
                    option: "allow_once".into(),
                },
            ))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            outbox: None,
        }
    );
}

/// Regression (round-3 L1): generic `kind = 'glance'` cards (not `outbound_relaxation`) render
/// permission-option labels (`允许本次` / `拒绝`) and generic status/toast copy without hardcoding
/// 「免确认」, and `Decision::Approve` on `GlancePayload::Other` validates `options_json`.
#[tokio::test]
async fn r3_l1_generic_glance_card_uses_generic_copy_and_checks_approve_options() {
    use crate::feishu::ingest::CardActionSink;

    let r = rig().await;
    let (poster, cards) = card_rig(&r);

    let perm_opts = serde_json::to_string(&[
        ApprovalOption {
            id: "allow_once".into(),
            label: "允许本次".into(),
            kind: ApprovalOptionKind::AllowOnce,
        },
        ApprovalOption {
            id: "allow_class".into(),
            label: "本任务允许同类".into(),
            kind: ApprovalOptionKind::AllowClassInTask,
        },
        ApprovalOption {
            id: "reject".into(),
            label: "拒绝".into(),
            kind: ApprovalOptionKind::Reject,
        },
    ])
    .unwrap();
    let reject_only_opts = serde_json::to_string(&[
        ApprovalOption {
            id: "reject".into(),
            label: "拒绝".into(),
            kind: ApprovalOptionKind::Reject,
        },
        ApprovalOption {
            id: "ack".into(),
            label: "知道了".into(),
            kind: ApprovalOptionKind::Ack,
        },
    ])
    .unwrap();

    r.outbox
        .store()
        .write({
            let perm_opts = perm_opts.clone();
            let reject_only_opts = reject_only_opts.clone();
            move |tx| {
                for (id, opts) in [
                    ("ap_perm_ok", &perm_opts),
                    ("ap_perm_rej", &perm_opts),
                    ("ap_perm_no_approve", &reject_only_opts),
                ] {
                    tx.execute(
                        "INSERT INTO approvals(id, kind, status, origin_lane, title, detail, options_json, created_at)
                         VALUES (?1, 'glance', 'pending', ?2, '权限确认', '执行命令？', ?3, ?4)",
                        params![id, LANE, opts, tx.now()],
                    )?;
                }
                Ok::<_, StoreError>(())
            }
        })
        .await
        .unwrap();

    assert_eq!(cards.push_pending().await.unwrap(), 3);
    let posted = poster.posted.lock().unwrap().clone();
    let ok_card = posted[0].to_string();
    assert!(ok_card.contains("允许本次"), "{ok_card}");
    assert!(ok_card.contains("拒绝"), "{ok_card}");
    assert!(
        !ok_card.contains("免确认"),
        "generic glance card must not render outbound-relaxation copy: {ok_card}"
    );
    let no_approve_card = posted[2].to_string();
    assert!(
        !no_approve_card.contains("\"d\":\"approve\""),
        "generic glance card without approve option must omit approve button: {no_approve_card}"
    );

    // Click approve on `ap_perm_ok` -> generic toast ("已批准"), not "免确认已生效".
    let ok_msg = one::<String>(
        &r.outbox,
        "SELECT card_msg_ref FROM approvals WHERE id = ?1",
        "ap_perm_ok",
    );
    let (h_ok, a_ok) = card_click(
        "ev-r3-l1-ok",
        OWNER,
        &ok_msg,
        json!({ "ut": "ut_approval", "ap": "ap_perm_ok", "v": 1, "d": "approve" }),
    );
    let resp_ok = cards.on_card_action(h_ok, a_ok).await.unwrap().unwrap();
    assert_eq!(resp_ok["toast"]["content"], json!("已批准"));

    // Click reject on `ap_perm_rej` -> generic toast ("已拒绝") and status ("已拒绝").
    let rej_msg = one::<String>(
        &r.outbox,
        "SELECT card_msg_ref FROM approvals WHERE id = ?1",
        "ap_perm_rej",
    );
    let (h_rej, a_rej) = card_click(
        "ev-r3-l1-rej",
        OWNER,
        &rej_msg,
        json!({ "ut": "ut_approval", "ap": "ap_perm_rej", "v": 1, "d": "reject" }),
    );
    let resp_rej = cards.on_card_action(h_rej, a_rej).await.unwrap().unwrap();
    assert_eq!(resp_rej["toast"]["content"], json!("已拒绝"));
    let rej_card_str = resp_rej["card"]["data"].to_string();
    assert!(
        rej_card_str.contains("已拒绝") && !rej_card_str.contains("仍需确认"),
        "{rej_card_str}"
    );

    // Direct `Decision::Approve` on a `GlancePayload::Other` card without any approve-like option
    // in `options_json` must be refused as `Unsupported`.
    let res = r
        .outbox
        .decide(Click {
            approval_id: "ap_perm_no_approve".into(),
            surface: Surface::Desktop,
            actor_ref: OWNER.into(),
            is_owner: true,
            event_key: "r3-l1-no-approve".into(),
            draft_version: 1,
            decision: Decision::Approve { text: None },
        })
        .await
        .unwrap();
    assert_eq!(res, DecideOutcome::NotApplied(NotApplied::Unsupported));
}

/// Regression (round-3 L2):
/// 1. Rejecting a `confirm: false` relaxation on target A (`H1`), switching config to target B
///    (`H2`, still `confirm: false`, no send in between), and switching back to target A (`H1`)
///    resets the reject suppression so a subsequent send raises a fresh glance card.
/// 2. When a confirmed bot send (no new `approval_id`) runs `record_sighting` and supersedes a
///    stale pending glance card for another entry of the same project, `outbox.card_signal()` is
///    notified immediately.
#[tokio::test]
async fn r3_l2_reject_reset_across_target_roundtrip_and_sighting_wakes_card_signal() {
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::mcp::{IssueTokenRequest, SecretRegistry, TokenAuthority, TokenSigner, UntreadMcp};
    use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, ProjectId, RunId};
    use ut_protocol::node::McpCall;

    let r = rig().await;
    let store = r.outbox.store().clone();

    let yaml_a = r#"
version: 1
name: Demo
sources:
  - { kind: github, id: gh, repo: demo-org/demo }
outbound:
  - as: bot
    id: chat-bot
    confirm: false
    channel: { kind: feishu_chat, chat: "项目群A" }
  - as: bot
    id: gh-bot
    confirm: false
    channel: { kind: github_comment, source: gh }
"#;
    let yaml_b = yaml_a.replace("项目群A", "项目群B");
    let yaml_gh_changed = yaml_a.replace("demo-org/demo", "other-org/other");
    let parse_cfg = |y: &str| {
        let p = crate::config::project::parse_project(y).unwrap();
        serde_json::to_string(&p.file).unwrap()
    };

    let node_id = DeviceId("nd_r3_l2".into());
    store
        .write({
            let cfg_a = parse_cfg(yaml_a);
            move |tx| {
                let now = tx.now();
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
                     VALUES ('pj_r3_l2', 'demo', 'Demo', '/demo', ?1, ?2, ?2)",
                    params![cfg_a, now],
                )?;
                tx.execute(
                    "UPDATE lanes SET project_id = 'pj_r3_l2' WHERE id = ?1",
                    [LANE],
                )?;
                tx.execute(
                    "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                     VALUES ('pj_r3_l2', 'chat', '项目群A', 'oc_fake_r3_l2_a', ?1),
                            ('pj_r3_l2', 'chat', '项目群B', 'oc_fake_r3_l2_b', ?1)",
                    params![now],
                )?;
                tx.execute(
                    "INSERT INTO names(kind, ref, display, updated_at)
                     VALUES ('chat', 'oc_fake_r3_l2_a', '项目群A', ?1),
                            ('chat', 'oc_fake_r3_l2_b', '项目群B', ?1)",
                    params![now],
                )?;
                tx.execute(
                    "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                     VALUES ('run_r3_l2', ?1, 1, 'job', 'job@workbench', 'main', '{}', 'running', ?2, 0)",
                    params![LANE, now],
                )?;
                Ok::<_, StoreError>(())
            }
        })
        .await
        .unwrap();

    let tokens = TokenAuthority::new(store.clone(), TokenSigner::from_key([0x78; 32]));
    let issued = tokens
        .issue(IssueTokenRequest {
            lane: LaneId(LANE.into()),
            run_id: RunId("run_r3_l2".into()),
            origin_kind: OriginKind::Job,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node_id.clone(),
            ttl_ms: None,
        })
        .await
        .unwrap();
    let mcp = UntreadMcp::new(
        store.clone(),
        tokens,
        RolesHandle::fixed(RoleTable::defaults()),
        Arc::new(r.outbox.clone()),
        Arc::new(SecretRegistry::new()),
    );

    // Part 1: raise and reject glance card on `chat-bot` targeting 项目群A.
    let res1 = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-l2-1".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "feishu_chat", "outbound_id": "chat-bot", "body": "hi A" }),
            },
        )
        .await;
    assert!(res1.ok, "{res1:?}");
    assert_eq!(res1.result["confirm_required"], json!(true));
    let gid1: String = store
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        r.outbox
            .decide(Click {
                approval_id: gid1,
                surface: Surface::Desktop,
                actor_ref: OWNER.into(),
                is_owner: true,
                event_key: "r3-l2-rej-a".into(),
                draft_version: 1,
                decision: Decision::Reject { reason: None },
            })
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Rejected,
            outbox: None,
        }
    );

    // Config changes to 项目群B (still `confirm: false`) and reconciles (no send), then changes
    // back to 项目群A and reconciles (no send).
    for y in [yaml_b.as_str(), yaml_a] {
        let cfg = parse_cfg(y);
        store
            .write(move |tx| {
                tx.execute(
                    "UPDATE projects SET config_json = ?1 WHERE id = 'pj_r3_l2'",
                    params![cfg],
                )?;
                let _ = crate::mcp::reconcile_outbound_confirmations(
                    tx,
                    &ProjectId("pj_r3_l2".into()),
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    // Next send to 项目群A must raise a fresh glance card!
    let res2 = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-l2-2".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "feishu_chat", "outbound_id": "chat-bot", "body": "hi A2" }),
            },
        )
        .await;
    assert!(res2.ok, "{res2:?}");
    assert_eq!(res2.result["confirm_required"], json!(true));
    let gid2: String = store
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();

    // Part 2: approve `chat-bot` so future sends to it have `confirm_required = false` (no send
    // approval_id). Raise a pending glance card for `gh-bot`, then mutate `gh`'s repo directly
    // (simulating config edit before reconcile) so `chat-bot`'s confirmed send supersedes `gh-bot`'s
    // stale pending glance card via `record_sighting` -> must immediately wake `card_signal()`.
    assert_eq!(
        r.outbox
            .decide(Click {
                approval_id: gid2,
                surface: Surface::Desktop,
                actor_ref: OWNER.into(),
                is_owner: true,
                event_key: "r3-l2-app-a".into(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            })
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            outbox: None,
        }
    );
    let _ = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-l2-gh".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({
                    "channel": "github_comment",
                    "outbound_id": "gh-bot",
                    "target": "demo-org/demo#1",
                    "body": "comment"
                }),
            },
        )
        .await;
    let gh_gid: String = store
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT id FROM approvals WHERE kind = 'glance' AND status = 'pending'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();

    // Update `gh` repo without calling reconcile yet.
    let cfg_gh_changed = parse_cfg(&yaml_gh_changed);
    store
        .write(move |tx| {
            tx.execute(
                "UPDATE projects SET config_json = ?1 WHERE id = 'pj_r3_l2'",
                params![cfg_gh_changed],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // Arm card signal listener before the confirmed `chat-bot` send (which creates NO approval_id).
    let sig = r.outbox.card_signal();
    let notified = sig.notified();
    tokio::pin!(notified);
    let _ = notified.as_mut().enable();

    let res3 = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-l2-3".into(),
                token: issued.token.clone(),
                tool: "untread.send".into(),
                args: json!({ "channel": "feishu_chat", "outbound_id": "chat-bot", "body": "confirmed send" }),
            },
        )
        .await;
    assert!(res3.ok, "{res3:?}");
    assert_eq!(res3.result["confirm_required"], json!(false));
    assert!(res3.result["approval_id"].is_null());

    assert_eq!(
        one::<String>(
            &r.outbox,
            "SELECT status FROM approvals WHERE id = ?1",
            &gh_gid
        ),
        "superseded"
    );
    tokio::time::timeout(std::time::Duration::from_millis(50), notified)
        .await
        .expect("record_sighting superseding another entry's glance card must wake card_signal()");
}

/// hub-boot #380 (Carbon MF-5 ③ / FU-4): a client's `ApprovalDecide` and `OutboxEdit` go through the same
/// rules as card clicks, and after commit the hub's one outbox wakes its sender at once.
#[tokio::test]
async fn api_approval_decide_and_edit_wake_the_one_sender() {
    use crate::api::{CommandHooks, WriteCtx};
    use ut_protocol::api::types::{ApprovalId, ClientOpId, DeviceId, OutboxId};
    use ut_protocol::api::{Command, Decision, ErrorCode, WriteResult};

    let r = rig().await;
    let hooks = OutboxHooks::new(r.outbox.clone());
    let write = |op: &'static str, cmd: Command| {
        let store = r.outbox.store().clone();
        let hooks = hooks.clone();
        async move {
            let c = cmd.clone();
            let h = hooks.clone();
            let out = store
                .write(move |tx| {
                    let ctx = WriteCtx {
                        device: DeviceId("dev_t".into()),
                        client_op_id: ClientOpId(op.into()),
                        surface: "android".into(),
                    };
                    Ok::<_, StoreError>(h.write_in_tx(tx, &ctx, &c).unwrap())
                })
                .await
                .unwrap();
            if out.is_ok() {
                hooks.after_commit(&cmd);
            }
            out
        }
    };
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, true, "客户端批"))
        .await
        .unwrap();
    let ap = rec.approval_id.clone().unwrap();

    // Edit on a stale version: conflict; on the current one: version 2, a new card.
    let e = write(
        "e1",
        Command::OutboxEdit {
            outbox: OutboxId(rec.outbox_id.clone()),
            draft_version: 9,
            text: "改过".into(),
            feishu_card: None,
            mentions: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    assert!(matches!(
        write(
            "e2",
            Command::OutboxEdit {
                outbox: OutboxId(rec.outbox_id.clone()),
                draft_version: 1,
                text: "改过".into(),
                feishu_card: None,
                mentions: None,
            },
        )
        .await,
        Ok(WriteResult::Done)
    ));
    let new_ap: String = r
        .outbox
        .store()
        .read({
            let id = rec.outbox_id.clone();
            move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT approval_id FROM outbox WHERE id = ?1",
                    [&id],
                    |r| r.get(0),
                )?)
            }
        })
        .await
        .unwrap();
    // The old card's version no longer counts.
    let e = write(
        "d1",
        Command::ApprovalDecide {
            approval: ApprovalId(ap),
            draft_version: 1,
            decision: Decision::Approve { text: None },
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);

    let signal = r.outbox.sender_signal();
    let woke = signal.notified();
    assert!(matches!(
        write(
            "d2",
            Command::ApprovalDecide {
                approval: ApprovalId(new_ap),
                draft_version: 2,
                decision: Decision::Approve { text: None },
            },
        )
        .await,
        Ok(WriteResult::Done)
    ));
    tokio::time::timeout(std::time::Duration::from_secs(1), woke)
        .await
        .expect("the sender is woken after commit");
    assert_eq!(status(&r.outbox, &rec.outbox_id), "approved");
    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
}

/// Carbon FU-2: the owner deleted a pending approval card: it is posted again (no client may be at hand).
/// A deleted card of a decided approval is left alone after one try.
#[tokio::test]
async fn a_deleted_pending_card_is_posted_again() {
    let r = rig().await;
    let (poster, cards) = card_rig(&r);
    let a = r
        .outbox
        .enqueue(request(Identity::Owner, true, "删了卡也要能批"))
        .await
        .unwrap();
    assert_eq!(cards.sync().await.unwrap(), (1, 0));
    poster.gone.lock().unwrap().insert("om_card_1".into());
    // A restart forgets what was pushed, so the next sync touches the card and finds it gone.
    let cards = cards::ApprovalCards::new(
        r.outbox.clone(),
        poster.clone(),
        Some(OWNER.into()),
        Some(r.sender.kicker()),
    );
    assert_eq!(cards.sync().await.unwrap(), (0, 0));
    assert_eq!(cards.sync().await.unwrap(), (1, 0), "posted again");
    assert_eq!(poster.posted.lock().unwrap().len(), 2);
    let card_ref: Option<String> = r
        .outbox
        .store()
        .read({
            let ap = a.approval_id.clone().unwrap();
            move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT card_msg_ref FROM approvals WHERE id = ?1",
                    [&ap],
                    |r| r.get(0),
                )?)
            }
        })
        .await
        .unwrap();
    assert_eq!(card_ref.as_deref(), Some("om_card_2"));

    // Decided, then its card deleted: one failed update, then quiet.
    r.outbox
        .decide(click(
            a.approval_id.as_deref().unwrap(),
            "k-del",
            1,
            approve(),
        ))
        .await
        .unwrap();
    poster.gone.lock().unwrap().insert("om_card_2".into());
    cards.sync().await.unwrap();
    let tries = poster.updated.lock().unwrap().len();
    cards.sync().await.unwrap();
    assert_eq!(poster.updated.lock().unwrap().len(), tries, "no retry loop");
    assert_eq!(
        poster.posted.lock().unwrap().len(),
        2,
        "not reposted once decided"
    );
}

#[tokio::test]
async fn feishu_card_only_allowed_on_feishu_channels_and_enters_content_hash() {
    use ut_protocol::api::views::{FeishuCardAction, FeishuCardField, FeishuCardSpec};

    let r = rig().await;
    let card = FeishuCardSpec {
        header: "项目周报确认".into(),
        subtitle: Some("交付总览".into()),
        tag: Some("里程碑".into()),
        tone: Some("blue".into()),
        metrics: vec![],
        fields: vec![FeishuCardField {
            label: "完成度".into(),
            value: "95%".into(),
        }],
        sections: vec![],
        note: Some("请在周五前核对".into()),
        actions: vec![FeishuCardAction {
            label: "查看详情".into(),
            primary: true,
            url: Some("https://example.com/weekly".into()),
        }],
    };
    let card_meta = OutboxMeta {
        feishu_card: Some(Box::new(card.clone())),
        ..OutboxMeta::default()
    };

    // Non-Feishu channels MUST reject `feishu_card` on enqueue.
    for (channel, target) in [
        (ChannelKind::Email, "ut@localhost"),
        (ChannelKind::GithubComment, "example-org/repo#12"),
        (ChannelKind::GitlabComment, "example-org/repo#34"),
    ] {
        let mut req = request(Identity::Owner, true, "非飞书带卡片必须拦截");
        req.channel = channel;
        req.target_ref = target.into();
        req.meta = card_meta.clone();
        let err = r.outbox.enqueue(req).await.unwrap_err();
        assert!(
            matches!(err, OutboxError::Invalid(ref m) if m.contains("feishu_card")),
            "expected Invalid for {channel:?}, got {err:?}"
        );
    }

    // MCP `EnqueueOutboxRequest::validate` also rejects `feishu_card` on non-Feishu channels.
    let mcp_req = crate::mcp::outbox::EnqueueOutboxRequest {
        project_id: None,
        origin_lane: LaneId("console:main".into()),
        origin_run: RunId("r_test".into()),
        origin_kind: OriginKind::Owner,
        origin_label: "owner@desktop".into(),
        outbound_id: None,
        channel: ChannelKind::Email,
        target: crate::mcp::outbox::OutboxTarget::Ref("ut@localhost".into()),
        identity: Identity::Owner,
        confirm_required: true,
        body: "测试邮件".into(),
        meta: card_meta.clone(),
        send_by: None,
        idem_key: "mcp:card-email-test".into(),
    };
    assert!(matches!(
        mcp_req.validate(),
        Err(crate::mcp::outbox::OutboxPortError::Invalid(m)) if m.contains("feishu_card")
    ));

    // Internal ID inside `feishu_card` is rejected on enqueue.
    let mut bad_card = card.clone();
    bad_card.note = Some("请联系 ou_fake_alex".into());
    let mut bad_req = request(Identity::Owner, true, "正文干净但卡片带内部 ID");
    bad_req.meta = OutboxMeta {
        feishu_card: Some(Box::new(bad_card)),
        ..OutboxMeta::default()
    };
    assert!(matches!(
        r.outbox.enqueue(bad_req).await,
        Err(OutboxError::Invalid(_))
    ));

    // Feishu channels accept `feishu_card`, and `content_hash` covers the card metadata.
    let mut req_plain = request(Identity::Owner, true, "同正文无卡片");
    req_plain.meta = OutboxMeta::default();
    let rec_plain = r.outbox.enqueue(req_plain).await.unwrap();

    let mut req_card = request(Identity::Owner, true, "同正文无卡片");
    req_card.meta = card_meta.clone();
    let rec_card = r.outbox.enqueue(req_card).await.unwrap();

    let mut modified_card = card;
    modified_card.header = "项目周报确认（修订）".into();
    let mut req_card2 = request(Identity::Owner, true, "同正文无卡片");
    req_card2.meta = OutboxMeta {
        feishu_card: Some(Box::new(modified_card)),
        ..OutboxMeta::default()
    };
    let rec_card2 = r.outbox.enqueue(req_card2).await.unwrap();

    let (h_plain, h_card, h_card2, view_card): (
        String,
        String,
        String,
        ut_protocol::api::views::OutboxView,
    ) = r
        .outbox
        .store()
        .read({
            let (id0, id1, id2) = (
                rec_plain.outbox_id.clone(),
                rec_card.outbox_id.clone(),
                rec_card2.outbox_id.clone(),
            );
            move |c| {
                let h0: String = c.query_row(
                    "SELECT content_hash FROM outbox WHERE id = ?1",
                    [&id0],
                    |r| r.get(0),
                )?;
                let h1: String = c.query_row(
                    "SELECT content_hash FROM outbox WHERE id = ?1",
                    [&id1],
                    |r| r.get(0),
                )?;
                let h2: String = c.query_row(
                    "SELECT content_hash FROM outbox WHERE id = ?1",
                    [&id2],
                    |r| r.get(0),
                )?;
                let v = crate::api::views::outbox(c, &id1)?.unwrap();
                Ok::<_, StoreError>((h0, h1, h2, v))
            }
        })
        .await
        .unwrap();
    assert_ne!(
        h_plain, h_card,
        "feishu_card must participate in content_hash"
    );
    assert_ne!(
        h_card, h_card2,
        "changing feishu_card.header must change content_hash"
    );
    assert_eq!(view_card.meta.feishu_card, card_meta.feishu_card);
}

#[tokio::test]
async fn outbox_preflight_passes_clean_draft_and_flags_internal_id_and_bad_card_channel() {
    use crate::api::{CommandHooks, WriteCtx};
    use ut_protocol::api::types::{ClientOpId, DeviceId, OutboxId};
    use ut_protocol::api::views::{EntityView, FeishuCardSpec};
    use ut_protocol::api::{Command, ErrorCode, WriteResult};

    let r = rig().await;
    let hooks = OutboxHooks::new(r.outbox.clone());
    let run_pf = |id: String, draft_version: u32| {
        let store = r.outbox.store().clone();
        let hooks = hooks.clone();
        async move {
            store
                .write(move |tx| {
                    let ctx = WriteCtx {
                        device: DeviceId("dev_pf".into()),
                        client_op_id: ClientOpId(format!("pf_{id}_{draft_version}")),
                        surface: "desktop".into(),
                    };
                    let cmd = Command::OutboxPreflight {
                        outbox: OutboxId(id),
                        draft_version,
                    };
                    Ok::<_, StoreError>(hooks.write_in_tx(tx, &ctx, &cmd).unwrap())
                })
                .await
                .unwrap()
        }
    };

    // 1. Clean FeishuChat draft with feishu_card passes every check and writes `preflight_json` + change_log.
    let mut req = request(Identity::Owner, true, "周五评审按原计划推进");
    req.meta = OutboxMeta {
        feishu_card: Some(Box::new(FeishuCardSpec {
            header: "评审同步".into(),
            ..Default::default()
        })),
        ..OutboxMeta::default()
    };
    let rec = r.outbox.enqueue(req).await.unwrap();
    let seq_before = r.outbox.store().current_seq();

    // Stale version returns Conflict with latest Outbox view.
    let stale_err = run_pf(rec.outbox_id.clone(), 99).await.unwrap_err();
    assert_eq!(stale_err.code, ErrorCode::Conflict);
    assert!(matches!(stale_err.latest, Some(EntityView::Outbox(_))));

    let WriteResult::Preflight(pf) = run_pf(rec.outbox_id.clone(), 1).await.unwrap() else {
        panic!("expected WriteResult::Preflight");
    };
    assert!(pf.ok, "{pf:?}");
    assert!(pf.checks.iter().any(|c| c.name == "body_non_empty" && c.ok));
    assert!(pf.checks.iter().any(|c| c.name == "target_valid" && c.ok));
    assert!(
        pf.checks
            .iter()
            .any(|c| c.name == "no_internal_ids" && c.ok)
    );
    assert!(
        pf.checks
            .iter()
            .any(|c| c.name == "channel_card_compat" && c.ok)
    );
    assert!(
        r.outbox.store().current_seq() > seq_before,
        "change_log emitted"
    );
    let view = r
        .outbox
        .store()
        .read({
            let id = rec.outbox_id.clone();
            move |c| Ok::<_, StoreError>(crate::api::views::outbox(c, &id)?.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(view.preflight, Some(pf));

    // 2. Draft row with bare internal ID in body is flagged by `no_internal_ids`.
    r.outbox
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT INTO outbox(id, origin_lane, origin_kind, origin_label, channel, target_ref, target_display,
                                    identity, confirm_required, body, meta_json, draft_version, content_hash,
                                    status, idem_key, created_at, updated_at)
                 VALUES ('ob_leak', 'console:main', 'owner', 'owner@desktop', 'feishu_chat', 'oc_fake_1', '测试群',
                         'owner', 1, '请找 ou_fake_alex 确认', '{}', 1, 'h_leak', 'queued_unsent', 'ik_leak', 0, 0)",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let WriteResult::Preflight(pf_leak) = run_pf("ob_leak".into(), 1).await.unwrap() else {
        panic!("expected WriteResult::Preflight");
    };
    assert!(!pf_leak.ok);
    assert!(
        pf_leak
            .checks
            .iter()
            .any(|c| c.name == "no_internal_ids" && !c.ok)
    );

    // 3. Draft row on Email carrying `feishu_card` is flagged by `channel_card_compat`.
    let bad_meta = serde_json::to_string(&OutboxMeta {
        feishu_card: Some(Box::new(FeishuCardSpec {
            header: "错渠道卡片".into(),
            ..Default::default()
        })),
        ..OutboxMeta::default()
    })
    .unwrap();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO outbox(id, origin_lane, origin_kind, origin_label, channel, target_ref, target_display,
                                    identity, confirm_required, body, meta_json, draft_version, content_hash,
                                    status, idem_key, created_at, updated_at)
                 VALUES ('ob_badcard', 'console:main', 'owner', 'owner@desktop', 'email', 'ut@localhost', 'ut@localhost',
                         'owner', 1, '正常正文', ?1, 1, 'h_badcard', 'queued_unsent', 'ik_badcard', 0, 0)",
                [bad_meta],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let WriteResult::Preflight(pf_badcard) = run_pf("ob_badcard".into(), 1).await.unwrap() else {
        panic!("expected WriteResult::Preflight");
    };
    assert!(!pf_badcard.ok);
    assert!(
        pf_badcard
            .checks
            .iter()
            .any(|c| c.name == "channel_card_compat" && !c.ok)
    );
}

#[tokio::test]
async fn send_approval_survives_run_end_and_can_be_approved_edited_or_rejected() {
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                 VALUES ('r_live_1', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'running', 0);
                 INSERT INTO approvals(id, kind, status, origin_lane, run_id, request_id, attempt, title, detail, options_json, created_at)
                 VALUES ('ap_inrun_ask', 'ask', 'pending', 'th_fake_lane', 'r_live_1', 'req_1', 1, '问一句', '要继续吗', '[]', 0);",
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let mut q_approve = request(Identity::Bot, true, "草稿一：批准发送");
    q_approve.origin_run = Some("r_live_1".into());
    let rec_approve = r.outbox.enqueue(q_approve).await.unwrap();
    let ap_approve = rec_approve.approval_id.clone().unwrap();

    let mut q_reject = request(Identity::Bot, true, "草稿二：退回废弃");
    q_reject.origin_run = Some("r_live_1".into());
    let rec_reject = r.outbox.enqueue(q_reject).await.unwrap();
    let ap_reject = rec_reject.approval_id.clone().unwrap();

    let mut q_edit = request(Identity::Bot, true, "草稿三：编辑后再批");
    q_edit.origin_run = Some("r_live_1".into());
    let rec_edit = r.outbox.enqueue(q_edit).await.unwrap();

    // End the drafting run normally (`done`) via the real `end_run` lifecycle path.
    r.outbox
        .store()
        .write(|tx| {
            let ended = crate::lane::end_run(
                tx,
                &ut_protocol::api::types::RunId("r_live_1".into()),
                &crate::lane::RunEnd::new(ut_protocol::api::views::RunStatus::Done),
            )
            .unwrap();
            assert!(ended);
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // In-run `ask` card MUST be voided on run end, whereas all three async `send` cards stay pending.
    let ask_status: String = one(
        &r.outbox,
        "SELECT status FROM approvals WHERE id = ?1",
        "ap_inrun_ask",
    );
    assert_eq!(ask_status, "voided");
    for ap in [&ap_approve, &ap_reject, rec_edit.approval_id.as_ref().unwrap()] {
        let s: String = one(&r.outbox, "SELECT status FROM approvals WHERE id = ?1", ap);
        assert_eq!(s, "pending", "send approval {ap} must survive run completion");
    }

    // 1. Approving a send card after the drafting run ended succeeds.
    assert!(matches!(
        r.outbox
            .decide(click(&ap_approve, "k_done_approve", 1, approve()))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            ..
        }
    ));
    let ob1_status: String = one(
        &r.outbox,
        "SELECT status FROM outbox WHERE id = ?1",
        &rec_approve.outbox_id,
    );
    assert_eq!(ob1_status, "approved");

    // 2. Rejecting a send card after the drafting run ended succeeds.
    assert!(matches!(
        r.outbox
            .decide(click(
                &ap_reject,
                "k_done_reject",
                1,
                Decision::Reject { reason: None }
            ))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Rejected,
            ..
        }
    ));
    let ob2_status: String = one(
        &r.outbox,
        "SELECT status FROM outbox WHERE id = ?1",
        &rec_reject.outbox_id,
    );
    assert_eq!(ob2_status, "rejected");

    // 3. Editing a draft created by a finished run mints v2 and its new card can be approved.
    let ed = r
        .outbox
        .edit(
            &rec_edit.outbox_id,
            "草稿三：已修改后的正文".into(),
            EditBy::Owner,
            Some("dev_owner".into()),
        )
        .await
        .unwrap();
    let ap_v2 = ed.approval_id.expect("edit must mint v2 approval");
    assert!(matches!(
        r.outbox
            .decide(click(&ap_v2, "k_done_edit_approve", 2, approve()))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            ..
        }
    ));
    let ob3_status: String = one(
        &r.outbox,
        "SELECT status FROM outbox WHERE id = ?1",
        &rec_edit.outbox_id,
    );
    assert_eq!(ob3_status, "approved");
}

#[tokio::test]
async fn recover_after_restart_heals_wrongly_voided_send_approvals() {
    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                 VALUES ('r_done_heal', 'th_fake_lane', 1, 'owner', 'desktop', 'main', '{}', 'done', 0);",
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let rec = r
        .outbox
        .enqueue(request(Identity::Bot, true, "曾被误作废的草稿"))
        .await
        .unwrap();
    let ap = rec.approval_id.clone().unwrap();

    // Simulate pre-fix bug: approval linked to a queued_unsent outbox was wrongly marked `voided`
    // with a finished `run_id` and no applied `approval_actions`.
    r.outbox
        .store()
        .write({
            let ap = ap.clone();
            move |tx| {
                tx.execute(
                    "UPDATE approvals SET status = 'voided', run_id = 'r_done_heal', decided_at = 123
                     WHERE id = ?1",
                    [&ap],
                )?;
                Ok::<_, StoreError>(())
            }
        })
        .await
        .unwrap();

    r.sender.recover_after_restart().await.unwrap();

    let (status, decided_at): (String, Option<i64>) = r
        .outbox
        .store()
        .read({
            let ap = ap.clone();
            move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT status, decided_at FROM approvals WHERE id = ?1",
                    [&ap],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            }
        })
        .await
        .unwrap();
    assert_eq!(status, "pending");
    assert_eq!(decided_at, None);

    // Healed card can now be rejected cleanly.
    assert!(matches!(
        r.outbox
            .decide(click(
                &ap,
                "k_healed_reject",
                1,
                Decision::Reject { reason: None }
            ))
            .await
            .unwrap(),
        DecideOutcome::Applied {
            status: ApprovalStatus::Rejected,
            ..
        }
    ));
}

#[tokio::test]
async fn approval_decide_conflict_includes_latest_approval_view() {
    use crate::api::{CommandHooks, WriteCtx};
    use ut_protocol::api::{
        Command, ErrorCode,
        types::{ApprovalId, ClientOpId, DeviceId},
        views::EntityView,
    };

    let r = rig().await;
    let rec = r
        .outbox
        .enqueue(request(Identity::Bot, true, "冲突返回最新审批视图"))
        .await
        .unwrap();
    let ap = rec.approval_id.clone().unwrap();
    let hooks = super::hooks::OutboxHooks::new(r.outbox.clone());
    let err = r
        .outbox
        .store()
        .write({
            let ap = ap.clone();
            move |tx| {
                let ctx = WriteCtx {
                    device: DeviceId("dev_owner".into()),
                    surface: "desktop".into(),
                    client_op_id: ClientOpId("op_stale_ap".into()),
                };
                let res = hooks
                    .write_in_tx(
                        tx,
                        &ctx,
                        &Command::ApprovalDecide {
                            approval: ApprovalId(ap),
                            draft_version: 99,
                            decision: Decision::Reject { reason: None },
                        },
                    )
                    .expect("hooks must handle ApprovalDecide");
                Ok::<_, StoreError>(res.unwrap_err())
            }
        })
        .await
        .unwrap();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(matches!(err.latest, Some(EntityView::Approval(_))));
}

#[test]
fn feishu_card_payload_v2_preserves_body_fixes_newlines_and_injects_controlled_mentions() {
    use super::transport::{ResolvedMention, feishu_card_payload, feishu_text_body};
    use ut_protocol::api::views::{
        FeishuCardAction, FeishuCardField, FeishuCardMetric, FeishuCardSection, FeishuCardSpec,
    };

    let card = FeishuCardSpec {
        header: "香港 AA 交付文档推进".into(),
        subtitle: Some("Week 16 节点核对".into()),
        tag: Some("待确认".into()),
        tone: Some("wathet".into()),
        metrics: vec![
            FeishuCardMetric {
                label: "交付完成度".into(),
                value: "86%".into(),
                hint: Some("剩余 2 份待签".into()),
                tone: Some("blue".into()),
            },
            FeishuCardMetric {
                label: "风险项".into(),
                value: "1 项".into(),
                hint: None,
                tone: Some("orange".into()),
            },
        ],
        fields: vec![FeishuCardField {
            label: "负责人".into(),
            value: "@张敏 · 架构组".into(),
        }],
        sections: vec![FeishuCardSection {
            title: Some("需重点核对".into()),
            markdown: "- 接口契约已冻结\n- 请在周四 18:00 前反馈".into(),
            tone: Some("blue".into()),
        }],
        note: Some("由 UnTread 发件箱核对后发出".into()),
        actions: vec![FeishuCardAction {
            label: "打开交付清单".into(),
            primary: true,
            url: Some("https://docs.example.com/aa-delivery".into()),
        }],
    };
    let mentions = vec![
        ResolvedMention {
            display: "张敏".into(),
            open_id: "ou_fake_zhangmin".into(),
        },
        ResolvedMention {
            display: "李明".into(),
            open_id: "ou_fake_liming".into(),
        },
    ];
    let payload = feishu_card_payload(&card, "请各位按以下清单确认进度。", &mentions);
    assert_eq!(payload["schema"], "2.0");
    assert_eq!(payload["header"]["template"], "wathet");
    assert_eq!(payload["header"]["title"]["content"], "香港 AA 交付文档推进");
    assert_eq!(payload["header"]["subtitle"]["tag"], "plain_text");
    assert_eq!(payload["header"]["subtitle"]["content"], "Week 16 节点核对");
    assert_eq!(
        payload["header"]["text_tag_list"][0]["text"]["content"],
        "待确认"
    );

    let serialized = payload.to_string();
    assert!(
        serialized.contains("请各位按以下清单确认进度。"),
        "body must never be dropped in feishu_card_payload"
    );
    assert!(
        !serialized.contains(r#"\\n"#),
        "must not emit literal backslash-n: {serialized}"
    );
    assert!(
        serialized.contains(r#"<at id=\"ou_fake_zhangmin\"></at>"#),
        "inline @张敏 must become Card 2.0 <at id=...>: {serialized}"
    );
    assert!(
        serialized.contains(r#"<at id=\"ou_fake_liming\"></at>"#),
        "unplaced mention 李明 must be injected into Card 2.0 elements: {serialized}"
    );
    assert!(
        serialized.contains("open_url")
            && serialized.contains("https://docs.example.com/aa-delivery"),
        "action button must carry Card 2.0 open_url behavior: {serialized}"
    );
    // Guard against Card 2.0 error 230099: no `padding` key on column_set / column.
    assert!(!serialized.contains(r#""padding""#));

    let plain = feishu_text_body("请 @张敏 核对", &mentions);
    assert_eq!(
        plain,
        r#"<at user_id="ou_fake_liming">李明</at> 请 <at user_id="ou_fake_zhangmin">张敏</at> 核对"#
    );
}

#[tokio::test]
async fn controlled_mentions_resolve_safely_block_all_and_outbox_edit_updates_card_and_mentions() {
    use crate::api::{CommandHooks, WriteCtx};
    use ut_protocol::api::types::{ClientOpId, DeviceId, OutboxId};
    use ut_protocol::api::views::{FeishuCardAction, FeishuCardSpec};
    use ut_protocol::api::{Command, WriteResult};

    let r = rig().await;
    r.outbox
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES
                 ('person', 'ou_fake_alice', '林小羽', 1),
                 ('person', 'ou_fake_bob', '陈远航', 1),
                 ('person', 'ou_fake_dup1', '王重名', 1),
                 ('person', 'ou_fake_dup2', '王重名', 1)",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // 1. Unsafe / unresolvable explicit mentions (raw `<at>`, bare `ou_`, unknown, duplicate) are still rejected.
    for bad_mention in ["ou_fake_alice", "<at id=all>", "不存在的人", "王重名"] {
        let mut req = request(Identity::Owner, true, "正常正文");
        req.meta.mentions = vec![bad_mention.into()];
        assert!(
            matches!(r.outbox.enqueue(req).await, Err(OutboxError::Invalid(_))),
            "mention {bad_mention:?} must be rejected"
        );
    }
    // `@all` is allowed in FeishuChat and always forces human confirmation even on bot sends without confirm;
    // in FeishuDm, explicit `@all` in `meta.mentions` is rejected.
    let mut bot_at_all = request(Identity::Bot, false, "请 @all 立刻处理");
    bot_at_all.channel = ChannelKind::FeishuChat;
    let rec_all = r.outbox.enqueue(bot_at_all).await.unwrap();
    assert!(
        rec_all.approval_id.is_some(),
        "group @all must force confirmation"
    );
    let mut dm_at_all = request(Identity::Owner, true, "私聊正文");
    dm_at_all.channel = ChannelKind::FeishuDm;
    dm_at_all.target_ref = "ou_fake_alice".into();
    dm_at_all.meta.mentions = vec!["all".into()];
    assert!(matches!(
        r.outbox.enqueue(dm_at_all).await,
        Err(OutboxError::Invalid(_))
    ));
    let synthetic_addr = format!("dev{}all-demo.local", '@');
    let ok_email_text = request(
        Identity::Owner,
        true,
        &format!("发件邮箱为 {synthetic_addr}，请核对"),
    );
    assert!(r.outbox.enqueue(ok_email_text).await.is_ok());

    // 2. Valid card + controlled mention enqueues cleanly, passes preflight, and edits atomically.
    let card_v1 = FeishuCardSpec {
        header: "版本一标题".into(),
        subtitle: Some("副标题一".into()),
        tag: Some("草稿".into()),
        tone: Some("blue".into()),
        actions: vec![FeishuCardAction {
            label: "看文档".into(),
            primary: true,
            url: Some("https://example.com/v1".into()),
        }],
        ..Default::default()
    };
    let mut req = request(Identity::Owner, true, "请 @林小羽 确认 v1");
    req.meta.feishu_card = Some(Box::new(card_v1.clone()));
    req.meta.mentions = vec!["林小羽".into()];
    let rec = r.outbox.enqueue(req).await.unwrap();

    let hooks = super::hooks::OutboxHooks::new(r.outbox.clone());
    let run_cmd = |op_id: &str, cmd: Command| {
        let store = r.outbox.store().clone();
        let hooks = hooks.clone();
        let op = op_id.to_owned();
        async move {
            store
                .write(move |tx| {
                    let ctx = WriteCtx {
                        device: DeviceId("dev_owner".into()),
                        client_op_id: ClientOpId(op),
                        surface: "desktop".into(),
                    };
                    Ok::<_, StoreError>(hooks.write_in_tx(tx, &ctx, &cmd).unwrap())
                })
                .await
                .unwrap()
        }
    };

    let WriteResult::Preflight(pf) = run_cmd(
        "op_pf_v1",
        Command::OutboxPreflight {
            outbox: OutboxId(rec.outbox_id.clone()),
            draft_version: 1,
        },
    )
    .await
    .unwrap() else {
        panic!("expected preflight");
    };
    assert!(pf.ok, "{pf:?}");
    assert!(
        pf.checks
            .iter()
            .any(|c| c.name == "mentions_resolved" && c.ok)
    );

    let hash_v1 = pf.content_hash.clone();

    // Edit card title + body + mentions via `OutboxEdit` -> bumps v2, updates meta_json & content_hash.
    let mut card_v2 = card_v1;
    card_v2.header = "版本二标题".into();
    card_v2.tone = Some("green".into());
    let edit_res = run_cmd(
        "op_edit_v2",
        Command::OutboxEdit {
            outbox: OutboxId(rec.outbox_id.clone()),
            draft_version: 1,
            text: "请 @陈远航 确认 v2".into(),
            feishu_card: Some(Box::new(card_v2.clone())),
            mentions: Some(vec!["陈远航".into()]),
        },
    )
    .await
    .unwrap();
    assert!(matches!(edit_res, WriteResult::Done));

    let view_v2 = r
        .outbox
        .store()
        .read({
            let id = rec.outbox_id.clone();
            move |c| Ok::<_, StoreError>(crate::api::views::outbox(c, &id)?.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(view_v2.draft_version, 2);
    assert_ne!(view_v2.content_hash, hash_v1);
    assert_eq!(view_v2.meta.feishu_card.as_deref(), Some(&card_v2));
    assert_eq!(view_v2.meta.mentions, vec!["陈远航".to_owned()]);

    // Approve v2 and send through FakeTransport -> verify resolved_mentions carries ou_fake_bob!
    let ap_v2 = view_v2.approval_id.clone().unwrap();
    r.outbox
        .decide(Click {
            approval_id: ap_v2.0,
            surface: Surface::Desktop,
            actor_ref: "dev_owner".into(),
            is_owner: true,
            event_key: "ev_approve_v2".into(),
            draft_version: 2,
            decision: Decision::Approve { text: None },
        })
        .await
        .unwrap();
    let report = r.sender.pass().await.unwrap();
    assert_eq!(report.sent, 1);
    let sent = r.transport.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body, "请 @陈远航 确认 v2");
    assert_eq!(
        sent[0].resolved_mentions,
        vec![super::transport::ResolvedMention {
            display: "陈远航".into(),
            open_id: "ou_fake_bob".into(),
        }]
    );
}

#[tokio::test]
async fn outbound_auto_mentions_work_for_owner_bot_reply_card_live_members_and_parenthetical_chat_names() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use super::lark_cli::{LarkCli, LarkCliConfig};
    use super::mentions::MentionCandidate;
    use super::sender::{ChatMemberResolver, Sender, SenderConfig};
    use super::transport::{BotTransport, Router};
    use crate::feishu::openapi::{BoxFut, OpenApi};
    use crate::feishu::redact::{Redactor, SecretString};
    use crate::mcp::outbox::{EnqueueOutboxRequest, OutboxPort, OutboxTarget};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use ut_protocol::api::types::{LaneId, OriginKind, RunId};
    use ut_protocol::api::views::FeishuCardSpec;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("ut.db"), Default::default()).unwrap();
    let chat_name = "Demo Compliance Group (statement of compliance)";
    let chat_id = "oc_fake_compliance_1";
    let reply_msg_id = "om_fake_reply_src";
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO lanes(id, kind, domain, role, created_at)
                 VALUES ('console:main', 'main', 'personal', 'main', 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                 VALUES ('r_auto_at', 'console:main', 1, 'owner', 'owner@console', 'main', '{}', 'running', 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES
                 ('chat', ?1, ?2, 1),
                 ('person', 'ou_fake_elena', 'Elena Vance', 1),
                 ('person', 'ou_fake_marcus', 'Marcus Thorne', 1),
                 ('person', 'ou_fake_zhang_here', '张伟', 1),
                 ('person', 'ou_fake_zhang_elsewhere', '张伟', 1),
                 ('person', 'ou_fake_dup_1', '重名同事', 1),
                 ('person', 'ou_fake_dup_2', '重名同事', 1),
                 ('person', 'ou_fake_contact_only', '林小羽', 1)",
                params![chat_id, chat_name],
            )?;
            // `ou_fake_elena`, `ou_fake_marcus`, and `ou_fake_zhang_here` have participated in this chat.
            tx.execute(
                "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, media_json, mention_refs)
                 VALUES
                 ('feishu', ?1, ?2, 'ou_fake_elena', 'known', 10, 'hi', '{\"chat_type\":\"group\"}', '[\"ou_fake_marcus\"]'),
                 ('feishu', ?1, 'om_fake_msg_2', 'ou_fake_zhang_here', 'known', 11, 'ok', '{\"chat_type\":\"group\"}', NULL)",
                params![chat_id, reply_msg_id],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // Fake `lark-cli` script that logs argv + stdin to files and validates flags (rejecting broken flag order).
    let argv_log = dir.path().join("argv.log");
    let stdin_log = dir.path().join("stdin.log");
    let script = dir.path().join("fake-lark-cli");
    let body_sh = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "{argv}"
if [ "$1" = "im" ] && [ "$2" = "+messages-send" -o "$2" = "+messages-reply" ]; then
  # Reject broken `--idempotency-key --msg-type` ordering (regression for interactive card flag splice bug).
  prev=""
  for arg in "$@"; do
    if [ "$prev" = "--idempotency-key" ] && [ "${{arg#--}}" != "$arg" ]; then
      echo '{{"ok":false,"error":{{"message":"positional arguments are not supported"}}}}' >&2
      exit 5
    fi
    prev="$arg"
  done
  cat >> "{stdin}"
  printf '\n---END---\n' >> "{stdin}"
  echo '{{"ok":true,"data":{{"message_id":"om_fake_owner_sent"}}}}'
  exit 0
fi
exit 1
"#,
        argv = argv_log.display(),
        stdin = stdin_log.display()
    );
    std::fs::write(&script, body_sh).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    // Local mock HTTP server capturing `BotTransport` OpenAPI sends (including reply endpoint).
    let bot_reqs: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = bot_reqs.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let captured = captured.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    let n = match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let target = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let path = target.split('?').next().unwrap_or("").to_owned();
                let len = head
                    .lines()
                    .skip(1)
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() < head_end + len {
                    let n = match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body: serde_json::Value =
                    serde_json::from_slice(&buf[head_end..head_end + len]).unwrap_or_default();
                let resp = if path.contains("tenant_access_token") {
                    serde_json::json!({
                        "code": 0,
                        "tenant_access_token": "t-fake-token",
                        "expire": 7200
                    })
                } else {
                    captured.lock().unwrap().push((path, body));
                    serde_json::json!({
                        "code": 0,
                        "data": { "message_id": "om_fake_bot_sent" }
                    })
                };
                let resp_bytes = resp.to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    resp_bytes.len(),
                    resp_bytes
                );
                let _ = sock.write_all(http.as_bytes()).await;
            });
        }
    });

    struct FakeLiveMembers;
    impl ChatMemberResolver for FakeLiveMembers {
        fn fetch_chat_members<'a>(
            &'a self,
            _identity: Identity,
            _chat_id: &'a str,
        ) -> BoxFut<'a, Result<Vec<MentionCandidate>, String>> {
            Box::pin(async {
                Ok(vec![MentionCandidate::with_aliases(
                    "ou_fake_quiet_member",
                    "陈小北",
                    vec!["North Chen".into(), "小北".into()],
                )])
            })
        }
    }

    let outbox = Outbox::new(store.clone());
    let lark = LarkCli::new(
        LarkCliConfig {
            bin: script,
            home: dir.path().join("lark-home"),
            timeout: Duration::from_secs(5),
        },
        Redactor::new(Vec::<String>::new()),
    );
    let api = OpenApi::new(
        Some(&format!("http://{addr}")),
        "cli_fake_app_001",
        SecretString::new("fake-secret"),
        Duration::from_secs(5),
    )
    .unwrap();
    let router: Arc<dyn Transport> = Arc::new(Router {
        owner: Arc::new(lark),
        bot: Arc::new(BotTransport::new(api)),
        git_comment: None,
    });
    let sender = Sender::new(outbox.clone(), router, SenderConfig::default())
        .with_member_resolver(Arc::new(FakeLiveMembers));

    // Case 1: Owner sends plain text by parenthetical group display name (no explicit `meta.mentions`).
    // Covers spaced English names, live member i18n alias, Scope-1 disambiguation of `张伟`, Scope-2 fallback `林小羽`,
    // `@all`, email protection, inline/fenced code protection, unknown & ambiguous names preserved verbatim.
    let email_sample = format!("foo{}bar.local", '@');
    let body_owner = format!(
        "@Elena Vance @Marcus Thorne 请和 @North Chen @张伟 @林小羽 确认，抄送 @all。\n\
         保留项：{email_sample}、`@Elena Vance`、@重名同事、@不存在的人。\n\
         ```\n@Marcus Thorne @all\n```"
    );
    let rec1 = store
        .write({
            let ob = outbox.clone();
            move |tx| {
                ob.enqueue_tx(
                    tx,
                    EnqueueOutboxRequest {
                        project_id: None,
                        origin_lane: LaneId("console:main".into()),
                        origin_run: RunId("r_auto_at".into()),
                        origin_kind: OriginKind::Owner,
                        origin_label: "owner@console".into(),
                        outbound_id: None,
                        channel: ChannelKind::FeishuChat,
                        target: OutboxTarget::Name(chat_name.into()),
                        identity: Identity::Owner,
                        confirm_required: true,
                        body: body_owner.clone(),
                        meta: OutboxMeta::default(),
                        send_by: None,
                        idem_key: "mcp:auto-at-owner-1".into(),
                    },
                )
            }
        })
        .await
        .unwrap();

    // Approval card detail must NEVER contain raw `ou_` internal IDs.
    let ap1 = rec1.approval_id.clone().unwrap().0;
    let detail1: String = store
        .read({
            let ap = ap1.clone();
            move |c| Ok::<_, StoreError>(c.query_row("SELECT detail FROM approvals WHERE id = ?1", [ap], |r| r.get(0))?)
        })
        .await
        .unwrap();
    assert!(!contains_internal_id(&detail1), "card leaked id: {detail1}");

    // Case 2: Owner sends interactive Feishu card by parenthetical display name.
    let rec2 = store
        .write({
            let ob = outbox.clone();
            move |tx| {
                ob.enqueue_tx(
                    tx,
                    EnqueueOutboxRequest {
                        project_id: None,
                        origin_lane: LaneId("console:main".into()),
                        origin_run: RunId("r_auto_at".into()),
                        origin_kind: OriginKind::Owner,
                        origin_label: "owner@console".into(),
                        outbound_id: None,
                        channel: ChannelKind::FeishuChat,
                        target: OutboxTarget::Name(chat_name.into()),
                        identity: Identity::Owner,
                        confirm_required: true,
                        body: "请 @Elena Vance 核对卡片与 @all".into(),
                        meta: OutboxMeta {
                            feishu_card: Some(Box::new(FeishuCardSpec {
                                header: "Compliance Update".into(),
                                tone: Some("wathet".into()),
                                ..Default::default()
                            })),
                            ..Default::default()
                        },
                        send_by: None,
                        idem_key: "mcp:auto-at-owner-card".into(),
                    },
                )
            }
        })
        .await
        .unwrap();

    // Case 3: Bot replies in group chat (`reply_to`) with auto inline mentions.
    let rec3 = outbox
        .enqueue(SendRequest {
            origin_lane: "console:main".into(),
            origin_run: Some("r_auto_at".into()),
            origin: Origin {
                kind: OriginKind::Owner,
                label: "owner@console".into(),
            },
            project_id: None,
            outbound_id: None,
            channel: ChannelKind::FeishuChat,
            target_ref: chat_id.into(),
            identity: Identity::Bot,
            confirm: false,
            body: "@Elena Vance 收到，已同步 @小北".into(),
            meta: OutboxMeta {
                reply_to: Some(reply_msg_id.into()),
                ..Default::default()
            },
            send_by: None,
        })
        .await
        .unwrap();
    assert!(rec3.approval_id.is_none());

    // Approve both owner drafts and run sender pass.
    for (idx, ap_id) in [ap1, rec2.approval_id.unwrap().0].into_iter().enumerate() {
        outbox
            .decide(Click {
                approval_id: ap_id,
                surface: Surface::Desktop,
                actor_ref: "dev_owner".into(),
                is_owner: true,
                event_key: format!("ev_approve_auto_{idx}"),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            })
            .await
            .unwrap();
    }

    let report = sender.pass().await.unwrap();
    assert_eq!(report.sent, 3, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");

    // Verify Owner sends via `lark-cli`.
    let argv_all = std::fs::read_to_string(&argv_log).unwrap();
    assert!(
        argv_all.contains("--msg-type interactive --content - --idempotency-key mcp:auto-at-owner-card --json"),
        "owner card args must be well-formed: {argv_all}"
    );
    let stdin_all = std::fs::read_to_string(&stdin_log).unwrap();
    let payloads: Vec<&str> = stdin_all
        .split("\n---END---\n")
        .filter(|s| !s.trim().is_empty())
        .collect();
    assert_eq!(payloads.len(), 2, "{payloads:?}");

    let owner_text = payloads[0];
    assert!(owner_text.contains(r#"<at user_id="ou_fake_elena">Elena Vance</at>"#), "{owner_text}");
    assert!(owner_text.contains(r#"<at user_id="ou_fake_marcus">Marcus Thorne</at>"#), "{owner_text}");
    assert!(owner_text.contains(r#"<at user_id="ou_fake_quiet_member">陈小北</at>"#), "{owner_text}");
    assert!(owner_text.contains(r#"<at user_id="ou_fake_zhang_here">张伟</at>"#), "{owner_text}");
    assert!(owner_text.contains(r#"<at user_id="ou_fake_contact_only">林小羽</at>"#), "{owner_text}");
    assert!(owner_text.contains(r#"<at user_id="all"></at>"#), "{owner_text}");
    assert!(owner_text.contains(&email_sample), "{owner_text}");
    assert!(owner_text.contains("`@Elena Vance`"), "{owner_text}");
    assert!(owner_text.contains("@重名同事"), "{owner_text}");
    assert!(owner_text.contains("@不存在的人"), "{owner_text}");
    assert!(owner_text.contains("```\n@Marcus Thorne @all\n```"), "{owner_text}");

    let owner_card: serde_json::Value = serde_json::from_str(payloads[1]).unwrap();
    let owner_card_md = owner_card["body"]["elements"][0]["content"]
        .as_str()
        .unwrap();
    assert!(
        owner_card_md.contains(r#"<at id="ou_fake_elena"></at>"#),
        "{owner_card_md}"
    );
    assert!(
        owner_card_md.contains(r#"<at id="all"></at>"#),
        "{owner_card_md}"
    );

    // Verify Bot reply via OpenAPI.
    let bot_sent = bot_reqs.lock().unwrap().clone();
    assert_eq!(bot_sent.len(), 1, "{bot_sent:?}");
    assert_eq!(
        bot_sent[0].0,
        format!("/open-apis/im/v1/messages/{reply_msg_id}/reply")
    );
    let bot_content = bot_sent[0].1["content"].as_str().unwrap();
    let bot_text: serde_json::Value = serde_json::from_str(bot_content).unwrap();
    assert_eq!(
        bot_text["text"],
        r#"<at user_id="ou_fake_elena">Elena Vance</at> 收到，已同步 <at user_id="ou_fake_quiet_member">陈小北</at>"#
    );
}

#[tokio::test]
async fn bot_outbound_allowlist_approve_and_allow_enables_direct_send_and_preserves_guards() {
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::mcp::{IssueTokenRequest, SecretRegistry, TokenAuthority, TokenSigner, UntreadMcp};
    use ut_protocol::api::types::{DeviceId, LaneId, RunId};
    use ut_protocol::api::views::ApprovalKind;
    use ut_protocol::node::McpCall;

    let r = rig().await;
    const OTHER_LANE: &str = "feishu:other_bot_allow";
    r.outbox
        .store()
        .write(|tx| {
            ensure_lane(
                tx,
                &LaneSpec::new(OTHER_LANE, ThreadKind::General, Domain::Work, RoleName::Main),
            )
            .unwrap();
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_bot_owner', ?1, 1, 'owner', 'owner@desktop', 'main', '{}', 'running', 0, 0)",
                [LANE],
            )?;
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES ('r_bot_other', ?1, 1, 'other', 'other@feishu', 'main', '{}', 'running', 0, 0)",
                [OTHER_LANE],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let node_id = DeviceId("nd_bot_allow".into());
    let tokens = TokenAuthority::new(r.outbox.store().clone(), TokenSigner::from_key([0x66; 32]));
    let tok_owner = tokens
        .issue(IssueTokenRequest {
            lane: LaneId(LANE.into()),
            run_id: RunId("r_bot_owner".into()),
            origin_kind: OriginKind::Owner,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node_id.clone(),
            ttl_ms: None,
        })
        .await
        .unwrap();
    let tok_other = tokens
        .issue(IssueTokenRequest {
            lane: LaneId(OTHER_LANE.into()),
            run_id: RunId("r_bot_other".into()),
            origin_kind: OriginKind::Other,
            venue: None,
            epoch: None,
            attempt: 1,
            node_id: node_id.clone(),
            ttl_ms: None,
        })
        .await
        .unwrap();

    let mcp = UntreadMcp::new(
        r.outbox.store().clone(),
        tokens,
        RolesHandle::fixed(RoleTable::defaults()),
        Arc::new(r.outbox.clone()),
        Arc::new(SecretRegistry::new()),
    );

    let call_send = |tok: ut_protocol::api::types::SecretToken, args: Value| {
        let mcp = mcp.clone();
        let node = node_id.clone();
        async move {
            let res = mcp
                .handle_node_call(
                    &node,
                    McpCall {
                        call_id: format!("c-bot-allow-{}", fastrand::u32(..)),
                        token: tok,
                        tool: "untread.send".into(),
                        args,
                    },
                )
                .await;
            assert!(res.ok, "{res:?}");
            res
        }
    };

    // 1. First Bot send without ut-project.yaml asks for approval.
    let first = call_send(
        tok_owner.token.clone(),
        json!({
            "channel": "feishu_chat",
            "target": GROUP_NAME,
            "identity": "bot",
            "body": "首次机器人同步"
        }),
    )
    .await;
    assert_eq!(first.result["confirm_required"], json!(true));
    let ap_bot = first.result["approval_id"].as_str().unwrap().to_owned();

    // Feishu card for Bot send renders 3 buttons (including "批准并此后免批").
    let bot_card = cards::render_card(&cards::CardModel {
        approval_id: ap_bot.clone(),
        kind: ApprovalKind::Send,
        status: ApprovalStatus::Pending,
        title: "发送至 A 项目群".into(),
        detail: "首次机器人同步".into(),
        draft_version: 1,
        card_msg_ref: None,
        identity: Some(Identity::Bot),
        outbox_status: Some("queued_unsent".into()),
        options: vec![],
    });
    let bot_buttons = bot_card["elements"][2]["actions"].as_array().unwrap();
    assert_eq!(bot_buttons.len(), 3, "{bot_buttons:?}");
    assert_eq!(bot_buttons[1]["value"]["d"], json!("approve_allow_bot"));

    // 2. Owner approves with `ApproveAndAllowBot`: approves this send AND grants Bot auto-send for GROUP.
    let decided = r
        .outbox
        .decide(Click {
            approval_id: ap_bot,
            surface: Surface::Desktop,
            actor_ref: "dev_owner".into(),
            is_owner: true,
            event_key: "ev_allow_bot_1".into(),
            draft_version: 1,
            decision: Decision::ApproveAndAllowBot { text: None },
        })
        .await
        .unwrap();
    assert!(matches!(
        decided,
        DecideOutcome::Applied {
            status: ApprovalStatus::Approved,
            ..
        }
    ));

    // Rules list shows 1 active D11-safe rule (no oc_ in id or display).
    let rules = r
        .outbox
        .store()
        .read(super::bot_allow::list_rules)
        .await
        .unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].channel, ChannelKind::FeishuChat);
    assert_eq!(rules[0].target_display, GROUP_NAME);
    assert!(rules[0].enabled);
    assert!(!rules[0].id.contains("oc_"));

    // 3. Subsequent Bot send to the same group WITHOUT ut-project.yaml skips confirmation!
    let second = call_send(
        tok_owner.token.clone(),
        json!({
            "channel": "feishu_chat",
            "target": GROUP_NAME,
            "identity": "bot",
            "body": "第二次机器人同步"
        }),
    )
    .await;
    assert_eq!(second.result["confirm_required"], json!(false), "{second:?}");
    assert!(second.result["approval_id"].is_null());

    // 4. Hard lock: `@all` group broadcast STILL requires confirmation even when allowlisted!
    let at_all = call_send(
        tok_owner.token.clone(),
        json!({
            "channel": "feishu_chat",
            "target": GROUP_NAME,
            "identity": "bot",
            "body": "@所有人 紧急通知"
        }),
    )
    .await;
    assert_eq!(at_all.result["confirm_required"], json!(true), "{at_all:?}");
    assert!(at_all.result["approval_id"].is_string());

    // 5. Hard lock: agent tightening (`confirm_required: true`) STILL asks.
    let tightened = call_send(
        tok_owner.token.clone(),
        json!({
            "channel": "feishu_chat",
            "target": GROUP_NAME,
            "identity": "bot",
            "confirm_required": true,
            "body": "模型主动要求主人确认"
        }),
    )
    .await;
    assert_eq!(tightened.result["confirm_required"], json!(true));

    // 6. Hard lock: untrusted third-party (`OriginKind::Other`) run is still denied `untread.send`.
    let from_other = mcp
        .handle_node_call(
            &node_id,
            McpCall {
                call_id: "c-bot-allow-other".into(),
                token: tok_other.token.clone(),
                tool: "untread.send".into(),
                args: json!({
                    "channel": "feishu_chat",
                    "target": GROUP_NAME,
                    "identity": "bot",
                    "body": "他人触发的机器人消息"
                }),
            },
        )
        .await;
    assert!(!from_other.ok, "OriginKind::Other must stay denied: {from_other:?}");

    // 7. Hard lock (Baseline 1): Owner send to the same group STILL requires approval,
    // renders only 2 buttons on Feishu card, and REFUSES `ApproveAndAllowBot`.
    let as_owner = call_send(
        tok_owner.token.clone(),
        json!({
            "channel": "feishu_chat",
            "target": GROUP_NAME,
            "identity": "owner",
            "body": "以我名义发送"
        }),
    )
    .await;
    assert_eq!(as_owner.result["confirm_required"], json!(true));
    let ap_owner = as_owner.result["approval_id"].as_str().unwrap().to_owned();
    let owner_card = cards::render_card(&cards::CardModel {
        approval_id: ap_owner.clone(),
        kind: ApprovalKind::Send,
        status: ApprovalStatus::Pending,
        title: "发送至 A 项目群".into(),
        detail: "以我名义发送".into(),
        draft_version: 1,
        card_msg_ref: None,
        identity: Some(Identity::Owner),
        outbox_status: Some("queued_unsent".into()),
        options: vec![],
    });
    assert_eq!(owner_card["elements"][2]["actions"].as_array().unwrap().len(), 2);

    let refused = r
        .outbox
        .decide(Click {
            approval_id: ap_owner,
            surface: Surface::Desktop,
            actor_ref: "dev_owner".into(),
            is_owner: true,
            event_key: "ev_owner_refuse_allow".into(),
            draft_version: 1,
            decision: Decision::ApproveAndAllowBot { text: None },
        })
        .await
        .unwrap();
    assert_eq!(refused, DecideOutcome::NotApplied(NotApplied::Unsupported));

    // 8. Toggling the rule OFF restores confirmation for Bot sends immediately.
    let rule_id = rules[0].id.clone();
    r.outbox
        .store()
        .write(move |tx| super::bot_allow::set_enabled_in_tx(tx, &rule_id, false))
        .await
        .unwrap();
    let after_disable = call_send(
        tok_owner.token.clone(),
        json!({
            "channel": "feishu_chat",
            "target": GROUP_NAME,
            "identity": "bot",
            "body": "关闭后再次机器人同步"
        }),
    )
    .await;
    assert_eq!(after_disable.result["confirm_required"], json!(true));

    // 9. Hard lock: allowlisted GitHub repo still creates an approval card when bot Git creds are absent.
    if !super::git_comment::has_bot_credentials(ChannelKind::GithubComment) {
        r.outbox
            .store()
            .write(|tx| {
                super::bot_allow::add_by_target_in_tx(
                    tx,
                    ChannelKind::GithubComment,
                    "example-org/harbor-roster",
                    None,
                )
            })
            .await
            .unwrap();
        let gh_comment = call_send(
            tok_owner.token.clone(),
            json!({
                "channel": "github_comment",
                "target": "example-org/harbor-roster#41",
                "identity": "bot",
                "body": "自动评论需要独立 Bot 凭证"
            }),
        )
        .await;
        assert!(
            gh_comment.result["approval_id"].is_string(),
            "missing bot git creds must still force an approval card: {gh_comment:?}"
        );
    }
}
