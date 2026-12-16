use super::*;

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
    ["附件", "见附", "附上", "附后", "附送", "attached", "attachment"]
        .iter()
        .any(|kw| lower.contains(kw))
}

impl DesktopAppState {
    /// Direction A v8 one-click preflight + hash-lock check + approve/send flow (D26):
    /// 1. Ensures the local draft buffer matches the server version with no unsaved manual edits
    ///    (if unsaved manual edits exist, saves them via `OutboxEdit` first and prompts before send).
    /// 2. Verifies `policy::outbox_preimage_v2` content hash integrity and fast local safety guards
    ///    (non-empty body, no unresolved `ou_`/`oc_`/`om_` IDs, `feishu_card` only on Feishu).
    /// 3. If the current draft version already passed preflight for this `content_hash`, sends
    ///    `Command::ApprovalDecide(Approve)` directly.
    /// 4. Otherwise runs `Command::OutboxPreflight` with `auto_approve_after_preflight` so a clean
    ///    dry-run automatically chains into `ApprovalDecide(Approve)` on one user click, while any
    ///    failed check blocks sending and surfaces the failing items via toast.
    pub fn one_click_send_outbox(&mut self, outbox_id: OutboxId) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再发送", ToastTone::Danger);
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(&outbox_id).cloned() else {
            self.push_toast("找不到该发件箱草稿", ToastTone::Danger);
            return false;
        };
        if ob.status != OutboxStatus::QueuedUnsent {
            self.push_toast(
                format!(
                    "当前外发状态为「{}」，无法一键发送",
                    format_outbox_status(ob.status)
                ),
                ToastTone::Danger,
            );
            return false;
        }
        if self.outbox_ai_pending.contains(&outbox_id) {
            self.push_toast("AI 正在改稿中，请等改稿完成后再发出", ToastTone::Pending);
            return false;
        }
        if self.pending_save_syncs.contains_key(&outbox_id)
            || self.pending_ai_revise_syncs.contains_key(&outbox_id)
        {
            self.push_toast("草稿正在同步最新版本，请稍候再发出", ToastTone::Pending);
            return false;
        }
        let Some(approval_id) = ob.approval_id.clone() else {
            self.push_toast(
                "该外发草稿没有待决审批卡，无法直接批准发出",
                ToastTone::Danger,
            );
            return false;
        };
        if self.is_approval_busy(&approval_id) {
            self.push_toast("该外发审批正在提交中，请勿重复点击", ToastTone::Pending);
            return false;
        }
        if let Some(appr) = self.session.store.approvals.get(&approval_id) {
            if appr.status != ApprovalStatus::Pending {
                self.push_toast(
                    format!(
                        "该审批卡已处理（{}），无需重复发送",
                        format_approval_status(appr.status)
                    ),
                    ToastTone::Neutral,
                );
                return false;
            }
            if self.approval_is_stale(&approval_id) {
                self.push_toast(
                    "审批草稿已被外部更新，请先确认最新版后再发出",
                    ToastTone::Danger,
                );
                return false;
            }
        }
        if self.outbox_is_stale(&outbox_id) {
            self.push_toast(
                "草稿已被外部更新，请先「加载最新版」核对后再发出",
                ToastTone::Danger,
            );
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
            if crate::fake_hub::text_contains_broadcast_mention(&draft_text)
                || candidate_meta
                    .mentions
                    .iter()
                    .any(|m| crate::fake_hub::is_forbidden_broadcast_mention(m))
            {
                self.push_toast("检测到禁止的 @all / @所有人 全体提醒，已阻断保存与发出", ToastTone::Danger);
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
                    format!("已先保存手工改稿（v{ver}），请核对新哈希锁后再次点击发出"),
                    ToastTone::Neutral,
                );
            }
            return false;
        }

        // Step 2: fast local defensive checks + policy::outbox_preimage_v2 hash lock check.
        if let Err(reason) = self.validate_outbox_before_send(&ob) {
            self.push_toast(reason, ToastTone::Danger);
            return false;
        }

        let rendered_version = self
            .outbox_rendered_version(&outbox_id)
            .unwrap_or(ob.draft_version);
        if rendered_version != ob.draft_version {
            self.push_toast(
                "本地视图版本与服务端不一致，请先加载最新版后再发出",
                ToastTone::Danger,
            );
            return false;
        }

        // Step 3: already preflighted and passed for this exact `content_hash` -> approve directly.
        if ob
            .preflight
            .as_ref()
            .is_some_and(|p| p.ok && p.content_hash == ob.content_hash)
        {
            self.decide_approval(
                approval_id.clone(),
                Decision::Approve { text: None },
                Some(rendered_version),
            );
            return self.conflict_notice.is_none()
                && (self.is_approval_busy(&approval_id)
                    || self
                        .session
                        .store
                        .outbox
                        .get(&outbox_id)
                        .is_some_and(|o| o.status != OutboxStatus::QueuedUnsent));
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
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::PreflightOutbox {
                        outbox_id: outbox_id.clone(),
                        draft_version: rendered_version,
                        auto_approve_after_preflight: Some(approval_id.clone()),
                    },
                );
                self.persist_pending_action_intents();
                self.session.persist_cache();
                if is_offline {
                    self.push_toast(
                        "当前离线，已排队预检与发送，待联网后校验发出（超时自动失效）",
                        ToastTone::Pending,
                    );
                    true
                } else {
                    self.push_toast("正在执行发前预检与哈希锁校验…", ToastTone::Pending);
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
        if crate::fake_hub::text_contains_broadcast_mention(&ob.text)
            || ob
                .meta
                .mentions
                .iter()
                .any(|m| crate::fake_hub::is_forbidden_broadcast_mention(m))
        {
            return Err("检测到禁止的 @all / @所有人 全体提醒，已阻断发出".to_owned());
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
        if self.outbox_has_unsaved_edits(outbox_id) && !self.outbox_is_stale(outbox_id) {
            self.notice = Some("当前编辑框有未保存的改稿，请先「保存改稿」后再批准发送".to_owned());
            return false;
        }
        let Some(aid) = self
            .session
            .store
            .outbox
            .get(outbox_id)
            .and_then(|o| o.approval_id.clone())
        else {
            return false;
        };
        let Some(rendered_version) = self.outbox_rendered_version(outbox_id) else {
            return false;
        };
        self.decide_approval(
            aid,
            Decision::Approve { text: None },
            Some(rendered_version),
        );
        self.conflict_notice.is_none()
            && self
                .session
                .store
                .outbox
                .get(outbox_id)
                .is_some_and(|o| o.status != OutboxStatus::QueuedUnsent)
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
