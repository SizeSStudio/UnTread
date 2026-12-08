//! `ApprovalOutbox` (12 §7.3) as a proptest state machine: random interleavings of enqueue, clicks (owner /
//! not, current / stale version, repeated event keys), edits, auth going down and up, and sender passes.
//!
//! After every step:
//! - an approval has at most one applied decisive action;
//! - a row is handed to the transport at most once per auth refusal plus once more, and that once more only
//!   if it is now `sent`;
//! - what was delivered is the row's current text, locked by an approved card (for confirm-required rows);
//!   every refused attempt carried one of the row's revisions, and only after an applied approve.
//!
//! At the end, with auth up, passes deliver every approved row exactly once (授权恢复后精确投递一次).

use std::collections::{HashMap, HashSet};

use proptest::prelude::*;
use tempfile::TempDir;

use super::sender::Sender;
use super::tests::{FakeTransport, click, fast_cfg, request};
use super::transport::OutboundMessage;
use super::*;
use crate::feishu::ingest::tests::{RecordingWake, open_store};

#[derive(Debug, Clone)]
enum Op {
    Enqueue {
        owner: bool,
        confirm: bool,
    },
    Click {
        row: usize,
        key: u8,
        stale: bool,
        owner: bool,
        approve: bool,
    },
    Edit {
        row: usize,
    },
    AuthDown,
    AuthUp,
    Pass,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (any::<bool>(), any::<bool>()).prop_map(|(owner, confirm)| Op::Enqueue { owner, confirm }),
        4 => (0usize..6, 0u8..8, prop::bool::weighted(0.2), prop::bool::weighted(0.85), prop::bool::weighted(0.75))
            .prop_map(|(row, key, stale, owner, approve)| Op::Click { row, key, stale, owner, approve }),
        1 => (0usize..6).prop_map(|row| Op::Edit { row }),
        1 => Just(Op::AuthDown),
        1 => Just(Op::AuthUp),
        3 => Just(Op::Pass),
    ]
}

struct Row {
    outbox_id: String,
    approval_id: Option<String>,
    version: u32,
}

struct World {
    _dir: TempDir,
    outbox: Outbox,
    transport: Arc<FakeTransport>,
    sender: Sender,
    rows: Vec<Row>,
    auth_up: bool,
    n: u32,
}

/// Per-row facts read back from the db.
struct Fact {
    status: String,
    confirm: bool,
    content_hash: String,
    approved_hash: Option<String>,
    approval_status: Option<String>,
    auth_waits: usize,
    revisions: HashSet<String>,
    ever_approved: bool,
}

impl World {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let outbox = Outbox::new(open_store(&dir), Arc::new(RecordingWake::default()));
        let transport = Arc::new(FakeTransport::default());
        let sender = Sender::new(outbox.clone(), transport.clone(), fast_cfg());
        Self {
            _dir: dir,
            outbox,
            transport,
            sender,
            rows: vec![],
            auth_up: true,
            n: 0,
        }
    }

    /// One sender pass under the current auth state: while down, owner sends are refused with an auth
    /// error and renew says "expired".
    async fn pass(&self) {
        *self.transport.owner_auth_down.lock().unwrap() = !self.auth_up;
        self.sender.pass().await.unwrap();
    }

    async fn apply(&mut self, op: Op) {
        match op {
            Op::Enqueue { owner, confirm } => {
                self.n += 1;
                let identity = if owner {
                    Identity::Owner
                } else {
                    Identity::Bot
                };
                let rec = self
                    .outbox
                    .enqueue(request(identity, confirm, &format!("msg {}", self.n)))
                    .await
                    .unwrap();
                self.rows.push(Row {
                    outbox_id: rec.outbox_id,
                    approval_id: rec.approval_id,
                    version: 1,
                });
            }
            Op::Click {
                row,
                key,
                stale,
                owner,
                approve,
            } => {
                if self.rows.is_empty() {
                    return;
                }
                let r = &self.rows[row % self.rows.len()];
                let Some(ap) = &r.approval_id else { return };
                let v = match (stale, r.version) {
                    (false, v) => v,
                    (true, 1) => 2,
                    (true, v) => v - 1,
                };
                let decision = if approve {
                    Decision::Approve { text: None }
                } else {
                    Decision::Reject { reason: None }
                };
                let mut c = click(ap, &format!("k{key}"), v, decision);
                c.is_owner = owner;
                self.outbox.decide(c).await.unwrap();
            }
            Op::Edit { row } => {
                if self.rows.is_empty() {
                    return;
                }
                let len = self.rows.len();
                let r = &mut self.rows[row % len];
                self.n += 1;
                if let Ok(ed) = self
                    .outbox
                    .edit(
                        &r.outbox_id,
                        format!("edit {}", self.n),
                        EditBy::Agent,
                        None,
                    )
                    .await
                {
                    r.version = ed.draft_version;
                    r.approval_id = ed.approval_id;
                }
            }
            Op::AuthDown => self.auth_up = false,
            Op::AuthUp => self.auth_up = true,
            Op::Pass => self.pass().await,
        }
    }

    fn facts(&self) -> (i64, HashMap<String, Fact>) {
        self.outbox
            .store()
            .read_blocking(|c| {
                let double: i64 = c.query_row(
                    "SELECT count(*) FROM (SELECT approval_id FROM approval_actions
                       WHERE applied = 1 AND action IN ('approve','reject') GROUP BY approval_id HAVING count(*) > 1)",
                    [],
                    |r| r.get(0),
                )?;
                let mut rows: HashMap<String, Fact> = c
                    .prepare(
                        "SELECT o.id, o.status, o.confirm_required, o.content_hash, o.approved_hash, a.status, o.auth_waits,
                                EXISTS(SELECT 1 FROM approval_actions x JOIN approvals a2 ON a2.id = x.approval_id
                                       WHERE a2.outbox_id = o.id AND x.applied = 1 AND x.action = 'approve')
                         FROM outbox o LEFT JOIN approvals a ON a.id = o.approval_id",
                    )?
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            Fact {
                                status: r.get(1)?,
                                confirm: r.get(2)?,
                                content_hash: r.get(3)?,
                                approved_hash: r.get(4)?,
                                approval_status: r.get(5)?,
                                auth_waits: r.get::<_, u32>(6)? as usize,
                                revisions: HashSet::new(),
                                ever_approved: r.get(7)?,
                            },
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let mut revs = c.prepare("SELECT outbox_id, content_hash FROM outbox_revisions")?;
                let revs = revs
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (id, h) in revs {
                    if let Some(f) = rows.get_mut(&id) {
                        f.revisions.insert(h);
                    }
                }
                Ok::<_, StoreError>((double, rows))
            })
            .unwrap()
    }

    fn check(&self) -> Result<(), TestCaseError> {
        let sent: Vec<OutboundMessage> = self.transport.sent.lock().unwrap().clone();
        let (double, rows) = self.facts();
        prop_assert_eq!(double, 0, "an approval took effect twice");
        let mut per_row: HashMap<&str, Vec<&OutboundMessage>> = HashMap::new();
        for m in &sent {
            per_row.entry(m.outbox_id.as_str()).or_default().push(m);
        }
        for (id, msgs) in per_row {
            let f = &rows[id];
            let delivered = usize::from(f.status == "sent");
            prop_assert_eq!(
                msgs.len(),
                f.auth_waits + delivered,
                "row {} handed over {} times with {} refusals, status {}",
                id,
                msgs.len(),
                f.auth_waits,
                f.status
            );
            for m in &msgs {
                let h = content_hash(m.identity, m.channel, &m.target_ref, &m.meta, &m.body);
                prop_assert!(
                    f.revisions.contains(&h),
                    "sent text that was never a revision"
                );
                if f.confirm {
                    prop_assert!(
                        f.ever_approved,
                        "confirm-required row handed over without an applied approve"
                    );
                }
            }
            if delivered == 1 {
                let last = msgs.last().unwrap();
                let h = content_hash(
                    last.identity,
                    last.channel,
                    &last.target_ref,
                    &last.meta,
                    &last.body,
                );
                prop_assert_eq!(&h, &f.content_hash);
                if f.confirm {
                    prop_assert_eq!(
                        Some(&h),
                        f.approved_hash.as_ref(),
                        "delivered text is not the approved text"
                    );
                    prop_assert_eq!(f.approval_status.as_deref(), Some("approved"));
                }
            }
        }
        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn approval_outbox_state_machine(ops in prop::collection::vec(op(), 1..40)) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut w = World::new();
            for op in ops {
                w.apply(op).await;
                w.check()?;
            }
            // Auth back: everything approved goes out exactly once. Parked rows wait for their re-check
            // time, so the owner's "authorized" (auth_restored) is what brings them back here.
            w.auth_up = true;
            *w.transport.owner_auth_down.lock().unwrap() = false;
            w.sender.auth_restored(Identity::Owner).await.unwrap();
            w.pass().await;
            w.check()?;
            let (_, rows) = w.facts();
            for (id, f) in &rows {
                let should_be_sent = (f.confirm && f.approval_status.as_deref() == Some("approved"))
                    || (!f.confirm && f.status != "invalidated");
                if should_be_sent {
                    prop_assert_eq!(&f.status, "sent", "row {} not delivered after auth came back", id);
                }
            }
            Ok(())
        })?;
    }
}
