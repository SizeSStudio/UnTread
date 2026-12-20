use super::*;
use ut_protocol::api::views::EntityKind;

impl DesktopAppState {
    // ---------------------------------------------------------------- Waiting, approvals, outbox, seat

    pub fn waiting_outbox_id(&self, w: &WaitingView) -> Option<OutboxId> {
        let store = &self.session.store;
        crate::store::waiting_outbox_id(w, &store.approvals)
            .filter(|id| w.target.entity == EntityKind::Outbox || store.outbox.contains_key(id))
    }

    pub fn waiting_label(&self, w: &WaitingView) -> &'static str {
        let outbox = self
            .waiting_outbox_id(w)
            .and_then(|id| self.session.store.outbox.get(&id));
        match outbox.map(|o| o.status) {
            Some(OutboxStatus::Unknown) => "可能已发出，请先核实",
            Some(OutboxStatus::Failed) => "发送失败",
            _ => format_waiting_kind(w.kind),
        }
    }

    pub(super) fn unlisted_failures(&self) -> impl Iterator<Item = &OutboxView> {
        let store = &self.session.store;
        crate::store::unlisted_failures(&store.waiting, &store.approvals, &store.outbox)
    }

    pub fn waiting_items(&self, filter: WaitingFilter) -> Vec<WaitingView> {
        let store = &self.session.store;
        let rows = match filter {
            WaitingFilter::All => store.waiting_sorted(),
            WaitingFilter::ApprovalsAndOutbox => store.waiting_groups().approvals_and_outbox,
            WaitingFilter::AsksAndGlances => store.waiting_groups().asks_and_glances,
            WaitingFilter::ReviewsAndDeliveries => store.waiting_groups().reviews_and_deliveries,
            WaitingFilter::SeatAndTasks => store.waiting_groups().seat_and_tasks,
        };
        let mut items: Vec<_> = rows.into_iter().cloned().collect();
        if matches!(
            filter,
            WaitingFilter::All | WaitingFilter::ApprovalsAndOutbox
        ) {
            let offset = items.len();
            items.extend(self.unlisted_failures().map(|o| WaitingView {
                id: format!("outbox-failed:{}", o.id),
                kind: WaitingKind::NeedsYou,
                title: o.target.display.clone(),
                target: ut_protocol::api::views::EntityRef {
                    entity: EntityKind::Outbox,
                    id: o.id.0.clone(),
                },
                lane: Some(o.origin_lane.clone()),
                project_id: o.project_id.clone(),
                since: o.updated_at,
                rank: 0,
                due_at: None,
                silent_consent: false,
                suggested_project: None,
                detail: None,
                source_path: None,
                snoozed_until: None,
                snooze_options: Vec::new(),
            }));
            items[offset..].sort_by_key(|w| std::cmp::Reverse(w.since));
        }
        items
    }

    pub fn today_waiting(&self) -> Vec<WaitingView> {
        let mut rows = self.waiting_items(WaitingFilter::All);
        rows.sort_by_key(|w| {
            !self
                .waiting_outbox_id(w)
                .and_then(|id| self.session.store.outbox.get(&id))
                .is_some_and(|o| matches!(o.status, OutboxStatus::Unknown | OutboxStatus::Failed))
        });
        rows
    }

    pub fn filtered_waiting(&self) -> Vec<WaitingView> {
        self.waiting_items(self.waiting_filter)
    }

    /// Sets the active filter bucket in `等你 N` and ensures a valid selection.
    pub fn set_waiting_filter(&mut self, filter: WaitingFilter) {
        self.waiting_filter = filter;
        self.ensure_waiting_selection();
    }

    /// Selects a waiting item by id and opens `等你 N`.
    pub fn select_waiting_item(&mut self, id: String) {
        self.save_active_draft();
        self.route = DesktopRoute::Waiting;
        if self.waiting_filter != WaitingFilter::All
            && !self.filtered_waiting().iter().any(|w| w.id == id)
        {
            self.waiting_filter = WaitingFilter::All;
        }
        self.user_navigated_since_startup = true;
        self.selected_waiting_id = Some(id);
        self.conflict_notice = None;
    }

    /// Returns the currently selected [`WaitingView`] (falling back to the first filtered item).
    pub fn selected_waiting(&self) -> Option<WaitingView> {
        let items = self.filtered_waiting();
        let index = items
            .iter()
            .position(|w| Some(&w.id) == self.selected_waiting_id.as_ref());
        items.into_iter().nth(index.unwrap_or(0))
    }

    /// Moves the selection in `等你 N` by `delta` (`+1` for `J` / `↓`, `-1` for `K` / `↑`), wrapping cleanly.
    pub fn step_waiting_selection(&mut self, delta: isize) -> bool {
        let items = self.filtered_waiting();
        if items.is_empty() {
            return false;
        }
        let cur = items
            .iter()
            .position(|w| Some(&w.id) == self.selected_waiting_id.as_ref())
            .unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(items.len() as isize) as usize;
        self.selected_waiting_id = Some(items[next].id.clone());
        self.conflict_notice = None;
        true
    }

    /// Whether the currently selected `等你 N` card can be approved safely via keyboard (`A`):
    /// single-card only, strictly enforcing pending status, non-stale draft version, no conflict,
    /// non-busy state, and full D26 outbox send-card guards (DESIGN §触6.1).
    pub fn can_keyboard_approve_selected_waiting(&self) -> bool {
        let Some(item) = self.selected_waiting() else {
            return false;
        };
        if item.target.entity != ut_protocol::api::views::EntityKind::Approval {
            return false;
        }
        let id = ApprovalId(item.target.id);
        let Some(appr) = self.session.store.approvals.get(&id) else {
            return false;
        };
        if appr.status != ApprovalStatus::Pending
            || !matches!(appr.kind, ApprovalKind::Send | ApprovalKind::Plan)
            || self.is_approval_busy(&id)
            || self.approval_is_stale(&id)
            || self
                .conflict_notice
                .as_ref()
                .is_some_and(|c| c.approval_id == id)
        {
            return false;
        }
        if appr.kind == ApprovalKind::Send && !self.can_approve_send_card(&id) {
            return false;
        }
        true
    }

    /// Approves the currently selected `等你 N` card via keyboard (`A`) using its exact rendered
    /// draft version, then advances focus to the next remaining card (DESIGN §触6.1).
    pub fn keyboard_approve_selected_waiting(&mut self) -> bool {
        if !self.can_keyboard_approve_selected_waiting() {
            return false;
        }
        let items = self.filtered_waiting();
        let cur_idx = items
            .iter()
            .position(|w| Some(&w.id) == self.selected_waiting_id.as_ref())
            .unwrap_or(0);
        let Some(current) = items.get(cur_idx) else {
            return false;
        };
        let next_candidate = items
            .get(cur_idx + 1)
            .or_else(|| cur_idx.checked_sub(1).and_then(|p| items.get(p)))
            .map(|w| w.id.clone());
        let id = ApprovalId(current.target.id.clone());
        let ver = self.approval_rendered_version(&id);
        self.decide_approval(id, Decision::Approve { text: None }, ver);
        // If the decided item already left the pending queue, land focus on its immediate neighbor.
        let still_present = self
            .filtered_waiting()
            .iter()
            .any(|w| Some(&w.id) == self.selected_waiting_id.as_ref());
        if !still_present {
            if let Some(next_id) = next_candidate
                && self.filtered_waiting().iter().any(|w| w.id == next_id)
            {
                self.selected_waiting_id = Some(next_id);
            } else {
                self.ensure_waiting_selection();
            }
        }
        true
    }

    /// Pending approval/ask cards linked to `lane` (rendered inline inside the thread header).
    pub fn pending_approvals_for_lane(&self, lane: &LaneId) -> Vec<&ApprovalView> {
        self.session
            .store
            .approvals_pending()
            .into_iter()
            .filter(|a| &a.origin_lane == lane)
            .collect()
    }

    /// Updates the inline reply text for an `Ask` card.
    pub fn set_approval_reply_draft(&mut self, id: ApprovalId, text: String) {
        self.approval_reply_drafts.insert(id, text);
    }

    /// Updates the optional user-provided rejection reason for a `Send`/`Plan` card.
    pub fn set_approval_reject_reason(&mut self, id: ApprovalId, text: String) {
        self.approval_reject_reasons.insert(id, text);
    }

    /// Returns the exact `draft_version` rendered on screen for `approval_id`.
    pub fn approval_rendered_version(&self, id: &ApprovalId) -> Option<u32> {
        self.viewed_approvals
            .get(id)
            .map(|v| v.version)
            .or_else(|| {
                self.session
                    .store
                    .approvals
                    .get(id)
                    .map(|a| a.draft_version)
            })
    }

    /// Returns the exact detail text rendered on screen for `approval_id`.
    pub fn approval_rendered_detail(&self, id: &ApprovalId) -> String {
        self.viewed_approvals
            .get(id)
            .map(|v| v.detail.clone())
            .or_else(|| {
                self.session
                    .store
                    .approvals
                    .get(id)
                    .map(|a| a.detail.clone())
            })
            .unwrap_or_default()
    }

    /// True if an external `Durable` update bumped a still-pending `approval_id`'s `draft_version`
    /// past what is currently rendered on screen.
    pub fn approval_is_stale(&self, id: &ApprovalId) -> bool {
        let Some(server) = self.session.store.approvals.get(id) else {
            return false;
        };
        if server.status != ApprovalStatus::Pending {
            return false;
        }
        self.viewed_approvals
            .get(id)
            .is_some_and(|v| v.version != server.draft_version)
    }

    /// Returns the exact `(version, detail, is_conflict)` currently pinned in the conflict/stale
    /// banner for `id` (N2 + Round 3 #8: never falls back blindly to live `store.draft_version`).
    pub fn approval_banner_snapshot(&self, id: &ApprovalId) -> Option<(u32, String, bool)> {
        if let Some(c) = &self.conflict_notice
            && &c.approval_id == id
        {
            return Some((c.server_version, c.server_text.clone(), true));
        }
        if self.approval_is_stale(id)
            && let Some(b) = self.stale_approval_banners.get(id)
        {
            return Some((b.version, b.detail.clone(), false));
        }
        None
    }

    /// Returns the exact server `draft_version` currently displayed in the conflict/stale banner
    /// for `id` (N2 + Round 3 #8: confirmation checks that the store version still equals this
    /// pinned banner version).
    pub fn approval_banner_version(&self, id: &ApprovalId) -> Option<u32> {
        self.approval_banner_snapshot(id).map(|(v, _, _)| v)
    }

    /// True if an approval decision for `id` is currently waiting in the offline write queue.
    pub fn is_approval_queued_offline(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_pending_approval(id)
    }

    /// True if an approval decision for `id` is currently in flight awaiting hub reply/stream (N8).
    pub fn is_approval_in_flight(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_in_flight_approval(id)
    }

    /// True if an approval decision for `id` is either queued offline or in flight (N8: disables clicks).
    pub fn is_approval_busy(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_active_approval(id)
    }

    /// True if a one-click outbox send (either its preflight or its auto-approval) is currently
    /// active in memory. Always tracks live `pending_actions` rather than a persisted snapshot so
    /// a failed or rejected preflight immediately re-enables the send button.
    pub fn is_one_click_send_busy(&self, outbox_id: &OutboxId, approval_id: &ApprovalId) -> bool {
        self.is_approval_busy(approval_id)
            || self.pending_actions.values().any(|action| {
                matches!(
                    action,
                    PendingWriteAction::PreflightOutbox {
                        outbox_id: oid,
                        auto_approve_after_preflight: Some(aid),
                        ..
                    } if oid == outbox_id && aid == approval_id
                )
            })
    }

    /// True if an approval decision for `id` was sent once, lost its reply, and expired unknown (N8).
    pub fn is_approval_outcome_unknown(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_unknown_approval(id)
    }

    /// True if an `OutboxRetry` for `id` is currently waiting in the offline write queue (Round 3 #3).
    pub fn is_outbox_retry_queued_offline(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_pending_outbox_retry(id)
    }

    /// True if an `OutboxRetry` for `id` is currently in flight awaiting hub reply/stream (Round 3 #3).
    pub fn is_outbox_retry_in_flight(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_in_flight_outbox_retry(id)
    }

    /// True if an `OutboxRetry` for `id` is either queued offline or in flight (Round 3 #3).
    pub fn is_outbox_retry_busy(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_active_outbox_retry(id)
    }

    /// True if an `OutboxRetry` for `id` was sent once, lost its reply, and expired unknown.
    pub fn is_outbox_retry_outcome_unknown(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_unknown_outbox_retry(id)
    }

    /// Returns `(op_id, is_unknown, message)` for the latest `Failed` or `OutcomeUnknown` write
    /// targeting `approval_id`, if any (Round 3 #6: surfaced to UI with dismiss action).
    pub fn failed_or_unknown_write_for_approval(
        &self,
        id: &ApprovalId,
    ) -> Option<(ClientOpId, bool, String)> {
        let entry = self
            .session
            .write_queue
            .latest_failed_or_unknown_for_approval(id)?;
        match &entry.status {
            QueuedWriteStatus::OutcomeUnknown { message, .. } => {
                Some((entry.op_id.clone(), true, message.clone()))
            }
            QueuedWriteStatus::Failed { error } => {
                Some((entry.op_id.clone(), false, error.message.clone()))
            }
            _ => None,
        }
    }

    /// Returns `(op_id, is_unknown, message)` for the latest `Failed` or `OutcomeUnknown` write
    /// targeting `outbox_id`, if any (Round 3 #6: surfaced to UI with dismiss action).
    pub fn failed_or_unknown_write_for_outbox(
        &self,
        id: &OutboxId,
    ) -> Option<(ClientOpId, bool, String)> {
        let entry = self
            .session
            .write_queue
            .latest_failed_or_unknown_for_outbox(id)?;
        match &entry.status {
            QueuedWriteStatus::OutcomeUnknown { message, .. } => {
                Some((entry.op_id.clone(), true, message.clone()))
            }
            QueuedWriteStatus::Failed { error } => {
                Some((entry.op_id.clone(), false, error.message.clone()))
            }
            _ => None,
        }
    }

    /// Dismisses a `Failed` or `OutcomeUnknown` write queue entry from the UI (Round 3 #6).
    pub fn dismiss_failed_write(&mut self, op_id: &ClientOpId) -> bool {
        let removed = self.session.write_queue.dismiss_failed(op_id);
        if removed {
            self.persist_pending_action_intents();
            self.session.persist_cache();
            self.notice = Some("已清除操作失败/结果不明提示".to_owned());
        }
        removed
    }

    /// Updates the inline outbox draft editor buffer while preserving its viewed `base_version`.
    pub fn set_outbox_draft(&mut self, id: OutboxId, text: String) {
        if let Some(buf) = self.outbox_drafts.get_mut(&id) {
            buf.text = text;
        } else if let Some(server) = self.session.store.outbox.get(&id).cloned() {
            let mut buf = OutboxDraftBuffer::from_outbox(&server);
            buf.text = text;
            self.outbox_drafts.insert(id, buf);
        }
    }

    /// Updates the in-progress Feishu card draft in the local editor buffer (WYSIWYG live preview).
    pub fn set_outbox_draft_card(&mut self, id: OutboxId, card: FeishuCardSpec) {
        if let Some(buf) = self.outbox_drafts.get_mut(&id) {
            buf.card = Some(card);
        } else if let Some(server) = self.session.store.outbox.get(&id).cloned() {
            let mut buf = OutboxDraftBuffer::from_outbox(&server);
            buf.card = Some(card);
            self.outbox_drafts.insert(id, buf);
        }
    }

    /// Updates the in-progress controlled `@mention` display-name list in the local editor buffer.
    pub fn set_outbox_draft_mentions(&mut self, id: OutboxId, mentions: Vec<String>) {
        let cleaned: Vec<String> = mentions
            .into_iter()
            .map(|m| m.trim().trim_start_matches('@').trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect();
        if let Some(buf) = self.outbox_drafts.get_mut(&id) {
            buf.mentions = cleaned;
        } else if let Some(server) = self.session.store.outbox.get(&id).cloned() {
            let mut buf = OutboxDraftBuffer::from_outbox(&server);
            buf.mentions = cleaned;
            self.outbox_drafts.insert(id, buf);
        }
    }

    /// Returns the current editor buffer text for an outbox item.
    pub fn outbox_draft_text(&self, id: &OutboxId) -> String {
        self.outbox_drafts
            .get(id)
            .map(|b| b.text.clone())
            .or_else(|| self.session.store.outbox.get(id).map(|o| o.text.clone()))
            .unwrap_or_default()
    }

    /// Returns the current edited (or server) `FeishuCardSpec` for live WYSIWYG preview & editing.
    pub fn outbox_draft_card(&self, id: &OutboxId) -> Option<FeishuCardSpec> {
        self.outbox_drafts
            .get(id)
            .map(|b| b.card.clone())
            .unwrap_or_else(|| {
                self.session
                    .store
                    .outbox
                    .get(id)
                    .and_then(|o| o.meta.feishu_card.as_deref().cloned())
            })
    }

    /// Returns the current edited (or server) controlled `@mention` display-name list.
    pub fn outbox_draft_mentions(&self, id: &OutboxId) -> Vec<String> {
        self.outbox_drafts
            .get(id)
            .map(|b| b.mentions.clone())
            .or_else(|| {
                self.session
                    .store
                    .outbox
                    .get(id)
                    .map(|o| o.meta.mentions.clone())
            })
            .unwrap_or_default()
    }

    /// Computes a live preview hash of the current editor buffer (`text` + `card` + `mentions`).
    /// When there are no unsaved edits, returns the authoritative server `content_hash`.
    pub fn outbox_live_content_hash(&self, id: &OutboxId) -> Option<String> {
        let ob = self.session.store.outbox.get(id)?;
        if !self.outbox_has_unsaved_edits(id) {
            return Some(ob.content_hash.clone());
        }
        let mut meta = ob.meta.clone();
        meta.feishu_card = self.outbox_draft_card(id).map(Box::new);
        meta.mentions = self.outbox_draft_mentions(id);
        let body = self.outbox_draft_text(id);
        Some(compute_outbox_hash(
            ob.identity,
            ob.channel,
            &ob.target.display,
            &meta,
            &body,
        ))
    }

    /// Returns the exact `draft_version` that the outbox editor box is based on.
    pub fn outbox_rendered_version(&self, id: &OutboxId) -> Option<u32> {
        self.outbox_drafts
            .get(id)
            .map(|b| b.base_version)
            .or_else(|| self.session.store.outbox.get(id).map(|o| o.draft_version))
    }

    /// True when the user edited text, card fields, or mentions without saving yet (Case A).
    pub fn outbox_has_unsaved_edits(&self, id: &OutboxId) -> bool {
        let Some(buf) = self.outbox_drafts.get(id) else {
            return false;
        };
        let server = self.session.store.outbox.get(id);
        let server_text = server.map(|o| o.text.as_str()).unwrap_or(&buf.base_text);
        let text_dirty = buf.text != buf.base_text || buf.text != server_text;
        let card_dirty = buf.card != buf.base_card
            || server.is_some_and(|o| buf.card.as_ref() != o.meta.feishu_card.as_deref());
        let mentions_dirty = buf.mentions != buf.base_mentions
            || server.is_some_and(|o| buf.mentions != o.meta.mentions);
        text_dirty || card_dirty || mentions_dirty
    }

    /// True when an external `Durable` updated `id` to a newer version than what the editor shows (Case B).
    pub fn outbox_is_stale(&self, id: &OutboxId) -> bool {
        let Some(server) = self.session.store.outbox.get(id) else {
            return false;
        };
        self.outbox_drafts
            .get(id)
            .is_some_and(|b| b.base_version != server.draft_version)
    }

    /// True only when approving `id` guarantees the exact draft currently displayed on screen
    /// matches the server's version (blocks Case A unsaved edits, Case B stale versions, pending
    /// save syncs, and in-flight/queued approvals).
    pub fn can_approve_outbox(&self, id: &OutboxId) -> bool {
        let Some(ob) = self.session.store.outbox.get(id) else {
            return false;
        };
        ob.approval_id.as_ref().is_some_and(|aid| {
            !self.is_one_click_send_busy(id, aid)
                && self.checked_send_draft(id, aid, ob.draft_version).is_ok()
        })
    }

    pub fn can_approve_send_card(&self, aid: &ApprovalId) -> bool {
        self.session.store.approvals.get(aid).is_some_and(|card| {
            card.outbox_id.as_ref().is_some_and(|id| {
                !self.is_one_click_send_busy(id, aid)
                    && self.checked_send_draft(id, aid, card.draft_version).is_ok()
            })
        })
    }

    /// True only when retrying `id` is safe (N3 + Round 3 #3 + `policy::outbox_retryable`):
    /// status is in `outbox_retryable` (`failed | expired | awaiting_auth | unknown`), no active
    /// retry is already queued/in-flight, no unsaved local edits, buffer version matches server,
    /// and any cached linked approval is approved at the current version.
    pub fn can_retry_outbox(&self, id: &OutboxId) -> bool {
        if self.is_unpaired() {
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(id) else {
            return false;
        };
        if !ut_protocol::api::policy::outbox_retryable(ob.status) {
            return false;
        }
        if self.is_outbox_retry_busy(id) {
            return false;
        }
        if self.outbox_has_unsaved_edits(id)
            || self.outbox_is_stale(id)
            || self.pending_save_syncs.contains_key(id)
        {
            return false;
        }
        if let Some(aid) = &ob.approval_id
            && let Some(appr) = self.session.store.approvals.get(aid)
            && (appr.status != ApprovalStatus::Approved || appr.draft_version != ob.draft_version)
        {
            return false;
        }
        true
    }

    /// Explicitly reloads the server's latest version of `id` into the editor buffer.
    pub fn sync_outbox_to_latest(&mut self, id: &OutboxId) {
        let Some(server) = self.session.store.outbox.get(id).cloned() else {
            return;
        };
        self.pending_save_syncs.remove(id);
        self.outbox_drafts
            .insert(id.clone(), OutboxDraftBuffer::from_outbox(&server));
        if let Some(aid) = &server.approval_id {
            if let Some(appr) = self.session.store.approvals.get(aid)
                && appr.draft_version == server.draft_version
            {
                self.viewed_approvals.insert(
                    aid.clone(),
                    ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    },
                );
            }
            if self
                .conflict_notice
                .as_ref()
                .is_some_and(|c| &c.approval_id == aid && c.server_version == server.draft_version)
            {
                self.conflict_notice = None;
            }
            self.stale_approval_banners.remove(aid);
        }
        self.notice = Some(format!(
            "已加载最新版草稿 v{}，请核对内容后再批准",
            server.draft_version
        ));
    }

    /// Saves an edited outbox draft (`Command::OutboxEdit`) using the buffer's `base_version`
    /// so external edits are NEVER silently overwritten.
    pub fn save_outbox_edit(&mut self, outbox_id: OutboxId) {
        if self.outbox_mutation_busy(&outbox_id) {
            self.push_toast("草稿正在处理，请稍候再保存", ToastTone::Pending);
            return;
        }
        let Some(base_version) = self.outbox_rendered_version(&outbox_id) else {
            return;
        };
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        let text = self.outbox_draft_text(&outbox_id);
        let buf = self.outbox_drafts.get(&outbox_id);
        let feishu_card = buf.and_then(|b| {
            if b.card != b.base_card {
                b.card.clone()
            } else {
                None
            }
        });
        let mentions = buf.and_then(|b| {
            if b.mentions != b.base_mentions {
                Some(b.mentions.clone())
            } else {
                None
            }
        });
        match self.session.send_command(Command::OutboxEdit {
            outbox: outbox_id.clone(),
            draft_version: base_version,
            text: text.clone(),
            feishu_card: feishu_card.clone().map(Box::new),
            mentions: mentions.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SaveOutboxEdit {
                        outbox_id,
                        base_version,
                        submitted_text: text,
                        submitted_card: feishu_card,
                        submitted_mentions: mentions,
                    },
                );
                self.poll_events();
            }
            Err(err) => {
                let msg = err.to_string();
                self.notice = Some(msg.clone());
                self.push_toast(msg, ToastTone::Danger);
            }
        }
    }

    /// Runs dry-run preflight on an outbox draft (`Command::OutboxPreflight`) at its viewed version.
    pub fn run_outbox_preflight(&mut self, outbox_id: OutboxId) {
        if self.outbox_has_unsaved_edits(&outbox_id) || self.outbox_is_stale(&outbox_id) {
            return;
        }
        let Some(base_version) = self.outbox_rendered_version(&outbox_id) else {
            return;
        };
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        match self.session.send_command(Command::OutboxPreflight {
            outbox: outbox_id.clone(),
            draft_version: base_version,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::PreflightOutbox {
                        outbox_id,
                        draft_version: base_version,
                        auto_approve_after_preflight: None,
                    },
                );
                self.poll_events();
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
            }
        }
    }

    /// Updates the inline AI revision instruction buffer for an outbox item.
    pub fn set_outbox_ai_instruction(&mut self, id: OutboxId, text: String) {
        self.outbox_ai_instructions.insert(id, text);
    }

    /// Requests inline AI draft revision (`Command::OutboxAiRevise`) on `id` at its viewed
    /// `draft_version`.
    ///
    /// Never silently discards unsaved manual edits: if the local buffer has unsaved edits,
    /// preserves both the manual draft and the AI instruction, prompts the user to save first,
    /// and returns `false`.
    pub fn revise_outbox_with_ai(&mut self, id: OutboxId, instruction: String) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        if self.outbox_mutation_busy(&id)
            || self
                .session
                .store
                .outbox
                .get(&id)
                .and_then(|o| o.approval_id.as_ref())
                .is_some_and(|aid| self.is_one_click_send_busy(&id, aid))
        {
            self.push_toast("草稿正在处理，请稍候再改稿", ToastTone::Pending);
            return false;
        }
        let trimmed = instruction.trim().to_owned();
        self.outbox_ai_instructions.insert(id.clone(), instruction);
        if trimmed.is_empty() {
            self.push_toast("请输入 AI 改稿指令", ToastTone::Danger);
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(&id).cloned() else {
            self.push_toast("找不到该发件箱草稿", ToastTone::Danger);
            return false;
        };
        if matches!(
            ob.status,
            OutboxStatus::Sending
                | OutboxStatus::Sent
                | OutboxStatus::Rejected
                | OutboxStatus::Unknown
                | OutboxStatus::Invalidated
        ) {
            self.push_toast(
                format!(
                    "当前状态（{}）不支持 AI 改稿",
                    format_outbox_status(ob.status)
                ),
                ToastTone::Danger,
            );
            return false;
        }
        if self.outbox_is_stale(&id) {
            self.push_toast(
                "草稿已被外部更新，请先「加载最新版」后再让 AI 改稿",
                ToastTone::Danger,
            );
            return false;
        }
        if self.outbox_has_unsaved_edits(&id) {
            self.push_toast(
                "当前编辑框有未保存的手工改稿，请先「保存改稿」后再让 AI 改稿",
                ToastTone::Danger,
            );
            return false;
        }
        let Some(base_version) = self.outbox_rendered_version(&id) else {
            return false;
        };
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&id);
        self.outbox_ai_pending.insert(id.clone());
        match self.session.send_command(Command::OutboxAiRevise {
            outbox: id.clone(),
            draft_version: base_version,
            instruction: trimmed,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::AiReviseOutbox {
                        outbox_id: id.clone(),
                        base_version,
                    },
                );
                self.push_toast("正在让 AI 改稿…", ToastTone::Pending);
                self.poll_events();
                let failed_now = self
                    .session
                    .write_queue
                    .latest_failed_or_unknown_for_outbox(&id)
                    .is_some_and(|e| e.op_id == op_id);
                !failed_now
            }
            Err(err) => {
                self.outbox_ai_pending.remove(&id);
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Restores a prior revision of an outbox draft (`Command::OutboxRestoreRevision`, Issue #464 P2),
    /// creating a new draft version, recomputing `content_hash`, and superseding any prior approval card.
    pub fn restore_outbox_revision(&mut self, id: OutboxId, restore_version: u32) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        if self.outbox_mutation_busy(&id)
            || self.outbox_has_unsaved_edits(&id)
            || self.outbox_is_stale(&id)
        {
            self.push_toast("请先同步并保存手改，再恢复历史版本", ToastTone::Pending);
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(&id) else {
            return false;
        };
        if !matches!(
            ob.status,
            OutboxStatus::QueuedUnsent
                | OutboxStatus::Approved
                | OutboxStatus::Failed
                | OutboxStatus::AwaitingAuth
        ) {
            self.push_toast("当前发件箱状态不可恢复历史版本", ToastTone::Danger);
            return false;
        }
        let Some(base_version) = self.outbox_rendered_version(&id) else {
            return false;
        };
        if base_version == restore_version {
            return false;
        }
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&id);
        match self.session.send_command(Command::OutboxRestoreRevision {
            outbox: id.clone(),
            draft_version: base_version,
            restore_version,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::RestoreOutboxRevision {
                        outbox_id: id.clone(),
                        restore_version,
                    },
                );
                self.poll_events();
                let failed_now = self
                    .session
                    .write_queue
                    .latest_failed_or_unknown_for_outbox(&id)
                    .is_some_and(|e| e.op_id == op_id);
                !failed_now
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Sets or clears a project's sidebar group (`Command::ProjectGroupSet`) via `WriteQueue`.
    pub fn set_project_group(&mut self, project: ProjectId, group: Option<String>) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        if !self.session.store.projects.contains_key(&project) {
            self.push_toast("找不到目标项目", ToastTone::Danger);
            return false;
        }
        let normalized = group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(48).collect::<String>());
        match self.session.send_command(Command::ProjectGroupSet {
            project: project.clone(),
            group: normalized.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::SetProjectGroup { group: normalized },
                );
                self.poll_events();
                // Entityless command errors are dequeued immediately and surface a Danger toast.
                !self.toast.as_ref().is_some_and(|t| {
                    t.tone == ToastTone::Danger && t.text.starts_with("设置项目分组失败")
                })
            }
            Err(err) => {
                self.push_toast(format!("设置项目分组失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Pins or unpins a project (`Command::ProjectPin`) via `WriteQueue`.
    /// Pinned projects appear at the top of the sidebar and remain visible under `仅看活跃`.
    pub fn set_project_pinned(&mut self, project: ProjectId, pinned: bool) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        if !self.session.store.projects.contains_key(&project) {
            self.push_toast("找不到目标项目", ToastTone::Danger);
            return false;
        }
        match self
            .session
            .send_command(Command::ProjectPin { project, pinned })
        {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::SetProjectPinned { pinned });
                self.poll_events();
                !self.toast.as_ref().is_some_and(|t| {
                    t.tone == ToastTone::Danger && t.text.starts_with("置顶项目失败")
                        || t.tone == ToastTone::Danger && t.text.starts_with("取消置顶失败")
                })
            }
            Err(err) => {
                let verb = if pinned {
                    "置顶项目"
                } else {
                    "取消置顶"
                };
                self.push_toast(format!("{verb}失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Routes approvals through the operation that owns their semantics.
    /// Send approvals linked to an outbox must use the D26 preflight/hash-lock path. Plan
    /// approvals remain ordinary approvals and never touch the outbox.
    pub fn decide_approval(
        &mut self,
        approval_id: ApprovalId,
        decision: Decision,
        rendered_version: Option<u32>,
    ) {
        let Some(version) =
            rendered_version.or_else(|| self.approval_rendered_version(&approval_id))
        else {
            self.push_toast("找不到审批卡，请刷新后重试", ToastTone::Danger);
            return;
        };
        let card = self.session.store.approvals.get(&approval_id);
        if let Some(send) = card.filter(|a| a.kind == ApprovalKind::Send)
            && !matches!(decision, Decision::Reject { .. })
        {
            if matches!(decision, Decision::Approve { text: None })
                && self.approval_rendered_version(&approval_id) == Some(version)
                && let Some(id) = send.outbox_id.clone()
                && self
                    .session
                    .store
                    .outbox
                    .get(&id)
                    .and_then(|o| o.approval_id.as_ref())
                    == Some(&approval_id)
            {
                self.approve_outbox(&id);
            } else {
                let msg = "请在发件箱核对当前已保存的草稿和版本后再批准发送";
                self.notice = Some(msg.to_owned());
                self.push_toast(msg, ToastTone::Danger);
            }
            return;
        }
        if matches!(decision, Decision::Approve { .. })
            && card.is_none_or(|a| {
                a.kind != ApprovalKind::Plan
                    || a.outbox_id.is_some()
                    || a.status != ApprovalStatus::Pending
                    || a.draft_version != version
                    || self.approval_rendered_version(&approval_id) != Some(version)
                    || self
                        .conflict_notice
                        .as_ref()
                        .is_some_and(|c| c.approval_id == approval_id)
            })
        {
            self.push_toast("计划审批信息不一致，请刷新后重试", ToastTone::Danger);
            return;
        }
        self.decide_approval_command(approval_id, decision, version);
    }

    /// Send approvals reach this queue only after a matching dry-run.
    pub(super) fn decide_approval_command(
        &mut self,
        approval_id: ApprovalId,
        decision: Decision,
        version: u32,
    ) {
        if self.is_approval_busy(&approval_id) {
            let msg = "该审批正在提交中，请勿重复点击".to_owned();
            self.notice = Some(msg.clone());
            self.push_toast(msg, ToastTone::Pending);
            return;
        }
        let is_send_approve = matches!(decision, Decision::Approve { .. })
            && self
                .session
                .store
                .approvals
                .get(&approval_id)
                .is_some_and(|a| a.kind == ApprovalKind::Send);
        let is_offline = !self.session.connection.state().is_connected();
        self.session
            .write_queue
            .clear_failed_or_unknown_for_approval(&approval_id);
        // N8: ALL ApprovalDecide commands carry an expiry deadline (not only when detected offline).
        let expires_at = Some(now_ms() + self.offline_approval_ttl_ms);

        match self.session.send_command_with_expiry(
            Command::ApprovalDecide {
                approval: approval_id.clone(),
                draft_version: version,
                decision,
            },
            expires_at,
        ) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::DecideApproval {
                        approval_id,
                        is_send_approve,
                    },
                );
                self.persist_pending_action_intents();
                self.session.persist_cache();
                if is_offline {
                    self.notice = Some("当前离线，已排队，待联网后发出（超时自动失效）".to_owned());
                } else {
                    self.poll_events();
                }
            }
            Err(err) => {
                let msg = err.to_string();
                self.notice = Some(msg.clone());
                self.push_toast(msg, ToastTone::Danger);
            }
        }
    }

    /// Acknowledges an optimistic-lock conflict or external update on `approval_id`, verifying
    /// the store version still equals the banner version before allowing approval (N2).
    pub fn acknowledge_conflict(&mut self) -> bool {
        let target_id = self
            .conflict_notice
            .as_ref()
            .map(|c| c.approval_id.clone())
            .or_else(|| {
                self.selected_waiting().and_then(|w| {
                    (w.target.entity == ut_protocol::api::views::EntityKind::Approval)
                        .then(|| ApprovalId(w.target.id.clone()))
                })
            });
        if let Some(aid) = target_id {
            self.acknowledge_approval_latest(&aid)
        } else {
            self.conflict_notice = None;
            self.notice = Some("已确认最新版草稿，可以继续审批".to_owned());
            true
        }
    }

    /// Syncs `viewed_approvals` using the currently displayed banner version for `approval_id`.
    /// Returns `false` and refreshes the banner if the store moved to a newer version (N2).
    pub fn acknowledge_approval_latest(&mut self, approval_id: &ApprovalId) -> bool {
        let Some(banner_version) = self.approval_banner_version(approval_id) else {
            return false;
        };
        self.acknowledge_approval_version(approval_id, banner_version)
    }

    /// Confirms that the user reviewed `expected_banner_version` of `approval_id` (N2):
    /// - If `store.approvals[approval_id].draft_version != expected_banner_version` (or disagrees
    ///   with `conflict_notice.server_version`), refreshes `conflict_notice` to the store's newer
    ///   version, leaves `viewed_approvals` untouched (blocking approval), and returns `false`.
    /// - Otherwise updates `viewed_approvals` (and matching linked `outbox_drafts`), clears
    ///   `conflict_notice`, and returns `true`.
    pub fn acknowledge_approval_version(
        &mut self,
        approval_id: &ApprovalId,
        expected_banner_version: u32,
    ) -> bool {
        let Some(appr) = self.session.store.approvals.get(approval_id).cloned() else {
            return false;
        };
        let banner_mismatch = appr.draft_version != expected_banner_version
            || self.conflict_notice.as_ref().is_some_and(|c| {
                &c.approval_id == approval_id && c.server_version != appr.draft_version
            })
            || self
                .stale_approval_banners
                .get(approval_id)
                .is_some_and(|b| b.version != appr.draft_version);
        if banner_mismatch {
            if self
                .conflict_notice
                .as_ref()
                .is_some_and(|c| &c.approval_id == approval_id)
            {
                self.conflict_notice = Some(ConflictNotice {
                    approval_id: approval_id.clone(),
                    server_version: appr.draft_version,
                    server_text: appr.detail.clone(),
                });
            }
            self.stale_approval_banners.insert(
                approval_id.clone(),
                ViewedApprovalSnapshot {
                    version: appr.draft_version,
                    detail: appr.detail,
                },
            );
            self.notice = Some(format!(
                "草稿在确认前已更新至 v{}，已刷新横幅，请先核对新内容后再确认",
                appr.draft_version
            ));
            return false;
        }

        self.viewed_approvals.insert(
            approval_id.clone(),
            ViewedApprovalSnapshot {
                version: appr.draft_version,
                detail: appr.detail.clone(),
            },
        );
        self.stale_approval_banners.remove(approval_id);
        if appr.kind == ApprovalKind::Send
            && let Some(ob_id) = appr.outbox_id
            && let Some(ob) = self.session.store.outbox.get(&ob_id)
            && ob.approval_id.as_ref() == Some(approval_id)
            && ob.draft_version == appr.draft_version
            && !self.outbox_drafts.get(&ob_id).is_some_and(|b| {
                b.text != b.base_text || b.card != b.base_card || b.mentions != b.base_mentions
            })
        {
            self.pending_save_syncs.remove(&ob_id);
            self.outbox_drafts
                .insert(ob_id, OutboxDraftBuffer::from_outbox(ob));
        }
        if self
            .conflict_notice
            .as_ref()
            .is_some_and(|c| &c.approval_id == approval_id)
        {
            self.conflict_notice = None;
        }
        self.notice = Some(format!(
            "已确认最新版草稿 v{}，可以继续审批",
            appr.draft_version
        ));
        true
    }

    /// Simulates an external draft edit on `outbox_id` WITHOUT pushing the durable update first.
    pub fn simulate_stale_conflict_on_outbox(&mut self, outbox_id: &OutboxId) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let _ = fake
            .hub
            .simulate_external_outbox_edit(outbox_id, "外部更新版本：周四 16:00 切换排班接口 v2。");
    }

    /// Simulates switching the main agent seat to the VPS fallback node (`claude-agent-acp`).
    pub fn simulate_seat_fallback(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let frames = fake.hub.set_seat_state(
            SeatPhase::Active,
            AgentSlot::Fallback,
            Some(("node-vps-fallback", "VPS 兜底节点", false)),
            None,
            Vec::new(),
            vec!["local-notes/shift-private.md".to_owned()],
        );
        fake.push_server_frames(frames);
        let _ = self.poll_events();
        self.notice = Some("席位已切换至 VPS 兜底期（claude-agent-acp）".to_owned());
    }

    /// Simulates seat `Blocked` (no available fallback) -> seat lanes become read-only.
    pub fn simulate_seat_blocked(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let frames = fake.hub.set_seat_state(
            SeatPhase::Blocked,
            AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            vec![SeatWait::PrimaryAgent, SeatWait::PreferredNode],
            Vec::new(),
        );
        fake.push_server_frames(frames);
        let _ = self.poll_events();
        self.notice = Some("席位受阻：等 agy / 等 Mac，主对话只读".to_owned());
    }

    /// Restores the main agent seat to preferred Mac primary (`agy`).
    pub fn simulate_seat_restore_primary(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let frames = fake.hub.set_seat_state(
            SeatPhase::Active,
            AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            Vec::new(),
            Vec::new(),
        );
        fake.push_server_frames(frames);
        let _ = self.poll_events();
        self.notice = Some("席位已切回首选 Mac 节点（agy）".to_owned());
    }

    pub(crate) fn ensure_waiting_selection(&mut self) {
        let items = self.filtered_waiting();
        let valid = self
            .selected_waiting_id
            .as_ref()
            .is_some_and(|sel| items.iter().any(|w| &w.id == sel));
        if !valid {
            self.selected_waiting_id = items.into_iter().next().map(|w| w.id);
        }
    }
}
