use super::*;

impl DesktopAppState {
    pub(crate) fn advance_uploads(&mut self, chunk_budget: &mut usize) -> bool {
        if self.active_uploads.is_empty() {
            return false;
        }
        let mut progressed = false;

        // Loop bounded by `chunk_budget` (`MAX_UPLOAD_CHUNKS_PER_POLL`) so no single `poll_events()`
        // call can run an entire large attachment synchronously on the UI thread (Round 4 #1 / N7).
        for _ in 0..=MAX_UPLOAD_CHUNKS_PER_POLL {
            let mut step_did_work = false;
            let outcomes = self.session.take_blob_put_outcomes();
            if !outcomes.is_empty() {
                step_did_work = true;
            }

            struct ReadyThreadUpload {
                lane: LaneId,
                text: String,
                refs: Vec<BlobRef>,
                attachments: Vec<AttachmentMeta>,
                skipped_empty: usize,
                mode: Option<ut_protocol::api::types::SendMode>,
            }
            struct FailedThreadUpload {
                lane: LaneId,
                text: String,
                attachments: Vec<AttachmentMeta>,
                error: String,
            }

            let mut ready_to_send: Vec<ReadyThreadUpload> = Vec::new();
            let mut failed_uploads: Vec<FailedThreadUpload> = Vec::new();
            let mut remaining = Vec::with_capacity(self.active_uploads.len());

            for mut upload in std::mem::take(&mut self.active_uploads) {
                let mut outcome_error: Option<String> = None;

                // 1. Transition Spooling -> Streaming once background thread finishes.
                if let UploadStage::Spooling { rx, .. } = &upload.stage {
                    match rx.try_recv() {
                        Ok(Ok(blobs)) => {
                            upload.stage = UploadStage::Streaming {
                                blobs,
                                current_idx: 0,
                                reader: None,
                                awaiting_req_id: None,
                                completed_refs: Vec::new(),
                            };
                            step_did_work = true;
                        }
                        Ok(Err(err)) => {
                            outcome_error = Some(err);
                            step_did_work = true;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            outcome_error = Some("后台附件准备线程意外中止".to_owned());
                            step_did_work = true;
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }

                // 2. Apply any matching BlobPutOutcome (using server-returned `blob` and `complete`).
                if outcome_error.is_none()
                    && let UploadStage::Streaming {
                        current_idx,
                        reader,
                        awaiting_req_id,
                        completed_refs,
                        ..
                    } = &mut upload.stage
                    && let Some(req_id) = *awaiting_req_id
                {
                    for out in &outcomes {
                        match out {
                            BlobPutOutcome::Stored {
                                req_id: id,
                                blob,
                                complete,
                            } if *id == req_id => {
                                *awaiting_req_id = None;
                                if *complete {
                                    completed_refs.push(blob.clone());
                                    *current_idx += 1;
                                    *reader = None;
                                }
                                step_did_work = true;
                                break;
                            }
                            BlobPutOutcome::Failed { req_id: id, error } if *id == req_id => {
                                *awaiting_req_id = None;
                                outcome_error = Some(error.message.clone());
                                step_did_work = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    let conn_state = self.session.connection.state();
                    let connection_lost =
                        matches!(conn_state, ConnectionState::Reconnecting { .. })
                            || conn_state.is_terminal();
                    if outcome_error.is_none() && awaiting_req_id.is_some() && connection_lost {
                        *awaiting_req_id = None;
                        outcome_error = Some("附件上传途中断开连接".to_owned());
                        step_did_work = true;
                    }
                }

                // 3. If idle in Streaming, either finalize ThreadSend or transmit next 64 KiB chunk
                //    (respecting per-poll `chunk_budget` so UI ticks stay responsive).
                let mut finished_refs: Option<Vec<BlobRef>> = None;
                if outcome_error.is_none()
                    && let UploadStage::Streaming {
                        blobs,
                        current_idx,
                        reader,
                        awaiting_req_id,
                        completed_refs,
                    } = &mut upload.stage
                    && awaiting_req_id.is_none()
                {
                    if *current_idx >= blobs.len() {
                        finished_refs = Some(std::mem::take(completed_refs));
                        step_did_work = true;
                    } else if *chunk_budget > 0 {
                        let blob = &blobs[*current_idx];
                        if reader.is_none() {
                            match blob.open_reader() {
                                Ok(r) => *reader = Some(r),
                                Err(err) => {
                                    outcome_error = Some(format!("打开临时附件分片失败：{err}"));
                                }
                            }
                        }
                        if outcome_error.is_none()
                            && let Some(r) = reader.as_mut()
                        {
                            match r.next_chunk() {
                                Ok(Some((offset, chunk))) => {
                                    let encoded = BASE64.encode(&chunk);
                                    match self.session.send_blob_chunk(
                                        blob.sha256.clone(),
                                        offset,
                                        blob.total,
                                        encoded,
                                    ) {
                                        Ok(req_id) => {
                                            *awaiting_req_id = Some(req_id);
                                            *chunk_budget = chunk_budget.saturating_sub(1);
                                            step_did_work = true;
                                        }
                                        Err(err) => {
                                            outcome_error = Some(err.to_string());
                                        }
                                    }
                                }
                                Ok(None) => {
                                    outcome_error =
                                        Some("附件已读完但主尚未确认 complete=true".to_owned());
                                }
                                Err(err) => {
                                    outcome_error = Some(format!("读取附件分片失败：{err}"));
                                }
                            }
                        }
                    }
                }

                if let Some(error) = outcome_error {
                    failed_uploads.push(FailedThreadUpload {
                        lane: upload.lane,
                        text: upload.text,
                        attachments: upload.attachments,
                        error,
                    });
                } else if let Some(refs) = finished_refs {
                    ready_to_send.push(ReadyThreadUpload {
                        lane: upload.lane,
                        text: upload.text,
                        refs,
                        attachments: upload.attachments,
                        skipped_empty: upload.skipped_empty,
                        mode: upload.mode,
                    });
                } else {
                    remaining.push(upload);
                }
            }
            self.active_uploads = remaining;

            for failed in failed_uploads {
                self.handle_failed_submission(
                    &failed.lane,
                    failed.text,
                    failed.attachments,
                    "附件上传失败",
                    failed.error,
                );
                step_did_work = true;
            }
            for ready in ready_to_send {
                self.notice = None;
                let _ = self.send_thread_message_with_mode(
                    ready.lane,
                    ready.text,
                    ready.refs,
                    ready.attachments,
                    ready.skipped_empty,
                    ready.mode,
                );
                step_did_work = true;
            }

            if step_did_work {
                progressed = true;
                let n = self.session.drive_to_idle().unwrap_or(0);
                if n == 0 && self.active_uploads.is_empty() {
                    break;
                }
                if *chunk_budget == 0 {
                    break;
                }
                if n == 0
                    && self.active_uploads.iter().all(|u| {
                        matches!(
                            &u.stage,
                            UploadStage::Spooling { .. }
                                | UploadStage::Streaming {
                                    awaiting_req_id: Some(_),
                                    ..
                                }
                        )
                    })
                {
                    break;
                }
            } else {
                break;
            }
        }
        progressed
    }

    pub(crate) fn handle_write_outcome(&mut self, outcome: WriteOutcome) {
        let op_id = match &outcome {
            WriteOutcome::Committed { op_id, .. }
            | WriteOutcome::AckedPendingStream { op_id, .. }
            | WriteOutcome::Failed { op_id, .. }
            | WriteOutcome::OutcomeUnknown { op_id, .. } => op_id.clone(),
        };
        let action = self.pending_actions.remove(&op_id);
        if let Some(PendingWriteAction::OpenCreatedThread(request)) = &action
            && !matches!(&outcome, WriteOutcome::Committed { ack, .. }
                | WriteOutcome::AckedPendingStream { ack, .. }
                if matches!(ack.result, WriteResult::ThreadCreated { .. }))
        {
            self.recover_thread_request(request);
        }
        let refresh_pending_intents = matches!(
            action,
            Some(PendingWriteAction::PreflightOutbox {
                auto_approve_after_preflight: Some(_),
                ..
            }) | Some(PendingWriteAction::DecideApproval {
                is_send_approve: true,
                ..
            })
        );
        match outcome {
            WriteOutcome::Committed { ack, command, .. }
            | WriteOutcome::AckedPendingStream { ack, command, .. } => {
                match (action, ack.result) {
                    (
                        Some(PendingWriteAction::OpenCreatedThread(request)),
                        WriteResult::ThreadCreated { lane },
                    ) => {
                        self.created_threads.insert(lane, request);
                    }
                    (
                        Some(PendingWriteAction::OpenActionThread),
                        WriteResult::ActionStarted { lane },
                    ) => {
                        if matches!(self.inspector, Some(InspectorState::ProjectView { .. })) {
                            self.push_toast("动作已启动", ToastTone::Positive);
                        } else {
                            self.select_thread(lane);
                            self.push_toast("动作已运行，输出已打开", ToastTone::Positive);
                        }
                    }
                    (
                        Some(PendingWriteAction::OpenAddedProject),
                        WriteResult::ProjectAdded { project },
                    ) => {
                        self.open_project(project, ProjectMode::Dossier);
                        self.push_toast("已添加项目", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::PatrolProject { project_id }), _) => {
                        let _ = self.session.load_project_status(project_id);
                        if self.notice.as_deref() == Some("已提交巡检请求…") {
                            self.notice = None;
                        }
                        self.push_toast("主端已收到巡检请求", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::RunProjectAutomation), _) => {
                        self.push_toast("已触发运行机制", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::ToggleProjectAutomation { enabled }), _) => {
                        self.push_toast(
                            if enabled {
                                "已恢复运行机制"
                            } else {
                                "已暂停运行机制"
                            },
                            ToastTone::Positive,
                        );
                    }
                    (Some(PendingWriteAction::SetThreadAgent { agent_id }), _) => {
                        self.push_toast(
                            match agent_id {
                                Some(id) => format!("下次请求将使用 {id}，以 ACP 回报为准"),
                                None => "下次请求将跟随角色默认配置".to_owned(),
                            },
                            ToastTone::Positive,
                        );
                    }
                    (Some(PendingWriteAction::CompactThread), _) => {
                        self.assist.compacting = false;
                        self.push_toast("已压缩上下文", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::HandoffThread),
                        WriteResult::ThreadCreated { lane },
                    ) => {
                        self.select_thread(lane);
                        self.push_toast("已交接到干净新线程", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::ReorderQueue { lane }), _) => {
                        let _ = self
                            .session
                            .query(ut_protocol::api::Query::LaneInputs { lane });
                    }
                    (
                        Some(PendingWriteAction::RewindThread {
                            lane,
                            restore_files,
                        }),
                        WriteResult::ThreadRewound {
                            backup_ref,
                            truncated_items,
                        },
                    ) => {
                        self.session.store.items_by_lane.remove(&lane);
                        let _ = self.session.load_thread(lane.clone());
                        let _ = self.session.load_lane_inputs(lane.clone());
                        let _ = self.session.load_lane_runs(lane, Some(30));
                        let msg = if restore_files {
                            match backup_ref {
                                Some(_) => format!(
                                    "已回退至检查点并还原文件（已隐藏 {truncated_items} 条，原状态已自动备份）"
                                ),
                                None => format!(
                                    "已回退至检查点并还原文件（已隐藏 {truncated_items} 条）"
                                ),
                            }
                        } else {
                            format!("已回退对话时间线至检查点（已隐藏 {truncated_items} 条）")
                        };
                        self.push_toast(msg, ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::ForkThread), WriteResult::ThreadCreated { lane }) => {
                        self.select_thread(lane);
                        self.push_toast("已从检查点分叉出新线程", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::ReleaseThread), _) => {
                        self.push_toast(
                            "已释放后台进程，可在原生 CLI 安全接管",
                            ToastTone::Positive,
                        );
                    }
                    (
                        Some(PendingWriteAction::AttachExternalSession),
                        WriteResult::ThreadCreated { lane },
                    ) => {
                        self.external_sessions_open = false;
                        self.select_thread(lane);
                        self.push_toast(
                            "已导入外部 CLI 会话，下条消息将直接续接",
                            ToastTone::Positive,
                        );
                    }
                    (Some(PendingWriteAction::StopRun), _) => {
                        self.push_toast("已发送停止指令", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::ResumeRun), _) => {
                        self.push_toast("已继续当前线程", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::ArchiveProject {
                            project_id,
                            archived,
                        }),
                        _,
                    ) => {
                        if archived {
                            self.session.store.projects.remove(&project_id);
                            if self.active_project_id().as_ref() == Some(&project_id) {
                                self.open_today();
                            }
                            self.push_toast(
                                "已归档项目（可在设置「已归档」中恢复）",
                                ToastTone::Positive,
                            );
                        } else {
                            self.archived_projects.retain(|p| p.id != project_id);
                            self.push_toast("已恢复项目到侧栏", ToastTone::Positive);
                        }
                        if matches!(
                            self.route,
                            DesktopRoute::Settings(SettingsSection::Archived)
                        ) {
                            self.refresh_archived_items();
                        }
                    }
                    (Some(PendingWriteAction::SyncSources), WriteResult::SourcesSynced(reply)) => {
                        self.sources_syncing = false;
                        let failing = reply
                            .sources
                            .iter()
                            .filter(|s| s.enabled && s.last_run_at.is_some() && !s.ok)
                            .count();
                        let written_now: u64 =
                            reply.sources.iter().map(|s| s.added + s.updated).sum();
                        self.apply_sources_status_reply(reply);
                        if failing > 0 {
                            self.push_toast(
                                format!("外部数据源同步完成，其中 {failing} 项存在异常"),
                                ToastTone::Pending,
                            );
                        } else if written_now > 0 {
                            self.push_toast(
                                format!("外部数据源同步完成，新增/更新 {written_now} 条记录"),
                                ToastTone::Positive,
                            );
                        } else {
                            self.push_toast("外部数据源已是最新", ToastTone::Positive);
                        }
                    }
                    (
                        Some(PendingWriteAction::SaveOwnerSelfProfile),
                        WriteResult::OwnerChart(view),
                    ) => {
                        self.apply_owner_chart_reply(*view);
                        self.owner_chart_save_seq = self.owner_chart_save_seq.wrapping_add(1);
                        self.push_toast("出生信息已保存并完成命盘重算", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::UpdateHubSettings), result) => {
                        self.hub_settings_saving = self.has_pending_hub_settings_write();
                        if let WriteResult::HubSettings(view) = result {
                            let new_tz = view.tz.clone();
                            self.apply_hub_settings_reply(*view);
                            if let Some(diag) = self.hub_diagnostics.as_mut() {
                                diag.active_tz = new_tz;
                            }
                        } else {
                            self.refresh_hub_settings();
                        }
                        if self.sources_status.is_some() {
                            self.refresh_sources_status();
                        }
                        self.push_toast("设置已保存并立即生效", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::ToggleJob { name, enabled }), result) => {
                        self.hub_settings_saving = self.has_pending_hub_settings_write();
                        if let WriteResult::HubSettings(view) = result {
                            self.apply_hub_settings_reply(*view);
                        } else {
                            self.refresh_hub_settings();
                        }
                        self.push_toast(
                            if enabled {
                                format!("定时任务「{name}」已启用")
                            } else {
                                format!("定时任务「{name}」已暂停")
                            },
                            ToastTone::Positive,
                        );
                    }
                    (Some(PendingWriteAction::RunJobNow { name }), _) => {
                        self.job_running.remove(&name);
                        self.refresh_hub_settings();
                        self.push_toast(
                            format!("已触发定时任务「{name}」立即运行"),
                            ToastTone::Positive,
                        );
                    }
                    (Some(PendingWriteAction::UpdateRoleBinding { role }), result) => {
                        if self.role_saving == Some(role) {
                            self.role_saving = None;
                        }
                        if let WriteResult::Roles(view) = result {
                            self.session.store.roles = Some(*view);
                        }
                        self.push_toast("角色映射已保存并立即生效", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::UpdateNodeSettings { device }), _) => {
                        self.node_settings_saving.remove(&device);
                        self.push_toast("节点并发与席位设置已保存", ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::ArchiveThread { lane, archived }), _) => {
                        if archived {
                            self.open_threads.retain(|id| id != &lane);
                            if self.active_lane == lane {
                                let project_id = self
                                    .session
                                    .store
                                    .threads
                                    .get(&lane)
                                    .and_then(|t| t.project_id.clone());
                                if let Some(pid) = project_id {
                                    self.open_project(pid, ProjectMode::Dossier);
                                } else {
                                    self.open_main_chat();
                                }
                            }
                            self.push_toast("已归档线程", ToastTone::Positive);
                        } else {
                            self.push_toast("已恢复线程", ToastTone::Positive);
                        }
                    }
                    (
                        Some(PendingWriteAction::SaveOutboxEdit {
                            outbox_id,
                            base_version,
                            submitted_text,
                            submitted_card,
                            submitted_mentions,
                        }),
                        _,
                    ) => {
                        self.apply_saved_outbox_sync(
                            outbox_id,
                            base_version + 1,
                            submitted_text,
                            submitted_card,
                            submitted_mentions,
                            ack.seq,
                        );
                    }
                    (
                        Some(PendingWriteAction::PreflightOutbox {
                            outbox_id,
                            draft_version,
                            auto_approve_after_preflight,
                        }),
                        WriteResult::Preflight(pf),
                    ) => {
                        if pf.ok {
                            if let Some(aid) = auto_approve_after_preflight {
                                let store_matches =
                                    self.session.store.outbox.get(&outbox_id).is_some_and(|o| {
                                        o.draft_version == draft_version
                                            && o.content_hash == pf.content_hash
                                    });
                                if !store_matches {
                                    self.push_toast(
                                        "预检返回时草稿版本或哈希锁已变化，已阻断发出，请重新核对",
                                        ToastTone::Danger,
                                    );
                                } else if self.outbox_has_unsaved_edits(&outbox_id)
                                    || self.outbox_is_stale(&outbox_id)
                                {
                                    self.push_toast(
                                        "预检期间编辑框内容已改动，已取消自动发出",
                                        ToastTone::Danger,
                                    );
                                } else {
                                    self.finish_outbox_preflight(
                                        outbox_id,
                                        aid,
                                        draft_version,
                                        &pf,
                                    );
                                }
                            } else {
                                self.push_toast("预检通过，可批准发送", ToastTone::Positive);
                            }
                        } else if auto_approve_after_preflight.is_some() {
                            let reasons: Vec<String> = pf
                                .checks
                                .iter()
                                .filter(|c| !c.ok)
                                .map(|c| c.detail.clone().unwrap_or_else(|| c.name.clone()))
                                .collect();
                            let detail = if reasons.is_empty() {
                                "请查看检查项".to_owned()
                            } else {
                                reasons.join("；")
                            };
                            self.push_toast(
                                format!("预检未通过，已阻断发出：{detail}"),
                                ToastTone::Danger,
                            );
                        } else {
                            self.push_toast("预检未通过，请查看下方检查项", ToastTone::Danger);
                        }
                    }
                    (
                        Some(PendingWriteAction::RestoreOutboxRevision {
                            outbox_id,
                            restore_version,
                        }),
                        _,
                    ) => {
                        if let Command::OutboxRestoreRevision { draft_version, .. } = command {
                            self.apply_revised_outbox_sync(
                                outbox_id,
                                draft_version + 1,
                                ack.seq,
                                Some(restore_version),
                            );
                        }
                    }
                    (
                        Some(PendingWriteAction::WaterLevelSet { rest }),
                        WriteResult::WaterLevelUpdated(view),
                    ) => {
                        if let Some(st) = self.soul_status.as_mut() {
                            st.water_level = view.clone();
                        }
                        if let Some(b) = self.today_briefing.as_mut() {
                            b.water_level = Some(view);
                        }
                        let _ = self.session.query(ut_protocol::api::Query::TodayBriefing);
                        self.push_toast(
                            if rest {
                                "已切至省心水位：只推要紧事，非紧急留在客户端"
                            } else {
                                "已恢复常态水位"
                            },
                            ToastTone::Positive,
                        );
                    }
                    (
                        Some(PendingWriteAction::WaitingSnooze),
                        WriteResult::WaitingSnoozed { .. },
                    ) => {
                        self.push_toast("已暂缓提醒，到点再提醒你", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::DreamRollback { run_id }),
                        WriteResult::DreamRolledBack { .. },
                    ) => {
                        for r in &mut self.dream_history {
                            if r.run_id == run_id {
                                r.rolled_back_at = Some(1);
                            }
                        }
                        let _ = self.session.query(ut_protocol::api::Query::TodayBriefing);
                        let _ = self.session.load_soul_status();
                        self.push_toast("已回滚昨晚的记忆变动", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::MemoryForget { path }),
                        WriteResult::MemoryForgotten { .. },
                    ) => {
                        self.push_toast(
                            format!("已遗忘 {path} 中的该条记忆（原文已归档）"),
                            ToastTone::Positive,
                        );
                    }
                    (Some(PendingWriteAction::RuleDecision { id }), WriteResult::Done) => {
                        self.rule_candidates.retain(|item| item.id != id);
                        self.refresh_rule_candidates();
                    }
                    (
                        Some(PendingWriteAction::LearnedVeto { id }),
                        WriteResult::LearnedVetoed { .. },
                    ) => {
                        self.learned_items.retain(|i| i.id != id);
                        if let Some(b) = self.today_briefing.as_mut() {
                            b.learned_recent.retain(|i| i.id != id);
                        }
                        let _ = self.session.load_soul_status();
                        self.push_toast("已否决该条学到的偏好，以后不再采用", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeCastLiuyao),
                        WriteResult::ReadingCreated { cast, .. },
                    ) => {
                        self.last_liuyao_cast = Some(*cast);
                        let _ = self.session.load_life_workbench(Some(30));
                        let _ = self.session.load_five_rings_summary();
                        self.push_toast("已起卦并冻结写入解读账本", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeRevisit),
                        WriteResult::ReadingRevisited { .. }
                        | WriteResult::CrosscheckRevisited { .. }
                        | WriteResult::OutlookRevisited { .. },
                    ) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        self.push_toast("已追加回看记录（原结论保持冻结）", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeCrosscheckCreate),
                        WriteResult::CrosscheckCreated { .. },
                    ) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        let _ = self.session.load_five_rings_summary();
                        self.push_toast("已写入多视角互参账本", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeOutlookCreate),
                        WriteResult::OutlookCreated { .. },
                    ) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        let _ = self.session.load_five_rings_summary();
                        self.push_toast("已保存前瞻并冻结原文", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeReviewSubmit),
                        WriteResult::PersonalReviewSaved { .. },
                    ) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        let _ = self.session.load_five_rings_summary();
                        self.push_toast("已记录复盘", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeSelfItemSave),
                        WriteResult::SelfItemSaved { .. },
                    ) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        let _ = self.session.load_five_rings_summary();
                        self.push_toast("已更新习气 / 节律条目", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeNoticingRecord),
                        WriteResult::NoticingRecorded { item_status, .. },
                    ) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        let msg =
                            if item_status == ut_protocol::api::views::SelfItemStatusView::SeeOff {
                                "已记录：连续 3 次是你先看见，该条目已进入「送一程」"
                            } else {
                                "已记录一条「谁先看见」"
                            };
                        self.push_toast(msg, ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::LifeNoteAdd), WriteResult::LifeNoteAdded { .. }) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        let _ = self.session.load_five_rings_summary();
                        self.push_toast("已随手记下", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::LifeBodyEntryAdd),
                        WriteResult::BodyEntryAdded { .. },
                    ) => {
                        let _ = self.session.load_life_workbench(Some(30));
                        self.push_toast("已录入身体档案（仅本人可见）", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::SetDevicePushToken { clearing }),
                        WriteResult::DevicePushTokenUpdated {
                            fcm_enabled,
                            registered,
                        },
                    ) => {
                        self.fcm_token_updating = false;
                        self.fcm_server_enabled = Some(fcm_enabled);
                        self.fcm_token_registered = registered;
                        let msg = if registered {
                            "已启用并注册本机手机推送"
                        } else if !self.preferences.mobile_push_enabled && clearing {
                            "已关闭本机手机推送"
                        } else if !fcm_enabled {
                            "主端未启用 FCM，将继续使用飞书与应用内「等你」提醒"
                        } else {
                            "主端已就绪，等待系统下发推送令牌"
                        };
                        self.push_toast(msg, ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::AiReviseOutbox {
                            outbox_id,
                            base_version,
                        }),
                        result,
                    ) => {
                        self.outbox_ai_pending.remove(&outbox_id);
                        if let WriteResult::OutboxRevised {
                            outbox,
                            draft_version,
                        } = result
                            && outbox == outbox_id
                            && base_version.checked_add(1) == Some(draft_version)
                        {
                            if let Command::OutboxAiRevise { instruction, .. } = command
                                && self
                                    .outbox_ai_instructions
                                    .get(&outbox_id)
                                    .is_some_and(|s| s.trim() == instruction.trim())
                            {
                                self.outbox_ai_instructions.remove(&outbox_id);
                            }
                            self.apply_revised_outbox_sync(outbox_id, draft_version, ack.seq, None);
                        } else {
                            self.push_toast("改稿回执与草稿不符，请重新核对", ToastTone::Danger);
                        }
                    }
                    (Some(PendingWriteAction::SetProjectGroup { group }), _) => {
                        let msg = match group {
                            Some(g) => format!("项目分组已设为「{g}」"),
                            None => format!("项目已移入「{UNGROUPED_PROJECT_LABEL}」"),
                        };
                        self.push_toast(msg, ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::SetProjectPinned { pinned }), _) => {
                        let msg = if pinned {
                            "已置顶项目（仅看活跃时仍会显示）"
                        } else {
                            "已取消置顶"
                        };
                        self.push_toast(msg, ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::RetryOutbox { outbox_id }), _) => {
                        let status = self.session.store.outbox.get(&outbox_id).map(|o| o.status);
                        let (message, tone) = match status {
                            Some(OutboxStatus::Sent) => ("已发出", ToastTone::Positive),
                            Some(OutboxStatus::Sending) => ("正在重试发送", ToastTone::Neutral),
                            Some(OutboxStatus::Failed) => ("重试发送失败", ToastTone::Danger),
                            Some(OutboxStatus::Unknown) => {
                                ("可能已发出，请核实对方是否收到", ToastTone::Neutral)
                            }
                            _ => ("已提交重试，等待发送", ToastTone::Neutral),
                        };
                        self.notice = Some(message.to_owned());
                        self.push_toast(message, tone);
                    }
                    (Some(PendingWriteAction::DiscardOutbox { outbox_id }), _) => {
                        let approval_id = self
                            .session
                            .store
                            .outbox
                            .get(&outbox_id)
                            .and_then(|o| o.approval_id.clone());
                        if let Some(aid) = &approval_id {
                            self.stale_approval_banners.remove(aid);
                            self.approval_reply_drafts.remove(aid);
                            self.approval_reject_reasons.remove(aid);
                            self.session
                                .store
                                .waiting
                                .remove(&format!("approval:{}", aid.0));
                        }
                        self.session
                            .store
                            .waiting
                            .remove(&format!("outbox:{}", outbox_id.0));
                        self.outbox_drafts.remove(&outbox_id);
                        self.outbox_ai_instructions.remove(&outbox_id);
                        self.outbox_ai_hunks.remove(&outbox_id);
                        self.outbox_ai_pending.remove(&outbox_id);
                        self.pending_save_syncs.remove(&outbox_id);
                        self.pending_ai_revise_syncs.remove(&outbox_id);
                        let close_inspector = match &self.inspector {
                            Some(InspectorState::Outbox(id)) => id == &outbox_id,
                            Some(InspectorState::Approval(aid)) => {
                                approval_id.as_ref() == Some(aid)
                                    || self
                                        .session
                                        .store
                                        .approvals
                                        .get(aid)
                                        .and_then(|a| a.outbox_id.as_ref())
                                        == Some(&outbox_id)
                            }
                            _ => false,
                        };
                        if close_inspector {
                            self.inspector = None;
                        }
                        self.ensure_waiting_selection();
                        self.push_toast("已删除待发消息", ToastTone::Positive);
                    }
                    (
                        Some(PendingWriteAction::DecideApproval {
                            approval_id,
                            is_send_approve,
                        }),
                        _,
                    ) => {
                        self.conflict_notice = None;
                        self.stale_approval_banners.remove(&approval_id);
                        self.approval_reply_drafts.remove(&approval_id);
                        self.approval_reject_reasons.remove(&approval_id);
                        self.push_toast(
                            if is_send_approve {
                                "已批准，等待发送"
                            } else {
                                "已处理该卡"
                            },
                            ToastTone::Positive,
                        );
                    }
                    (
                        Some(PendingWriteAction::ShowInviteLink),
                        WriteResult::Invite { link, .. },
                    ) => {
                        self.generated_invite_link = Some(link.clone());
                        self.notice =
                            Some("已生成一次性配对链接（10 分钟有效，用一次作废）".to_owned());
                    }
                    (
                        Some(PendingWriteAction::ShowInviteLink),
                        WriteResult::InviteAlreadyIssued { .. },
                    ) => {
                        self.notice = Some("该邀请已签发过，请重新生成".to_owned());
                    }
                    (Some(PendingWriteAction::RemoveDevice), _) => {
                        self.notice = Some("已移除并吊销该设备".to_owned());
                    }
                    (
                        Some(PendingWriteAction::SendMessage {
                            optimistic: Some(id),
                            ..
                        }),
                        WriteResult::InputQueued { input, .. },
                    ) => self.resolve_optimistic_send(&id, &input),
                    (
                        Some(PendingWriteAction::SendMessage {
                            lane,
                            text,
                            optimistic: Some(id),
                            ..
                        }),
                        _,
                    ) => {
                        // Committed without an input id (older hub): keep the bubble until the
                        // hub's `in:<id>` item retires it, but stop tracking it as in flight.
                        self.optimistic_sends
                            .retain(|(l, t, x)| !(l == &lane && t == &text && x == &id));
                    }
                    (Some(PendingWriteAction::SendMessage { .. }), _) => {}
                    (
                        Some(
                            action @ (PendingWriteAction::RefreshBriefing
                            | PendingWriteAction::SaveProjectDefinition { .. }
                            | PendingWriteAction::AddProjectNote { .. }
                            | PendingWriteAction::AssignMiscEvent { .. }
                            | PendingWriteAction::ReassignMiscEvent { .. }
                            | PendingWriteAction::DismissMiscEvent { .. }
                            | PendingWriteAction::ResolveMailEvent { .. }
                            | PendingWriteAction::PromoteEventProject { .. }),
                        ),
                        _,
                    ) => self.on_folio_write_committed(action),
                    _ => {}
                }
            }
            WriteOutcome::Failed { error, .. } => match action {
                Some(PendingWriteAction::RuleDecision { .. }) => {
                    self.refresh_rule_candidates();
                    self.push_toast(format!("规则未更新：{}", error.message), ToastTone::Danger);
                }
                Some(PendingWriteAction::SendMessage {
                    lane,
                    text,
                    attachments,
                    ..
                }) => {
                    self.handle_failed_submission(
                        &lane,
                        text,
                        attachments,
                        "消息发送失败",
                        error.message,
                    );
                }
                Some(PendingWriteAction::PatrolProject { .. }) => {
                    self.notice = Some(format!("巡检失败：{}", error.message));
                }
                Some(PendingWriteAction::RunProjectAutomation) => {
                    self.push_toast(
                        format!("触发运行机制失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::ToggleProjectAutomation { .. }) => {
                    self.push_toast(
                        format!("切换运行机制状态失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::CompactThread) => {
                    self.on_compact_failed(error.code, &error.message);
                }
                Some(PendingWriteAction::HandoffThread) => {
                    self.push_toast(format!("交接失败：{}", error.message), ToastTone::Danger);
                }
                Some(PendingWriteAction::SaveOutboxEdit { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id.clone(), latest);
                        }
                        let v = self
                            .session
                            .store
                            .outbox
                            .get(&ob_id)
                            .map(|o| o.draft_version)
                            .unwrap_or(0);
                        self.notice = Some(format!(
                            "草稿已被外部更新至 v{v}，未覆盖他人改动，请先加载最新版再编辑"
                        ));
                    } else {
                        self.notice = Some(error.message);
                    }
                }
                Some(PendingWriteAction::RetryOutbox { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id.clone(), latest);
                        }
                        let v = self
                            .session
                            .store
                            .outbox
                            .get(&ob_id)
                            .map(|o| o.draft_version)
                            .unwrap_or(0);
                        self.notice = Some(format!(
                            "无法重试发送：草稿已变更为 v{v} 或尚未获批，请先查看最新版"
                        ));
                    } else {
                        self.notice = Some(error.message);
                    }
                    if let Some(message) = self.notice.clone() {
                        self.push_toast(message, ToastTone::Danger);
                    }
                }
                Some(PendingWriteAction::DiscardOutbox { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id, latest);
                        }
                        self.push_toast("无法删除：该消息已在发送或已发出", ToastTone::Danger);
                    } else {
                        self.push_toast(
                            format!("删除待发消息失败：{}", error.message),
                            ToastTone::Danger,
                        );
                    }
                }
                Some(PendingWriteAction::DecideApproval { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Approval(latest)) = error.latest
                    {
                        let aid = latest.id.clone();
                        let existing = self.session.store.approvals.get(&aid);
                        if should_apply_conflict_approval(existing, &latest) {
                            self.session
                                .store
                                .approvals
                                .insert(aid.clone(), latest.clone());
                        }
                        let effective = self
                            .session
                            .store
                            .approvals
                            .get(&aid)
                            .cloned()
                            .unwrap_or(latest);
                        let status = effective.status;
                        if status != ApprovalStatus::Pending {
                            // N8: already decided elsewhere — do NOT treat as a draft-version drift.
                            if self
                                .conflict_notice
                                .as_ref()
                                .is_some_and(|c| c.approval_id == aid)
                            {
                                self.conflict_notice = None;
                            }
                            self.stale_approval_banners.remove(&aid);
                            self.session
                                .write_queue
                                .clear_failed_or_unknown_for_approval(&aid);
                            self.viewed_approvals.insert(
                                aid,
                                ViewedApprovalSnapshot {
                                    version: effective.draft_version,
                                    detail: effective.detail,
                                },
                            );
                            let msg = format!(
                                "该审批卡已在别处处理（当前状态：{}），无需重复操作",
                                format_approval_status(status)
                            );
                            self.notice = Some(msg.clone());
                            self.push_toast(msg, ToastTone::Danger);
                        } else {
                            self.conflict_notice = Some(ConflictNotice {
                                approval_id: aid,
                                server_version: effective.draft_version,
                                server_text: effective.detail,
                            });
                            let msg = "草稿已被外部更新，请先确认最新版后再批".to_owned();
                            self.notice = Some(msg.clone());
                            self.push_toast(msg, ToastTone::Danger);
                        }
                    } else {
                        let msg = format!("审批操作失败：{}", error.message);
                        self.notice = Some(error.message);
                        self.push_toast(msg, ToastTone::Danger);
                    }
                }
                Some(PendingWriteAction::PreflightOutbox {
                    outbox_id,
                    auto_approve_after_preflight,
                    ..
                }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                        && latest.id == outbox_id
                    {
                        if should_apply_conflict_outbox(
                            self.session.store.outbox.get(&outbox_id),
                            &latest,
                        ) {
                            self.session.store.outbox.insert(outbox_id.clone(), latest);
                        }
                        let ob = &self.session.store.outbox[&outbox_id];
                        let version = ob.draft_version;
                        if let Some(aid) = auto_approve_after_preflight
                            && ob.approval_id.as_ref() == Some(&aid)
                            && let Some(card) = self.session.store.approvals.get(&aid)
                            && card.kind == ApprovalKind::Send
                            && card.outbox_id.as_ref() == Some(&outbox_id)
                        {
                            if card.status != ApprovalStatus::Pending
                                || ob.status != OutboxStatus::QueuedUnsent
                            {
                                self.notice = Some("这条审批已在别处处理".to_owned());
                                self.session
                                    .write_queue
                                    .clear_failed_or_unknown_for_approval(&aid);
                            } else {
                                // Never manufacture a pending card from the outbox body: it lacks recipient metadata.
                                let refresh = card.draft_version < version;
                                self.conflict_notice = Some(ConflictNotice {
                                    approval_id: aid.clone(),
                                    server_version: version.max(card.draft_version),
                                    server_text: if refresh {
                                        ob.text.clone()
                                    } else {
                                        card.detail.clone()
                                    },
                                });
                                if refresh {
                                    let _ =
                                        self.session.query(ut_protocol::api::Query::ApprovalGet {
                                            approval: aid,
                                        });
                                }
                            }
                        }
                        self.push_toast("草稿已变化，请核对最新版", ToastTone::Danger);
                    } else {
                        self.push_toast(format!("预检失败：{}", error.message), ToastTone::Danger);
                    }
                }
                Some(PendingWriteAction::RestoreOutboxRevision { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let v = latest.draft_version;
                        if should_apply_conflict_outbox(
                            self.session.store.outbox.get(&ob_id),
                            &latest,
                        ) {
                            self.session.store.outbox.insert(ob_id, latest);
                        }
                        self.push_toast(
                            format!("恢复失败：草稿已更新至 v{v}，请重新查看后再操作"),
                            ToastTone::Danger,
                        );
                    } else {
                        self.push_toast(
                            format!("恢复历史版本失败：{}", error.message),
                            ToastTone::Danger,
                        );
                    }
                }
                Some(PendingWriteAction::AiReviseOutbox { outbox_id, .. }) => {
                    self.outbox_ai_pending.remove(&outbox_id);
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id.clone(), latest);
                        }
                        let v = self
                            .session
                            .store
                            .outbox
                            .get(&ob_id)
                            .map(|o| o.draft_version)
                            .unwrap_or(0);
                        self.push_toast(
                            format!("AI 改稿冲突：草稿已被外部更新至 v{v}，请先加载最新版"),
                            ToastTone::Danger,
                        );
                    } else {
                        self.push_toast(
                            format!("AI 改稿失败：{}", error.message),
                            ToastTone::Danger,
                        );
                    }
                }
                Some(PendingWriteAction::SetProjectGroup { .. }) => {
                    self.push_toast(
                        format!("设置项目分组失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::SetProjectPinned { pinned }) => {
                    let verb = if pinned {
                        "置顶项目"
                    } else {
                        "取消置顶"
                    };
                    self.push_toast(format!("{verb}失败：{}", error.message), ToastTone::Danger);
                }
                Some(PendingWriteAction::ArchiveProject { archived, .. }) => {
                    self.push_toast(
                        format!(
                            "{}失败：{}",
                            if archived {
                                "归档项目"
                            } else {
                                "恢复项目"
                            },
                            error.message
                        ),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::SyncSources) => {
                    self.sources_syncing = false;
                    self.sources_error = Some(error.message.clone());
                    self.push_toast(
                        format!("数据源同步失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::SaveOwnerSelfProfile) => {
                    self.owner_chart_saving = false;
                    self.owner_chart_error = Some(error.message.clone());
                    self.push_toast(
                        format!("保存出生信息失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::UpdateHubSettings) => {
                    self.hub_settings_saving = self.has_pending_hub_settings_write();
                    self.hub_settings_error = Some(error.message.clone());
                    self.push_toast(
                        format!("保存主端设置失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::ToggleJob { .. }) => {
                    self.hub_settings_saving = self.has_pending_hub_settings_write();
                    self.hub_settings_error = Some(error.message.clone());
                    self.push_toast(
                        format!("切换定时任务失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::RunJobNow { name }) => {
                    self.job_running.remove(&name);
                    self.push_toast(
                        format!("触发定时任务失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::UpdateRoleBinding { role }) => {
                    if self.role_saving == Some(role) {
                        self.role_saving = None;
                    }
                    self.hub_settings_error = Some(error.message.clone());
                    self.push_toast(
                        format!("保存角色映射失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::UpdateNodeSettings { device }) => {
                    self.node_settings_saving.remove(&device);
                    self.push_toast(
                        format!("保存节点设置失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::ArchiveThread { archived, .. }) => {
                    self.push_toast(
                        format!(
                            "{}失败：{}",
                            if archived {
                                "归档线程"
                            } else {
                                "恢复线程"
                            },
                            error.message
                        ),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::RemoveDevice) => {
                    self.notice = Some(format!("移除设备失败：{}", error.message));
                }
                Some(PendingWriteAction::SetDevicePushToken { .. }) => {
                    self.fcm_token_updating = false;
                    self.push_toast(
                        format!("更新推送令牌失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(action) if self.on_folio_write_failed(&action, &error.message) => {}
                _ => {
                    self.notice = Some(error.message);
                }
            },
            WriteOutcome::OutcomeUnknown { message, .. } => {
                if let Some(PendingWriteAction::AiReviseOutbox { outbox_id, .. }) = action {
                    self.outbox_ai_pending.remove(&outbox_id);
                } else if matches!(action, Some(PendingWriteAction::SyncSources)) {
                    self.sources_syncing = false;
                } else if matches!(action, Some(PendingWriteAction::SaveOwnerSelfProfile)) {
                    self.owner_chart_saving = false;
                    self.owner_chart_error = Some(message.clone());
                } else if matches!(
                    action,
                    Some(
                        PendingWriteAction::UpdateHubSettings
                            | PendingWriteAction::ToggleJob { .. }
                    )
                ) {
                    self.hub_settings_saving = self.has_pending_hub_settings_write();
                    self.hub_settings_error = Some(message.clone());
                } else if let Some(PendingWriteAction::RunJobNow { name }) = action {
                    self.job_running.remove(&name);
                } else if let Some(PendingWriteAction::UpdateRoleBinding { role }) = action {
                    if self.role_saving == Some(role) {
                        self.role_saving = None;
                    }
                    self.hub_settings_error = Some(message.clone());
                } else if let Some(PendingWriteAction::UpdateNodeSettings { device }) = action {
                    self.node_settings_saving.remove(&device);
                } else if matches!(action, Some(PendingWriteAction::RefreshBriefing)) {
                    self.briefing_refreshing = false;
                } else if matches!(action, Some(PendingWriteAction::CompactThread)) {
                    self.assist.compacting = false;
                } else if matches!(action, Some(PendingWriteAction::SetDevicePushToken { .. })) {
                    self.fcm_token_updating = false;
                }
                // An unknown outcome must be checked by hand: it stays in the notice bar until
                // dismissed, not only in a toast that expires.
                self.notice = Some(message.clone());
                self.push_toast(message, ToastTone::Danger);
            }
        }
        if refresh_pending_intents {
            self.persist_pending_action_intents();
        }
    }

    fn has_pending_hub_settings_write(&self) -> bool {
        self.pending_actions.values().any(|a| {
            matches!(
                a,
                PendingWriteAction::UpdateHubSettings | PendingWriteAction::ToggleJob { .. }
            )
        })
    }

    /// Reconciles an acknowledged `OutboxEdit` reply against `self.session.store` (N1 + N4):
    /// - Syncs editor buffer & viewed approval snapshot ONLY when `store.draft_version == expected`
    ///   AND `store.text == submitted_text`.
    /// - When `store.draft_version < expected` (reply arrived before Durable in split mode),
    ///   preserves the editor buffer and defers reconciliation until Durable catches up.
    /// - When `store` already holds someone else's newer draft (e.g. v3), leaves the buffer intact
    ///   so the stale-version banner triggers instead of adopting another user's draft.
    pub(crate) fn apply_saved_outbox_sync(
        &mut self,
        outbox_id: OutboxId,
        expected_version: u32,
        submitted_text: String,
        submitted_card: Option<FeishuCardSpec>,
        submitted_mentions: Option<Vec<String>>,
        ack_seq: Seq,
    ) {
        let Some(ob) = self.session.store.outbox.get(&outbox_id).cloned() else {
            return;
        };
        let card_matches = submitted_card
            .as_ref()
            .is_none_or(|c| ob.meta.feishu_card.as_deref() == Some(c));
        let mentions_matches = submitted_mentions
            .as_ref()
            .is_none_or(|m| &ob.meta.mentions == m);
        if ob.draft_version == expected_version
            && ob.text == submitted_text
            && card_matches
            && mentions_matches
        {
            self.pending_save_syncs.remove(&outbox_id);
            let prev = self.outbox_drafts.get(&outbox_id).cloned();
            let next_text = prev
                .as_ref()
                .map(|b| b.text.clone())
                .filter(|cur| cur != &submitted_text)
                .unwrap_or_else(|| submitted_text.clone());
            let server_card = ob.meta.feishu_card.as_deref().cloned();
            let next_card = prev
                .as_ref()
                .and_then(|b| {
                    if b.card != server_card
                        && submitted_card
                            .as_ref()
                            .is_some_and(|s| b.card.as_ref() != Some(s))
                    {
                        b.card.clone()
                    } else {
                        server_card.clone()
                    }
                })
                .or_else(|| server_card.clone());
            let next_mentions = prev
                .as_ref()
                .map(|b| b.mentions.clone())
                .filter(|cur| {
                    cur != &ob.meta.mentions
                        && submitted_mentions.as_ref().is_some_and(|s| cur != s)
                })
                .unwrap_or_else(|| ob.meta.mentions.clone());
            self.outbox_drafts.insert(
                outbox_id,
                OutboxDraftBuffer {
                    base_version: expected_version,
                    base_text: submitted_text.clone(),
                    text: next_text,
                    base_card: server_card,
                    card: next_card,
                    base_mentions: ob.meta.mentions.clone(),
                    mentions: next_mentions,
                },
            );
            if let Some(aid) = ob.approval_id
                && let Some(appr) = self.session.store.approvals.get(&aid)
                && appr.draft_version == expected_version
                && Self::send_detail_matches(&appr.detail, &submitted_text)
            {
                self.viewed_approvals.insert(
                    aid,
                    ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    },
                );
            }
            self.notice = Some("已保存改稿并重算哈希，请重新预检".to_owned());
        } else if ob.draft_version < expected_version {
            // N4: reply arrived ahead of Durable — keep editor buffer intact until Durable arrives!
            self.pending_save_syncs.insert(
                outbox_id,
                PendingSaveSync {
                    expected_version,
                    submitted_text,
                    submitted_card,
                    submitted_mentions,
                    ack_seq,
                },
            );
            self.notice = Some("已保存改稿，等待状态同步…".to_owned());
        } else {
            // N1: someone else updated the draft (e.g. v3) — never adopt their draft as ours!
            self.pending_save_syncs.remove(&outbox_id);
            self.notice = Some(format!(
                "草稿已被外部更新至 v{}，已保留你的编辑内容，请先查看最新版",
                ob.draft_version
            ));
        }
    }
}
