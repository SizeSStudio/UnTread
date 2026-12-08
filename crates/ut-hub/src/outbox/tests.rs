//! Outbox: enqueue / decide / edit semantics, the sender's claim-and-record loop, S14 (auth expired →
//! renew → resend once) against a fake `lark-cli` script, and the Feishu card path.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;
use tempfile::TempDir;
use ut_protocol::api::types::Origin;

use super::sender::{PassReport, Sender, SenderConfig};
use super::transport::{AuthProblem, AuthState, OutboundMessage, SendError, Transport};
use super::*;
use crate::feishu::ingest::tests::{OWNER, RecordingWake, open_store};
use crate::feishu::openapi::BoxFut;

pub(crate) const LANE: &str = "th_fake_lane";
pub(crate) const GROUP: &str = "oc_fake_group";

pub(crate) fn request(identity: Identity, confirm: bool, body: &str) -> SendRequest {
    SendRequest {
        origin_lane: LANE.into(),
        origin_run: Some("r_fake".into()),
        origin: Origin {
            kind: OriginKind::Owner,
            label: "desktop".into(),
        },
        project_id: None,
        outbound_id: None,
        channel: ChannelKind::FeishuChat,
        target_ref: GROUP.into(),
        target_display: "A 项目群".into(),
        identity,
        confirm,
        body: body.into(),
        meta: OutboxMeta::default(),
        send_by: None,
    }
}

/// Scripted transport: pops one result per send (default `Ok`), records every send.
#[derive(Default)]
pub(crate) struct FakeTransport {
    pub script: Mutex<VecDeque<Result<String, SendError>>>,
    pub sent: Mutex<Vec<OutboundMessage>>,
    pub auth: Mutex<Option<AuthState>>,
    pub renews: Mutex<u32>,
    /// While set, every owner-identity send is refused with an auth error (bot sends are unaffected:
    /// the tenant token renews itself).
    pub owner_auth_down: Mutex<bool>,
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
            if msg.identity == Identity::Owner && *self.owner_auth_down.lock().unwrap() {
                return Err(SendError::Auth {
                    problem: AuthProblem::Expired,
                    detail: "expired".into(),
                });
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
            if *self.owner_auth_down.lock().unwrap() {
                return AuthState::NotReady(AuthProblem::Expired);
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
    wake: Arc<RecordingWake>,
    transport: Arc<FakeTransport>,
    sender: Sender,
}

fn rig() -> Rig {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let wake = Arc::new(RecordingWake::default());
    let outbox = Outbox::new(store, wake.clone());
    let transport = Arc::new(FakeTransport::default());
    let sender = Sender::new(outbox.clone(), transport.clone(), fast_cfg());
    Rig {
        _dir: dir,
        outbox,
        wake,
        transport,
        sender,
    }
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
    let id = id.to_owned();
    outbox
        .store()
        .read_blocking(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT status FROM outbox WHERE id = ?1",
                [id],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

fn events(outbox: &Outbox) -> Vec<String> {
    outbox
        .store()
        .read_blocking(|c| {
            let v = c
                .prepare("SELECT source_msg_id FROM inputs WHERE kind = 'outbox' ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok::<_, StoreError>(v)
        })
        .unwrap()
}

#[tokio::test]
async fn send_returns_queued_unsent_and_owner_always_needs_a_card() {
    let r = rig();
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

    // Even if a row is forced to `approved` without a lock, the sender's claim refuses it. (The schema's
    // CHECK does not catch this case: `approved_hash = content_hash` is NULL, not false, when the lock is
    // missing — reported in the PR.)
    let id = rec.outbox_id.clone();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute("UPDATE outbox SET status = 'approved' WHERE id = ?1", [&id])?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
    assert_eq!(r.transport.sends(), 0);
    let id = rec.outbox_id.clone();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE outbox SET status = 'queued_unsent' WHERE id = ?1",
                [&id],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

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
async fn rejects_bad_requests() {
    let r = rig();
    let mut q = request(Identity::Owner, true, "hi");
    q.target_display = "oc_fake_group".into();
    assert!(matches!(
        r.outbox.enqueue(q).await,
        Err(OutboxError::Invalid(_))
    ));
    let mut q = request(Identity::Bot, true, "hi");
    q.channel = ChannelKind::Email;
    assert!(r.outbox.enqueue(q).await.is_err());
    assert!(
        r.outbox
            .enqueue(request(Identity::Owner, true, "  "))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn one_click_takes_effect_and_the_sender_sends_once() {
    let r = rig();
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
    assert_eq!(r.wake.0.lock().unwrap().as_slice(), [LANE]);

    let rep = r.sender.pass().await.unwrap();
    assert_eq!(rep.sent, 1);
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
    assert_eq!(r.transport.sends(), 1);
    let sent = r.transport.sent.lock().unwrap()[0].clone();
    assert_eq!(sent.body, "周五对一下进度");
    assert_eq!(sent.idem_key, rec.outbox_id);
    assert_eq!(status(&r.outbox, &rec.outbox_id), "sent");
    let ev = events(&r.outbox);
    assert_eq!(
        ev,
        [
            format!("{}:approved:v1", rec.outbox_id),
            format!("{}:sent", rec.outbox_id)
        ]
    );
    let applied: i64 = r
        .outbox
        .store()
        .read_blocking(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT count(*) FROM approval_actions WHERE approval_id = ?1 AND applied = 1",
                [ap],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(applied, 1);
}

#[tokio::test]
async fn edit_voids_the_old_approval_and_old_version_clicks() {
    let r = rig();
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, true, "v1"))
        .await
        .unwrap();
    let ap = rec.approval_id.clone().unwrap();
    r.outbox
        .decide(click(&ap, "k1", 1, approve()))
        .await
        .unwrap();
    // Edited after approval but before the sender ran: back to queued; the decided card is superseded by a
    // new one at v2 (a card takes effect once).
    let ed = r
        .outbox
        .edit(&rec.outbox_id, "v2".into(), EditBy::Agent, None)
        .await
        .unwrap();
    assert_eq!(ed.draft_version, 2);
    let ap2 = ed.approval_id.clone().unwrap();
    assert_ne!(ap2, ap);
    assert_eq!(status(&r.outbox, &rec.outbox_id), "queued_unsent");
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
    assert_eq!(
        r.outbox
            .decide(click(&ap, "k2", 2, approve()))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::AlreadyDecided(ApprovalStatus::Superseded))
    );
    // A pending card is edited in place: v3 on the same new card, old-version clicks refused.
    let ed = r
        .outbox
        .edit(&rec.outbox_id, "v3-draft".into(), EditBy::Agent, None)
        .await
        .unwrap();
    assert_eq!(ed.approval_id.as_deref(), Some(ap2.as_str()));
    assert_eq!(
        r.outbox
            .decide(click(&ap2, "k3", 2, approve()))
            .await
            .unwrap(),
        DecideOutcome::NotApplied(NotApplied::StaleVersion { current: 3 })
    );
    // Approve-with-edit: edit to v4 and approve v4 in one go.
    let out = r
        .outbox
        .decide(click(
            &ap2,
            "k4",
            3,
            Decision::Approve {
                text: Some("v4".into()),
            },
        ))
        .await
        .unwrap();
    assert!(matches!(out, DecideOutcome::Applied { .. }));
    r.sender.pass().await.unwrap();
    let sent = r.transport.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body, "v4");
    let revs: i64 = r
        .outbox
        .store()
        .read_blocking(|c| {
            Ok::<_, StoreError>(
                c.query_row("SELECT count(*) FROM outbox_revisions", [], |r| r.get(0))?,
            )
        })
        .unwrap();
    assert_eq!(revs, 4);
    // Sent text is history.
    assert!(matches!(
        r.outbox
            .edit(&rec.outbox_id, "v4".into(), EditBy::Owner, None)
            .await,
        Err(OutboxError::NotEditable { .. })
    ));
}

#[tokio::test]
async fn transient_failures_retry_then_fail_and_unknown_is_never_resent() {
    let r = rig();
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
    // Manual retry puts it back with the same key.
    r.outbox.retry(&a.outbox_id).await.unwrap();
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
}

#[tokio::test]
async fn crash_mid_send_becomes_unknown() {
    let r = rig();
    let a = r
        .outbox
        .enqueue(request(Identity::Bot, false, "a"))
        .await
        .unwrap();
    let id = a.outbox_id.clone();
    r.outbox
        .store()
        .write(move |tx| {
            tx.execute("UPDATE outbox SET status = 'sending' WHERE id = ?1", [id])?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(r.sender.recover_after_restart().await.unwrap(), 1);
    assert_eq!(status(&r.outbox, &a.outbox_id), "unknown");
    assert_eq!(r.sender.pass().await.unwrap().sent, 0);
}

#[tokio::test]
async fn auth_wait_counts_separately_and_resumes_once() {
    let r = rig();
    let rec = r
        .outbox
        .enqueue(request(Identity::Owner, true, "到群里"))
        .await
        .unwrap();
    let ap = rec.approval_id.clone().unwrap();
    r.outbox
        .decide(click(&ap, "k", 1, approve()))
        .await
        .unwrap();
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

fn waiting_counts_e(c: &rusqlite::Connection) -> Result<WaitingCounts, StoreError> {
    Ok(waiting_counts(c)?)
}

// ------------------------------------------------------------------ S14 with a fake lark-cli

/// A shell script standing in for `lark-cli`: the first send answers 230027, `auth status` says ready, the
/// next send succeeds. It logs each call (args, stdin, env names) to files in its dir.
#[cfg(unix)]
fn fake_lark_cli(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("lark-cli");
    let script = r#"#!/bin/sh
d="$(dirname "$0")"
echo "$*" >> "$d/calls.log"
env | cut -d= -f1 | sort >> "$d/env.log"
case "$1 $2" in
  "auth status")
    echo '{"identities":{"user":{"status":"ready"},"bot":{"status":"ready"}}}'
    exit 0 ;;
  "im +messages-send")
    cat > "$d/stdin.$(wc -l < "$d/calls.log" | tr -d ' ')"
    if [ ! -f "$d/sent_once_failed" ]; then
      touch "$d/sent_once_failed"
      echo 'Error: access denied code=230027 user_unauthorized (token t-fake-tenant-xyz, user ou_fake_owner)' >&2
      exit 1
    fi
    echo '{"ok":true,"data":{"message_id":"om_fake_sent_1"}}'
    exit 0 ;;
esac
echo "unexpected: $*" >&2
exit 2
"#;
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[cfg(unix)]
#[tokio::test]
async fn s14_auth_expired_renews_then_sends_exactly_once_via_lark_cli() {
    use super::lark_cli::{LarkCli, LarkCliConfig};
    use super::transport::{BotTransport, Router};
    use crate::feishu::openapi::OpenApi;
    use crate::feishu::redact::{Redactor, SecretString};

    let dir = TempDir::new().unwrap();
    let cli_dir = dir.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let bin = fake_lark_cli(&cli_dir);
    let store = open_store(&dir);
    let wake = Arc::new(RecordingWake::default());
    let outbox = Outbox::new(store, wake);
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
    let ev = events(&outbox);
    assert_eq!(
        ev,
        [
            format!("{}:approved:v1", rec.outbox_id),
            format!("{}:awaiting_auth:1", rec.outbox_id),
            format!("{}:sent", rec.outbox_id),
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
    // The error kept for the owner is redacted.
    let err: Option<String> = {
        let id = rec.outbox_id.clone();
        outbox
            .store()
            .read_blocking(move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT error_json FROM outbox WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    };
    assert!(err.is_none(), "cleared once sent");
}

#[cfg(unix)]
#[tokio::test]
async fn lark_cli_errors_are_redacted() {
    use super::lark_cli::{LarkCli, LarkCliConfig, LarkCliError};
    use crate::feishu::redact::Redactor;
    let dir = TempDir::new().unwrap();
    let bin = fake_lark_cli(dir.path());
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
    value: serde_json::Value,
) -> (crate::feishu::EventHeader, crate::feishu::CardActionTrigger) {
    let header = serde_json::from_value(json!({
        "event_id": event_id, "event_type": "card.action.trigger"
    }))
    .unwrap();
    let action = serde_json::from_value(json!({
        "operator": { "open_id": operator },
        "action": { "tag": "button", "value": value },
        "context": { "open_message_id": "om_card_1", "open_chat_id": "oc_fake_dm" }
    }))
    .unwrap();
    (header, action)
}

#[tokio::test]
async fn feishu_card_click_approves_and_reconnect_repushes_pending() {
    use crate::feishu::ingest::CardActionSink;
    let r = rig();
    let poster = Arc::new(FakePoster::default());
    let cards = cards::ApprovalCards::new(
        r.outbox.clone(),
        poster.clone(),
        Some(OWNER.into()),
        Some(r.sender.kicker()),
    );
    let a = r
        .outbox
        .enqueue(request(Identity::Owner, true, "提醒 ou_fake_alex 交表"))
        .await
        .unwrap();
    let b = r
        .outbox
        .enqueue(request(Identity::Owner, true, "第二条"))
        .await
        .unwrap();
    // Name cache: the card shows names, never ids (§6-2).
    r.outbox
        .store()
        .write(|tx| {
            crate::feishu::ingest::upsert_name(tx, "person", "ou_fake_alex", "Alex", tx.now())?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(cards.push_pending().await.unwrap(), 2);
    assert_eq!(cards.push_pending().await.unwrap(), 0);
    let posted = poster.posted.lock().unwrap().clone();
    let text = posted[0].to_string();
    assert!(
        text.contains("Alex") && !text.contains("ou_fake_alex"),
        "{text}"
    );
    assert!(text.contains("以你的名义"));

    let ap_a = a.approval_id.clone().unwrap();
    let value = json!({ "ut": "ut_approval", "ap": ap_a, "v": 1, "d": "approve" });
    // Someone else in the chat clicks: refused.
    let (h, act) = card_click("ev_1", "ou_fake_alex", value.clone());
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "error");
    // The owner clicks; Feishu delivers it twice.
    let (h, act) = card_click("ev_2", OWNER, value.clone());
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["type"], "success");
    assert!(resp["card"]["data"].to_string().contains("已批准"));
    assert!(!resp["card"]["data"].to_string().contains("\"action\""));
    let (h, act) = card_click("ev_2", OWNER, value);
    let resp = cards.on_card_action(h, act).await.unwrap().unwrap();
    assert_eq!(resp["toast"]["content"], "已收到");
    // Other cards' clicks are not ours.
    let (h, act) = card_click("ev_3", OWNER, json!({ "foo": 1 }));
    assert!(cards.on_card_action(h, act).await.unwrap().is_none());

    assert_eq!(r.sender.pass().await.unwrap().sent, 1);
    assert_eq!(status(&r.outbox, &a.outbox_id), "sent");
    assert!(cards.refresh(&ap_a).await.unwrap());

    // Reconnect: the still-pending card (b) is posted again; the old copy points to the new one.
    assert_eq!(cards.repush_pending().await.unwrap(), 1);
    let posted = poster.posted.lock().unwrap().len();
    assert_eq!(posted, 3);
    let upd = poster.updated.lock().unwrap().clone();
    assert!(
        upd.iter()
            .any(|(m, c)| m == "om_card_2" && c.to_string().contains("重新推送"))
    );
    assert_eq!(status(&r.outbox, &b.outbox_id), "queued_unsent");
}
