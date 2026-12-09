//! `ApprovalOutbox` (12 §7.3) as a proptest state machine against an **independent model**.
//!
//! The model keeps its own idea of every row (versions and their texts, which version the lock is on,
//! status, attempts, auth waits, per-row planned failures) and of every card (which version it is for,
//! whether it should take effect). Each step runs the same operation on the real outbox and on the model,
//! then compares: the decide outcome click by click, every row's status, every card's status, and what
//! the transport was handed per row (count and exact text). The model never reads the database to decide
//! what should happen, so deleting a guard in the code (non-owner click, stale version, the one-renew-
//! per-pass rule, the lock check …) makes the two disagree.
//!
//! Operations: enqueue (owner / bot, confirm or not, already past its deadline), clicks (owner or not, on
//! the current or an old card, current or stale version, repeated event keys, approve-with-edit), edits,
//! planned per-row failures (transient / refused / unknown outcome), auth going down (renewable or a
//! missing scope) and up, renew that says ready while sends are still refused, the owner saying "I
//! re-authorized", sender passes, a pass whose results never get recorded followed by a restart, manual
//! retries (with and without confirming an `unknown`, with a missing or stale version; weighted so retry
//! × unknown shows up at the default case count), and invalidation.
//!
//! At the end, with auth up and no planned failures, every approved row is delivered exactly once.

use std::collections::{HashMap, VecDeque};

use proptest::prelude::*;
use tempfile::TempDir;

use super::sender::{Sender, SenderConfig};
use super::tests::{FakeTransport, click, request, seed};
use super::transport::{AuthProblem, SendError};
use super::*;
use crate::feishu::ingest::tests::open_store;

const MAX_ATTEMPTS: u32 = 3;
const MAX_AUTH_WAITS: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fail {
    Transient,
    Refused,
    Unknown,
}

#[derive(Debug, Clone)]
enum Op {
    Enqueue {
        owner: bool,
        confirm: bool,
        past_deadline: bool,
    },
    Click {
        row: usize,
        old_card: bool,
        stale: bool,
        owner: bool,
        approve: bool,
        edit: bool,
        reuse_key: Option<usize>,
    },
    Edit {
        row: usize,
    },
    Plan {
        row: usize,
        fail: Fail,
    },
    AuthDown {
        scope: bool,
    },
    AuthUp,
    RenewLies(bool),
    OwnerSaysAuthorized,
    Pass,
    CrashPass,
    Restart,
    Retry {
        row: usize,
        ack: bool,
        /// Send no version or a wrong one (an old client, a stale screen).
        stale: bool,
        /// Pick an `unknown` row when there is one, so retry × unknown shows up at the default case count.
        unknown_first: bool,
    },
    Invalidate {
        row: usize,
    },
}

fn op() -> impl Strategy<Value = Op> {
    let row = 0usize..8;
    prop_oneof![
        3 => (any::<bool>(), any::<bool>(), prop::bool::weighted(0.1))
            .prop_map(|(owner, confirm, past_deadline)| Op::Enqueue { owner, confirm, past_deadline }),
        6 => (row.clone(), prop::bool::weighted(0.2), prop::bool::weighted(0.2), prop::bool::weighted(0.85),
              prop::bool::weighted(0.75), prop::bool::weighted(0.1), prop::option::weighted(0.15, 0usize..8))
            .prop_map(|(row, old_card, stale, owner, approve, edit, reuse_key)| Op::Click {
                row, old_card, stale, owner, approve, edit, reuse_key,
            }),
        2 => row.clone().prop_map(|row| Op::Edit { row }),
        4 => (row.clone(), prop_oneof![1 => Just(Fail::Transient), 1 => Just(Fail::Refused), 3 => Just(Fail::Unknown)])
            .prop_map(|(row, fail)| Op::Plan { row, fail }),
        1 => any::<bool>().prop_map(|scope| Op::AuthDown { scope }),
        1 => Just(Op::AuthUp),
        1 => any::<bool>().prop_map(Op::RenewLies),
        1 => Just(Op::OwnerSaysAuthorized),
        5 => Just(Op::Pass),
        1 => Just(Op::CrashPass),
        1 => Just(Op::Restart),
        4 => (row.clone(), any::<bool>(), prop::bool::weighted(0.2), prop::bool::weighted(0.7))
            .prop_map(|(row, ack, stale, unknown_first)| Op::Retry { row, ack, stale, unknown_first }),
        1 => row.prop_map(|row| Op::Invalidate { row }),
    ]
}

// ------------------------------------------------------------------ the model

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum St {
    Queued,
    Approved,
    Rejected,
    Sending,
    Sent,
    Failed,
    Awaiting { renewable: bool },
    Expired,
    Unknown,
    Invalidated,
}

impl St {
    fn db(self) -> &'static str {
        match self {
            Self::Queued => "queued_unsent",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Awaiting { .. } => "awaiting_auth",
            Self::Expired => "expired",
            Self::Unknown => "unknown",
            Self::Invalidated => "invalidated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Card {
    Pending,
    Approved,
    Rejected,
    Superseded,
    Expired,
    Invalidated,
}

impl Card {
    fn api(self) -> ApprovalStatus {
        match self {
            Self::Pending => ApprovalStatus::Pending,
            Self::Approved => ApprovalStatus::Approved,
            Self::Rejected => ApprovalStatus::Rejected,
            Self::Superseded => ApprovalStatus::Superseded,
            Self::Expired => ApprovalStatus::Expired,
            Self::Invalidated => ApprovalStatus::Invalidated,
        }
    }
}

#[derive(Debug, Clone)]
struct MCard {
    id: String,
    version: u32,
    status: Card,
}

#[derive(Debug, Clone)]
struct MRow {
    id: String,
    owner: bool,
    confirm: bool,
    bodies: Vec<String>,
    status: St,
    cards: Vec<MCard>,
    /// Version the approval lock is on (`approved_hash`).
    locked: Option<u32>,
    deadline: bool,
    attempts: u32,
    auth_waits: u32,
    plan: VecDeque<Fail>,
    /// Texts handed to the transport, in order.
    sends: Vec<String>,
}

impl MRow {
    fn version(&self) -> u32 {
        self.bodies.len() as u32
    }
    fn body(&self) -> &str {
        self.bodies.last().unwrap()
    }
    fn resume_to(&self) -> St {
        if self.confirm {
            St::Approved
        } else {
            St::Queued
        }
    }
}

#[derive(Default)]
struct Model {
    rows: Vec<MRow>,
    auth_down: Option<AuthProblem>,
    renew_lies: bool,
    keys: Vec<String>,
}

enum MOutcome {
    Sent,
    Auth(AuthProblem),
    Fail(Fail),
}

impl Model {
    fn renew(&self) -> bool {
        self.renew_lies || self.auth_down.is_none()
    }

    fn hand_over(&mut self, i: usize) -> MOutcome {
        let down = self.auth_down;
        let r = &mut self.rows[i];
        // What goes out is the current text, and for a confirmed row only the locked version.
        assert!(
            !r.confirm || r.locked == Some(r.version()),
            "model would send an unlocked confirmed row"
        );
        let body = r.body().to_owned();
        r.sends.push(body);
        if r.owner
            && let Some(p) = down
        {
            return MOutcome::Auth(p);
        }
        match r.plan.pop_front() {
            Some(f) => MOutcome::Fail(f),
            None => MOutcome::Sent,
        }
    }

    /// Returns `true` when the row is now parked on a renewable problem (a renew may resend it).
    fn record(&mut self, i: usize, o: MOutcome) -> bool {
        let r = &mut self.rows[i];
        match o {
            MOutcome::Sent => {
                r.status = St::Sent;
                r.auth_waits = 0;
                false
            }
            MOutcome::Auth(p) => {
                r.auth_waits += 1;
                if r.auth_waits >= MAX_AUTH_WAITS {
                    r.status = St::Failed;
                    false
                } else {
                    let renewable = p.renewable();
                    r.status = St::Awaiting { renewable };
                    renewable
                }
            }
            MOutcome::Fail(f) => {
                r.attempts += 1;
                r.status = match f {
                    Fail::Transient if r.attempts < MAX_ATTEMPTS => r.resume_to(),
                    Fail::Unknown => St::Unknown,
                    _ => St::Failed,
                };
                false
            }
        }
    }

    fn pass(&mut self, crash: bool) {
        // Expire first.
        for r in &mut self.rows {
            if r.deadline && matches!(r.status, St::Queued | St::Approved | St::Awaiting { .. }) {
                r.status = St::Expired;
                if let Some(c) = r.cards.last_mut()
                    && c.status == Card::Pending
                {
                    c.status = Card::Expired;
                }
            }
        }
        let mut renewed: Vec<usize> = Vec::new();
        // Parked on a renewable problem (re-check interval 0 → due): renew, resume.
        let parked: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.rows[i].status == St::Awaiting { renewable: true })
            .collect();
        if !parked.is_empty() && self.renew() {
            for i in parked {
                self.rows[i].status = self.rows[i].resume_to();
                renewed.push(i);
            }
        }
        let mut claim: Vec<usize> = (0..self.rows.len())
            .filter(|&i| {
                let r = &self.rows[i];
                r.status == St::Approved || (r.status == St::Queued && !r.confirm)
            })
            .collect();
        for _round in 0..2 {
            if claim.is_empty() {
                break;
            }
            let mut hit = Vec::new();
            for &i in &claim {
                self.rows[i].status = St::Sending;
                let o = self.hand_over(i);
                if crash {
                    continue;
                }
                if self.record(i, o) && !renewed.contains(&i) {
                    hit.push(i);
                }
            }
            if hit.is_empty() || !self.renew() {
                break;
            }
            claim = hit
                .into_iter()
                .filter(|&i| matches!(self.rows[i].status, St::Awaiting { .. }))
                .collect();
            for &i in &claim {
                self.rows[i].status = self.rows[i].resume_to();
                renewed.push(i);
            }
        }
    }

    fn owner_says_authorized(&mut self) {
        if !self.renew() {
            return;
        }
        for i in 0..self.rows.len() {
            if self.rows[i].owner && matches!(self.rows[i].status, St::Awaiting { .. }) {
                self.rows[i].status = self.rows[i].resume_to();
            }
        }
        self.pass(false);
    }

    fn editable(&self, i: usize) -> bool {
        matches!(
            self.rows[i].status,
            St::Queued | St::Approved | St::Awaiting { .. } | St::Failed | St::Expired
        )
    }

    /// Applies an edit; the new card's id comes from the real result (ids are opaque to the model).
    fn edit(&mut self, i: usize, body: String, new_card: Option<String>) {
        let r = &mut self.rows[i];
        r.bodies.push(body);
        r.status = St::Queued;
        r.locked = None;
        r.attempts = 0;
        r.auth_waits = 0;
        r.deadline = false;
        if r.confirm {
            if let Some(c) = r.cards.last_mut()
                && matches!(c.status, Card::Pending | Card::Approved | Card::Expired)
            {
                c.status = Card::Superseded;
            }
            let v = r.version();
            r.cards.push(MCard {
                id: new_card.expect("confirmed row gets a new card"),
                version: v,
                status: Card::Pending,
            });
        }
    }
}

// ------------------------------------------------------------------ the real thing

struct World {
    _dir: TempDir,
    outbox: Outbox,
    transport: Arc<FakeTransport>,
    sender: Sender,
    model: Model,
    n: u32,
}

fn cfg() -> SenderConfig {
    SenderConfig {
        max_attempts: MAX_ATTEMPTS,
        max_auth_waits: MAX_AUTH_WAITS,
        backoff: std::time::Duration::ZERO,
        auth_recheck: std::time::Duration::ZERO,
        batch: 1000,
        ..SenderConfig::default()
    }
}

impl World {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        seed(&store).await;
        let outbox = Outbox::new(store);
        let transport = Arc::new(FakeTransport::default());
        let sender = Sender::new(outbox.clone(), transport.clone(), cfg());
        Self {
            _dir: dir,
            outbox,
            transport,
            sender,
            model: Model::default(),
            n: 0,
        }
    }

    fn sync_auth(&self) {
        *self.transport.owner_auth_down.lock().unwrap() = self.model.auth_down;
        *self.transport.renew_lies.lock().unwrap() = self.model.renew_lies;
    }

    fn pick(&self, row: usize) -> Option<usize> {
        (!self.model.rows.is_empty()).then(|| row % self.model.rows.len())
    }

    fn current_card(&self, outbox_id: &str) -> Option<String> {
        let id = outbox_id.to_owned();
        self.outbox
            .store()
            .read_blocking(move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT approval_id FROM outbox WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    async fn apply(&mut self, op: Op) -> Result<(), TestCaseError> {
        match op {
            Op::Enqueue {
                owner,
                confirm,
                past_deadline,
            } => {
                self.n += 1;
                let body = format!("msg {}", self.n);
                let identity = if owner {
                    Identity::Owner
                } else {
                    Identity::Bot
                };
                let mut q = request(identity, confirm, &body);
                if past_deadline {
                    q.send_by = Some(1);
                }
                let rec = self.outbox.enqueue(q).await.unwrap();
                let confirm = owner || confirm;
                prop_assert_eq!(rec.approval_id.is_some(), confirm);
                self.model.rows.push(MRow {
                    id: rec.outbox_id,
                    owner,
                    confirm,
                    bodies: vec![body],
                    status: St::Queued,
                    cards: rec
                        .approval_id
                        .into_iter()
                        .map(|id| MCard {
                            id,
                            version: 1,
                            status: Card::Pending,
                        })
                        .collect(),
                    locked: None,
                    deadline: past_deadline,
                    attempts: 0,
                    auth_waits: 0,
                    plan: VecDeque::new(),
                    sends: vec![],
                });
            }
            Op::Click {
                row,
                old_card,
                stale,
                owner,
                approve,
                edit,
                reuse_key,
            } => {
                let Some(i) = self.pick(row) else {
                    return Ok(());
                };
                let cards = self.model.rows[i].cards.clone();
                let Some(card) = (if old_card && cards.len() >= 2 {
                    cards.get(cards.len() - 2)
                } else {
                    cards.last()
                }) else {
                    return Ok(());
                };
                let ci = cards.iter().position(|c| c.id == card.id).unwrap();
                let key = match reuse_key {
                    Some(k) if !self.model.keys.is_empty() => {
                        self.model.keys[k % self.model.keys.len()].clone()
                    }
                    _ => {
                        self.n += 1;
                        format!("k{}", self.n)
                    }
                };
                let v = match (stale, card.version) {
                    (false, v) => v,
                    (true, 1) => 2,
                    (true, v) => v - 1,
                };
                self.n += 1;
                let new_text = format!("edit {}", self.n);
                let decision = match (approve, edit) {
                    (true, true) => Decision::Approve {
                        text: Some(new_text.clone()),
                    },
                    (true, false) => Decision::Approve { text: None },
                    (false, _) => Decision::Reject { reason: None },
                };
                let mut c = click(&card.id, &key, v, decision);
                c.is_owner = owner;
                let got = self.outbox.decide(c).await.unwrap();

                // What the model says should happen.
                let expected = if self.model.keys.contains(&key) {
                    DecideOutcome::Duplicate
                } else {
                    self.model.keys.push(key);
                    if !owner {
                        DecideOutcome::NotApplied(NotApplied::NotOwner)
                    } else if card.status != Card::Pending {
                        DecideOutcome::NotApplied(NotApplied::AlreadyDecided(card.status.api()))
                    } else if v != card.version {
                        DecideOutcome::NotApplied(NotApplied::StaleVersion {
                            current: card.version,
                        })
                    } else {
                        let r = &self.model.rows[i];
                        prop_assert_eq!(
                            r.status,
                            St::Queued,
                            "a pending card belongs to a queued row"
                        );
                        if approve {
                            if edit {
                                let new_card = self.current_card(&r.id);
                                self.model.edit(i, new_text, new_card);
                            } else {
                                self.model.rows[i].cards[ci].status = Card::Approved;
                            }
                            let r = &mut self.model.rows[i];
                            r.cards.last_mut().unwrap().status = Card::Approved;
                            r.status = St::Approved;
                            r.locked = Some(r.version());
                            DecideOutcome::Applied {
                                status: ApprovalStatus::Approved,
                                outbox: Some((r.id.clone(), OutboxStatus::Approved)),
                            }
                        } else {
                            let r = &mut self.model.rows[i];
                            r.cards[ci].status = Card::Rejected;
                            r.status = St::Rejected;
                            DecideOutcome::Applied {
                                status: ApprovalStatus::Rejected,
                                outbox: Some((r.id.clone(), OutboxStatus::Rejected)),
                            }
                        }
                    }
                };
                prop_assert_eq!(got, expected);
            }
            Op::Edit { row } => {
                let Some(i) = self.pick(row) else {
                    return Ok(());
                };
                self.n += 1;
                let body = format!("edit {}", self.n);
                let got = self
                    .outbox
                    .edit(&self.model.rows[i].id, body.clone(), EditBy::Agent, None)
                    .await;
                if self.model.editable(i) {
                    let ed = got.unwrap();
                    prop_assert_eq!(ed.draft_version, self.model.rows[i].version() + 1);
                    let old = self.model.rows[i].cards.last().map(|c| c.id.clone());
                    prop_assert_eq!(ed.superseded, old);
                    self.model.edit(i, body, ed.approval_id);
                } else {
                    prop_assert!(
                        matches!(got, Err(OutboxError::NotEditable { .. })),
                        "edit on {:?} should be refused",
                        self.model.rows[i].status
                    );
                }
            }
            Op::Plan { row, fail } => {
                let Some(i) = self.pick(row) else {
                    return Ok(());
                };
                let r = &mut self.model.rows[i];
                r.plan.push_back(fail);
                self.transport
                    .plan
                    .lock()
                    .unwrap()
                    .entry(r.id.clone())
                    .or_default()
                    .push_back(Err(match fail {
                        Fail::Transient => SendError::Transient("planned".into()),
                        Fail::Refused => SendError::Permanent("planned".into()),
                        Fail::Unknown => SendError::Unknown("planned".into()),
                    }));
            }
            Op::AuthDown { scope } => {
                self.model.auth_down = Some(if scope {
                    AuthProblem::ScopeMissing
                } else {
                    AuthProblem::Expired
                });
            }
            Op::AuthUp => self.model.auth_down = None,
            Op::RenewLies(b) => self.model.renew_lies = b,
            Op::OwnerSaysAuthorized => {
                self.sync_auth();
                self.sender.auth_restored(Identity::Owner).await.unwrap();
                self.model.owner_says_authorized();
            }
            Op::Pass => {
                self.sync_auth();
                self.sender.pass().await.unwrap();
                self.model.pass(false);
            }
            Op::CrashPass => {
                // Every result write fails: what was handed over stays `sending`.
                self.sync_auth();
                self.outbox
                    .store()
                    .write(|tx| {
                        tx.execute_batch(
                            "CREATE TEMP TRIGGER crash BEFORE UPDATE ON outbox WHEN OLD.status = 'sending'
                             BEGIN SELECT RAISE(ABORT, 'crash'); END",
                        )?;
                        Ok::<_, StoreError>(())
                    })
        .await
                    .unwrap();
                self.sender.pass().await.unwrap();
                self.outbox
                    .store()
                    .write(|tx| {
                        tx.execute_batch("DROP TRIGGER temp.crash")?;
                        Ok::<_, StoreError>(())
                    })
                    .await
                    .unwrap();
                self.model.pass(true);
            }
            Op::Restart => {
                self.sender = Sender::new(self.outbox.clone(), self.transport.clone(), cfg());
                self.sender.recover_after_restart().await.unwrap();
                for r in &mut self.model.rows {
                    if r.status == St::Sending {
                        r.status = St::Unknown;
                    }
                }
            }
            Op::Retry {
                row,
                ack,
                stale,
                unknown_first,
            } => {
                let unknown = unknown_first
                    .then(|| self.model.rows.iter().position(|r| r.status == St::Unknown))
                    .flatten();
                let Some(i) = unknown.or_else(|| self.pick(row)) else {
                    return Ok(());
                };
                let v = self.model.rows[i].version();
                let shown = match (stale, row % 2) {
                    (false, _) => Some(v),
                    (true, 0) => None,
                    (true, _) => Some(v + 1),
                };
                let got = self.outbox.retry(&self.model.rows[i].id, shown, ack).await;
                let r = &mut self.model.rows[i];
                let approved_now = r.locked == Some(v)
                    && r.cards
                        .last()
                        .is_some_and(|c| c.version == v && c.status == Card::Approved);
                let allowed = !stale
                    && match r.status {
                        St::Failed | St::Expired | St::Awaiting { .. } => true,
                        St::Unknown => ack,
                        _ => false,
                    }
                    && (!r.confirm || approved_now);
                if allowed {
                    let next = r.resume_to();
                    prop_assert_eq!(got.unwrap(), parse_tag::<OutboxStatus>(next.db()).unwrap());
                    r.status = next;
                    r.attempts = 0;
                    r.auth_waits = 0;
                    r.deadline = false;
                } else {
                    prop_assert!(got.is_err(), "retry on {:?} should be refused", r.status);
                }
            }
            Op::Invalidate { row } => {
                let Some(i) = self.pick(row) else {
                    return Ok(());
                };
                let got = self
                    .outbox
                    .invalidate(&self.model.rows[i].id, "replied myself")
                    .await
                    .unwrap();
                let r = &mut self.model.rows[i];
                let applies = matches!(r.status, St::Queued | St::Approved | St::Awaiting { .. });
                prop_assert_eq!(got, applies);
                if applies {
                    r.status = St::Invalidated;
                    r.locked = None;
                    if let Some(c) = r.cards.last_mut()
                        && matches!(c.status, Card::Pending | Card::Approved)
                    {
                        c.status = Card::Invalidated;
                    }
                }
            }
        }
        Ok(())
    }

    fn check(&self) -> Result<(), TestCaseError> {
        let (rows, cards, double): (HashMap<String, String>, HashMap<String, String>, i64) = self
            .outbox
            .store()
            .read_blocking(|c| {
                let rows = c
                    .prepare("SELECT id, status FROM outbox")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let cards = c
                    .prepare("SELECT id, status FROM approvals")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let double: i64 = c.query_row(
                    "SELECT count(*) FROM (SELECT approval_id FROM approval_actions
                       WHERE applied = 1 AND action IN ('approve','reject') GROUP BY approval_id HAVING count(*) > 1)",
                    [],
                    |r| r.get(0),
                )?;
                Ok::<_, StoreError>((rows, cards, double))
            })
            .unwrap();
        prop_assert_eq!(double, 0, "a card took effect twice");
        let sent = self.transport.sent.lock().unwrap().clone();
        let mut per_row: HashMap<&str, Vec<&str>> = HashMap::new();
        for m in &sent {
            per_row
                .entry(m.outbox_id.as_str())
                .or_default()
                .push(m.body.as_str());
        }
        for r in &self.model.rows {
            prop_assert_eq!(
                rows.get(&r.id).map(String::as_str),
                Some(r.status.db()),
                "row {} status",
                r.id
            );
            for c in &r.cards {
                let want = tag(&c.status.api());
                prop_assert_eq!(
                    cards.get(&c.id).map(String::as_str),
                    Some(want.as_str()),
                    "card {} (v{}) of row {}",
                    c.id,
                    c.version,
                    r.id
                );
            }
            let got = per_row.remove(r.id.as_str()).unwrap_or_default();
            let want: Vec<&str> = r.sends.iter().map(String::as_str).collect();
            prop_assert_eq!(got, want, "hand-overs of row {}", r.id);
        }
        prop_assert!(per_row.is_empty(), "sends for rows the model never made");
        Ok(())
    }
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(64)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), ..ProptestConfig::default() })]

    #[test]
    fn approval_outbox_state_machine(ops in prop::collection::vec(op(), 1..60)) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut w = World::new().await;
            for op in ops {
                w.apply(op).await?;
                w.check()?;
            }
            // Auth back, no more planned failures: the owner says so, and every approved row goes out
            // exactly once (授权恢复后精确投递一次).
            w.model.auth_down = None;
            w.model.renew_lies = false;
            w.transport.plan.lock().unwrap().clear();
            for r in &mut w.model.rows {
                r.plan.clear();
            }
            w.apply(Op::OwnerSaysAuthorized).await?;
            w.check()?;
            for r in &w.model.rows {
                prop_assert!(
                    !matches!(r.status, St::Approved | St::Awaiting { .. })
                        && !(r.status == St::Queued && !r.confirm),
                    "row {} left undelivered as {:?}",
                    r.id,
                    r.status
                );
                if r.status == St::Sent {
                    prop_assert_eq!(r.sends.last().map(String::as_str), Some(r.body()));
                }
            }
            Ok(())
        })?;
    }
}
