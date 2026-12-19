use super::*;
use ut_protocol::api::views::Preflight;

#[cfg(test)]
mod send_guards;

/// Gentle error-prevention heuristic (Nielsen #5): detects when an outbox draft mentions an
/// attachment ("附件", "见附", "attached", etc.) while ignoring explicit negations ("无附件",
/// "没有附件", "no attachment"). Non-blocking: UI uses this to show a calm pre-send reminder.
pub fn outbox_mentions_attachment(text: &str) -> bool {
    let cleaned = text
        .replace("无附件", "")
        .replace("没有附件", "")
        .replace("不带附件", "")
        .replace("无需附件", "")
        .replace("不含附件", "")
        .replace("不附带附件", "");
    let lower = cleaned.to_ascii_lowercase();
    let lower = lower
        .replace("no attachment", "")
        .replace("without attachment", "")
        .replace("not attached", "");
    [
        "附件",
        "见附",
        "附上",
        "附后",
        "附送",
        "attached",
        "attachment",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

impl DesktopAppState {
    pub fn outbox_rewrite_busy(&self, id: &OutboxId) -> bool {
        self.outbox_ai_pending.contains(id) || self.pending_ai_revise_syncs.contains_key(id)
    }

    pub fn outbox_mutation_busy(&self, id: &OutboxId) -> bool {
        self.outbox_rewrite_busy(id)
            || self.pending_save_syncs.contains_key(id)
            || self.is_outbox_discard_busy(id)
            || self.is_outbox_retry_busy(id)
            || self.session.write_queue.entries().iter().any(|entry| {
                matches!(
                    entry.status,
                    QueuedWriteStatus::Pending
                        | QueuedWriteStatus::InFlight { .. }
                        | QueuedWriteStatus::AckedWaitingStream { .. }
                ) && matches!(&entry.command, Command::OutboxEdit { outbox, .. }
                        | Command::OutboxRestoreRevision { outbox, .. }
                        | Command::OutboxAiRevise { outbox, .. } if outbox == id)
            })
    }

    // Shared by the button, the preflight continuation and restored intents. Queue ownership
    // is checked separately: a restored operation may itself already be in the queue.
    pub(super) fn send_draft(
        &self,
        id: &OutboxId,
        aid: &ApprovalId,
        version: u32,
    ) -> Result<&OutboxView, &'static str> {
        if self.is_unpaired() {
            return Err("本机已解除配对，请重新配对后再发送");
        }
        let ob = self
            .session
            .store
            .outbox
            .get(id)
            .ok_or("找不到该发件箱草稿")?;
        let card = self
            .session
            .store
            .approvals
            .get(aid)
            .ok_or("找不到外发审批卡，请先刷新")?;
        if card.kind != ApprovalKind::Send {
            return Err("该审批不是外发确认，不能从发件箱发送");
        }
        if &ob.id != id
            || &card.id != aid
            || ob.approval_id.as_ref() != Some(aid)
            || card.outbox_id.as_ref() != Some(id)
            || card.identity != Some(ob.identity)
            || card.origin_lane != ob.origin_lane
        {
            return Err("审批卡与发件箱草稿不匹配，已阻断发出");
        }
        if ob.status != OutboxStatus::QueuedUnsent || card.status != ApprovalStatus::Pending {
            return Err("外发或审批已处理，请刷新状态");
        }
        if ob.draft_version != version
            || card.draft_version != version
            || self.approval_rendered_version(aid) != Some(version)
            || self.outbox_rendered_version(id) != Some(version)
            || self
                .viewed_approvals
                .get(aid)
                .is_some_and(|v| v.detail != card.detail)
            || self
                .conflict_notice
                .as_ref()
                .is_some_and(|c| &c.approval_id == aid)
        {
            return Err("审批卡与发件箱不是同一草稿版本，请先刷新确认");
        }
        if self.outbox_mutation_busy(id) {
            return Err("草稿正在修改或同步，请稍后再发出");
        }
        Ok(ob)
    }

    pub(super) fn send_detail_matches(detail: &str, body: &str) -> bool {
        detail == body
            || detail
                .strip_suffix(body)
                .is_some_and(|header| header.ends_with("\n\n"))
    }

    pub(super) fn checked_send_draft(
        &self,
        id: &OutboxId,
        aid: &ApprovalId,
        version: u32,
    ) -> Result<&OutboxView, String> {
        let ob = self.send_draft(id, aid, version)?;
        if self.outbox_has_unsaved_edits(id) {
            return Err("编辑框有未保存的改稿，请保存后再确认发送".to_owned());
        }
        self.validate_outbox_before_send(ob)?;
        // The hub may prepend a metadata header to the exact body (subject, cc, card, etc.).
        let detail = &self.session.store.approvals[aid].detail;
        if !Self::send_detail_matches(detail, &ob.text) {
            return Err("审批卡正文与发件箱草稿不一致，请先刷新核对".to_owned());
        }
        Ok(ob)
    }

    pub(super) fn preflight_matches(ob: &OutboxView, pf: &Preflight) -> bool {
        pf.ok && pf.content_hash == ob.content_hash && pf.checks.iter().all(|c| c.ok)
    }

    /// The inspector can save edits, but never sends them before a second review.
    pub fn one_click_send_outbox(&mut self, outbox_id: OutboxId) -> bool {
        self.one_click_send_outbox_with_allow_bot(outbox_id, false)
    }

    /// One-click outbox send with optional `allow_future_bot` (strictly for `Identity::Bot` cards).
    pub fn one_click_send_outbox_with_allow_bot(
        &mut self,
        outbox_id: OutboxId,
        allow_future_bot: bool,
    ) -> bool {
        let Some(ob) = self.session.store.outbox.get(&outbox_id).cloned() else {
            self.push_toast("找不到该发件箱草稿", ToastTone::Danger);
            return false;
        };
        if allow_future_bot && ob.identity != Identity::Bot {
            self.push_toast(
                "以我名义外发始终需逐条审批，仅机器人名义支持免批放宽",
                ToastTone::Danger,
            );
            return false;
        }
        let Some(approval_id) = ob.approval_id.clone() else {
            self.push_toast("该草稿没有待决审批卡", ToastTone::Danger);
            return false;
        };
        if self.is_one_click_send_busy(&outbox_id, &approval_id) {
            self.push_toast("该外发审批正在提交中，请勿重复点击", ToastTone::Pending);
            return false;
        }
        if let Err(reason) = self.send_draft(&outbox_id, &approval_id, ob.draft_version) {
            self.push_toast(reason, ToastTone::Danger);
            return false;
        }
        // Step 1: unsaved local edits -> save via OutboxEdit first and prompt for confirmation.
        if self.outbox_has_unsaved_edits(&outbox_id) {
            let draft_text = self.outbox_draft_text(&outbox_id);
            let draft_card = self.outbox_draft_card(&outbox_id);
            let draft_mentions = self.outbox_draft_mentions(&outbox_id);
            if draft_text.trim().is_empty() {
                self.push_toast("发件箱正文为空，已阻断保存与发出", ToastTone::Danger);
                return false;
            }
            let mut candidate_meta = ob.meta.clone();
            candidate_meta.feishu_card = draft_card.map(Box::new);
            candidate_meta.mentions = draft_mentions;
            if text_contains_internal_id(&draft_text)
                || outbox_meta_contains_internal_id(&candidate_meta)
            {
                self.push_toast(
                    "检测到未解析的内部 ID（ou_/oc_/om_），已阻断保存与发出",
                    ToastTone::Danger,
                );
                return false;
            }
            if ob.channel == ChannelKind::FeishuDm
                && candidate_meta
                    .mentions
                    .iter()
                    .any(|m| crate::fake_hub::is_forbidden_broadcast_mention(m))
            {
                self.push_toast(
                    "私聊不支持 @all / @所有人 全体提醒，已阻断保存与发出",
                    ToastTone::Danger,
                );
                return false;
            }
            self.save_outbox_edit(outbox_id.clone());
            if !self.outbox_has_unsaved_edits(&outbox_id)
                || self.pending_save_syncs.contains_key(&outbox_id)
            {
                let ver = self
                    .outbox_rendered_version(&outbox_id)
                    .unwrap_or(ob.draft_version + 1);
                self.push_toast(
                    format!("改稿已保存（v{ver}），请核对后再发送"),
                    ToastTone::Neutral,
                );
            }
            return false;
        }

        let rendered_version = ob.draft_version;
        if let Err(reason) = self.checked_send_draft(&outbox_id, &approval_id, rendered_version) {
            self.push_toast(reason, ToastTone::Danger);
            return false;
        }
        if let Some(pf) = ob
            .preflight
            .as_ref()
            .filter(|p| Self::preflight_matches(&ob, p))
        {
            return self.finish_outbox_preflight(
                outbox_id,
                approval_id,
                rendered_version,
                pf,
                allow_future_bot,
            );
        }

        // Step 4: not preflighted yet -> run dry-run preflight and auto-chain ApprovalDecide on ok.
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        let is_offline = !self.session.connection.state().is_connected();
        let expires_at = Some(now_ms() + self.offline_approval_ttl_ms);
        match self.session.send_command_with_expiry(
            Command::OutboxPreflight {
                outbox: outbox_id.clone(),
                draft_version: rendered_version,
            },
            expires_at,
        ) {
            Ok(op_id) => {
                self.session.write_queue.bind_preflight(&op_id, &approval_id);
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::PreflightOutbox {
                        outbox_id: outbox_id.clone(),
                        draft_version: rendered_version,
                        auto_approve_after_preflight: Some(approval_id.clone()),
                        allow_future_bot,
                    },
                );
                self.persist_pending_action_intents();
                self.session.persist_cache();
                if is_offline {
                    self.notice = Some("已排队，待联网后发出。超时需重新确认。".to_owned());
                    true
                } else {
                    self.push_toast("正在检查草稿…", ToastTone::Pending);
                    self.poll_events();
                    self.pending_actions.contains_key(&op_id)
                        || self.is_approval_busy(&approval_id)
                        || (self.conflict_notice.is_none()
                            && self
                                .session
                                .store
                                .outbox
                                .get(&outbox_id)
                                .is_some_and(|o| o.status != OutboxStatus::QueuedUnsent))
                }
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Use the successful ACK itself: the matching durable update may still be in transit.
    pub(crate) fn finish_outbox_preflight(
        &mut self,
        outbox_id: OutboxId,
        approval_id: ApprovalId,
        draft_version: u32,
        preflight: &Preflight,
        allow_future_bot: bool,
    ) -> bool {
        if self
            .session
            .store
            .approvals
            .get(&approval_id)
            .is_some_and(|card| card.status != ApprovalStatus::Pending)
        {
            let msg = "该审批卡已在别处处理，无需重复操作".to_owned();
            if self.conflict_notice.as_ref().is_some_and(|c| c.approval_id == approval_id) { self.conflict_notice = None; }
            self.notice = Some(msg.clone());
            self.push_toast(msg, ToastTone::Danger);
            self.session
                .write_queue
                .clear_failed_or_unknown_for_approval(&approval_id);
            return false;
        }
        let valid = self
            .checked_send_draft(&outbox_id, &approval_id, draft_version)
            .is_ok_and(|ob| Self::preflight_matches(ob, preflight));
        if !valid || self.is_one_click_send_busy(&outbox_id, &approval_id) {
            self.push_toast(
                "预检或草稿已变化，已阻断发出，请重新核对",
                ToastTone::Danger,
            );
            return false;
        }
        let decision = if allow_future_bot {
            Decision::ApproveAndAllowBot { text: None }
        } else {
            Decision::Approve { text: None }
        };
        self.decide_approval_command(approval_id.clone(), decision, draft_version);
        self.is_approval_busy(&approval_id)
            || self
                .session
                .store
                .approvals
                .get(&approval_id)
                .is_some_and(|a| {
                    a.status == ApprovalStatus::Approved && a.draft_version == draft_version
                })
    }

    pub(crate) fn validate_outbox_before_send(&self, ob: &OutboxView) -> Result<(), String> {
        if ob.text.trim().is_empty() {
            return Err("发件箱正文为空，已阻断发出".to_owned());
        }
        if ob.target.display.trim().is_empty() || text_contains_internal_id(&ob.target.display) {
            return Err("发送目标为空或包含未解析的内部 ID，已阻断发出".to_owned());
        }
        if text_contains_internal_id(&ob.text) || outbox_meta_contains_internal_id(&ob.meta) {
            return Err("检测到未解析的内部 ID（ou_/oc_/om_），已阻断发出".to_owned());
        }
        if ob.channel == ChannelKind::FeishuDm
            && ob
                .meta
                .mentions
                .iter()
                .any(|m| crate::fake_hub::is_forbidden_broadcast_mention(m))
        {
            return Err("私聊不支持 @all / @所有人 全体提醒，已阻断发出".to_owned());
        }
        if let Some(card) = &ob.meta.feishu_card {
            if !matches!(ob.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
                return Err("非飞书渠道不得包含 feishu_card 结构化卡片，已阻断发出".to_owned());
            }
            if card.header.trim().is_empty() {
                return Err("飞书结构化卡片标题为空，已阻断发出".to_owned());
            }
        }
        if !is_valid_sha256_hex(&ob.content_hash) {
            return Err("草稿哈希锁格式非法，已阻断发出".to_owned());
        }
        // In demo mode (FakeHub) and for non-Feishu channels (where target_ref == target_display on
        // ut-hub), verify the exact `policy::outbox_preimage_v2` hash locally. For live Feishu
        // sends, `target_ref` (`oc_`/`ou_`) never leaves ut-hub by design (12 §6 acceptance 2), so
        // the hub enforces v2 hash lock during `OutboxPreflight` + `ApprovalDecide` + `Sender`.
        let can_verify_v2_locally = self.is_demo_mode
            || !matches!(ob.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm);
        if can_verify_v2_locally {
            let expected = compute_outbox_hash(
                ob.identity,
                ob.channel,
                &ob.target.display,
                &ob.meta,
                &ob.text,
            );
            if expected != ob.content_hash {
                return Err(
                    "草稿内容与 outbox_preimage_v2 哈希锁不一致，已阻断发出，请先刷新核对"
                        .to_owned(),
                );
            }
        }
        Ok(())
    }

    /// Approves an outbox card using the EXACT version displayed in its editor buffer.
    pub fn approve_outbox(&mut self, outbox_id: &OutboxId) -> bool {
        self.approve_outbox_with_allow_bot(outbox_id, false)
    }

    /// Approves an outbox card, optionally granting Bot auto-send for its target (`Identity::Bot` only).
    pub fn approve_outbox_with_allow_bot(
        &mut self,
        outbox_id: &OutboxId,
        allow_future_bot: bool,
    ) -> bool {
        let Some(ob) = self.session.store.outbox.get(outbox_id) else {
            return false;
        };
        let Some(aid) = ob.approval_id.as_ref() else {
            return false;
        };
        if self.approval_is_stale(aid)
            && let Some(card) = self.session.store.approvals.get(aid)
            && card.kind == ApprovalKind::Send
            && card.outbox_id.as_ref() == Some(outbox_id)
        {
            self.conflict_notice = Some(ConflictNotice {
                approval_id: aid.clone(),
                server_version: card.draft_version,
                server_text: card.detail.clone(),
            });
        }
        if self.outbox_has_unsaved_edits(outbox_id) {
            self.notice = Some("当前编辑框有未保存的改稿，请先「保存改稿」后再批准发送".to_owned());
            return false;
        }
        self.one_click_send_outbox_with_allow_bot(outbox_id.clone(), allow_future_bot)
    }

    /// Retries sending an outbox item whose status satisfies [`ut_protocol::api::policy::outbox_retryable`]
    /// pinned to its viewed `draft_version` (N3 + Round 3 #3):
    /// - Blocks duplicate clicks while a retry is already queued offline or in flight.
    /// - Blocks unsaved local edits, stale buffers, and unapproved current versions.
    /// - ALWAYS attaches a deadline (`offline_approval_ttl_ms`) regardless of online/offline status,
    ///   surfaces "待联网后发出" when queued offline, and clears prior failed/unknown queue entries.
    pub fn retry_outbox(&mut self, outbox_id: OutboxId) -> bool {
        if self.is_outbox_retry_busy(&outbox_id) {
            self.notice = Some("该重试正在提交中，请勿重复点击".to_owned());
            return false;
        }
        if self.outbox_has_unsaved_edits(&outbox_id) && !self.outbox_is_stale(&outbox_id) {
            self.notice =
                Some("当前编辑框有未保存改动，请先「保存改稿」并重新审批后再发送".to_owned());
            return false;
        }
        if self.outbox_is_stale(&outbox_id) {
            self.notice = Some("草稿已被外部更新，请先「查看并同步最新版」确认后再试".to_owned());
            return false;
        }
        if !self.can_retry_outbox(&outbox_id) {
            self.notice = Some("当前草稿尚未获批或状态不可重试，无法直接重发".to_owned());
            return false;
        }
        let Some(rendered_version) = self.outbox_rendered_version(&outbox_id) else {
            return false;
        };
        let confirm_maybe_sent = self
            .session
            .store
            .outbox
            .get(&outbox_id)
            .is_some_and(|ob| ob.status == OutboxStatus::Unknown)
            .then_some(true);
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        let is_offline = !self.session.connection.state().is_connected();
        let expires_at = Some(now_ms() + self.offline_approval_ttl_ms);
        match self.session.send_command_with_expiry(
            Command::OutboxRetry {
                outbox: outbox_id.clone(),
                draft_version: Some(rendered_version),
                confirm_maybe_sent,
            },
            expires_at,
        ) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::RetryOutbox { outbox_id });
                if is_offline {
                    self.notice =
                        Some("当前离线，重试已排队，待联网后发出（超时自动失效）".to_owned());
                } else {
                    self.poll_events();
                }
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// True if an `OutboxDiscard` for `outbox_id` is currently queued or in flight.
    pub fn is_outbox_discard_busy(&self, outbox_id: &OutboxId) -> bool {
        self.session
            .write_queue
            .has_active_outbox_discard(outbox_id)
    }

    /// True when `outbox_id` is an unsent outbox draft that can be deleted/discarded directly.
    pub fn can_discard_outbox(&self, outbox_id: &OutboxId) -> bool {
        if self.is_unpaired()
            || self.is_outbox_discard_busy(outbox_id)
            || self.outbox_ai_pending.contains(outbox_id)
        {
            return false;
        }
        self.session.store.outbox.get(outbox_id).is_some_and(|ob| {
            !matches!(
                ob.status,
                OutboxStatus::Sent | OutboxStatus::Sending | OutboxStatus::Rejected
            )
        })
    }

    /// Discards/deletes any unsent outbox message (`queued_unsent | approved | awaiting_auth |
    /// failed | expired | unknown | invalidated`), marking it `rejected` and closing any linked
    /// pending approval card.
    pub fn discard_outbox(&mut self, outbox_id: OutboxId) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        if self.is_outbox_discard_busy(&outbox_id) {
            self.push_toast("正在删除该待发消息，请勿重复点击", ToastTone::Pending);
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(&outbox_id) else {
            self.push_toast("找不到该待发消息", ToastTone::Danger);
            return false;
        };
        if matches!(ob.status, OutboxStatus::Sent | OutboxStatus::Sending) {
            self.push_toast("该消息已在发送或已发出，无法删除", ToastTone::Danger);
            return false;
        }
        if ob.status == OutboxStatus::Rejected {
            if matches!(&self.inspector, Some(InspectorState::Outbox(id)) if id == &outbox_id) {
                self.inspector = None;
            }
            return true;
        }
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        let is_offline = !self.session.connection.state().is_connected();
        match self.session.send_command(Command::OutboxDiscard {
            outbox: outbox_id.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::DiscardOutbox { outbox_id });
                if is_offline {
                    self.push_toast("当前离线，已排队删除待发消息", ToastTone::Pending);
                } else {
                    self.poll_events();
                }
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }
}
