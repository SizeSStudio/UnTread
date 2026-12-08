//! The only code that sends. Each pass:
//!
//! 1. claims due rows in one transaction (`approved`, or `queued_unsent` without confirm) by moving them
//!    to `sending` — and only if `approved_hash = content_hash` still holds for confirmed rows;
//! 2. recomputes the hash from the claimed snapshot and refuses to send on mismatch (belt and braces);
//! 3. hands each to the [`Transport`] outside any transaction, then records the result.
//!
//! Auth failures park the row in `awaiting_auth` (not an attempt). The pass then asks the transport to
//! renew; if that works the parked rows go straight back to `approved` and are sent in the same pass, still
//! with their original lock and idempotency key (12 §3.3, S14). Rows found in `sending` at startup are
//! marked `unknown`: the process died mid-send and we never resend on doubt.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use serde_json::json;
use tokio::sync::Notify;
use tracing::{info, warn};
use ut_protocol::api::views::{Identity, OutboxStatus};

use crate::outbox::transport::{AuthState, OutboundMessage, SendError, Transport};
use crate::outbox::{Outbox, OutboxError, content_hash, lane_event, parse_tag, tag};
use crate::store::{WriteTx, now_ms};

#[derive(Debug, Clone)]
pub struct SenderConfig {
    /// Failed sends before giving up (status `failed`) ※.
    pub max_attempts: u32,
    /// First retry delay; doubles per attempt ※.
    pub backoff: Duration,
    pub max_backoff: Duration,
    /// How often a row waiting on auth re-checks by itself ※ (the owner saying "authorized" checks at once).
    pub auth_recheck: Duration,
    /// Rows claimed per pass.
    pub batch: usize,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            backoff: Duration::from_secs(30),
            max_backoff: Duration::from_secs(30 * 60),
            auth_recheck: Duration::from_secs(10 * 60),
            batch: 20,
        }
    }
}

/// What one pass did (tests and logs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassReport {
    pub sent: usize,
    pub awaiting_auth: usize,
    pub retry_later: usize,
    pub failed: usize,
    pub unknown: usize,
    pub expired: usize,
    pub resumed_after_auth: usize,
}

pub struct Sender {
    outbox: Outbox,
    transport: Arc<dyn Transport>,
    cfg: SenderConfig,
    kick: Arc<Notify>,
    // One pass at a time: two overlapping passes could not double-send (the claim is atomic) but would make
    // the auth-renew step race itself.
    pass: tokio::sync::Mutex<()>,
}

struct Claimed {
    msg: OutboundMessage,
    origin_lane: String,
    target_display: String,
    content_hash: String,
    confirm_required: bool,
    attempts: u32,
}

enum Outcome {
    Sent(String),
    Failed(SendError),
}

impl Sender {
    pub fn new(outbox: Outbox, transport: Arc<dyn Transport>, cfg: SenderConfig) -> Self {
        Self {
            outbox,
            transport,
            cfg,
            kick: Arc::new(Notify::new()),
            pass: tokio::sync::Mutex::new(()),
        }
    }

    /// Wake the loop now (after an approval, after the owner says auth is back).
    pub fn kicker(&self) -> Arc<Notify> {
        self.kick.clone()
    }

    /// Runs passes until the task is dropped: on every kick, and at least every `tick`.
    pub async fn run(self: Arc<Self>, tick: Duration) {
        if let Err(e) = self.recover_after_restart().await {
            warn!(error = %e, "outbox restart recovery failed");
        }
        loop {
            if let Err(e) = self.pass().await {
                warn!(error = %e, "outbox pass failed");
            }
            tokio::select! {
                () = self.kick.notified() => {}
                () = tokio::time::sleep(tick) => {}
            }
        }
    }

    /// Rows left in `sending` by a crash → `unknown` (never resent automatically), with an event each.
    pub async fn recover_after_restart(&self) -> Result<usize, OutboxError> {
        let (n, lanes) = self
            .outbox
            .store()
            .write(|tx| {
                let rows: Vec<(String, String, String)> = tx
                    .prepare("SELECT id, origin_lane, target_display FROM outbox WHERE status = 'sending'")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let mut lanes = vec![];
                for (id, lane, target) in &rows {
                    tx.execute(
                        "UPDATE outbox SET status = 'unknown', error_json = ?2, updated_at = ?3 WHERE id = ?1",
                        params![
                            id,
                            json!({ "reason": "主重启时这条正在发送，不确定是否已发出；请到目标处确认，需要时手动重试" })
                                .to_string(),
                            tx.now()
                        ],
                    )?;
                    if lane_event(
                        tx,
                        lane,
                        &format!("{id}:unknown:restart"),
                        &json!({ "outbox_id": id, "status": "unknown", "target": target }),
                    )? {
                        lanes.push(lane.clone());
                    }
                }
                Ok::<_, OutboxError>((rows.len(), lanes))
            })
            .await?;
        self.outbox.wake_all(&lanes);
        Ok(n)
    }

    /// The owner says auth is back (or a probe saw it): check, and if usable, resend parked rows now.
    pub async fn auth_restored(&self, identity: Identity) -> Result<PassReport, OutboxError> {
        if self.transport.renew(identity).await != AuthState::Ready {
            return Ok(PassReport::default());
        }
        let resumed = self.resume_parked(identity).await?;
        let mut report = self.pass().await?;
        report.resumed_after_auth += resumed;
        Ok(report)
    }

    /// One pass: expire, re-check parked rows that are due, claim, send, renew-and-resend on auth failure.
    pub async fn pass(&self) -> Result<PassReport, OutboxError> {
        let _guard = self.pass.lock().await;
        let mut report = PassReport {
            expired: self.expire_due().await?,
            ..PassReport::default()
        };

        // Parked rows whose re-check time came: try renewing before claiming.
        for identity in self.parked_due().await? {
            if self.transport.renew(identity).await == AuthState::Ready {
                report.resumed_after_auth += self.resume_parked(identity).await?;
            }
        }

        // At most two rounds: the second only re-sends what a successful renew just un-parked.
        for _round in 0..2 {
            let claimed = self.claim().await?;
            if claimed.is_empty() {
                break;
            }
            let mut auth_hit: Vec<Identity> = Vec::new();
            for c in claimed {
                let outcome = if content_hash(
                    c.msg.identity,
                    c.msg.channel,
                    &c.msg.target_ref,
                    &c.msg.meta,
                    &c.msg.body,
                ) != c.content_hash
                {
                    // The row changed under us in a way the claim did not catch: do not send it.
                    Outcome::Failed(SendError::Permanent(
                        "content hash mismatch at send time".into(),
                    ))
                } else {
                    match self.transport.send(&c.msg).await {
                        Ok(r) => Outcome::Sent(r),
                        Err(e) => Outcome::Failed(e),
                    }
                };
                if let Outcome::Failed(SendError::Auth { .. }) = &outcome
                    && !auth_hit.contains(&c.msg.identity)
                {
                    auth_hit.push(c.msg.identity);
                }
                self.record(c, outcome, &mut report).await?;
            }
            let mut resumed = 0;
            for identity in auth_hit {
                if self.transport.renew(identity).await == AuthState::Ready {
                    resumed += self.resume_parked(identity).await?;
                }
            }
            report.resumed_after_auth += resumed;
            if resumed == 0 {
                break;
            }
        }
        if report != PassReport::default() {
            info!(?report, "outbox pass");
        }
        Ok(report)
    }

    async fn expire_due(&self) -> Result<usize, OutboxError> {
        let (n, lanes) = self
            .outbox
            .store()
            .write(|tx| {
                let rows: Vec<(String, String, String)> = tx
                    .prepare(
                        "SELECT id, origin_lane, target_display FROM outbox
                         WHERE send_by IS NOT NULL AND send_by <= ?1
                           AND status IN ('queued_unsent', 'approved', 'awaiting_auth')",
                    )?
                    .query_map([tx.now()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let mut lanes = vec![];
                for (id, lane, target) in &rows {
                    tx.execute(
                        "UPDATE outbox SET status = 'expired', updated_at = ?2 WHERE id = ?1",
                        params![id, tx.now()],
                    )?;
                    tx.execute(
                        "UPDATE approvals SET status = 'expired' WHERE outbox_id = ?1 AND status = 'pending'",
                        [id],
                    )?;
                    if lane_event(
                        tx,
                        lane,
                        &format!("{id}:expired"),
                        &json!({ "outbox_id": id, "status": "expired", "target": target }),
                    )? {
                        lanes.push(lane.clone());
                    }
                }
                Ok::<_, OutboxError>((rows.len(), lanes))
            })
            .await?;
        self.outbox.wake_all(&lanes);
        Ok(n)
    }

    async fn parked_due(&self) -> Result<Vec<Identity>, OutboxError> {
        let now = now_ms();
        self.outbox
            .store()
            .read(move |c| {
                let ids: Vec<String> = c
                    .prepare(
                        "SELECT DISTINCT identity FROM outbox
                         WHERE status = 'awaiting_auth' AND (next_try_at IS NULL OR next_try_at <= ?1)",
                    )?
                    .query_map([now], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok::<_, OutboxError>(ids.iter().filter_map(|s| parse_tag(s)).collect())
            })
            .await
    }

    /// `awaiting_auth` → back in the queue with lock and key untouched.
    async fn resume_parked(&self, identity: Identity) -> Result<usize, OutboxError> {
        let ident = tag(&identity);
        self.outbox
            .store()
            .write(move |tx| {
                let n = tx.execute(
                    "UPDATE outbox SET status = CASE WHEN confirm_required = 1 THEN 'approved' ELSE 'queued_unsent' END,
                            next_try_at = NULL, updated_at = ?2
                     WHERE status = 'awaiting_auth' AND identity = ?1",
                    params![ident, tx.now()],
                )?;
                Ok::<_, OutboxError>(n)
            })
            .await
    }

    async fn claim(&self) -> Result<Vec<Claimed>, OutboxError> {
        let batch = self.cfg.batch as i64;
        self.outbox
            .store()
            .write(move |tx| claim_in_tx(tx, batch))
            .await
    }

    async fn record(
        &self,
        c: Claimed,
        outcome: Outcome,
        report: &mut PassReport,
    ) -> Result<(), OutboxError> {
        let cfg = self.cfg.clone();
        let (status, lane) = match &outcome {
            Outcome::Sent(_) => (OutboxStatus::Sent, true),
            Outcome::Failed(SendError::Auth { .. }) => (OutboxStatus::AwaitingAuth, true),
            Outcome::Failed(SendError::Transient(_)) if c.attempts + 1 < cfg.max_attempts => {
                // Stays in the queue; not worth an event per retry.
                (
                    if c.confirm_required {
                        OutboxStatus::Approved
                    } else {
                        OutboxStatus::QueuedUnsent
                    },
                    false,
                )
            }
            Outcome::Failed(SendError::Unknown(_)) => (OutboxStatus::Unknown, true),
            Outcome::Failed(_) => (OutboxStatus::Failed, true),
        };
        match status {
            OutboxStatus::Sent => report.sent += 1,
            OutboxStatus::AwaitingAuth => report.awaiting_auth += 1,
            OutboxStatus::Unknown => report.unknown += 1,
            OutboxStatus::Failed => report.failed += 1,
            _ => report.retry_later += 1,
        }
        let woke = self
            .outbox
            .store()
            .write(move |tx| record_in_tx(tx, &c, &outcome, status, lane, &cfg))
            .await?;
        self.outbox.wake_all(&woke);
        Ok(())
    }
}

fn claim_in_tx(tx: &WriteTx<'_>, batch: i64) -> Result<Vec<Claimed>, OutboxError> {
    struct Row {
        id: String,
        identity: String,
        channel: String,
        target_ref: String,
        meta: String,
        body: String,
        idem: String,
        lane: String,
        display: String,
        confirm: bool,
        attempts: u32,
        hash: String,
    }
    let rows: Vec<Row> = tx
        .prepare(
            "SELECT id, identity, channel, target_ref, meta_json, body, idem_key, origin_lane, target_display,
                    confirm_required, attempts, content_hash
             FROM outbox
             WHERE (status = 'approved' OR (status = 'queued_unsent' AND confirm_required = 0))
               AND (next_try_at IS NULL OR next_try_at <= ?1)
             ORDER BY updated_at LIMIT ?2",
        )?
        .query_map(params![tx.now(), batch], |r| {
            Ok(Row {
                id: r.get(0)?,
                identity: r.get(1)?,
                channel: r.get(2)?,
                target_ref: r.get(3)?,
                meta: r.get(4)?,
                body: r.get(5)?,
                idem: r.get(6)?,
                lane: r.get(7)?,
                display: r.get(8)?,
                confirm: r.get(9)?,
                attempts: r.get(10)?,
                hash: r.get(11)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let (Some(identity), Some(channel)) = (parse_tag(&row.identity), parse_tag(&row.channel))
        else {
            continue;
        };
        // The guard is in the WHERE: a confirmed row only moves if its lock still matches its content.
        let n = tx.execute(
            "UPDATE outbox SET status = 'sending', updated_at = ?2
             WHERE id = ?1
               AND (status = 'approved' OR (status = 'queued_unsent' AND confirm_required = 0))
               AND (confirm_required = 0 OR (approval_id IS NOT NULL AND approved_hash = content_hash))",
            params![row.id, tx.now()],
        )?;
        if n == 0 {
            continue;
        }
        out.push(Claimed {
            msg: OutboundMessage {
                outbox_id: row.id,
                identity,
                channel,
                target_ref: row.target_ref,
                meta: serde_json::from_str(&row.meta)?,
                body: row.body,
                idem_key: row.idem,
            },
            origin_lane: row.lane,
            target_display: row.display,
            content_hash: row.hash,
            confirm_required: row.confirm,
            attempts: row.attempts,
        });
    }
    Ok(out)
}

fn backoff_ms(cfg: &SenderConfig, attempts: u32) -> i64 {
    let base = cfg.backoff.as_millis() as i64;
    let max = cfg.max_backoff.as_millis() as i64;
    base.saturating_mul(1_i64 << attempts.min(20)).min(max)
}

fn record_in_tx(
    tx: &WriteTx<'_>,
    c: &Claimed,
    outcome: &Outcome,
    status: OutboxStatus,
    emit: bool,
    cfg: &SenderConfig,
) -> Result<Vec<String>, OutboxError> {
    let id = &c.msg.outbox_id;
    let now = tx.now();
    let mut payload =
        json!({ "outbox_id": id, "status": tag(&status), "target": c.target_display });
    let key = match outcome {
        Outcome::Sent(sent_ref) => {
            tx.execute(
                "UPDATE outbox SET status = 'sent', sent_ref = ?2, sent_at = ?3, error_json = NULL, next_try_at = NULL,
                        updated_at = ?3
                 WHERE id = ?1 AND status = 'sending'",
                params![id, sent_ref, now],
            )?;
            format!("{id}:sent")
        }
        Outcome::Failed(SendError::Auth { problem, .. }) => {
            let reason = format!("awaiting_auth:{}", problem.code());
            tx.execute(
                "UPDATE outbox SET status = 'awaiting_auth', auth_waits = auth_waits + 1, next_try_at = ?2,
                        error_json = ?3, updated_at = ?4
                 WHERE id = ?1 AND status = 'sending'",
                params![
                    id,
                    now + cfg.auth_recheck.as_millis() as i64,
                    json!({ "reason": reason, "action_hint": "settings:connectors", "hint": problem.hint() })
                        .to_string(),
                    now
                ],
            )?;
            payload["reason"] = json!(reason);
            payload["hint"] = json!(problem.hint());
            let waits: i64 =
                tx.query_row("SELECT auth_waits FROM outbox WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
            format!("{id}:awaiting_auth:{waits}")
        }
        Outcome::Failed(e) => {
            let next = matches!(status, OutboxStatus::Approved | OutboxStatus::QueuedUnsent)
                .then(|| now + backoff_ms(cfg, c.attempts));
            tx.execute(
                "UPDATE outbox SET status = ?2, attempts = attempts + 1, next_try_at = ?3, error_json = ?4,
                        updated_at = ?5
                 WHERE id = ?1 AND status = 'sending'",
                params![id, tag(&status), next, json!({ "reason": e.to_string() }).to_string(), now],
            )?;
            payload["reason"] = json!(e.to_string());
            format!("{id}:{}", tag(&status))
        }
    };
    let mut lanes = vec![];
    if emit && lane_event(tx, &c.origin_lane, &key, &payload)? {
        lanes.push(c.origin_lane.clone());
    }
    Ok(lanes)
}
