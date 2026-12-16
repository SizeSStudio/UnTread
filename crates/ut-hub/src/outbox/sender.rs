//! The only code that sends. Each pass:
//!
//! 1. claims due rows in one transaction (`approved`, or `queued_unsent` without confirm) by moving them
//!    to `sending` — and only if `approved_hash = content_hash` still holds for confirmed rows (migration
//!    3's triggers also insist on an applied approve for the current version);
//! 2. recomputes the hash from the claimed snapshot and refuses to send on mismatch (belt and braces);
//! 3. hands each to the [`Transport`] outside any transaction, then records the result. A failed record
//!    does not stop the batch: the rest are still sent and recorded.
//!
//! Auth failures park the row in `awaiting_auth` (not an attempt). Only a problem renewing can fix
//! (expired login, the IM "not authorized" code) is renewed automatically, and a row is renewed-and-resent
//! at most once per pass; a missing scope or a missing CLI waits for the owner ([`Sender::auth_restored`]).
//! After `max_auth_waits` consecutive refusals the row is `failed`. Rows found in `sending` at startup are
//! marked `unknown`: the process died mid-send and we never resend on doubt.
//!
//! Lane events carry a class code and a fixed hint; the channel's own error text goes to the log only
//! (it is not for the agent's context).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use serde_json::json;
use tokio::sync::Notify;
use tracing::{debug, info, warn};
use ut_protocol::api::views::{ChannelKind, Identity, OutboxStatus};

use crate::feishu::openapi::BoxFut;
use crate::lane::InputKind;
use crate::outbox::mentions::{MentionCandidate, text_has_candidate_mention};
use crate::outbox::transport::{AuthState, OutboundMessage, SendError, Transport};
use crate::outbox::{
    Outbox, OutboxError, channel_idem_key, content_hash, lane_event, parse_tag, status_text, tag,
    wakes_agent,
};
use crate::store::{WriteTx, now_ms};

#[derive(Debug, Clone)]
pub struct SenderConfig {
    /// Failed sends before giving up (status `failed`) ※.
    pub max_attempts: u32,
    /// First retry delay; doubles per attempt ※.
    pub backoff: Duration,
    pub max_backoff: Duration,
    /// How often a row waiting on a renewable auth problem re-checks by itself ※ (the owner saying
    /// "authorized" checks at once).
    pub auth_recheck: Duration,
    /// Consecutive auth refusals before the row is `failed` instead of waiting again ※.
    pub max_auth_waits: u32,
    /// Rows claimed per pass.
    pub batch: usize,
    /// How long a `sending` claim remains recoverable before it becomes `unknown`.
    pub lease: Duration,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            backoff: Duration::from_secs(30),
            max_backoff: Duration::from_secs(30 * 60),
            auth_recheck: Duration::from_secs(10 * 60),
            max_auth_waits: 5,
            batch: 20,
            lease: Duration::from_secs(5 * 60),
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
    /// Results that could not be written (the row stays `sending` → `unknown` after a restart).
    pub record_errors: usize,
}

/// Best-effort live Feishu chat member fetcher invoked outside DB transactions before sending a
/// message that contains `@...` mentions, so group members who have not spoken yet (and their
/// nicknames / i18n aliases) still resolve accurately inside Scope 1.
pub trait ChatMemberResolver: Send + Sync {
    fn fetch_chat_members<'a>(
        &'a self,
        identity: Identity,
        chat_id: &'a str,
    ) -> BoxFut<'a, Result<Vec<MentionCandidate>, String>>;
}

const LIVE_MEMBER_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

fn msg_has_candidate_mention(msg: &OutboundMessage) -> bool {
    if text_has_candidate_mention(&msg.body) {
        return true;
    }
    if let Some(card) = &msg.meta.feishu_card {
        if card
            .fields
            .iter()
            .any(|f| text_has_candidate_mention(&f.value))
        {
            return true;
        }
        if card
            .sections
            .iter()
            .any(|s| text_has_candidate_mention(&s.markdown))
        {
            return true;
        }
    }
    false
}

pub struct Sender {
    outbox: Outbox,
    transport: Arc<dyn Transport>,
    member_resolver: Option<Arc<dyn ChatMemberResolver>>,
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
    auth_waits: u32,
    draft_version: u32,
    retries: u32,
}

impl Claimed {
    /// Event key prefix: version and manual-retry count, so a retried or edited row reports again.
    fn key(&self, what: &str) -> String {
        format!(
            "{}:v{}:r{}:{what}",
            self.msg.outbox_id, self.draft_version, self.retries
        )
    }
}

enum Outcome {
    Sent(String),
    Failed(SendError),
}

/// Which rows a resume may touch.
enum Resume<'a> {
    /// Periodic re-check: only problems a renew can fix.
    Renewable,
    /// The owner says auth is back: everything parked for that identity.
    All,
    /// These rows, after this pass's renew.
    Rows(&'a [String]),
}

impl Sender {
    pub fn new(outbox: Outbox, transport: Arc<dyn Transport>, cfg: SenderConfig) -> Self {
        Self {
            kick: outbox.sender_signal(),
            outbox,
            transport,
            member_resolver: None,
            cfg,
            pass: tokio::sync::Mutex::new(()),
        }
    }

    /// Attaches a best-effort live Feishu chat member resolver for Scope 1 `@mention` enrichment.
    #[must_use]
    pub fn with_member_resolver(mut self, resolver: Arc<dyn ChatMemberResolver>) -> Self {
        self.member_resolver = Some(resolver);
        self
    }

    /// Held while a pass runs: taking it waits for the pass in progress (shutdown).
    pub async fn pass_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.pass.lock().await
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
            if let Err(e) = self.watchdog().await {
                warn!(error = %e, "outbox sending watchdog failed");
            }
            if let Err(e) = self.pass().await {
                warn!(error = %e, "outbox pass failed");
            }
            tokio::select! {
                () = self.kick.notified() => {}
                () = tokio::time::sleep(tick) => {}
            }
        }
    }

    /// Claims older than the lease are treated like a crashed sender. This runs every loop, not just at boot,
    /// so a stalled sender cannot leave a row in `sending` forever.
    async fn watchdog(&self) -> Result<usize, OutboxError> {
        let cutoff = now_ms().saturating_sub(self.cfg.lease.as_millis() as i64);
        let n = self.outbox.store().write(move |tx| {
            let rows: Vec<(String, String, String, u32, u32)> = tx
                .prepare("SELECT id, origin_lane, target_display, draft_version, retries FROM outbox
                          WHERE status = 'sending' AND updated_at <= ?1")?
                .query_map([cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, lane, target, v, retries) in &rows {
                tx.execute(
                    "UPDATE outbox SET status = 'unknown', error_json = ?2, updated_at = ?3
                     WHERE id = ?1 AND status = 'sending' AND updated_at <= ?4",
                    params![id, json!({"reason":"send_lease_expired", "hint":"发送租约已过期，可能已发出；请到目标处确认后再恢复"}).to_string(), tx.now(), cutoff],
                )?;
                lane_event(tx, lane, &format!("{id}:v{v}:r{retries}:unknown:lease"), InputKind::Outbox,
                    status_text(OutboxStatus::Unknown, target),
                    json!({"outbox_id": id, "status":"unknown", "target":target, "reason":"send_lease_expired"}),
                    wakes_agent(OutboxStatus::Unknown, None))?;
            }
            Ok::<_, OutboxError>(rows.len())
        }).await?;
        if n > 0 {
            self.outbox.cards_changed();
        }
        Ok(n)
    }

    /// Rows left in `sending` by a crash → `unknown` (never resent automatically), with an event each.
    /// Also heals any `kind = 'send'` approvals wrongly voided when their drafting run ended while
    /// their linked outbox row is still `queued_unsent`.
    pub async fn recover_after_restart(&self) -> Result<usize, OutboxError> {
        let (n, healed) = self
            .outbox
            .store()
            .write(|tx| {
                let rows: Vec<(String, String, String, u32, u32)> = tx
                    .prepare(
                        "SELECT id, origin_lane, target_display, draft_version, retries FROM outbox
                         WHERE status = 'sending'",
                    )?
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                for (id, lane, target, v, retries) in &rows {
                    tx.execute(
                        "UPDATE outbox SET status = 'unknown', error_json = ?2, updated_at = ?3 WHERE id = ?1",
                        params![
                            id,
                            json!({ "reason": "restart_mid_send", "hint": "主重启时这条正在发送，可能已发出；请到目标处确认，确认没发出再手动重试" })
                                .to_string(),
                            tx.now()
                        ],
                    )?;
                    lane_event(
                        tx,
                        lane,
                        &format!("{id}:v{v}:r{retries}:unknown:restart"),
                        InputKind::Outbox,
                        status_text(OutboxStatus::Unknown, target),
                        json!({ "outbox_id": id, "status": "unknown", "target": target, "reason": "restart_mid_send" }),
                        wakes_agent(OutboxStatus::Unknown, None),
                    )?;
                }
                let healed = super::heal_voided_send_approvals_in_tx(tx)?;
                if healed > 0 {
                    tracing::info!(healed, "restored wrongly voided send approvals on startup");
                }
                Ok::<_, OutboxError>((rows.len(), healed))
            })
            .await?;
        if n > 0 || healed > 0 {
            self.outbox.cards_changed();
        }
        Ok(n)
    }

    /// The owner says auth is back (or re-installed the CLI): check, and if usable, resend parked rows now.
    pub async fn auth_restored(&self, identity: Identity) -> Result<PassReport, OutboxError> {
        if self.transport.renew(identity).await != AuthState::Ready {
            return Ok(PassReport::default());
        }
        let resumed = self.resume_parked(identity, Resume::All).await?.len();
        let mut report = self.pass().await?;
        report.resumed_after_auth += resumed;
        Ok(report)
    }

    /// One pass: expire, re-check parked rows that are due, claim, send, renew-and-resend once on auth failure.
    pub async fn pass(&self) -> Result<PassReport, OutboxError> {
        let _guard = self.pass.lock().await;
        let mut report = PassReport {
            expired: self.expire_due().await?,
            ..PassReport::default()
        };

        // Rows renewed-and-resent in this pass: at most once each.
        let mut renewed: HashSet<String> = HashSet::new();
        // Parked rows whose re-check time came (renewable problems only): renew before claiming.
        for identity in self.parked_due().await? {
            if self.transport.renew(identity).await == AuthState::Ready {
                let ids = self.resume_parked(identity, Resume::Renewable).await?;
                report.resumed_after_auth += ids.len();
                renewed.extend(ids);
            }
        }

        let mut claimed = self.claim(None).await?;
        // At most two rounds: the second only re-sends the rows this pass's renew just un-parked.
        for _round in 0..2 {
            if claimed.is_empty() {
                break;
            }
            let mut auth_hit: Vec<(Identity, String)> = Vec::new();
            for mut c in claimed {
                let outcome = if content_hash(
                    c.msg.identity,
                    c.msg.channel,
                    &c.msg.target_ref,
                    &c.target_display,
                    &c.msg.meta,
                    &c.msg.body,
                ) != c.content_hash
                {
                    // The row changed under us in a way the claim did not catch: do not send it.
                    Outcome::Failed(SendError::Permanent(
                        "content hash mismatch at send time".into(),
                    ))
                } else {
                    if c.msg.channel == ChannelKind::FeishuChat
                        && msg_has_candidate_mention(&c.msg)
                        && let Some(resolver) = &self.member_resolver
                    {
                        match tokio::time::timeout(
                            LIVE_MEMBER_LOOKUP_TIMEOUT,
                            resolver.fetch_chat_members(c.msg.identity, &c.msg.target_ref),
                        )
                        .await
                        {
                            Ok(Ok(live)) => c.msg.mention_catalog.merge_chat_members(live),
                            Ok(Err(e)) => {
                                debug!(
                                    outbox = %c.msg.outbox_id,
                                    error = %e,
                                    "live Feishu chat member lookup failed; falling back to local mention catalog"
                                );
                            }
                            Err(_) => {
                                debug!(
                                    outbox = %c.msg.outbox_id,
                                    "live Feishu chat member lookup timed out; falling back to local mention catalog"
                                );
                            }
                        }
                    }
                    match self.transport.send(&c.msg).await {
                        Ok(r) => Outcome::Sent(r),
                        Err(e) => Outcome::Failed(e),
                    }
                };
                if let Outcome::Failed(SendError::Auth { problem, .. }) = &outcome
                    && problem.renewable()
                    && !renewed.contains(&c.msg.outbox_id)
                {
                    auth_hit.push((c.msg.identity, c.msg.outbox_id.clone()));
                }
                let id = c.msg.outbox_id.clone();
                if let Err(e) = self.record(c, outcome, &mut report).await {
                    // Keep going: the rest of the batch is already claimed and must be sent and recorded.
                    warn!(outbox = %id, error = %e, "outbox result not recorded; row stays sending");
                    report.record_errors += 1;
                    auth_hit.retain(|(_, r)| r != &id);
                }
            }
            let mut retry_rows: Vec<String> = Vec::new();
            let mut identities: Vec<Identity> = Vec::new();
            for (i, _) in &auth_hit {
                if !identities.contains(i) {
                    identities.push(*i);
                }
            }
            for identity in identities {
                if self.transport.renew(identity).await != AuthState::Ready {
                    continue;
                }
                let rows: Vec<String> = auth_hit
                    .iter()
                    .filter(|(i, _)| *i == identity)
                    .map(|(_, r)| r.clone())
                    .collect();
                let ids = self.resume_parked(identity, Resume::Rows(&rows)).await?;
                report.resumed_after_auth += ids.len();
                renewed.extend(ids.iter().cloned());
                retry_rows.extend(ids);
            }
            if retry_rows.is_empty() {
                break;
            }
            claimed = self.claim(Some(retry_rows)).await?;
        }
        if report != PassReport::default() {
            info!(?report, "outbox pass");
        }
        Ok(report)
    }

    async fn expire_due(&self) -> Result<usize, OutboxError> {
        let n = self
            .outbox
            .store()
            .write(|tx| {
                let rows: Vec<(String, String, String, u32, u32)> = tx
                    .prepare(
                        "SELECT id, origin_lane, target_display, draft_version, retries FROM outbox
                         WHERE send_by IS NOT NULL AND send_by <= ?1
                           AND status IN ('queued_unsent', 'approved', 'awaiting_auth')",
                    )?
                    .query_map([tx.now()], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                for (id, lane, target, v, retries) in &rows {
                    tx.execute(
                        "UPDATE outbox SET status = 'expired', updated_at = ?2 WHERE id = ?1",
                        params![id, tx.now()],
                    )?;
                    tx.execute(
                        "UPDATE approvals SET status = 'expired' WHERE outbox_id = ?1 AND status = 'pending'",
                        [id],
                    )?;
                    lane_event(
                        tx,
                        lane,
                        &format!("{id}:v{v}:r{retries}:expired"),
                        InputKind::Outbox,
                        status_text(OutboxStatus::Expired, target),
                        json!({ "outbox_id": id, "status": "expired", "target": target }),
                        wakes_agent(OutboxStatus::Expired, None),
                    )?;
                }
                Ok::<_, OutboxError>(rows.len())
            })
            .await?;
        if n > 0 {
            self.outbox.cards_changed();
        }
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
                         WHERE status = 'awaiting_auth' AND next_try_at IS NOT NULL AND next_try_at <= ?1
                           AND json_extract(error_json, '$.renewable') = 1",
                    )?
                    .query_map([now], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok::<_, OutboxError>(ids.iter().filter_map(|s| parse_tag(s)).collect())
            })
            .await
    }

    /// `awaiting_auth` → back in the queue with lock and key untouched. Returns the rows it moved.
    async fn resume_parked(
        &self,
        identity: Identity,
        which: Resume<'_>,
    ) -> Result<Vec<String>, OutboxError> {
        let ident = tag(&identity);
        let (filter, rows): (&str, Option<Vec<String>>) = match which {
            Resume::All => ("1", None),
            Resume::Renewable => ("json_extract(error_json, '$.renewable') = 1", None),
            Resume::Rows(r) => ("id IN (SELECT value FROM json_each(?3))", Some(r.to_vec())),
        };
        let sql = format!(
            "UPDATE outbox SET status = CASE WHEN confirm_required = 1 THEN 'approved' ELSE 'queued_unsent' END,
                    next_try_at = NULL, updated_at = ?2
             WHERE status = 'awaiting_auth' AND identity = ?1 AND {filter}
             RETURNING id"
        );
        self.outbox
            .store()
            .write(move |tx| {
                let mut st = tx.prepare(&sql)?;
                let ids = match &rows {
                    None => st
                        .query_map(params![ident, tx.now()], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()?,
                    Some(rows) => st
                        .query_map(
                            params![ident, tx.now(), serde_json::to_string(rows)?],
                            |r| r.get(0),
                        )?
                        .collect::<rusqlite::Result<Vec<String>>>()?,
                };
                Ok::<_, OutboxError>(ids)
            })
            .await
    }

    async fn claim(&self, only: Option<Vec<String>>) -> Result<Vec<Claimed>, OutboxError> {
        let batch = self.cfg.batch as i64;
        let lease_ms = self.cfg.lease.as_millis() as i64;
        self.outbox
            .store()
            .write(move |tx| claim_in_tx(tx, batch, lease_ms, only.as_deref()))
            .await
    }

    async fn record(
        &self,
        c: Claimed,
        outcome: Outcome,
        report: &mut PassReport,
    ) -> Result<(), OutboxError> {
        let cfg = self.cfg.clone();
        let status = match &outcome {
            Outcome::Sent(_) => OutboxStatus::Sent,
            Outcome::Failed(SendError::Auth { .. }) if c.auth_waits + 1 >= cfg.max_auth_waits => {
                OutboxStatus::Failed
            }
            Outcome::Failed(SendError::Auth { .. }) => OutboxStatus::AwaitingAuth,
            Outcome::Failed(SendError::Transient(_)) if c.attempts + 1 < cfg.max_attempts => {
                if c.confirm_required {
                    OutboxStatus::Approved
                } else {
                    OutboxStatus::QueuedUnsent
                }
            }
            Outcome::Failed(SendError::Unknown(_)) => OutboxStatus::Unknown,
            Outcome::Failed(_) => OutboxStatus::Failed,
        };
        if let Outcome::Failed(e) = &outcome {
            // The channel's words stay here (already redacted); events get a class code only.
            warn!(outbox = %c.msg.outbox_id, class = e.class(), detail = %e, "outbox send failed");
        }
        self.outbox
            .store()
            .write(move |tx| record_in_tx(tx, &c, &outcome, status, &cfg))
            .await?;
        match status {
            OutboxStatus::Sent => report.sent += 1,
            OutboxStatus::AwaitingAuth => report.awaiting_auth += 1,
            OutboxStatus::Unknown => report.unknown += 1,
            OutboxStatus::Failed => report.failed += 1,
            _ => report.retry_later += 1,
        }
        if !matches!(status, OutboxStatus::Approved | OutboxStatus::QueuedUnsent) {
            self.outbox.cards_changed();
        }
        Ok(())
    }
}

fn claim_in_tx(
    tx: &WriteTx<'_>,
    batch: i64,
    lease_ms: i64,
    only: Option<&[String]>,
) -> Result<Vec<Claimed>, OutboxError> {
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
        auth_waits: u32,
        version: u32,
        retries: u32,
    }
    let only_json = only.map(serde_json::to_string).transpose()?;
    let rows: Vec<Row> = tx
        .prepare(
            "SELECT id, identity, channel, target_ref, meta_json, body, idem_key, origin_lane, target_display,
                    confirm_required, attempts, content_hash, auth_waits, draft_version, retries
             FROM outbox
             WHERE (status = 'approved' OR (status = 'queued_unsent' AND confirm_required = 0))
               AND (next_try_at IS NULL OR next_try_at <= ?1)
               AND (?3 IS NULL OR id IN (SELECT value FROM json_each(?3)))
             ORDER BY updated_at LIMIT ?2",
        )?
        .query_map(params![tx.now(), batch, only_json], |r| {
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
                auth_waits: r.get(12)?,
                version: r.get(13)?,
                retries: r.get(14)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let (Some(identity), Some(channel)) = (parse_tag(&row.identity), parse_tag(&row.channel))
        else {
            continue;
        };
        if !matches!(
            channel,
            ut_protocol::api::views::ChannelKind::FeishuChat
                | ut_protocol::api::views::ChannelKind::FeishuDm
                | ut_protocol::api::views::ChannelKind::GithubComment
                | ut_protocol::api::views::ChannelKind::GitlabComment
        ) {
            let reason =
                format!("channel {channel:?} has no installed transport; delivery is refused");
            tx.execute(
                "UPDATE outbox SET status = 'failed', error_json = ?2, updated_at = ?3
                 WHERE id = ?1 AND status IN ('approved', 'queued_unsent')",
                params![
                    row.id,
                    json!({"reason":"transport_not_installed", "hint": reason}).to_string(),
                    tx.now()
                ],
            )?;
            lane_event(
                tx,
                &row.lane,
                &format!("{}:transport_not_installed", row.id),
                InputKind::Outbox,
                status_text(OutboxStatus::Failed, &row.display),
                json!({"outbox_id": row.id, "status":"failed", "reason":"transport_not_installed"}),
                true,
            )?;
            continue;
        }
        // Defense in depth: never auto-send an unapproved Bot git comment using the owner's
        // personal `gh`/`glab` login when dedicated bot git credentials are not configured.
        if identity == Identity::Bot
            && matches!(
                channel,
                ut_protocol::api::views::ChannelKind::GithubComment
                    | ut_protocol::api::views::ChannelKind::GitlabComment
            )
            && !row.confirm
            && !crate::outbox::git_comment::has_bot_credentials(channel)
        {
            let reason = "未配置机器人专用 Git 凭据（UT_BOT_GH_TOKEN/UT_BOT_GITLAB_TOKEN），拒绝免审批以本机账号代发";
            tx.execute(
                "UPDATE outbox SET status = 'failed', error_json = ?2, updated_at = ?3
                 WHERE id = ?1 AND status IN ('approved', 'queued_unsent')",
                params![
                    row.id,
                    json!({"reason":"git_bot_credentials_missing", "hint": reason}).to_string(),
                    tx.now()
                ],
            )?;
            lane_event(
                tx,
                &row.lane,
                &format!("{}:git_bot_credentials_missing", row.id),
                InputKind::Outbox,
                status_text(OutboxStatus::Failed, &row.display),
                json!({"outbox_id": row.id, "status":"failed", "reason":"git_bot_credentials_missing"}),
                true,
            )?;
            continue;
        }
        let meta: ut_protocol::api::views::OutboxMeta = serde_json::from_str(&row.meta)?;
        let is_feishu = matches!(channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm);
        let resolved_mentions = if !meta.mentions.is_empty() && is_feishu {
            match crate::outbox::resolve_mentions_in_tx(
                tx,
                channel,
                &row.target_ref,
                &meta.mentions,
            ) {
                Ok(list) => list,
                Err(err) => {
                    let reason = err.to_string();
                    tx.execute(
                        "UPDATE outbox SET status = 'failed', error_json = ?2, updated_at = ?3
                         WHERE id = ?1 AND status IN ('approved', 'queued_unsent')",
                        params![
                            row.id,
                            json!({"reason":"mentions_unresolved", "hint": reason}).to_string(),
                            tx.now()
                        ],
                    )?;
                    lane_event(
                        tx,
                        &row.lane,
                        &format!("{}:v{}:mentions_unresolved", row.id, row.version),
                        InputKind::Outbox,
                        status_text(OutboxStatus::Failed, &row.display),
                        json!({"outbox_id": row.id, "status":"failed", "reason":"mentions_unresolved"}),
                        true,
                    )?;
                    continue;
                }
            }
        } else {
            Vec::new()
        };
        let mention_catalog = if is_feishu {
            crate::outbox::mentions::collect_mention_catalog_in_tx(tx, channel, &row.target_ref)?
        } else {
            Default::default()
        };
        // The guard is in the WHERE: a confirmed row only moves if its lock still matches its content.
        let n = tx.execute(
            "UPDATE outbox SET status = 'sending', error_json = ?3, updated_at = ?2
             WHERE id = ?1
               AND (status = 'approved' OR (status = 'queued_unsent' AND confirm_required = 0))
               AND (confirm_required = 0 OR (approval_id IS NOT NULL AND approved_hash = content_hash))",
            params![row.id, tx.now(), json!({"reason":"send_lease_active", "lease_until": tx.now() + lease_ms}).to_string()],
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
                meta,
                body: row.body,
                resolved_mentions,
                mention_catalog,
                idem_key: channel_idem_key(&row.idem, row.version),
            },
            origin_lane: row.lane,
            target_display: row.display,
            content_hash: row.hash,
            confirm_required: row.confirm,
            attempts: row.attempts,
            auth_waits: row.auth_waits,
            draft_version: row.version,
            retries: row.retries,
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
    cfg: &SenderConfig,
) -> Result<(), OutboxError> {
    let id = &c.msg.outbox_id;
    let now = tx.now();
    let mut data = json!({ "outbox_id": id, "status": tag(&status), "target": c.target_display });
    let key = match outcome {
        Outcome::Sent(sent_ref) => {
            tx.execute(
                "UPDATE outbox SET status = 'sent', sent_ref = ?2, sent_at = ?3, error_json = NULL, next_try_at = NULL,
                        auth_waits = 0, updated_at = ?3
                 WHERE id = ?1 AND status = 'sending'",
                params![id, sent_ref, now],
            )?;
            Some(c.key("sent"))
        }
        Outcome::Failed(SendError::Auth { problem, .. }) => {
            let waits = c.auth_waits + 1;
            let renewable = problem.renewable();
            let (reason, hint) = if status == OutboxStatus::Failed {
                (
                    format!("auth_waits_exhausted:{}", problem.code()),
                    "授权多次未恢复，已停止补发；恢复授权后可在客户端手动重试",
                )
            } else {
                (format!("awaiting_auth:{}", problem.code()), problem.hint())
            };
            // Only a renewable problem re-checks by itself; the rest wait for the owner.
            let next = (status == OutboxStatus::AwaitingAuth && renewable)
                .then(|| now + cfg.auth_recheck.as_millis() as i64);
            tx.execute(
                "UPDATE outbox SET status = ?2, auth_waits = ?3, next_try_at = ?4, error_json = ?5, updated_at = ?6
                 WHERE id = ?1 AND status = 'sending'",
                params![
                    id,
                    tag(&status),
                    waits,
                    next,
                    json!({ "reason": reason, "renewable": renewable, "action_hint": "settings:connectors", "hint": hint })
                        .to_string(),
                    now
                ],
            )?;
            data["reason"] = json!(reason);
            data["hint"] = json!(hint);
            Some(c.key(&format!("{}:{waits}", tag(&status))))
        }
        Outcome::Failed(e) => {
            let retrying = matches!(status, OutboxStatus::Approved | OutboxStatus::QueuedUnsent);
            let next = retrying.then(|| now + backoff_ms(cfg, c.attempts));
            tx.execute(
                "UPDATE outbox SET status = ?2, attempts = attempts + 1, next_try_at = ?3, error_json = ?4,
                        updated_at = ?5
                 WHERE id = ?1 AND status = 'sending'",
                params![
                    id,
                    tag(&status),
                    next,
                    json!({ "reason": e.class(), "hint": e.hint() }).to_string(),
                    now
                ],
            )?;
            data["reason"] = json!(e.class());
            data["hint"] = json!(e.hint());
            // A transient failure that will be retried is not worth an event per retry.
            (!retrying).then(|| c.key(&tag(&status)))
        }
    };
    if let Some(key) = key {
        lane_event(
            tx,
            &c.origin_lane,
            &key,
            InputKind::Outbox,
            status_text(status, &c.target_display),
            data,
            wakes_agent(status, None),
        )?;
    }
    Ok(())
}
