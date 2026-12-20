//! Fine-grained interaction state inspired by modern agent workbenches (Mira Ch. 06/07/08/24 &
//! DESIGN §触6.1): per-lane prompt queues with steer/stop-and-run/recall/auto-pause, empty-composer
//! prompt history recall, in-thread transcript search (`⌘F`), live run elapsed/quiet tracking,
//! local transcript search for `⌘K`, and the `⌘/` shortcut sheet.
//!
//! All state here is pure in-memory UI state and never written to `cache.json`.

use ut_protocol::api::Command;
use ut_protocol::api::types::{InputId, ItemId, LaneId, OriginKind, RunId, SendMode, TsMs};
use ut_protocol::api::views::{ItemKind, ThreadStatus, ThreadView, TimelineItem};

use super::{
    AssistTarget, DesktopAppState, DesktopRoute, KB_SEARCH_MIN_CHARS, PaletteItem, PaletteTarget,
    PendingWriteAction, ProjectMode, ToastTone, now_ms,
};

/// Quiet threshold (seconds) before a running turn surfaces a gentle "waiting on model/tool" hint.
pub const RUN_QUIET_STALL_SECS: u64 = 25;

/// Maximum local transcript hits returned inside `⌘K`.
const PALETTE_TRANSCRIPT_LIMIT: usize = 6;

/// One follow-up prompt waiting in the hub-authoritative send queue (`inputs` table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPromptItem {
    pub id: InputId,
    pub text: String,
    pub attachments_count: usize,
    pub queued_at: TsMs,
}

/// Per-lane prompt queue projection built from `ClientStore.inputs_by_lane` and `ThreadView.queue_paused`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanePromptQueue {
    pub items: Vec<QueuedPromptItem>,
    /// True when the lane's durable queue is paused on the hub (e.g. after manual stop or interruption).
    pub paused: bool,
    pub pause_reason: Option<String>,
}

impl LanePromptQueue {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// One timeline item matched by in-thread find (`⌘F`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptFindHit {
    pub item_id: ItemId,
    pub match_count: usize,
}

/// Live elapsed / quiet activity snapshot for an active running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunActivitySnapshot {
    pub elapsed_secs: u64,
    pub quiet_secs: u64,
    pub stalled: bool,
}

impl RunActivitySnapshot {
    pub fn label(self) -> String {
        if self.stalled {
            format!(
                "运行中 · {} · 已静默 {}（等待模型或工具）",
                format_duration_short(self.elapsed_secs),
                format_duration_short(self.quiet_secs)
            )
        } else {
            format!("运行中 · {}", format_duration_short(self.elapsed_secs))
        }
    }
}

/// Formats a non-negative duration in seconds as `12s` or `2m 05s`.
pub fn format_duration_short(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        format!("{mins}m {rem:02}s")
    }
}

fn item_searchable_text(item: &TimelineItem) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(t) = item.text.as_deref()
        && !t.trim().is_empty()
    {
        parts.push(t);
    }
    if let Some(tool) = &item.tool {
        if !tool.title.trim().is_empty() {
            parts.push(&tool.title);
        }
        if let Some(s) = tool.input_summary.as_deref()
            && !s.trim().is_empty()
        {
            parts.push(s);
        }
        if let Some(s) = tool.output_summary.as_deref()
            && !s.trim().is_empty()
        {
            parts.push(s);
        }
    }
    parts.join("\n")
}

fn count_query_matches(haystack: &str, tokens: &[String]) -> usize {
    if tokens.is_empty() || haystack.is_empty() {
        return 0;
    }
    let lower = haystack.to_lowercase();
    if !tokens.iter().all(|tok| lower.contains(tok)) {
        return 0;
    }
    tokens
        .iter()
        .map(|tok| lower.matches(tok.as_str()).count())
        .sum::<usize>()
        .max(1)
}

/// Extracts a compact UTF-8-safe single-line snippet centered around the first matching token.
pub(crate) fn transcript_match_snippet(haystack: &str, first_token: &str) -> String {
    let collapsed: String = haystack.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= 54 {
        return collapsed;
    }
    let lower_chars: Vec<char> = collapsed.to_lowercase().chars().collect();
    let needle: Vec<char> = first_token.to_lowercase().chars().collect();
    let hit_pos = if needle.is_empty() || needle.len() > lower_chars.len() {
        0
    } else {
        lower_chars
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
            .unwrap_or(0)
    };
    let start = hit_pos.saturating_sub(16);
    let end = (start + 54).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

impl DesktopAppState {
    // ---------------------------------------------------------------- Hub-truth prompt queue & checkpoints

    pub fn prompt_queue_for_lane(&self, lane: &LaneId) -> Option<LanePromptQueue> {
        let items: Vec<QueuedPromptItem> = self
            .session
            .store
            .queued_inputs_for_lane(lane)
            .into_iter()
            .map(|inp| QueuedPromptItem {
                id: inp.id.clone(),
                text: inp.text.clone().unwrap_or_else(|| inp.preview.clone()),
                attachments_count: inp.attachments.len(),
                queued_at: inp.ts,
            })
            .collect();
        if items.is_empty() {
            return None;
        }
        let thread = self.session.store.threads.get(lane);
        let interrupted = thread.is_some_and(|t| t.status == ThreadStatus::Interrupted);
        let queue_paused = thread.is_some_and(|t| t.queue_paused);
        let paused = interrupted || queue_paused;
        let pause_reason = if interrupted {
            Some("本轮已中断，队列已暂停".to_owned())
        } else if queue_paused {
            Some("已手动停止本轮，队列已暂停".to_owned())
        } else {
            None
        };
        Some(LanePromptQueue {
            items,
            paused,
            pause_reason,
        })
    }

    pub fn active_prompt_queue(&self) -> Option<LanePromptQueue> {
        self.prompt_queue_for_lane(&self.active_lane)
    }

    fn lane_can_send(&self, lane: &LaneId) -> bool {
        if self.is_unpaired() {
            return false;
        }
        let Some(thread) = self.session.store.threads.get(lane) else {
            return true;
        };
        let is_seat_lane = thread.kind == ut_protocol::api::views::ThreadKind::Main
            || thread.agent_override.is_none();
        !(is_seat_lane
            && self
                .session
                .store
                .seat
                .as_ref()
                .is_some_and(|s| s.phase == ut_protocol::api::views::SeatPhase::Blocked))
    }

    fn lane_is_running(&self, lane: &LaneId) -> bool {
        self.session
            .store
            .threads
            .get(lane)
            .is_some_and(|t| self.thread_is_running(t))
    }

    /// Enqueues the current composer draft into the hub's durable `inputs` queue (`SendMode::Queue`),
    /// or sends immediately when idle with no paused/existing queue.
    pub fn enqueue_composer_prompt(&mut self) -> bool {
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，输入已禁用，请先重新配对".to_owned());
            return false;
        }
        if !self.can_send_active_lane() {
            self.notice = Some("席位受阻，当前线程只读".to_owned());
            return false;
        }
        let saved_mentions = self.take_mentions_into_draft();
        let Some(submission) = self.composer.take_submission() else {
            if let Some((original, mentions)) = saved_mentions {
                self.composer.set_draft(original);
                self.assist.mentions = mentions;
            }
            return false;
        };
        self.reset_composer_history();
        let lane = self.active_lane.clone();
        self.session.store.set_draft(lane.clone(), String::new());
        self.draft_attachments.remove(&lane);

        let should_queue = self.lane_is_running(&lane)
            || self.prompt_queue_for_lane(&lane).is_some()
            || self
                .session
                .store
                .threads
                .get(&lane)
                .is_some_and(|t| t.queue_paused);
        let mode = if should_queue {
            Some(SendMode::Queue)
        } else {
            None
        };
        let sent = self.submit_payload_to_lane_with_mode(
            lane.clone(),
            submission.text,
            submission.attachments,
            true,
            mode,
        );
        if !sent {
            if let Some(saved) = saved_mentions {
                self.restore_mentions_after_failed_send(&lane, saved);
            }
            return false;
        }
        if should_queue {
            let pos = self
                .prompt_queue_for_lane(&lane)
                .map_or(1, |q| q.items.len());
            self.push_toast(format!("已加入待发队列（第 {pos} 条）"), ToastTone::Neutral);
        }
        true
    }

    /// Promotes one queued input on the hub to steer immediately into the running turn.
    pub fn steer_queued_prompt(&mut self, lane: &LaneId, id: &InputId) -> bool {
        if !self.lane_can_send(lane) {
            self.notice = Some("当前线程暂不可发送".to_owned());
            return false;
        }
        match self.session.send_command(Command::InputPromote {
            input: id.clone(),
            mode: SendMode::Steer,
        }) {
            Ok(_) => {
                self.push_toast("已作为插话立即发送", ToastTone::Neutral);
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Interrupts the current running turn and runs the selected queued input next (Mira `Stop & run`).
    pub fn stop_and_run_queued_prompt(&mut self, lane: &LaneId, id: &InputId) -> bool {
        if !self.lane_can_send(lane) {
            self.notice = Some("当前线程暂不可发送".to_owned());
            return false;
        }
        match self.session.send_command(Command::InputPromote {
            input: id.clone(),
            mode: SendMode::StopAndRun,
        }) {
            Ok(_) => {
                self.push_toast("正在停止本轮，随后立即执行该条", ToastTone::Neutral);
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Reorders a queued input up (`delta < 0`) or down (`delta > 0`) on the hub.
    pub fn move_queued_prompt(&mut self, lane: &LaneId, id: &InputId, delta: isize) -> bool {
        match self.session.send_command(Command::InputReorder {
            lane: lane.clone(),
            input: id.clone(),
            delta: delta as i32,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::ReorderQueue { lane: lane.clone() },
                );
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Edits a still-queued input's text in place on the hub.
    pub fn edit_queued_prompt(&mut self, id: &InputId, text: String) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        match self.session.send_command(Command::InputEdit {
            input: id.clone(),
            text,
        }) {
            Ok(_) => {
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Withdraws a queued input from the hub and pulls its full text back into the composer.
    pub fn recall_queued_prompt(&mut self, lane: &LaneId, id: &InputId) -> bool {
        let Some(item) = self
            .session
            .store
            .queued_inputs_for_lane(lane)
            .into_iter()
            .find(|i| &i.id == id)
            .cloned()
        else {
            return false;
        };
        let full_text = item.text.unwrap_or(item.preview);
        if let Err(err) = self
            .session
            .send_command(Command::InputWithdraw { input: id.clone() })
        {
            self.notice = Some(err.to_string());
            return false;
        }
        self.poll_events();

        if &self.active_lane == lane {
            let merged = if self.composer.draft.trim().is_empty() {
                full_text
            } else if full_text.trim().is_empty() {
                self.composer.draft.clone()
            } else {
                format!("{full_text}\n{}", self.composer.draft)
            };
            self.set_composer_draft(merged);
            self.session
                .store
                .set_draft(lane.clone(), self.composer.draft.clone());
            self.push_toast("已撤回到输入框，可修改后重发", ToastTone::Neutral);
        } else {
            let existing = self.session.store.draft_for_lane(lane).to_owned();
            let merged = if existing.trim().is_empty() {
                full_text
            } else if full_text.trim().is_empty() {
                existing
            } else {
                format!("{full_text}\n{existing}")
            };
            self.session.store.set_draft(lane.clone(), merged);
        }
        true
    }

    /// Withdraws a single queued input on the hub without placing it into the composer.
    pub fn remove_queued_prompt(&mut self, _lane: &LaneId, id: &InputId) -> bool {
        match self
            .session
            .send_command(Command::InputWithdraw { input: id.clone() })
        {
            Ok(_) => {
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Resumes a paused durable queue on the hub so queued inputs begin dispatching again.
    pub fn resume_prompt_queue(&mut self, lane: &LaneId) -> bool {
        match self.session.send_command(Command::LaneQueueSetPaused {
            lane: lane.clone(),
            paused: false,
        }) {
            Ok(_) => {
                self.push_toast("队列已恢复发送", ToastTone::Neutral);
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Withdraws all queued inputs for `lane` on the hub and clears any paused flag.
    pub fn clear_prompt_queue(&mut self, lane: &LaneId) -> bool {
        let ids: Vec<InputId> = self
            .session
            .store
            .queued_inputs_for_lane(lane)
            .into_iter()
            .map(|i| i.id.clone())
            .collect();
        let was_paused = self
            .session
            .store
            .threads
            .get(lane)
            .is_some_and(|t| t.queue_paused);
        if ids.is_empty() && !was_paused {
            return false;
        }
        for id in ids {
            let _ = self
                .session
                .send_command(Command::InputWithdraw { input: id });
        }
        if was_paused {
            let _ = self.session.send_command(Command::LaneQueueSetPaused {
                lane: lane.clone(),
                paused: false,
            });
        }
        self.poll_events();
        true
    }

    /// Rewinds `lane` non-destructively to the checkpoint at `run` (optionally restoring repo files
    /// from `refs/ut/snap/...` with an automatic pre-rewind undo backup).
    pub fn rewind_thread(&mut self, lane: LaneId, run: RunId, restore_files: bool) -> bool {
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，无法回退检查点".to_owned());
            return false;
        }
        match self.session.send_command(Command::ThreadRewind {
            lane: lane.clone(),
            run,
            restore_files,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::RewindThread {
                        lane,
                        restore_files,
                    },
                );
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Forks a new thread from `lane` (optionally at `run`'s checkpoint & with its own worktree).
    pub fn fork_thread(
        &mut self,
        lane: LaneId,
        run: Option<RunId>,
        title: Option<String>,
        worktree: bool,
    ) -> bool {
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，无法分叉线程".to_owned());
            return false;
        }
        match self.session.send_command(Command::ThreadFork {
            lane,
            run,
            title,
            worktree,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ForkThread);
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    // ---------------------------------------------------------------- Wave D: CLI escape hatch, external sessions & 2-pane split

    /// Builds a safely shell-quoted native CLI resume command for `lane`'s latest non-rewound
    /// session (`cd '<cwd>' && claude --resume '<id>'` / `agy --resume '<id>'` / `codex resume '<id>'`).
    pub fn cli_resume_command_for_lane(&self, lane: &LaneId) -> Option<String> {
        let thread = self.session.store.threads.get(lane)?;
        let session_ref = thread.session_ref.as_deref()?.trim();
        if session_ref.is_empty() {
            return None;
        }
        let agent = thread
            .session_agent
            .as_ref()
            .map(|a| a.0.as_str())
            .or_else(|| thread.agent_override.as_ref().map(|a| a.agent.0.as_str()))
            .unwrap_or("agy");
        let resume_part = format_cli_resume_invocation(agent, session_ref);
        let cwd = thread
            .resolved_cwd
            .as_deref()
            .or_else(|| thread.workdir.as_ref().map(|w| w.path.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Some(match cwd {
            Some(dir) => format!("cd {} && {}", shell_single_quote(dir), resume_part),
            None => resume_part,
        })
    }

    /// Releases the live ACP process for `lane` while preserving `session_ref` so native CLI can
    /// resume without two clients racing the same session.
    pub fn release_thread_session(&mut self, lane: LaneId) -> bool {
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，无法释放进程".to_owned());
            return false;
        }
        match self.session.send_command(Command::ThreadRelease { lane }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ReleaseThread);
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Releases `lane`'s live ACP process, opens the interactive PTY terminal drawer at the exact
    /// resolved working directory, and queues the native CLI `--resume` command for immediate execution.
    pub fn handoff_thread_to_terminal(&mut self, lane: LaneId) -> bool {
        let Some(thread) = self.session.store.threads.get(&lane).cloned() else {
            return false;
        };
        let Some(session_ref) = thread
            .session_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            self.push_toast("当前线程还没有可接管的外部会话 ID", ToastTone::Pending);
            return false;
        };
        let agent = thread
            .session_agent
            .as_ref()
            .map(|a| a.0.as_str())
            .or_else(|| thread.agent_override.as_ref().map(|a| a.agent.0.as_str()))
            .unwrap_or("agy");
        let cmd = format_cli_resume_invocation(agent, session_ref);
        let cwd = thread
            .resolved_cwd
            .as_deref()
            .or_else(|| thread.workdir.as_ref().map(|w| w.path.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from);
        let _ = self.release_thread_session(lane);
        self.terminal_pending_cwd = cwd;
        self.terminal_pending_command = Some(cmd);
        self.terminal_launch_nonce = self.terminal_launch_nonce.wrapping_add(1);
        self.terminal_open = true;
        true
    }

    /// Consumes a queued terminal handoff `(cwd, command)` scheduled by `handoff_thread_to_terminal`.
    pub fn take_pending_terminal_command(
        &mut self,
    ) -> Option<(Option<std::path::PathBuf>, String)> {
        let cmd = self.terminal_pending_command.take()?;
        let cwd = self.terminal_pending_cwd.take();
        Some((cwd, cmd))
    }

    /// Opens the opt-in external native CLI session discovery sheet and queries connected nodes.
    pub fn open_external_sessions_modal(&mut self, cwd_filter: Option<String>) {
        self.external_sessions_open = true;
        self.refresh_external_sessions(cwd_filter);
    }

    pub fn close_external_sessions_modal(&mut self) {
        self.external_sessions_open = false;
    }

    pub fn refresh_external_sessions(&mut self, cwd_filter: Option<String>) {
        if !self.session.connection.state().is_connected() {
            self.external_sessions_loading = false;
            self.external_sessions_error = Some("尚未连接到主端".to_owned());
            return;
        }
        self.external_sessions_loading = true;
        self.external_sessions_error = None;
        if let Err(err) = self
            .session
            .load_external_sessions(None, None, cwd_filter, Some(30))
        {
            self.external_sessions_loading = false;
            self.external_sessions_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    /// Explicitly attaches an owner-selected external CLI session as a new UnTread thread.
    pub fn attach_external_session(
        &mut self,
        session: &ut_protocol::api::views::ExternalSessionSummary,
    ) -> bool {
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，无法导入外部会话".to_owned());
            return false;
        }
        let project = session.cwd.as_deref().and_then(|cwd| {
            let norm = cwd.trim().trim_end_matches('/');
            self.session.store.projects.values().find_map(|p| {
                p.dirs
                    .iter()
                    .any(|d| {
                        let root = d.path.trim().trim_end_matches('/');
                        !root.is_empty() && (norm == root || norm.starts_with(&format!("{root}/")))
                    })
                    .then(|| p.id.clone())
            })
        });
        match self.session.send_command(Command::ThreadAttachSession {
            project,
            title: session.title.clone(),
            agent: ut_protocol::api::types::AgentSpec {
                agent: session.agent.clone(),
                model: None,
                thinking: None,
            },
            session_ref: session.session_ref.clone(),
            workdir: session.cwd.clone(),
            node: session.node.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::AttachExternalSession);
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Opens `lane` in the secondary split stage pane side-by-side with the primary stage.
    pub fn open_in_secondary_pane(&mut self, lane: LaneId) {
        if !self.session.store.threads.contains_key(&lane) {
            return;
        }
        if self.secondary_lane.as_ref() != Some(&lane) {
            self.secondary_composer_draft.clear();
        }
        self.secondary_lane = Some(lane.clone());
        let _ = self.session.load_thread(lane.clone());
        let _ = self.session.load_lane_inputs(lane.clone());
        let _ = self.session.load_lane_runs(lane, Some(20));
        self.poll_events();
    }

    /// Closes the secondary split pane.
    pub fn close_secondary_pane(&mut self) {
        self.secondary_lane = None;
        self.secondary_composer_draft.clear();
    }

    /// Swaps the primary thread (`active_lane`) and secondary split pane (`secondary_lane`).
    pub fn swap_split_panes(&mut self) {
        let Some(sec) = self.secondary_lane.take() else {
            return;
        };
        let prev_primary = self.active_lane.clone();
        self.select_thread(sec);
        if prev_primary != self.active_lane {
            self.open_in_secondary_pane(prev_primary);
        }
    }

    /// Sets the primary/secondary split pane width ratio (clamped to `0.28..=0.72`).
    pub fn set_split_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() {
            self.split_ratio = ratio.clamp(0.28, 0.72);
        }
    }

    pub fn set_secondary_composer_draft(&mut self, draft: String) {
        self.secondary_composer_draft = draft;
    }

    /// Sends the quick-reply draft directly to `secondary_lane` without disturbing the primary composer.
    pub fn send_secondary_composer(&mut self) -> bool {
        let Some(lane) = self.secondary_lane.clone() else {
            return false;
        };
        let text = self.secondary_composer_draft.trim().to_owned();
        if text.is_empty() || self.is_unpaired() {
            return false;
        }
        match self.session.send_command(Command::ThreadSend {
            lane,
            text,
            attachments: Vec::new(),
            mode: Some(SendMode::Auto),
        }) {
            Ok(_) => {
                self.secondary_composer_draft.clear();
                self.poll_events();
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Tracks live run elapsed/quiet activity timestamps for active lanes.
    pub(crate) fn advance_prompt_queues(&mut self) -> bool {
        let now = now_ms();
        let snapshot: Vec<(LaneId, bool, usize, usize, Option<TsMs>)> = self
            .session
            .store
            .threads
            .iter()
            .map(|(lane, thread)| {
                let running = self.thread_is_running(thread);
                let items = self.session.store.items_for_lane(lane);
                let tail_len = items
                    .last()
                    .and_then(|i| i.text.as_ref().map(String::len))
                    .unwrap_or(0);
                (
                    lane.clone(),
                    running,
                    items.len(),
                    tail_len,
                    thread.last_item_at,
                )
            })
            .collect();

        for (lane, running, item_count, tail_len, last_item_at) in snapshot {
            self.last_observed_lane_running
                .insert(lane.clone(), running);
            if running {
                self.run_started_at
                    .entry(lane.clone())
                    .or_insert_with(|| last_item_at.filter(|&t| t > 0 && t <= now).unwrap_or(now));
                match self.run_last_activity.get_mut(&lane) {
                    Some((prev_count, prev_tail, last_ts)) => {
                        if *prev_count != item_count || *prev_tail != tail_len {
                            *prev_count = item_count;
                            *prev_tail = tail_len;
                            *last_ts = now;
                        }
                    }
                    None => {
                        let start = last_item_at.filter(|&t| t > 0 && t <= now).unwrap_or(now);
                        self.run_last_activity
                            .insert(lane.clone(), (item_count, tail_len, start));
                    }
                }
            } else {
                self.run_started_at.remove(&lane);
                self.run_last_activity.remove(&lane);
            }
        }
        false
    }

    // ---------------------------------------------------------------- Live run activity / stall

    /// Returns live elapsed and quiet duration for `lane` when it is currently running.
    pub fn run_activity_for_lane(&self, lane: &LaneId, now: TsMs) -> Option<RunActivitySnapshot> {
        if !self.lane_is_running(lane) {
            return None;
        }
        let started = self
            .run_started_at
            .get(lane)
            .copied()
            .or_else(|| {
                self.session
                    .store
                    .threads
                    .get(lane)
                    .and_then(|t| t.last_item_at)
            })
            .unwrap_or(now);
        let last_act = self
            .run_last_activity
            .get(lane)
            .map(|(_, _, ts)| *ts)
            .unwrap_or(started);
        let elapsed_secs = now.saturating_sub(started).max(0) as u64 / 1000;
        let quiet_secs = now.saturating_sub(last_act).max(0) as u64 / 1000;
        Some(RunActivitySnapshot {
            elapsed_secs,
            quiet_secs,
            stalled: quiet_secs >= RUN_QUIET_STALL_SECS,
        })
    }

    pub fn active_run_activity(&self) -> Option<RunActivitySnapshot> {
        let now = match &self.session.transport {
            crate::hub_link::DesktopTransport::Fake(fake) => fake.hub.now_ms,
            _ => now_ms(),
        };
        self.run_activity_for_lane(&self.active_lane, now)
    }

    // ---------------------------------------------------------------- Prompt history recall & reuse

    /// Resets empty-composer `↑`/`↓` history browsing state.
    pub(crate) fn reset_composer_history(&mut self) {
        self.composer_history_cursor = None;
        self.composer_history_saved_draft = None;
    }

    /// Owner-authored prompts in `lane`, newest first, deduplicating adjacent identical entries.
    pub fn owner_prompt_history(&self, lane: &LaneId) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for item in self.session.store.items_for_lane(lane).iter().rev() {
            if item.kind != ItemKind::User {
                continue;
            }
            if !item
                .origin
                .as_ref()
                .is_some_and(|o| o.kind == OriginKind::Owner)
            {
                continue;
            }
            let Some(raw) = item.text.as_deref() else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if out.last().is_some_and(|prev| prev == trimmed) {
                continue;
            }
            out.push(trimmed.to_owned());
        }
        out
    }

    /// Whether empty-composer `↑` (`delta < 0`) or `↓` (`delta > 0`) should step prompt history.
    /// Returns `false` whenever the user is editing normal multi-line text or any modal/popover is open.
    pub fn can_step_prompt_history(&self, delta: isize) -> bool {
        if self.is_unpaired()
            || self.assist_target() != AssistTarget::Lane
            || self.composer.composing
            || self.slash_popover_open()
            || self.mention_popover_open()
            || self.command_palette_open
            || self.shortcuts_sheet_open
            || self.transcript_find_open
            || self.seat_modal_open
            || self.create_project_modal.open
        {
            return false;
        }
        if delta < 0 {
            (self.composer.draft.is_empty() || self.composer_history_cursor.is_some())
                && !self.owner_prompt_history(&self.active_lane).is_empty()
        } else if delta > 0 {
            self.composer_history_cursor.is_some()
        } else {
            false
        }
    }

    /// Steps through sent prompts on the active lane (`delta < 0` older / `↑`, `delta > 0` newer / `↓`).
    pub fn step_prompt_history(&mut self, delta: isize) -> bool {
        if !self.can_step_prompt_history(delta) {
            return false;
        }
        let history = self.owner_prompt_history(&self.active_lane);
        if history.is_empty() {
            return false;
        }
        if delta < 0 {
            let next_idx = match self.composer_history_cursor {
                None => {
                    self.composer_history_saved_draft = Some(self.composer.draft.clone());
                    0
                }
                Some(cur) => (cur + 1).min(history.len() - 1),
            };
            self.composer_history_cursor = Some(next_idx);
            let text = history[next_idx].clone();
            self.composer.set_draft(text.clone());
            self.session.store.set_draft(self.active_lane.clone(), text);
            true
        } else {
            match self.composer_history_cursor {
                None => false,
                Some(0) => {
                    let restored = self.composer_history_saved_draft.take().unwrap_or_default();
                    self.composer_history_cursor = None;
                    self.composer.set_draft(restored.clone());
                    self.session
                        .store
                        .set_draft(self.active_lane.clone(), restored);
                    true
                }
                Some(cur) => {
                    let next_idx = cur - 1;
                    self.composer_history_cursor = Some(next_idx);
                    let text = history[next_idx].clone();
                    self.composer.set_draft(text.clone());
                    self.session.store.set_draft(self.active_lane.clone(), text);
                    true
                }
            }
        }
    }

    /// Fills the composer with an earlier prompt without modifying history (Mira `Reuse prompt`).
    pub fn reuse_prompt_into_composer(&mut self, prompt: String) -> bool {
        if self.is_unpaired() {
            return false;
        }
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.dismiss_assist_popovers();
        self.set_composer_draft(trimmed.to_owned());
        self.session
            .store
            .set_draft(self.active_lane.clone(), trimmed.to_owned());
        self.push_toast("已填入输入框，可修改后发送", ToastTone::Neutral);
        true
    }

    // ---------------------------------------------------------------- In-thread find (`⌘F`)

    /// True when the active route hosts a conversation stream (`主对话` or a project thread).
    pub fn can_open_transcript_find(&self) -> bool {
        matches!(
            self.route,
            DesktopRoute::MainChat
                | DesktopRoute::Project {
                    mode: ProjectMode::Thread,
                    ..
                }
        )
    }

    pub fn open_transcript_find(&mut self) -> bool {
        if !self.can_open_transcript_find() {
            return false;
        }
        self.shortcuts_sheet_open = false;
        self.command_palette_open = false;
        self.transcript_find_open = true;
        true
    }

    pub fn open_transcript_find_with_query(&mut self, query: String) -> bool {
        if !self.open_transcript_find() {
            return false;
        }
        self.transcript_find_query = query;
        self.transcript_find_index = 0;
        true
    }

    pub fn close_transcript_find(&mut self) -> bool {
        if !self.transcript_find_open
            && self.transcript_find_query.is_empty()
            && !self.transcript_find_only_matches
        {
            return false;
        }
        self.transcript_find_open = false;
        self.transcript_find_query.clear();
        self.transcript_find_index = 0;
        self.transcript_find_only_matches = false;
        true
    }

    pub fn set_transcript_find_query(&mut self, query: String) {
        self.transcript_find_query = query;
        self.transcript_find_index = 0;
    }

    pub fn toggle_transcript_find_only_matches(&mut self) {
        self.transcript_find_only_matches = !self.transcript_find_only_matches;
    }

    /// Matching timeline items in the active lane for `transcript_find_query`.
    pub fn transcript_find_hits(&self) -> Vec<TranscriptFindHit> {
        let tokens: Vec<String> = self
            .transcript_find_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        if tokens.is_empty() {
            return Vec::new();
        }
        self.session
            .store
            .items_for_lane(&self.active_lane)
            .iter()
            .filter_map(|item| {
                let hay = item_searchable_text(item);
                let count = count_query_matches(&hay, &tokens);
                (count > 0).then(|| TranscriptFindHit {
                    item_id: item.id.clone(),
                    match_count: count,
                })
            })
            .collect()
    }

    /// Steps the highlighted match inside the active conversation (`delta = +1` next, `-1` prev).
    pub fn step_transcript_find(&mut self, delta: isize) -> bool {
        let n = self.transcript_find_hits().len();
        if n == 0 {
            self.transcript_find_index = 0;
            return false;
        }
        let cur = self.transcript_find_index.min(n - 1) as isize;
        self.transcript_find_index = (cur + delta).rem_euclid(n as isize) as usize;
        true
    }

    pub fn active_transcript_find_item(&self) -> Option<ItemId> {
        if !self.transcript_find_open {
            return None;
        }
        let hits = self.transcript_find_hits();
        if hits.is_empty() {
            return None;
        }
        let idx = self.transcript_find_index.min(hits.len() - 1);
        Some(hits[idx].item_id.clone())
    }

    pub fn transcript_find_status_label(&self) -> String {
        if self.transcript_find_query.trim().is_empty() {
            return String::new();
        }
        let hits = self.transcript_find_hits();
        if hits.is_empty() {
            return "无匹配".to_owned();
        }
        let idx = self.transcript_find_index.min(hits.len() - 1) + 1;
        let total_occ: usize = hits.iter().map(|h| h.match_count).sum();
        if total_occ > hits.len() {
            format!("{idx} / {} 条（共 {total_occ} 处）", hits.len())
        } else {
            format!("{idx} / {} 条", hits.len())
        }
    }

    // ---------------------------------------------------------------- Shortcut sheet (`⌘/`)

    pub fn toggle_shortcuts_sheet(&mut self) {
        let next = !self.shortcuts_sheet_open;
        if next {
            self.command_palette_open = false;
            self.running_popover_open = false;
        }
        self.shortcuts_sheet_open = next;
    }

    pub fn close_shortcuts_sheet(&mut self) -> bool {
        if !self.shortcuts_sheet_open {
            return false;
        }
        self.shortcuts_sheet_open = false;
        true
    }

    // ---------------------------------------------------------------- ⌘K local transcript search

    /// Searches locally loaded thread transcripts (from 2 chars on), skipping lanes already present
    /// in the thread-title hits so results never duplicate.
    pub(crate) fn palette_transcript_hits(
        &self,
        tokens: &[String],
        already_matched_lanes: &std::collections::HashSet<LaneId>,
    ) -> Vec<PaletteItem> {
        let trimmed = self.command_palette_query.trim();
        if trimmed.chars().count() < KB_SEARCH_MIN_CHARS || tokens.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(TsMs, PaletteItem)> = Vec::new();
        for (lane, items) in &self.session.store.items_by_lane {
            if already_matched_lanes.contains(lane) {
                continue;
            }
            let Some(thread) = self.session.store.threads.get(lane) else {
                continue;
            };
            if thread.status == ThreadStatus::Archived {
                continue;
            }
            let matched = items.iter().rev().find_map(|item| {
                let hay = item_searchable_text(item);
                (count_query_matches(&hay, tokens) > 0).then_some((item.ts, hay))
            });
            let Some((ts, hay)) = matched else {
                continue;
            };
            let title = thread.title.clone().unwrap_or_else(|| lane.0.clone());
            let snippet = transcript_match_snippet(&hay, &tokens[0]);
            hits.push((
                ts,
                PaletteItem {
                    id: format!("msg:{}", lane.0),
                    title,
                    subtitle: snippet,
                    category: "对话",
                    target: PaletteTarget::ThreadMessage {
                        lane: lane.clone(),
                        query: trimmed.to_owned(),
                    },
                },
            ));
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
        hits.truncate(PALETTE_TRANSCRIPT_LIMIT);
        hits.into_iter().map(|(_, item)| item).collect()
    }

    /// Sort priority for threads inside `⌘K` (waiting → unread → running → pinned → active → archived).
    pub(crate) fn palette_thread_urgency(&self, thread: &ThreadView) -> u8 {
        if thread.status == ThreadStatus::Archived {
            5
        } else if thread.status == ThreadStatus::Waiting {
            0
        } else if self.is_thread_unread(&thread.id) {
            1
        } else if self.thread_is_running(thread) {
            2
        } else if thread.pinned {
            3
        } else {
            4
        }
    }
}

fn shell_single_quote(raw: &str) -> String {
    if !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '@'))
    {
        return raw.to_owned();
    }
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn format_cli_resume_invocation(agent: &str, session_ref: &str) -> String {
    let quoted = shell_single_quote(session_ref);
    let lower = agent.to_ascii_lowercase();
    if lower.contains("claude") {
        format!("claude --resume {quoted}")
    } else if lower.contains("codex") {
        format!("codex resume {quoted}")
    } else if lower.contains("agy") {
        format!("agy --resume {quoted}")
    } else {
        format!("{} --resume {quoted}", shell_single_quote(agent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::types::{ApprovalId, Origin, RunId};
    use ut_protocol::api::views::{
        ApprovalKind, ApprovalStatus, ApprovalView, ItemStatus, ToolCallView, WaitingKind,
    };

    fn set_thread_status(
        app: &mut DesktopAppState,
        lane: &LaneId,
        status: ThreadStatus,
        run: Option<&str>,
    ) {
        if let Some(fake) = app.session.transport.fake_mut()
            && let Some(t) = fake.hub.threads.get_mut(lane)
        {
            t.status = status;
            t.current_run = run.map(RunId::from);
        }
        if let Some(t) = app.session.store.threads.get_mut(lane) {
            t.status = status;
            t.current_run = run.map(RunId::from);
        }
    }

    #[test]
    fn prompt_queue_enqueue_reorder_recall_steer_and_auto_dispatch_on_turn_end() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        let lane = app.active_lane.clone();

        // Mark lane running so prompts queue into the hub's durable queue instead of firing immediately.
        set_thread_status(&mut app, &lane, ThreadStatus::Running, Some("run_q1"));
        app.poll_events();

        app.set_composer_draft("第一步检查配置".to_owned());
        assert!(app.enqueue_composer_prompt());
        app.set_composer_draft("第二步补全单测".to_owned());
        assert!(app.enqueue_composer_prompt());
        app.set_composer_draft("第三步更新文档".to_owned());
        assert!(app.enqueue_composer_prompt());

        let q = app.active_prompt_queue().expect("queue populated");
        assert_eq!(q.items.len(), 3);
        let id1 = q.items[0].id.clone();
        let id2 = q.items[1].id.clone();
        let id3 = q.items[2].id.clone();

        // Reorder: move #2 above #1 via Command::InputReorder.
        assert!(app.move_queued_prompt(&lane, &id2, -1));
        assert_eq!(
            app.active_prompt_queue().unwrap().items[0].id,
            id2,
            "moved item should be at front"
        );

        // Recall #3 back into composer via Command::InputWithdraw.
        assert!(app.recall_queued_prompt(&lane, &id3));
        assert_eq!(app.composer.draft, "第三步更新文档");
        assert_eq!(app.active_prompt_queue().unwrap().items.len(), 2);
        app.set_composer_draft(String::new());

        // Steer #1 immediately into the running turn via Command::InputPromote(Steer).
        assert!(app.steer_queued_prompt(&lane, &id1));
        assert_eq!(app.active_prompt_queue().unwrap().items.len(), 1);
        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("第一步检查配置"))
        );

        // Normal completion on the hub auto-dispatches the remaining queued item (#2).
        let frames = app
            .session
            .transport
            .fake_mut()
            .unwrap()
            .hub
            .complete_running_turn(&lane);
        app.session
            .transport
            .fake_mut()
            .unwrap()
            .push_server_frames(frames);
        app.poll_events();
        assert!(app.active_prompt_queue().is_none());
        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("第二步补全单测"))
        );
    }

    #[test]
    fn prompt_queue_auto_pauses_on_interrupted_or_manual_stop_and_resumes_cleanly() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        let lane = app.active_lane.clone();

        set_thread_status(&mut app, &lane, ThreadStatus::Running, Some("run_q2"));
        app.poll_events();

        app.set_composer_draft("等完成后再执行".to_owned());
        assert!(app.enqueue_composer_prompt());

        // Interrupting the running turn pauses the queue instead of firing blindly.
        set_thread_status(&mut app, &lane, ThreadStatus::Interrupted, None);
        app.poll_events();
        let q = app.active_prompt_queue().expect("queue kept while paused");
        assert!(q.paused);
        assert!(q.pause_reason.as_deref().unwrap_or("").contains("中断"));
        assert!(
            !app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("等完成后再执行"))
        );

        // Explicit resume dispatches the front item when idle/interrupted.
        assert!(app.resume_prompt_queue(&lane));
        assert!(app.active_prompt_queue().is_none());
        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("等完成后再执行"))
        );

        // Manual stop also pauses any queued prompts on the hub.
        set_thread_status(&mut app, &lane, ThreadStatus::Running, Some("run_q3"));
        app.poll_events();
        app.set_composer_draft("手动停后别自动发".to_owned());
        assert!(app.enqueue_composer_prompt());
        app.stop_active_run();
        let q2 = app.active_prompt_queue().expect("paused after stop");
        assert!(q2.paused);
        assert!(
            q2.pause_reason
                .as_deref()
                .unwrap_or("")
                .contains("手动停止")
        );
    }

    #[test]
    fn prompt_queue_stop_and_run_bypasses_pause_and_runs_selected_item_next() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        let lane = app.active_lane.clone();

        set_thread_status(&mut app, &lane, ThreadStatus::Running, Some("run_sr"));
        app.poll_events();

        app.set_composer_draft("普通后续".to_owned());
        assert!(app.enqueue_composer_prompt());
        app.set_composer_draft("高优插队任务".to_owned());
        assert!(app.enqueue_composer_prompt());
        let target_id = app.active_prompt_queue().unwrap().items[1].id.clone();

        assert!(app.stop_and_run_queued_prompt(&lane, &target_id));
        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("高优插队任务"))
        );
        // Remaining item stays queued on the hub rather than dumping immediately.
        let rem = app.active_prompt_queue().expect("other item stays queued");
        assert_eq!(rem.items.len(), 1);
        assert_eq!(rem.items[0].text, "普通后续");
    }

    #[test]
    fn thread_rewind_and_fork_operate_through_hub_checkpoints() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        let lane = app.active_lane.clone();

        app.set_composer_draft("第一轮改动".to_owned());
        assert!(app.submit_composer());
        let first_run = app
            .session
            .store
            .runs_for_lane(&lane)
            .first()
            .expect("first run recorded")
            .id
            .clone();

        app.set_composer_draft("第二轮改动".to_owned());
        assert!(app.submit_composer());
        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("第二轮改动"))
        );

        // Fork from the first run opens a brand-new thread.
        assert!(app.fork_thread(
            lane.clone(),
            Some(first_run.clone()),
            Some("尝试方案B".into()),
            false
        ));
        assert_ne!(app.active_lane, lane);
        assert_eq!(
            app.active_thread().and_then(|t| t.title.as_deref()),
            Some("尝试方案B")
        );

        // Switch back and rewind to the first run: second-turn items vanish cleanly.
        app.select_thread(lane.clone());
        assert!(app.rewind_thread(lane.clone(), first_run, true));
        assert!(
            !app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("第二轮改动"))
        );
        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("第一轮改动"))
        );
    }

    #[test]
    fn empty_composer_history_recall_steps_and_resets_on_manual_edit() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        let lane = app.active_lane.clone();

        let make_owner_item = |id: &str, text: &str, ts: i64| TimelineItem {
            id: ItemId::from(id),
            lane: lane.clone(),
            run_id: None,
            kind: ItemKind::User,
            status: ItemStatus::Done,
            ts,
            ended_at: None,
            author: None,
            text: Some(text.to_owned()),
            truncated: false,
            tool: None,
            origin: Some(Origin {
                kind: OriginKind::Owner,
                label: "桌面".to_owned(),
            }),
            input: None,
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        };
        app.session.store.items_by_lane.insert(
            lane.clone(),
            vec![
                make_owner_item("u1", "第一条历史", 100),
                make_owner_item("u2", "第二条历史", 200),
                make_owner_item("u3", "第二条历史", 210), // consecutive duplicate collapsed
            ],
        );

        assert!(app.can_step_prompt_history(-1));
        assert!(!app.can_step_prompt_history(1));

        assert!(app.step_prompt_history(-1));
        assert_eq!(app.composer.draft, "第二条历史");
        assert!(app.can_step_prompt_history(1));

        assert!(app.step_prompt_history(-1));
        assert_eq!(app.composer.draft, "第一条历史");

        assert!(app.step_prompt_history(1));
        assert_eq!(app.composer.draft, "第二条历史");

        assert!(app.step_prompt_history(1));
        assert_eq!(app.composer.draft, "");
        assert!(app.composer_history_cursor.is_none());

        // Manual edit exits history browsing and stops intercepting ↑/↓.
        assert!(app.step_prompt_history(-1));
        app.set_composer_draft("自己修改后的多行\n内容".to_owned());
        assert!(app.composer_history_cursor.is_none());
        assert!(!app.can_step_prompt_history(-1));
        assert!(!app.can_step_prompt_history(1));
    }

    #[test]
    fn transcript_find_matches_body_and_tools_wraps_and_filters() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        let lane = app.active_lane.clone();
        app.session.store.items_by_lane.insert(
            lane.clone(),
            vec![
                TimelineItem {
                    id: ItemId::from("m1"),
                    lane: lane.clone(),
                    run_id: None,
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts: 1,
                    ended_at: None,
                    author: None,
                    text: Some("核对了排班表里的夜班规则。".to_owned()),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
                TimelineItem {
                    id: ItemId::from("t1"),
                    lane: lane.clone(),
                    run_id: None,
                    kind: ItemKind::Tool,
                    status: ItemStatus::Done,
                    ts: 2,
                    ended_at: None,
                    author: None,
                    text: None,
                    truncated: false,
                    tool: Some(ToolCallView {
                        kind: Some("grep".to_owned()),
                        title: "搜索 夜班规则".to_owned(),
                        input_summary: Some("夜班规则".to_owned()),
                        output_summary: Some("命中 2 行".to_owned()),
                        locations: Vec::new(),
                        diff: None,
                    }),
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
            ],
        );

        assert!(app.open_transcript_find());
        app.set_transcript_find_query("夜班规则".to_owned());
        let hits = app.transcript_find_hits();
        assert_eq!(hits.len(), 2);
        assert_eq!(app.active_transcript_find_item(), Some(ItemId::from("m1")));
        assert!(app.transcript_find_status_label().starts_with("1 / 2 条"));

        assert!(app.step_transcript_find(1));
        assert_eq!(app.active_transcript_find_item(), Some(ItemId::from("t1")));
        assert!(app.step_transcript_find(1));
        assert_eq!(app.active_transcript_find_item(), Some(ItemId::from("m1")));

        assert!(app.close_transcript_find());
        assert!(!app.transcript_find_open);
    }

    #[test]
    fn palette_orders_urgent_threads_first_and_searches_local_transcripts() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane_main = app.session.store.main_thread().expect("main").id.clone();
        app.session.store.items_by_lane.insert(
            lane_main.clone(),
            vec![TimelineItem {
                id: ItemId::from("msg_unique"),
                lane: lane_main.clone(),
                run_id: None,
                kind: ItemKind::Assistant,
                status: ItemStatus::Done,
                ts: 9_999,
                ended_at: None,
                author: None,
                text: Some("这里记录了独一无二的暗语：青龙白虎校验通过。".to_owned()),
                truncated: false,
                tool: None,
                origin: None,
                input: None,
                attachments: Vec::new(),
                linked_lane: None,
                linked_status: None,
            }],
        );

        app.open_command_palette();
        app.set_command_palette_query("青龙白虎");
        let results = app.command_palette_results();
        let hit = results
            .iter()
            .find(|r| r.category == "对话")
            .expect("transcript hit in palette");
        assert!(hit.subtitle.contains("青龙白虎"));
        let target = hit.target.clone();
        app.select_palette_item(target);
        assert_eq!(app.active_lane, lane_main);
        assert!(app.transcript_find_open);
        assert_eq!(app.transcript_find_query, "青龙白虎");
    }

    #[test]
    fn waiting_keyboard_triage_steps_and_respects_send_and_conflict_guards() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = app.active_lane.clone();
        let plan_id = ApprovalId::from("ap_kb_plan");
        app.session.store.approvals.insert(
            plan_id.clone(),
            ApprovalView {
                id: plan_id.clone(),
                kind: ApprovalKind::Plan,
                status: ApprovalStatus::Pending,
                title: "执行方案确认".to_owned(),
                detail: "确认执行测试计划".to_owned(),
                origin_lane: lane.clone(),
                identity: None,
                draft_version: 1,
                outbox_id: None,
                options: Vec::new(),
                forwarded: false,
                created_at: 100,
                expires_at: None,
                decided_at: None,
                task_id: None,
                review_id: None,
                decided_via: None,
                answer_delivery_status: None,
                answer_delivery_error: None,
            },
        );
        app.session.store.waiting.insert(
            format!("approval:{plan_id}"),
            ut_protocol::api::views::WaitingView {
                id: format!("approval:{plan_id}"),
                kind: WaitingKind::Approval,
                title: "执行方案确认".to_owned(),
                rank: 999,
                since: 100,
                project_id: None,
                lane: Some(lane),
                target: ut_protocol::api::views::EntityRef {
                    entity: ut_protocol::api::views::EntityKind::Approval,
                    id: plan_id.0.clone(),
                },
                snoozed_until: None,
                snooze_options: Vec::new(),
                due_at: None,
                silent_consent: false,
                suggested_project: None,
                detail: None,
                source_path: None,
            },
        );
        app.poll_events();
        app.open_waiting();

        let first = app.selected_waiting().expect("first waiting item").id;
        assert!(app.step_waiting_selection(1));
        let second = app.selected_waiting().expect("second waiting item").id;
        if app.filtered_waiting().len() > 1 {
            assert_ne!(first, second);
            assert!(app.step_waiting_selection(-1));
            assert_eq!(app.selected_waiting().unwrap().id, first);
        }

        // Select the Plan approval and verify keyboard `A` approves only when non-stale.
        app.select_waiting_item(format!("approval:{plan_id}"));
        assert!(app.can_keyboard_approve_selected_waiting());

        // Simulate stale version -> keyboard approve must be blocked.
        app.viewed_approvals.insert(
            plan_id.clone(),
            super::super::ViewedApprovalSnapshot {
                version: 0,
                detail: "old".to_owned(),
            },
        );
        assert!(!app.can_keyboard_approve_selected_waiting());
        assert!(!app.keyboard_approve_selected_waiting());

        // Acknowledge latest version -> keyboard approve succeeds.
        app.acknowledge_approval_version(&plan_id, 1);
        assert!(app.can_keyboard_approve_selected_waiting());
        assert!(app.keyboard_approve_selected_waiting());
    }

    #[test]
    fn run_activity_formats_elapsed_and_flags_stalled_after_quiet_threshold() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        let lane = app.active_lane.clone();
        set_thread_status(&mut app, &lane, ThreadStatus::Running, Some("run_act"));
        app.run_started_at.insert(lane.clone(), 10_000);
        app.run_last_activity.insert(lane.clone(), (1, 10, 20_000));

        let fresh = app.run_activity_for_lane(&lane, 32_000).expect("running");
        assert!(!fresh.stalled);
        assert_eq!(fresh.elapsed_secs, 22);
        assert_eq!(fresh.quiet_secs, 12);
        assert_eq!(fresh.label(), "运行中 · 22s");

        let stalled = app.run_activity_for_lane(&lane, 85_000).expect("stalled");
        assert!(stalled.stalled);
        assert_eq!(stalled.elapsed_secs, 75);
        assert_eq!(stalled.quiet_secs, 65);
        assert!(stalled.label().contains("1m 15s"));
        assert!(stalled.label().contains("已静默 1m 05s"));
    }

    #[test]
    fn cjk_snippet_extraction_never_panics_on_multibyte_boundaries() {
        let long = "这是一段很长的中文对话内容，用来验证在多字节字符边界上截取上下文摘录绝对不会发生 UTF-8 切片恐慌，包含目标词「排班算法校验」以及后续长尾巴说明文字。";
        let snippet = transcript_match_snippet(long, "排班算法校验");
        assert!(snippet.contains("排班算法校验"));
        assert!(snippet.chars().count() <= 56);
    }

    #[test]
    fn wave_d_cli_escape_hatch_external_attach_and_split_pane() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = LaneId::from("th_harbor_sched");
        let cmd = app
            .cli_resume_command_for_lane(&lane)
            .expect("demo harbor thread carries session_ref");
        assert!(
            cmd.contains("claude --resume sess_demo_harbor_sched"),
            "unexpected resume cmd: {cmd}"
        );
        assert!(
            cmd.contains("cd /workspace/harbor-roster/.ut-worktrees/fix-overnight-shift &&"),
            "must cd to worktree resolved_cwd: {cmd}"
        );

        // Handoff releases live ACP process, opens terminal, and queues exact resume command.
        assert!(app.handoff_thread_to_terminal(lane.clone()));
        assert!(app.terminal_open);
        let (cwd, queued_cmd) = app
            .take_pending_terminal_command()
            .expect("pending terminal handoff");
        assert_eq!(
            cwd.as_deref().and_then(|p| p.to_str()),
            Some("/workspace/harbor-roster/.ut-worktrees/fix-overnight-shift")
        );
        assert_eq!(queued_cmd, "claude --resume sess_demo_harbor_sched");

        // External sessions discovery + opt-in attach creates a new thread with session_ref preserved.
        app.open_external_sessions_modal(None);
        assert!(app.external_sessions_open);
        assert!(!app.external_sessions.is_empty());
        let first = app.external_sessions[0].clone();
        assert!(app.attach_external_session(&first));
        assert!(!app.external_sessions_open);
        let attached = app.active_thread().expect("attached thread selected");
        assert_eq!(
            attached.session_ref.as_deref(),
            Some(first.session_ref.as_str())
        );

        // 2-pane split stage: open secondary, send quick reply, swap panes, and close.
        let primary_before = app.active_lane.clone();
        app.open_in_secondary_pane(lane.clone());
        assert_eq!(app.secondary_lane.as_ref(), Some(&lane));
        app.set_secondary_composer_draft("分屏快速跟进".into());
        assert!(app.send_secondary_composer());
        assert!(app.secondary_composer_draft.is_empty());
        app.swap_split_panes();
        assert_eq!(app.active_lane, lane);
        assert_eq!(app.secondary_lane.as_ref(), Some(&primary_before));
        app.close_secondary_pane();
        assert!(app.secondary_lane.is_none());
    }
}
