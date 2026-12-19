//! Idempotent write queue scoped to a single `hub_id` (12 §5.1, §7.2 G5, §触6.4).
//!
//! Every [`Command`] gets a stable [`ClientOpId`]. On disconnect, in-flight writes revert to
//! `Pending` keeping the exact same `client_op_id` so reconnect retries safely without duplication.
//! Optimistic local overlays stay visible until the event stream catches up to `WriteAck.seq`.

use serde::{Deserialize, Serialize};
use ut_protocol::api::types::{ApprovalId, ClientOpId, HubId, LaneId, OutboxId, Seq, TsMs};
use ut_protocol::api::{ApiError, ClientFrame, Command, ErrorCode, Reply, WriteAck};

/// Lifecycle state of a single queued write operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum QueuedWriteStatus {
    /// Not yet sent or waiting for retry after disconnect.
    Pending,
    /// Sent on the current connection epoch with wire request id `req_id`.
    InFlight {
        req_id: u64,
        #[serde(default)]
        conn_epoch: u64,
    },
    /// Hub acknowledged at `ack.seq`; waiting for the event stream cursor to reach `ack.seq`
    /// before removing the optimistic overlay.
    AckedWaitingStream { ack: WriteAck },
    /// Hub rejected the command (e.g. `Conflict`, `Unavailable`, `ClientOpReused`).
    Failed { error: Box<ApiError> },
    /// Command was sent on the wire at least once, its reply was lost, and its deadline expired:
    /// the hub may have already executed it, so we never resend and never claim it wasn't sent.
    /// Retains `(req_id, conn_epoch)` if expired while still in flight on the current connection
    /// so a late reply on the same connection epoch can backfill the true outcome.
    OutcomeUnknown {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        req_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conn_epoch: Option<u64>,
    },
}

/// One write operation held in [`WriteQueue`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedWrite {
    pub op_id: ClientOpId,
    pub command: Command,
    pub queued_at: TsMs,
    // Only a send initiated on a card owns its dry run. A standalone check never does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preflight_for: Option<ApprovalId>,
    /// Optional deadline (ms since epoch) after which an unsent write expires instead of replaying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<TsMs>,
    /// True once this write has been emitted on the wire at least once (`drain_sendable`).
    #[serde(default)]
    pub sent_once: bool,
    pub status: QueuedWriteStatus,
}

impl QueuedWrite {
    pub(crate) fn approval_id(&self) -> Option<&ApprovalId> {
        match &self.command {
            Command::ApprovalDecide { approval, .. } => Some(approval),
            // Once the dry run replies, the decision owns the remaining busy interval.
            Command::OutboxPreflight { .. } if !matches!(self.status, QueuedWriteStatus::AckedWaitingStream { .. }) => self.preflight_for.as_ref(),
            _ => None,
        }
    }
}

/// Outcome returned when a `HubFrame::Reply` matches a queued write or a deadline expires.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteOutcome {
    /// Hub wrote the op and the local event stream has already reached `ack.seq`.
    Committed {
        op_id: ClientOpId,
        command: Command,
        ack: WriteAck,
    },
    /// Hub wrote the op; keeping optimistic overlay until stream reaches `ack.seq`.
    AckedPendingStream {
        op_id: ClientOpId,
        command: Command,
        ack: WriteAck,
    },
    /// Hub rejected the op (or an unsent offline op expired before transmission).
    Failed {
        op_id: ClientOpId,
        command: Command,
        error: Box<ApiError>,
    },
    /// Op was transmitted at least once, its reply was lost, and its deadline expired; outcome is
    /// unknown and the op will NOT be automatically resent.
    OutcomeUnknown {
        op_id: ClientOpId,
        command: Command,
        message: String,
    },
}

/// FIFO idempotent write queue strictly scoped to one `hub_id` (G5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WriteQueue {
    hub_id: HubId,
    next_seq: u64,
    #[serde(default)]
    conn_epoch: u64,
    #[serde(default)]
    last_req_id: u64,
    entries: Vec<QueuedWrite>,
}

impl WriteQueue {
    /// Creates an empty queue bound to `hub_id`.
    pub fn new(hub_id: HubId) -> Self {
        Self {
            hub_id,
            next_seq: 1,
            conn_epoch: 1,
            last_req_id: 0,
            entries: Vec::new(),
        }
    }

    pub fn hub_id(&self) -> &HubId {
        &self.hub_id
    }

    pub(crate) fn bind_preflight(&mut self, op: &ClientOpId, approval: &ApprovalId) {
        if let Some(entry) = self.entries.iter_mut().find(|w| &w.op_id == op)
            && matches!(entry.command, Command::OutboxPreflight { .. })
        {
            entry.preflight_for = Some(approval.clone());
        }
    }

    pub fn entries(&self) -> &[QueuedWrite] {
        &self.entries
    }

    /// Returns `true` when `cmd` may be safely persisted to client `cache.json`.
    /// Uses an exhaustive `match` (no wildcard) so every future `Command` variant forces an
    /// explicit privacy decision at compile time (DESIGN §触6.4 / §读5.1 / §读5.2).
    fn is_disk_persistable_command(cmd: &Command) -> bool {
        match cmd {
            // Never persist owner-personal / birth / self / Wave 3 life ledger payloads or
            // ephemeral heartbeats to client `cache.json`.
            Command::OwnerSelfProfileSave { .. }
            | Command::RuleDecision { .. }
            | Command::MemoryForget { .. }
            | Command::PresenceHeartbeat { .. }
            | Command::DevicePushTokenSet { .. }
            | Command::ReadingCastLiuyao { .. }
            | Command::ReadingRevisit { .. }
            | Command::CrosscheckCreate { .. }
            | Command::CrosscheckRevisit { .. }
            | Command::OutlookCreate { .. }
            | Command::OutlookRevisit { .. }
            | Command::PersonalReviewSubmit { .. }
            | Command::SelfItemSave { .. }
            | Command::NoticingRecord { .. }
            | Command::LifeNoteAdd { .. }
            | Command::BodyEntryAdd { .. } => false,
            Command::ThreadCreate { .. }
            | Command::ThreadSend { .. }
            | Command::ThreadUpdate { .. }
            | Command::ThreadSetAgent { .. }
            | Command::ThreadCompact { .. }
            | Command::ThreadHandoff { .. }
            | Command::RunStop { .. }
            | Command::RunResume { .. }
            | Command::InputWithdraw { .. }
            | Command::InputEdit { .. }
            | Command::InputReorder { .. }
            | Command::InputPromote { .. }
            | Command::LaneQueueSetPaused { .. }
            | Command::ThreadRewind { .. }
            | Command::ThreadFork { .. }
            | Command::ThreadRelease { .. }
            | Command::ThreadAttachSession { .. }
            | Command::TaskCancel { .. }
            | Command::ApprovalDecide { .. }
            | Command::OutboxEdit { .. }
            | Command::OutboxPreflight { .. }
            | Command::OutboxAiRevise { .. }
            | Command::OutboxRestoreRevision { .. }
            | Command::OutboxRetry { .. }
            | Command::OutboxDiscard { .. }
            | Command::ProjectAdd { .. }
            | Command::ProjectGroupSet { .. }
            | Command::ProjectPatrolNow { .. }
            | Command::ActionRun { .. }
            | Command::ProjectAutomationRun { .. }
            | Command::ProjectAutomationToggle { .. }
            | Command::DeviceRename { .. }
            | Command::DeviceRemove { .. }
            | Command::PairInvite { .. }
            | Command::NodeSettings { .. }
            | Command::BlobPut { .. }
            | Command::ProjectDefinitionSet { .. }
            | Command::ProjectNoteAdd { .. }
            | Command::MiscEventAssign { .. }
            | Command::MiscEventDismiss { .. }
            | Command::BriefingRefresh
            | Command::EventResolve { .. }
            | Command::EventPromoteProject { .. }
            | Command::ProjectArchive { .. }
            | Command::ProjectPin { .. }
            | Command::SourcesSync { .. }
            | Command::HubSettingsUpdate { .. }
            | Command::BotOutboundRuleAdd { .. }
            | Command::BotOutboundRuleToggle { .. }
            | Command::BotOutboundRuleDelete { .. }
            | Command::JobToggle { .. }
            | Command::JobRunNow { .. }
            | Command::RoleBindingUpdate { .. }
            | Command::WaterLevelSet { .. }
            | Command::WaitingSnooze { .. }
            | Command::DreamRollback { .. }
            | Command::LearnedVeto { .. } => true,
        }
    }

    /// Returns a copy of this queue safe for disk persistence (`cache.json`): strips owner-only
    /// personal commands (`OwnerSelfProfileSave`, `MemoryForget`, and all Wave 3 `self/`/life
    /// ledger writes) so birth info, body data, readings, reviews, and quick notes never land on
    /// disk (DESIGN §触6.4 / §读5.1 / §读5.2), and drops ephemeral presence heartbeats.
    pub fn without_sensitive_commands(&self) -> Self {
        let mut filtered = self.clone();
        filtered
            .entries
            .retain(|e| Self::is_disk_persistable_command(&e.command));
        filtered
    }

    /// Returns the minimum safe starting wire request id so `req_id` is never reused across restarts.
    pub fn next_safe_req_id(&self) -> u64 {
        let max_entry_req = self
            .entries
            .iter()
            .filter_map(|e| match e.status {
                QueuedWriteStatus::InFlight { req_id, .. } => Some(req_id),
                QueuedWriteStatus::OutcomeUnknown { req_id, .. } => req_id,
                _ => None,
            })
            .max()
            .unwrap_or(0);
        self.last_req_id.max(max_entry_req).saturating_add(1).max(1)
    }

    /// Returns `true` for commands bound to a persistent entity card (`Approval` / `Outbox`) whose
    /// `Failed` / `OutcomeUnknown` status is shown on that card and dismissible by the user.
    ///
    /// This classification remains useful to the UI, but recovery preserves every persisted
    /// failure, including commands without an entity card, so a restart never erases a failed write.
    pub const fn has_entity_failure_surface(command: &Command) -> bool {
        matches!(
            command,
            Command::ApprovalDecide { .. }
                | Command::OutboxEdit { .. }
                | Command::OutboxPreflight { .. }
                | Command::OutboxAiRevise { .. }
                | Command::OutboxRestoreRevision { .. }
                | Command::OutboxRetry { .. }
                | Command::OutboxDiscard { .. }
        )
    }

    /// Reverts any persisted `InFlight` entries back to `Pending` after process restart and
    /// advances the connection epoch so stale replies can never cross-match.
    pub fn recover_after_load(&mut self) {
        let mut max_req = 0u64;
        for entry in &mut self.entries {
            match entry.status {
                QueuedWriteStatus::InFlight { req_id, .. } => {
                    max_req = max_req.max(req_id);
                    entry.sent_once = true;
                }
                QueuedWriteStatus::OutcomeUnknown {
                    req_id: Some(req_id),
                    ..
                } => {
                    max_req = max_req.max(req_id);
                }
                _ => {}
            }
        }
        self.last_req_id = self.last_req_id.max(max_req);
        // Failed writes are user-visible recovery records. Keep even entityless failures after a
        // restart; the caller can expose dismiss/retry actions instead of silently losing history.
        self.on_disconnect();
    }

    /// Number of operations not yet confirmed, failed, or expired-unknown.
    pub fn active_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| {
                !matches!(
                    e.status,
                    QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
                )
            })
            .count()
    }

    /// Enqueues `command` with a fresh, stable [`ClientOpId`].
    pub fn enqueue(&mut self, command: Command, now: TsMs) -> ClientOpId {
        self.enqueue_with_expiry(command, now, None)
    }

    /// Enqueues `command` with an optional expiry timestamp (e.g. offline approval TTL).
    pub fn enqueue_with_expiry(
        &mut self,
        command: Command,
        now: TsMs,
        expires_at: Option<TsMs>,
    ) -> ClientOpId {
        let seq = self.next_seq;
        self.next_seq += 1;
        let prefix: String = self
            .hub_id
            .0
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        let op_id = ClientOpId(format!("op_{prefix}_{now}_{seq}"));
        self.entries.push(QueuedWrite {
            op_id: op_id.clone(),
            command,
            queued_at: now,
            preflight_for: None,
            expires_at,
            sent_once: false,
            status: QueuedWriteStatus::Pending,
        });
        op_id
    }

    /// Expires any `Pending` or `InFlight` writes whose `expires_at` deadline has passed at `now`.
    ///
    /// - Entries that were never transmitted (`sent_once == false`) become `Failed` ("未自动发出").
    /// - Entries that were transmitted at least once (`sent_once == true`) and lost their reply
    ///   become `OutcomeUnknown` ("结果不明"), never auto-resent and never claiming "未发出".
    pub fn expire_stale(&mut self, now: TsMs) -> Vec<WriteOutcome> {
        let mut expired = Vec::new();
        for entry in &mut self.entries {
            if matches!(
                entry.status,
                QueuedWriteStatus::Pending | QueuedWriteStatus::InFlight { .. }
            ) && let Some(deadline) = entry.expires_at
                && now > deadline
            {
                if entry.sent_once {
                    let (req_id, conn_epoch) = match entry.status {
                        QueuedWriteStatus::InFlight { req_id, conn_epoch } => {
                            (Some(req_id), Some(conn_epoch))
                        }
                        _ => (None, None),
                    };
                    let message = if matches!(entry.command, Command::OutboxPreflight { .. }) {
                        "预检结果不明，未继续发送。请重新核对。"
                    } else {
                        "操作已发出但回执丢失且已超过时效，结果不明，请先核实状态（未自动重发）"
                    }.to_owned();
                    entry.status = QueuedWriteStatus::OutcomeUnknown {
                        message: message.clone(),
                        req_id,
                        conn_epoch,
                    };
                    expired.push(WriteOutcome::OutcomeUnknown {
                        op_id: entry.op_id.clone(),
                        command: entry.command.clone(),
                        message,
                    });
                } else {
                    let err = Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: "离线排队操作已超过时效，未自动发出，请重新确认".to_owned(),
                        latest: None,
                    });
                    entry.status = QueuedWriteStatus::Failed { error: err.clone() };
                    expired.push(WriteOutcome::Failed {
                        op_id: entry.op_id.clone(),
                        command: entry.command.clone(),
                        error: err,
                    });
                }
            }
        }
        // Failed operations remain available for explicit dismiss/retry, including commands that
        // do not own a durable entity card. A restart must not erase their only failure record.
        expired
    }

    /// Emits `ClientFrame::Write` for every `Pending` entry and marks them `InFlight`.
    pub fn drain_sendable<F>(&mut self, mut alloc_req_id: F) -> Vec<ClientFrame>
    where
        F: FnMut() -> u64,
    {
        let mut frames = Vec::new();
        for entry in &mut self.entries {
            if matches!(entry.status, QueuedWriteStatus::Pending) {
                let mut req_id = alloc_req_id();
                if req_id <= self.last_req_id {
                    req_id = self.last_req_id.saturating_add(1);
                }
                self.last_req_id = req_id;
                entry.sent_once = true;
                entry.status = QueuedWriteStatus::InFlight {
                    req_id,
                    conn_epoch: self.conn_epoch,
                };
                frames.push(ClientFrame::Write {
                    id: req_id,
                    client_op_id: entry.op_id.clone(),
                    command: entry.command.clone(),
                });
            }
        }
        frames
    }

    /// Moves any `InFlight` writes back to `Pending` on disconnect and advances `conn_epoch`
    /// so they replay with the exact same `ClientOpId` and never collide with stale `req_id`s.
    pub fn on_disconnect(&mut self) {
        self.conn_epoch = self.conn_epoch.saturating_add(1);
        for entry in &mut self.entries {
            if matches!(entry.status, QueuedWriteStatus::InFlight { .. }) {
                entry.status = QueuedWriteStatus::Pending;
            }
        }
    }

    /// Matches a hub `Reply` by `req_id` within the current connection epoch and updates queue state.
    ///
    /// Also backfills late replies arriving on the same `conn_epoch` for an entry that transitioned
    /// to `OutcomeUnknown` while still in flight on this connection (Round 3 #6).
    pub fn on_reply(
        &mut self,
        req_id: u64,
        reply: Reply,
        current_seq: Seq,
    ) -> Option<WriteOutcome> {
        let epoch = self.conn_epoch;
        let idx = self.entries.iter().position(|e| {
            matches!(
                e.status,
                QueuedWriteStatus::InFlight {
                    req_id: r,
                    conn_epoch: c,
                } if r == req_id && c == epoch
            ) || matches!(
                e.status,
                QueuedWriteStatus::OutcomeUnknown {
                    req_id: Some(r),
                    conn_epoch: Some(c),
                    ..
                } if r == req_id && c == epoch
            )
        })?;

        match reply {
            Reply::Written(ack) => {
                if current_seq >= ack.seq {
                    let removed = self.entries.remove(idx);
                    Some(WriteOutcome::Committed {
                        op_id: removed.op_id,
                        command: removed.command,
                        ack,
                    })
                } else {
                    let entry = &mut self.entries[idx];
                    entry.status = QueuedWriteStatus::AckedWaitingStream { ack: ack.clone() };
                    Some(WriteOutcome::AckedPendingStream {
                        op_id: entry.op_id.clone(),
                        command: entry.command.clone(),
                        ack,
                    })
                }
            }
            Reply::Error(error) => {
                let boxed = Box::new(error);
                if Self::has_entity_failure_surface(&self.entries[idx].command) {
                    let entry = &mut self.entries[idx];
                    entry.status = QueuedWriteStatus::Failed {
                        error: boxed.clone(),
                    };
                    Some(WriteOutcome::Failed {
                        op_id: entry.op_id.clone(),
                        command: entry.command.clone(),
                        error: boxed,
                    })
                } else {
                    let removed = self.entries.remove(idx);
                    Some(WriteOutcome::Failed {
                        op_id: removed.op_id,
                        command: removed.command,
                        error: boxed,
                    })
                }
            }
            Reply::Ok { .. } => None,
        }
    }

    /// Retires any `AckedWaitingStream` entries once the durable event stream reaches their `ack.seq`.
    pub fn on_seq_advanced(&mut self, seq: Seq) -> Vec<WriteAck> {
        let mut retired = Vec::new();
        self.entries.retain(|entry| {
            if let QueuedWriteStatus::AckedWaitingStream { ack } = &entry.status
                && ack.seq <= seq
            {
                retired.push(ack.clone());
                return false;
            }
            true
        });
        retired
    }

    /// Removes a failed or expired-unknown write entry after the UI has acknowledged it.
    pub fn dismiss_failed(&mut self, op_id: &ClientOpId) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| {
            !(&e.op_id == op_id
                && matches!(
                    e.status,
                    QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
                ))
        });
        self.entries.len() != before
    }

    /// Marks a restored write as failed when its saved UI intent no longer matches the hub state.
    pub fn invalidate(&mut self, op_id: &ClientOpId, message: impl Into<String>) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|e| &e.op_id == op_id) else {
            return false;
        };
        if matches!(
            entry.status,
            QueuedWriteStatus::Pending | QueuedWriteStatus::InFlight { .. }
        ) {
            entry.status = QueuedWriteStatus::Failed {
                error: Box::new(ApiError {
                    code: ErrorCode::Conflict,
                    message: message.into(),
                    latest: None,
                }),
            };
            true
        } else {
            false
        }
    }

    /// Requeues a failed or outcome-unknown write only after an explicit user retry.
    pub fn retry_failed(&mut self, op_id: &ClientOpId) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|e| &e.op_id == op_id) else {
            return false;
        };
        if matches!(
            entry.status,
            QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
        ) {
            entry.status = QueuedWriteStatus::Pending;
            true
        } else {
            false
        }
    }

    /// Returns optimistic unconfirmed `ThreadSend` entries for `lane` so the thread UI shows
    /// pending sends immediately until the event stream confirms them.
    pub fn optimistic_sends_for_lane<'a>(&'a self, lane: &LaneId) -> Vec<&'a QueuedWrite> {
        self.entries
            .iter()
            .filter(|e| {
                !matches!(
                    e.status,
                    QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
                ) && matches!(&e.command, Command::ThreadSend { lane: l, .. } if l == lane)
            })
            .collect()
    }

    /// Returns `true` if there is an unsent/pending approval action for `approval_id` queued offline.
    pub fn has_pending_approval(&self, approval_id: &ApprovalId) -> bool {
        self.entries.iter().any(|e| {
            matches!(e.status, QueuedWriteStatus::Pending)
                && e.approval_id() == Some(approval_id)
        })
    }

    /// Returns `true` if there is an in-flight or stream-awaiting approval action for `approval_id`.
    pub fn has_in_flight_approval(&self, approval_id: &ApprovalId) -> bool {
        self.entries.iter().any(|e| {
            matches!(
                e.status,
                QueuedWriteStatus::InFlight { .. } | QueuedWriteStatus::AckedWaitingStream { .. }
            ) && e.approval_id() == Some(approval_id)
        })
    }

    /// Returns `true` if any approval action for `approval_id` is currently active
    /// (`Pending`, `InFlight`, or `AckedWaitingStream`) so duplicate clicks are disabled.
    pub fn has_active_approval(&self, approval_id: &ApprovalId) -> bool {
        self.has_pending_approval(approval_id) || self.has_in_flight_approval(approval_id)
    }

    /// Returns `true` if an approval action for `approval_id` was sent once, lost its reply,
    /// and expired with unknown outcome.
    pub fn has_unknown_approval(&self, approval_id: &ApprovalId) -> bool {
        self.entries.iter().any(|e| {
            matches!(e.status, QueuedWriteStatus::OutcomeUnknown { .. })
                && e.approval_id() == Some(approval_id)
        })
    }

    /// Returns `true` if there is an unsent/pending `OutboxRetry` for `outbox_id` queued offline.
    pub fn has_pending_outbox_retry(&self, outbox_id: &OutboxId) -> bool {
        self.entries.iter().any(|e| {
            matches!(e.status, QueuedWriteStatus::Pending)
                && matches!(&e.command, Command::OutboxRetry { outbox, .. } if outbox == outbox_id)
        })
    }

    /// Returns `true` if there is an in-flight or stream-awaiting `OutboxRetry` for `outbox_id`.
    pub fn has_in_flight_outbox_retry(&self, outbox_id: &OutboxId) -> bool {
        self.entries.iter().any(|e| {
            matches!(
                e.status,
                QueuedWriteStatus::InFlight { .. } | QueuedWriteStatus::AckedWaitingStream { .. }
            ) && matches!(&e.command, Command::OutboxRetry { outbox, .. } if outbox == outbox_id)
        })
    }

    /// Returns `true` if any `OutboxRetry` for `outbox_id` is currently active
    /// (`Pending`, `InFlight`, or `AckedWaitingStream`) so duplicate clicks are disabled.
    pub fn has_active_outbox_retry(&self, outbox_id: &OutboxId) -> bool {
        self.has_pending_outbox_retry(outbox_id) || self.has_in_flight_outbox_retry(outbox_id)
    }

    /// Returns `true` if an `OutboxRetry` for `outbox_id` was sent once, lost its reply,
    /// and expired with unknown outcome.
    pub fn has_unknown_outbox_retry(&self, outbox_id: &OutboxId) -> bool {
        self.entries.iter().any(|e| {
            matches!(e.status, QueuedWriteStatus::OutcomeUnknown { .. })
                && matches!(&e.command, Command::OutboxRetry { outbox, .. } if outbox == outbox_id)
        })
    }

    /// Returns `true` if any `OutboxDiscard` for `outbox_id` is currently active
    /// (`Pending`, `InFlight`, or `AckedWaitingStream`) so duplicate clicks are ignored.
    pub fn has_active_outbox_discard(&self, outbox_id: &OutboxId) -> bool {
        self.entries.iter().any(|e| {
            matches!(
                e.status,
                QueuedWriteStatus::Pending
                    | QueuedWriteStatus::InFlight { .. }
                    | QueuedWriteStatus::AckedWaitingStream { .. }
            ) && matches!(&e.command, Command::OutboxDiscard { outbox } if outbox == outbox_id)
        })
    }

    /// Returns the most recent `Failed` or `OutcomeUnknown` entry for `approval_id`, if any.
    pub fn latest_failed_or_unknown_for_approval(
        &self,
        approval_id: &ApprovalId,
    ) -> Option<&QueuedWrite> {
        self.entries.iter().rev().find(|e| {
            matches!(
                e.status,
                QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
            ) && e.approval_id() == Some(approval_id)
        })
    }

    /// Returns the most recent `Failed` or `OutcomeUnknown` outbox entry for `outbox_id`, if any.
    pub fn latest_failed_or_unknown_for_outbox(
        &self,
        outbox_id: &OutboxId,
    ) -> Option<&QueuedWrite> {
        self.entries.iter().rev().find(|e| {
            matches!(
                e.status,
                QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
            ) && matches!(
                &e.command,
                Command::OutboxRetry { outbox, .. }
                    | Command::OutboxDiscard { outbox }
                    | Command::OutboxEdit { outbox, .. }
                    | Command::OutboxPreflight { outbox, .. }
                    | Command::OutboxAiRevise { outbox, .. }
                    | Command::OutboxRestoreRevision { outbox, .. }
                    if outbox == outbox_id
            )
        })
    }

    /// Clears any `Failed` or `OutcomeUnknown` `ApprovalDecide` entries for `approval_id`
    /// (called when the approval reaches a terminal state or the user acts on it again).
    pub fn clear_failed_or_unknown_for_approval(&mut self, approval_id: &ApprovalId) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| {
            !(matches!(
                e.status,
                QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
            ) && e.approval_id() == Some(approval_id))
        });
        before - self.entries.len()
    }

    /// Clears any `Failed` or `OutcomeUnknown` outbox entries for `outbox_id`
    /// (called when the outbox item reaches a terminal/sending state or the user acts again).
    pub fn clear_failed_or_unknown_for_outbox(&mut self, outbox_id: &OutboxId) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| {
            !(matches!(
                e.status,
                QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
            ) && matches!(
                &e.command,
                Command::OutboxRetry { outbox, .. }
                    | Command::OutboxDiscard { outbox }
                    | Command::OutboxEdit { outbox, .. }
                    | Command::OutboxPreflight { outbox, .. }
                    | Command::OutboxAiRevise { outbox, .. }
                    | Command::OutboxRestoreRevision { outbox, .. }
                    if outbox == outbox_id
            ))
        });
        before - self.entries.len()
    }

    /// Clears any `Failed` or `OutcomeUnknown` `ThreadSend` entries for `lane`.
    pub fn clear_failed_or_unknown_for_lane(&mut self, lane: &LaneId) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| {
            !(matches!(
                e.status,
                QueuedWriteStatus::Failed { .. } | QueuedWriteStatus::OutcomeUnknown { .. }
            ) && matches!(&e.command, Command::ThreadSend { lane: l, .. } if l == lane))
        });
        before - self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::{ErrorCode, WriteResult};

    #[test]
    fn disconnect_replays_same_client_op_id_and_retires_when_stream_catches_up() {
        let mut q = WriteQueue::new(HubId::from("hub-alpha"));
        let lane = LaneId::from("console:main");
        let op_id = q.enqueue(
            Command::ThreadSend {
                lane: lane.clone(),
                text: "测试幂等".to_owned(),
                attachments: Vec::new(),
                mode: None,
            },
            1_700_000_000_000,
        );

        let mut req = 10u64;
        let batch1 = q.drain_sendable(|| {
            req += 1;
            req
        });
        assert_eq!(batch1.len(), 1);
        assert_eq!(q.optimistic_sends_for_lane(&lane).len(), 1);

        // Simulate disconnect before reply arrives: must revert to Pending with identical client_op_id.
        q.on_disconnect();
        let batch2 = q.drain_sendable(|| {
            req += 1;
            req
        });
        assert_eq!(batch2.len(), 1);
        match &batch2[0] {
            ClientFrame::Write {
                id, client_op_id, ..
            } => {
                assert_eq!(*client_op_id, op_id);
                // Reply arrives at seq 42 while client stream is still at seq 40.
                let outcome = q
                    .on_reply(
                        *id,
                        Reply::Written(WriteAck {
                            seq: 42,
                            result: WriteResult::Done,
                        }),
                        40,
                    )
                    .expect("matched");
                assert!(matches!(outcome, WriteOutcome::AckedPendingStream { .. }));
            }
            other => panic!("unexpected frame: {other:?}"),
        }

        // Optimistic overlay stays until stream catches up to 42.
        assert_eq!(q.optimistic_sends_for_lane(&lane).len(), 1);
        assert!(q.on_seq_advanced(41).is_empty());
        assert_eq!(q.optimistic_sends_for_lane(&lane).len(), 1);

        let retired = q.on_seq_advanced(42);
        assert_eq!(retired.len(), 1);
        assert!(q.optimistic_sends_for_lane(&lane).is_empty());
        assert_eq!(q.active_count(), 0);
    }

    #[test]
    fn failed_write_retains_error_until_dismissed() {
        let mut q = WriteQueue::new(HubId::from("hub-alpha"));
        let op_id = q.enqueue(
            Command::OutboxEdit {
                outbox: OutboxId::from("ob_1"),
                draft_version: 1,
                text: "edited".to_owned(),
                feishu_card: None,
                mentions: None,
            },
            1_700_000_000_000,
        );
        let frames = q.drain_sendable(|| 7);
        assert_eq!(frames.len(), 1);

        let outcome = q
            .on_reply(
                7,
                Reply::Error(ApiError {
                    code: ErrorCode::Conflict,
                    message: "draft changed".to_owned(),
                    latest: None,
                }),
                10,
            )
            .expect("matched");
        assert!(matches!(outcome, WriteOutcome::Failed { .. }));
        assert_eq!(q.active_count(), 0);
        assert!(q.dismiss_failed(&op_id));
        assert!(q.entries().is_empty());
    }

    /// Regression Round 4 #5: entityless commands (patrol, thread create, project add, invite,
    /// device remove) surface `WriteOutcome::Failed` and dequeue immediately so they never
    /// accumulate in `WriteQueue` or get persisted into `cache.json`.
    #[test]
    fn entityless_failed_writes_dequeue_immediately_and_never_persist() {
        use ut_protocol::api::types::{DeviceId, DeviceRole, ProjectId};

        let mut q = WriteQueue::new(HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        let commands = vec![
            Command::ProjectPatrolNow {
                project: ProjectId::from("proj-demo"),
            },
            Command::ThreadCreate {
                project: Some(ProjectId::from("proj-demo")),
                title: Some("新线程".to_owned()),
                role: None,
                agent: None,
                workdir: None,
                branch: None,
                worktree: false,
            },
            Command::ProjectAdd {
                path: "/tmp/demo".to_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
            Command::PairInvite {
                role: DeviceRole::Client,
            },
            Command::DeviceRemove {
                device: DeviceId::from("dev-old"),
            },
        ];

        for (i, cmd) in commands.into_iter().enumerate() {
            let req_id = (i as u64) + 1;
            let op_id = q.enqueue(cmd, 1_700_000_000_000 + i as i64);
            let sent = q.drain_sendable(|| req_id);
            assert_eq!(sent.len(), 1);
            let outcome = q
                .on_reply(
                    req_id,
                    Reply::Error(ApiError {
                        code: ErrorCode::Unavailable,
                        message: "节点离线".to_owned(),
                        latest: None,
                    }),
                    1,
                )
                .expect("matched");
            assert!(matches!(outcome, WriteOutcome::Failed { op_id: id, .. } if id == op_id));
            assert!(
                q.entries().is_empty(),
                "entityless failed command must be dequeued immediately"
            );
        }
    }

    #[test]
    fn recover_after_load_keeps_entityless_failed_write_visible() {
        let mut q = WriteQueue::new(HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        let op_id = q.enqueue(
            Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "重启前失败".to_owned(),
                attachments: Vec::new(),
                mode: None,
            },
            1_000,
        );
        // A persisted failure can come from a previous client version or an interrupted snapshot;
        // construct that on-disk state directly because the current live reply path intentionally
        // emits entityless failures and removes them from the active queue immediately.
        q.entries[0].status = QueuedWriteStatus::Failed {
            error: Box::new(ApiError {
                code: ErrorCode::Unavailable,
                message: "离线".to_owned(),
                latest: None,
            }),
        };
        let json = serde_json::to_string(&q).expect("serialize");
        let mut restored: WriteQueue = serde_json::from_str(&json).expect("deserialize");
        restored.recover_after_load();
        assert!(restored.entries().iter().any(|entry| entry.op_id == op_id));
        assert!(restored.dismiss_failed(&op_id));
    }

    #[test]
    fn recover_after_load_reverts_inflight_to_pending_without_req_id_collision() {
        let mut q = WriteQueue::new(HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        let op1 = q.enqueue(
            Command::RunStop {
                lane: LaneId::from("th_1"),
            },
            1_000,
        );
        let batch1 = q.drain_sendable(|| 1);
        assert_eq!(batch1.len(), 1);
        assert!(matches!(
            q.entries()[0].status,
            QueuedWriteStatus::InFlight { req_id: 1, .. }
        ));

        // Simulate crash/restart by round-tripping through JSON while entry 1 is InFlight.
        let json = serde_json::to_string(&q).expect("serialize");
        let mut restored: WriteQueue = serde_json::from_str(&json).expect("deserialize");
        restored.recover_after_load();
        assert!(matches!(
            restored.entries()[0].status,
            QueuedWriteStatus::Pending
        ));
        assert!(restored.next_safe_req_id() > 1);

        // Enqueue a second write and simulate a naive allocator starting back at 1:
        // drain_sendable must NEVER reuse req_id 1 and must replay op1 with its original op_id.
        let op2 = restored.enqueue(
            Command::RunResume {
                lane: LaneId::from("th_1"),
            },
            2_000,
        );
        let mut naive = 0u64;
        let batch2 = restored.drain_sendable(|| {
            naive += 1;
            naive
        });
        assert_eq!(batch2.len(), 2);
        let (id1, cid1) = match &batch2[0] {
            ClientFrame::Write {
                id, client_op_id, ..
            } => (*id, client_op_id.clone()),
            other => panic!("unexpected: {other:?}"),
        };
        let (id2, cid2) = match &batch2[1] {
            ClientFrame::Write {
                id, client_op_id, ..
            } => (*id, client_op_id.clone()),
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(cid1, op1);
        assert_eq!(cid2, op2);
        assert!(id1 > 1);
        assert!(id2 > id1);

        // Stale reply for old req_id=1 must be ignored (no cross-match).
        assert!(
            restored
                .on_reply(
                    1,
                    Reply::Written(WriteAck {
                        seq: 99,
                        result: WriteResult::Done,
                    }),
                    99,
                )
                .is_none()
        );
        // Reply for id2 matches op2 specifically.
        let out2 = restored
            .on_reply(
                id2,
                Reply::Written(WriteAck {
                    seq: 100,
                    result: WriteResult::Done,
                }),
                100,
            )
            .expect("match op2");
        assert!(matches!(out2, WriteOutcome::Committed { op_id, .. } if op_id == op2));
    }

    /// Regression N8: an approval sent once whose reply is lost and then expires MUST be marked
    /// `OutcomeUnknown` ("结果不明"), never resent and never claiming "未发出"; in-flight also counts as active.
    #[test]
    fn sent_once_expired_approval_marks_outcome_unknown_and_never_resends_n8() {
        let mut q = WriteQueue::new(HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        let aid = ApprovalId::from("ap_n8");
        let op = q.enqueue_with_expiry(
            Command::ApprovalDecide {
                approval: aid.clone(),
                draft_version: 1,
                decision: ut_protocol::api::Decision::Approve { text: None },
            },
            1_000,
            Some(5_000),
        );
        assert!(q.has_pending_approval(&aid));
        assert!(q.has_active_approval(&aid));

        let sent = q.drain_sendable(|| 10);
        assert_eq!(sent.len(), 1);
        assert!(!q.has_pending_approval(&aid));
        assert!(q.has_in_flight_approval(&aid));
        assert!(q.has_active_approval(&aid));

        // Disconnect loses the reply -> reverts to Pending with sent_once == true.
        q.on_disconnect();
        assert!(q.entries()[0].sent_once);

        // Deadline passes before reconnect -> OutcomeUnknown ("结果不明"), never "未发出".
        let expired = q.expire_stale(6_000);
        assert_eq!(expired.len(), 1);
        match &expired[0] {
            WriteOutcome::OutcomeUnknown { op_id, message, .. } => {
                assert_eq!(op_id, &op);
                assert!(message.contains("结果不明"));
                assert!(!message.contains("未自动发出"));
            }
            other => panic!("expected OutcomeUnknown, got {other:?}"),
        }
        assert!(q.has_unknown_approval(&aid));
        assert!(!q.has_active_approval(&aid));
        assert_eq!(q.active_count(), 0);
        // Reconnect drain MUST NOT resend it.
        assert!(q.drain_sendable(|| 11).is_empty());
    }

    /// Regression Round 3 #6: an in-flight write that expires to `OutcomeUnknown` MUST backfill its
    /// true result if a late reply arrives with matching `(req_id, conn_epoch)`, while ignoring
    /// stale replies from a previous connection epoch; terminal/re-action cleanup removes entries.
    #[test]
    fn late_reply_backfills_outcome_unknown_on_same_conn_epoch_and_clears_entry() {
        let mut q = WriteQueue::new(HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        let aid = ApprovalId::from("ap_late_backfill");
        let op = q.enqueue_with_expiry(
            Command::ApprovalDecide {
                approval: aid.clone(),
                draft_version: 1,
                decision: ut_protocol::api::Decision::Approve { text: None },
            },
            1_000,
            Some(5_000),
        );
        let sent = q.drain_sendable(|| 42);
        assert_eq!(sent.len(), 1);

        // Expires while STILL on the same connection (no disconnect yet) -> OutcomeUnknown keeps req_id & epoch.
        let expired = q.expire_stale(6_000);
        assert_eq!(expired.len(), 1);
        assert!(q.has_unknown_approval(&aid));
        assert!(q.latest_failed_or_unknown_for_approval(&aid).is_some());

        // Late reply arrives on the SAME connection epoch for req_id=42 -> backfills Committed and clears!
        let outcome = q
            .on_reply(
                42,
                Reply::Written(WriteAck {
                    seq: 20,
                    result: WriteResult::Done,
                }),
                20,
            )
            .expect("late reply on same epoch must backfill OutcomeUnknown");
        assert!(matches!(outcome, WriteOutcome::Committed { op_id, .. } if op_id == op));
        assert!(!q.has_unknown_approval(&aid));
        assert!(q.entries().is_empty());

        // Now verify a reply from a DIFFERENT connection epoch does NOT match after disconnect.
        let ob_id = OutboxId::from("ob_late_mismatch");
        let _ = q.enqueue_with_expiry(
            Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
            10_000,
            Some(12_000),
        );
        let _ = q.drain_sendable(|| 43);
        let _ = q.expire_stale(13_000);
        assert!(q.has_unknown_outbox_retry(&ob_id));
        q.on_disconnect(); // increments conn_epoch
        assert!(
            q.on_reply(
                43,
                Reply::Written(WriteAck {
                    seq: 30,
                    result: WriteResult::Done,
                }),
                30,
            )
            .is_none()
        );
        assert!(q.has_unknown_outbox_retry(&ob_id));
        assert_eq!(q.clear_failed_or_unknown_for_outbox(&ob_id), 1);
        assert!(!q.has_unknown_outbox_retry(&ob_id));
    }

    #[test]
    fn without_sensitive_commands_strips_all_owner_personal_and_wave3_commands() {
        use ut_protocol::api::views::*;

        let mut q = WriteQueue::new(HubId::from("hub_test"));
        q.enqueue(
            Command::OwnerSelfProfileSave {
                birth_date: "1991-03-14".to_owned(),
                birth_time: "08:20".to_owned(),
                gender: "male".to_owned(),
                timezone: None,
                place: Some("虚构城".to_owned()),
            },
            999,
        );
        q.enqueue(
            Command::MemoryForget {
                path: "self/practice.md".to_owned(),
                line: "- [2026-12-01] 私人功课原话".to_owned(),
                reason: "不需要了".to_owned(),
            },
            1_000,
        );
        q.enqueue(
            Command::PresenceHeartbeat {
                viewing_ref: Some("thread:console:main".to_owned()),
            },
            1_001,
        );
        // All 11 Wave 3 owner-personal commands must be stripped before disk persistence.
        q.enqueue(
            Command::ReadingCastLiuyao {
                question: "私密起卦问题".to_owned(),
                method: "time".to_owned(),
                numbers: None,
                coins: None,
                matter_id: None,
            },
            1_002,
        );
        q.enqueue(
            Command::ReadingRevisit {
                id: "rd_1".to_owned(),
                feeling: RevisitFeelingView::Resonant,
                owner_words: "私密解读回看".to_owned(),
            },
            1_003,
        );
        q.enqueue(
            Command::CrosscheckCreate {
                kind: "ad_hoc".to_owned(),
                question: "私密互参".to_owned(),
                sources: CrosscheckSourcesView::default(),
                agreements: String::new(),
                divergences: "私密分歧".to_owned(),
                blind_spots: String::new(),
                suggestion: String::new(),
            },
            1_004,
        );
        q.enqueue(
            Command::CrosscheckRevisit {
                id: "xc_1".to_owned(),
                feeling: RevisitFeelingView::Neutral,
                owner_words: "私密互参回看".to_owned(),
            },
            1_005,
        );
        q.enqueue(
            Command::OutlookCreate {
                horizon: OutlookHorizonView::Day,
                period: "2026-12-15".to_owned(),
                intention_words: "私密发心".to_owned(),
                items: vec![OutlookItemView {
                    text: "私密前瞻".to_owned(),
                    why_refs: vec![],
                    look_for: String::new(),
                    revisit_at: None,
                    owner_words: None,
                    feeling: None,
                    revisits: vec![],
                }],
                reading_ids: vec![],
            },
            1_006,
        );
        q.enqueue(
            Command::OutlookRevisit {
                id: "ol_1".to_owned(),
                item_index: Some(0),
                feeling: RevisitFeelingView::Resonant,
                owner_words: "私密前瞻回看".to_owned(),
            },
            1_007,
        );
        q.enqueue(
            Command::PersonalReviewSubmit {
                id: None,
                kind: PersonalReviewKindView::Daily,
                period: "2026-12-15".to_owned(),
                draft_facts: Some("私密事实".to_owned()),
                owner_reflection: Some("私密复盘".to_owned()),
                status: None,
            },
            1_008,
        );
        q.enqueue(
            Command::SelfItemSave {
                id: None,
                kind: SelfItemKindView::Habit,
                polarity: SelfItemPolarityView::Drain,
                title: "私密习气".to_owned(),
                detail: String::new(),
                status: None,
                owner_words: None,
            },
            1_009,
        );
        q.enqueue(
            Command::NoticingRecord {
                self_item_id: "si_1".to_owned(),
                first_by_owner: true,
                prompted: false,
                has_new_facts: false,
                owner_words: Some("私密看见".to_owned()),
                ref_note: None,
            },
            1_010,
        );
        q.enqueue(
            Command::LifeNoteAdd {
                text: "私密随手记".to_owned(),
                domain: None,
                surface: None,
                matter_id: None,
            },
            1_011,
        );
        q.enqueue(
            Command::BodyEntryAdd {
                date: Some("2026-12-15".to_owned()),
                kind: BodyEntryKindView::DailySummary,
                summary: "睡眠偏少".to_owned(),
                sleep_minutes: Some(330),
                energy_level: Some(2),
                steps: None,
                note: None,
            },
            1_012,
        );
        q.enqueue(
            Command::DevicePushTokenSet {
                token: Some("fake-fcm-secret-token-NEVER-CACHE-001".to_owned()),
            },
            1_013,
        );
        q.enqueue(Command::WaterLevelSet { rest: true }, 1_014);

        let sanitized = q.without_sensitive_commands();
        assert_eq!(sanitized.entries().len(), 1);
        assert!(matches!(
            sanitized.entries()[0].command,
            Command::WaterLevelSet { rest: true }
        ));
        let json = serde_json::to_string(&sanitized).expect("serialize");
        for forbidden in [
            "1991-03-14",
            "私人功课原话",
            "presence_heartbeat",
            "fake-fcm-secret-token-NEVER-CACHE-001",
            "私密起卦问题",
            "私密解读回看",
            "私密互参",
            "私密前瞻",
            "私密复盘",
            "私密习气",
            "私密看见",
            "私密随手记",
            "睡眠偏少",
        ] {
            assert!(
                !json.contains(forbidden),
                "cache.json must never contain `{forbidden}`"
            );
        }
    }
}
