use super::*;

impl DesktopAppState {
    pub(crate) fn resolve_pending_save_syncs(&mut self) -> bool {
        if self.pending_save_syncs.is_empty() {
            return false;
        }
        let store_seq = self.session.store.last_seq;
        let ready_ids: Vec<OutboxId> = self
            .pending_save_syncs
            .iter()
            .filter(|(ob_id, sync)| {
                store_seq >= sync.ack_seq
                    || self
                        .session
                        .store
                        .outbox
                        .get(*ob_id)
                        .is_some_and(|o| o.draft_version >= sync.expected_version)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if ready_ids.is_empty() {
            return false;
        }
        for ob_id in ready_ids {
            if let Some(sync) = self.pending_save_syncs.remove(&ob_id) {
                self.apply_saved_outbox_sync(
                    ob_id,
                    sync.expected_version,
                    sync.submitted_text,
                    sync.submitted_card,
                    sync.submitted_mentions,
                    sync.ack_seq,
                );
            }
        }
        true
    }

    pub(crate) fn apply_revised_outbox_sync(
        &mut self,
        outbox_id: OutboxId,
        expected_version: u32,
        ack_seq: Seq,
        restored_from: Option<u32>,
    ) {
        let Some(ob) = self.session.store.outbox.get(&outbox_id).cloned() else {
            return;
        };
        if ob.draft_version == expected_version {
            self.pending_ai_revise_syncs.remove(&outbox_id);
            self.outbox_ai_hunks.remove(&outbox_id);
            // Compare to the original base, not the server: AI itself just changed the latter.
            if self.outbox_drafts.get(&outbox_id).is_some_and(|local| {
                local.text != local.base_text
                    || local.card != local.base_card
                    || local.mentions != local.base_mentions
            }) {
                // Keep the old base too: saving must not overwrite an unseen AI revision.
                let msg = format!(
                    "草稿已更新至 v{expected_version}，已保留手改。请先复制手改，再加载最新版核对。"
                );
                self.notice = Some(msg.clone());
                self.push_toast(msg, ToastTone::Pending);
                return;
            }
            self.outbox_drafts
                .insert(outbox_id.clone(), OutboxDraftBuffer::from_outbox(&ob));
            if let Some(aid) = ob.approval_id
                && let Some(appr) = self.session.store.approvals.get(&aid)
                && appr.kind == ApprovalKind::Send
                && appr.outbox_id.as_ref() == Some(&outbox_id)
                && appr.draft_version == expected_version
            {
                self.viewed_approvals.insert(
                    aid.clone(),
                    ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    },
                );
                self.stale_approval_banners.remove(&aid);
            }
            self.push_toast(
                match restored_from {
                    Some(v) => format!("已恢复 v{v}，请核对后发送"),
                    None => format!("AI 已完成改稿（v{expected_version}），请核对后发出"),
                },
                ToastTone::Positive,
            );
        } else if ob.draft_version < expected_version {
            self.pending_ai_revise_syncs.insert(
                outbox_id,
                PendingAiReviseSync {
                    restored_from,
                    expected_version,
                    ack_seq,
                },
            );
            self.push_toast("正在同步新版草稿…", ToastTone::Pending);
        } else {
            self.pending_ai_revise_syncs.remove(&outbox_id);
            self.push_toast(
                format!(
                    "草稿已被外部更新至 v{}，请先加载最新版核对",
                    ob.draft_version
                ),
                ToastTone::Neutral,
            );
        }
    }

    pub(crate) fn resolve_pending_ai_revise_syncs(&mut self) -> bool {
        if self.pending_ai_revise_syncs.is_empty() {
            return false;
        }
        let store_seq = self.session.store.last_seq;
        let ready_ids: Vec<OutboxId> = self
            .pending_ai_revise_syncs
            .iter()
            .filter(|(ob_id, sync)| {
                store_seq >= sync.ack_seq
                    || self
                        .session
                        .store
                        .outbox
                        .get(*ob_id)
                        .is_some_and(|o| o.draft_version >= sync.expected_version)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if ready_ids.is_empty() {
            return false;
        }
        for ob_id in ready_ids {
            if let Some(sync) = self.pending_ai_revise_syncs.remove(&ob_id) {
                self.apply_revised_outbox_sync(
                    ob_id,
                    sync.expected_version,
                    sync.ack_seq,
                    sync.restored_from,
                );
            }
        }
        true
    }

    pub(crate) fn load_attachments_into_composer(&mut self, attachments: Vec<AttachmentMeta>) {
        self.composer.attachments.clear();
        for att in attachments {
            if let Some(path) = att.path {
                self.composer
                    .add_attachment_from_path(att.name, att.mime, path);
            } else {
                self.composer.add_attachment_with_bytes(
                    att.name,
                    att.mime,
                    att.size_bytes,
                    att.bytes,
                );
            }
        }
    }

    pub(crate) fn restore_into_active_composer_exact(
        &mut self,
        lane: &LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
    ) {
        self.composer.set_draft(text.clone());
        self.load_attachments_into_composer(attachments);
        self.session.store.set_draft(lane.clone(), text);
        if self.composer.attachments.is_empty() {
            self.draft_attachments.remove(lane);
        } else {
            self.draft_attachments
                .insert(lane.clone(), self.composer.attachments.clone());
        }
    }

    pub(crate) fn record_failed_unsent(
        &mut self,
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        error: String,
    ) {
        let id = self.next_unsent_id;
        self.next_unsent_id += 1;
        self.failed_unsent_by_lane
            .entry(lane.clone())
            .or_default()
            .push(FailedUnsentMessage {
                id,
                lane,
                text,
                attachments,
                error,
            });
    }

    /// Handles a failed attachment upload or `ThreadSend` (Round 4 #3):
    /// - If the user is still on `lane` AND the composer is completely empty (no text and no
    ///   attachments), restores both text and attachments into the active composer.
    /// - If the user switched to another thread OR has already started composing a new message,
    ///   preserves the failed payload as a standalone `FailedUnsentMessage` in `lane` without
    ///   overwriting drafts or mixing attachments into the current input, and writes a factual notice.
    pub(crate) fn handle_failed_submission(
        &mut self,
        lane: &LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        kind_label: &str,
        error: String,
    ) {
        self.drop_optimistic_send(lane, &text);
        let same_lane = &self.active_lane == lane;
        let composer_empty = self.composer.draft.is_empty() && self.composer.attachments.is_empty();
        if same_lane && composer_empty {
            self.restore_into_active_composer_exact(lane, text, attachments);
            self.notice = Some(format!("{kind_label}，已恢复到当前输入框：{error}"));
            return;
        }
        self.record_failed_unsent(lane.clone(), text, attachments, error.clone());
        if !same_lane {
            let thread_name = self
                .session
                .store
                .threads
                .get(lane)
                .and_then(|t| t.title.as_deref())
                .unwrap_or(&lane.0);
            self.notice = Some(format!(
                "线程「{thread_name}」{kind_label}（{error}），已保留为该线程的「未发出」条目，可切回重发或放弃"
            ));
        } else {
            self.notice = Some(format!(
                "{kind_label}（{error}），因当前输入框已有新内容，已单独保留为「未发出」条目，可重发或放弃"
            ));
        }
    }

    /// Restores only durable one-click follow-ups whose queue command and current server state
    /// still match the saved version, hash, and approval status.
    pub(crate) fn restore_pending_action_intents(&mut self) {
        // Live sessions attach while offline. Wait for Bootstrap so validation uses the hub's
        // current version, hash, and approval state instead of treating an empty local store as
        // proof that the saved intent is stale.
        if !self.session.connection.state().is_connected() {
            return;
        }
        let snapshots = self.session.take_restored_pending_actions();
        for snapshot in snapshots {
            let op_id = snapshot.op_id();
            let Some(entry) = self
                .session
                .write_queue
                .entries()
                .iter()
                .find(|entry| entry.op_id == op_id)
            else {
                self.notice = Some("已丢失待续传操作对应的写入记录，未自动继续".to_owned());
                continue;
            };
            let kind = snapshot.kind.clone();
            let valid = match kind {
                PendingActionKind::OneClickSend {
                    ref outbox_id,
                    draft_version,
                    ref content_hash,
                    ref approval_id,
                } => {
                    matches!(
                            &entry.command,
                            Command::OutboxPreflight { outbox, draft_version: command_version }
                                if outbox == outbox_id && *command_version == draft_version
                    ) && self
                        .checked_send_draft(outbox_id, approval_id, draft_version)
                        .is_ok_and(|ob| ob.content_hash == *content_hash)
                }
                PendingActionKind::AutoApprove {
                    ref approval_id,
                    draft_version,
                } => {
                    matches!(
                            &entry.command,
                            Command::ApprovalDecide {
                                approval,
                                draft_version: command_version,
                                decision: Decision::Approve { text: None },
                            } if approval == approval_id && *command_version == draft_version
                    ) && self
                        .session
                        .store
                        .approvals
                        .get(approval_id)
                        .and_then(|card| card.outbox_id.as_ref())
                        .and_then(|id| self.checked_send_draft(id, approval_id, draft_version).ok())
                        .is_some_and(|ob| {
                            ob.preflight
                                .as_ref()
                                .is_some_and(|pf| Self::preflight_matches(ob, pf))
                        })
                }
            };
            if valid {
                match kind {
                    PendingActionKind::OneClickSend {
                        outbox_id,
                        draft_version,
                        approval_id,
                        ..
                    } => {
                        self.session
                            .write_queue
                            .bind_preflight(&op_id, &approval_id);
                        self.pending_actions.insert(
                            op_id,
                            PendingWriteAction::PreflightOutbox {
                                outbox_id,
                                draft_version,
                                auto_approve_after_preflight: Some(approval_id),
                            },
                        );
                    }
                    PendingActionKind::AutoApprove { approval_id, .. } => {
                        self.pending_actions.insert(
                            op_id,
                            PendingWriteAction::DecideApproval {
                                approval_id,
                                is_send_approve: true,
                            },
                        );
                    }
                }
            } else {
                let _ = self.session.write_queue.invalidate(
                    &op_id,
                    "重启后服务端版本、哈希锁或审批状态已变化，未自动继续，请重新确认",
                );
                self.notice = Some("待续传操作已失效，请核对最新版后重新确认".to_owned());
            }
        }
        self.persist_pending_action_intents();
    }

    pub(crate) fn sync_selected_diff_file(&mut self) {
        let diffs = self.active_lane_diffs();
        let valid = self
            .selected_diff_file
            .as_ref()
            .is_some_and(|sel| diffs.iter().any(|d| &d.path == sel));
        if !valid {
            self.selected_diff_file = diffs.first().map(|d| d.path.clone());
        }
    }

    pub(crate) fn execute_action_now(&mut self, project_id: ProjectId, action_id: ActionId) {
        if let Ok(op_id) = self.session.send_command(Command::ActionRun {
            project: project_id,
            action: action_id,
        }) {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenActionThread);
            self.poll_events();
        }
    }

    pub(crate) fn save_active_draft(&mut self) {
        if self.is_unpaired() {
            return;
        }
        self.session
            .store
            .set_draft(self.active_lane.clone(), self.composer.draft.clone());
        self.save_lane_mentions();
        if self.composer.attachments.is_empty() {
            self.draft_attachments.remove(&self.active_lane);
        } else {
            self.draft_attachments
                .insert(self.active_lane.clone(), self.composer.attachments.clone());
        }
        self.persist_pending_action_intents();
    }

    pub(crate) fn switch_active_lane(&mut self, lane: LaneId) {
        self.active_lane = lane.clone();
        if self
            .session
            .store
            .threads
            .get(&lane)
            .is_some_and(|t| t.project_id.is_some())
            && !self.open_threads.contains(&lane)
        {
            self.open_threads.push(lane.clone());
        }
        let restored = self.session.store.draft_for_lane(&lane).to_owned();
        self.composer.set_draft(restored);
        let restored_atts = self
            .draft_attachments
            .get(&lane)
            .cloned()
            .unwrap_or_default();
        self.load_attachments_into_composer(restored_atts);
        self.restore_lane_mentions(&lane);
        self.composer.set_composition(false, "");
        self.reset_composer_history();
        self.close_transcript_find();
        crate::app_state::artifacts::invalidate_artifact_stat_cache();
        let _ = self.session.load_thread(lane.clone());
        let _ = self.session.load_lane_inputs(lane.clone());
        let _ = self.session.load_lane_runs(lane.clone(), Some(30));
        let _ = self.session.load_diff(lane.clone());
        let _ = self.session.load_progress(lane);
        self.sync_selected_diff_file();
        self.sync_unread_state();
    }
}
