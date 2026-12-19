//! Fine-grained interaction state inspired by modern agent workbenches (Mira Ch. 06/07/08/24 &
//! DESIGN §触6.1): per-lane prompt queues with steer/stop-and-run/recall/auto-pause, empty-composer
//! prompt history recall, in-thread transcript search (`⌘F`), live run elapsed/quiet tracking,
//! local transcript search for `⌘K`, and the `⌘/` shortcut sheet.
//!
//! All state here is pure in-memory UI state and never written to `cache.json`.

use ut_protocol::api::Command;
use ut_protocol::api::types::{ItemId, LaneId, OriginKind, TsMs};
use ut_protocol::api::views::{ItemKind, ThreadStatus, ThreadView, TimelineItem};

use super::{
    AssistTarget, DesktopAppState, DesktopRoute, KB_SEARCH_MIN_CHARS, PaletteItem, PaletteTarget,
    PendingWriteAction, ProjectMode, ToastTone, now_ms,
};
use crate::workbench::AttachmentMeta;

/// Quiet threshold (seconds) before a running turn surfaces a gentle "waiting on model/tool" hint.
pub const RUN_QUIET_STALL_SECS: u64 = 25;

/// Maximum local transcript hits returned inside `⌘K`.
const PALETTE_TRANSCRIPT_LIMIT: usize = 6;

/// One follow-up prompt waiting in a lane's send queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPromptItem {
    pub id: u64,
    pub text: String,
    pub attachments: Vec<AttachmentMeta>,
    pub queued_at: TsMs,
}

/// Per-lane prompt queue state (pure in-memory, never persisted).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanePromptQueue {
    pub items: Vec<QueuedPromptItem>,
    /// Set automatically when a running turn stops or is interrupted, preventing cascade sends.
    pub paused: bool,
    pub pause_reason: Option<String>,
    /// Item explicitly chosen via "停并运行": bypasses pause once the current run stops.
    pub pending_stop_and_run: Option<u64>,
    /// Guards against double-dispatching the next item before the hub reports `Running`.
    pub(crate) dispatched_waiting_run: bool,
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
    let collapsed: String = haystack
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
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
    // ---------------------------------------------------------------- Prompt queue & steering

    pub fn prompt_queue_for_lane(&self, lane: &LaneId) -> Option<&LanePromptQueue> {
        self.prompt_queues.get(lane).filter(|q| !q.is_empty())
    }

    pub fn active_prompt_queue(&self) -> Option<&LanePromptQueue> {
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

    /// Enqueues the current composer draft behind the active turn, or sends immediately when idle.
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
            || self
                .prompt_queues
                .get(&lane)
                .is_some_and(|q| !q.is_empty() || q.paused);
        if !should_queue {
            let sent = self.submit_payload_to_lane(
                lane.clone(),
                submission.text,
                submission.attachments,
                true,
            );
            if !sent && let Some(saved) = saved_mentions {
                self.restore_mentions_after_failed_send(&lane, saved);
            }
            return sent;
        }

        let id = self.next_queued_prompt_id;
        self.next_queued_prompt_id = self.next_queued_prompt_id.saturating_add(1);
        let queue = self.prompt_queues.entry(lane).or_default();
        queue.items.push(QueuedPromptItem {
            id,
            text: submission.text,
            attachments: submission.attachments,
            queued_at: now_ms(),
        });
        let pos = queue.items.len();
        self.push_toast(format!("已加入待发队列（第 {pos} 条）"), ToastTone::Neutral);
        true
    }

    /// Removes one queued prompt and immediately steers it into the running turn.
    pub fn steer_queued_prompt(&mut self, lane: &LaneId, id: u64) -> bool {
        if !self.lane_can_send(lane) {
            self.notice = Some("当前线程暂不可发送".to_owned());
            return false;
        }
        let item = {
            let Some(queue) = self.prompt_queues.get_mut(lane) else {
                return false;
            };
            let Some(pos) = queue.items.iter().position(|it| it.id == id) else {
                return false;
            };
            let item = queue.items.remove(pos);
            if queue.pending_stop_and_run == Some(id) {
                queue.pending_stop_and_run = None;
            }
            item
        };
        self.cleanup_empty_queue(lane);
        let sent = self.submit_payload_to_lane(lane.clone(), item.text, item.attachments, false);
        if sent {
            self.push_toast("已作为插话立即发送", ToastTone::Neutral);
        }
        sent
    }

    /// Interrupts the current running turn and runs the selected queued prompt next (Mira `Stop & run`).
    pub fn stop_and_run_queued_prompt(&mut self, lane: &LaneId, id: u64) -> bool {
        if !self.lane_can_send(lane) {
            self.notice = Some("当前线程暂不可发送".to_owned());
            return false;
        }
        let is_running = self.lane_is_running(lane);
        if !is_running {
            return self.dispatch_specific_queued_item(lane, id, false);
        }
        {
            let Some(queue) = self.prompt_queues.get_mut(lane) else {
                return false;
            };
            let Some(pos) = queue.items.iter().position(|it| it.id == id) else {
                return false;
            };
            let item = queue.items.remove(pos);
            queue.items.insert(0, item);
            queue.paused = false;
            queue.pause_reason = None;
            queue.pending_stop_and_run = Some(id);
            queue.dispatched_waiting_run = false;
        }
        match self.session.send_command(Command::RunStop {
            lane: lane.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::StopRun);
                self.push_toast("正在停止本轮，随后立即发送该条", ToastTone::Neutral);
                self.poll_events();
                true
            }
            Err(err) => {
                if let Some(queue) = self.prompt_queues.get_mut(lane)
                    && queue.pending_stop_and_run == Some(id)
                {
                    queue.pending_stop_and_run = None;
                }
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Moves a queued prompt up (`delta < 0`) or down (`delta > 0`) in its lane's queue.
    pub fn move_queued_prompt(&mut self, lane: &LaneId, id: u64, delta: isize) -> bool {
        let Some(queue) = self.prompt_queues.get_mut(lane) else {
            return false;
        };
        let Some(pos) = queue.items.iter().position(|it| it.id == id) else {
            return false;
        };
        let target = (pos as isize + delta).clamp(0, queue.items.len().saturating_sub(1) as isize)
            as usize;
        if target == pos {
            return false;
        }
        let item = queue.items.remove(pos);
        queue.items.insert(target, item);
        true
    }

    /// Pulls a queued prompt back into the composer for editing without losing existing draft text.
    pub fn recall_queued_prompt(&mut self, lane: &LaneId, id: u64) -> bool {
        let item = {
            let Some(queue) = self.prompt_queues.get_mut(lane) else {
                return false;
            };
            let Some(pos) = queue.items.iter().position(|it| it.id == id) else {
                return false;
            };
            let item = queue.items.remove(pos);
            if queue.pending_stop_and_run == Some(id) {
                queue.pending_stop_and_run = None;
            }
            item
        };
        self.cleanup_empty_queue(lane);

        if &self.active_lane == lane {
            let merged = if self.composer.draft.trim().is_empty() {
                item.text
            } else if item.text.trim().is_empty() {
                self.composer.draft.clone()
            } else {
                format!("{}\n{}", item.text, self.composer.draft)
            };
            self.set_composer_draft(merged);
            self.session
                .store
                .set_draft(lane.clone(), self.composer.draft.clone());
            for att in item.attachments {
                if let Some(path) = att.path {
                    self.composer.add_attachment_from_path(att.name, att.mime, path);
                } else {
                    self.composer.add_attachment_with_bytes(
                        att.name,
                        att.mime,
                        att.size_bytes,
                        att.bytes,
                    );
                }
            }
            self.push_toast("已撤回到输入框，可修改后重发", ToastTone::Neutral);
        } else {
            let existing = self.session.store.draft_for_lane(lane).to_owned();
            let merged = if existing.trim().is_empty() {
                item.text
            } else if item.text.trim().is_empty() {
                existing
            } else {
                format!("{}\n{existing}", item.text)
            };
            self.session.store.set_draft(lane.clone(), merged);
            if !item.attachments.is_empty() {
                self.draft_attachments
                    .entry(lane.clone())
                    .or_default()
                    .extend(item.attachments);
            }
        }
        true
    }

    /// Removes a single queued prompt without placing it into the composer.
    pub fn remove_queued_prompt(&mut self, lane: &LaneId, id: u64) -> bool {
        let removed = {
            let Some(queue) = self.prompt_queues.get_mut(lane) else {
                return false;
            };
            let Some(pos) = queue.items.iter().position(|it| it.id == id) else {
                return false;
            };
            queue.items.remove(pos);
            if queue.pending_stop_and_run == Some(id) {
                queue.pending_stop_and_run = None;
            }
            true
        };
        if removed {
            self.cleanup_empty_queue(lane);
        }
        removed
    }

    /// Resumes a paused prompt queue and dispatches the front item if the lane is currently idle.
    pub fn resume_prompt_queue(&mut self, lane: &LaneId) -> bool {
        let first_id = {
            let Some(queue) = self.prompt_queues.get_mut(lane) else {
                return false;
            };
            queue.paused = false;
            queue.pause_reason = None;
            queue.dispatched_waiting_run = false;
            queue.items.first().map(|it| it.id)
        };
        let Some(id) = first_id else {
            self.cleanup_empty_queue(lane);
            return false;
        };
        if !self.lane_is_running(lane) && self.lane_can_send(lane) {
            self.dispatch_specific_queued_item(lane, id, true)
        } else {
            self.push_toast("队列已恢复，当前轮结束后继续发送", ToastTone::Neutral);
            true
        }
    }

    /// Drops all queued prompts for `lane`.
    pub fn clear_prompt_queue(&mut self, lane: &LaneId) -> bool {
        self.prompt_queues.remove(lane).is_some()
    }

    /// Marks `lane`'s queue as paused when the user explicitly clicks `停止`.
    pub(crate) fn pause_prompt_queue_on_stop(&mut self, lane: &LaneId) {
        if let Some(queue) = self.prompt_queues.get_mut(lane)
            && !queue.items.is_empty()
        {
            queue.paused = true;
            queue.pause_reason = Some("已手动停止本轮，队列已暂停".to_owned());
            queue.pending_stop_and_run = None;
            queue.dispatched_waiting_run = false;
        }
    }

    /// Pauses any remaining queued prompts on `lane` after a send/upload failure so later turns
    /// never fire on top of a failed message.
    pub(crate) fn pause_prompt_queue_on_send_failure(&mut self, lane: &LaneId) {
        if let Some(queue) = self.prompt_queues.get_mut(lane)
            && !queue.items.is_empty()
        {
            queue.paused = true;
            queue.pause_reason = Some("上一条发送失败，队列已暂停".to_owned());
            queue.pending_stop_and_run = None;
            queue.dispatched_waiting_run = false;
        }
    }

    fn cleanup_empty_queue(&mut self, lane: &LaneId) {
        if self.prompt_queues.get(lane).is_some_and(|q| q.is_empty()) {
            self.prompt_queues.remove(lane);
        }
    }

    fn dispatch_specific_queued_item(&mut self, lane: &LaneId, id: u64, mark_waiting: bool) -> bool {
        if !self.lane_can_send(lane) {
            return false;
        }
        let item = {
            let Some(queue) = self.prompt_queues.get_mut(lane) else {
                return false;
            };
            let Some(pos) = queue.items.iter().position(|it| it.id == id) else {
                return false;
            };
            let item = queue.items.remove(pos);
            if queue.pending_stop_and_run == Some(id) {
                queue.pending_stop_and_run = None;
            }
            queue.paused = false;
            queue.pause_reason = None;
            queue.dispatched_waiting_run = mark_waiting && !queue.items.is_empty();
            item
        };
        self.cleanup_empty_queue(lane);
        let sent = self.submit_payload_to_lane(lane.clone(), item.text, item.attachments, false);
        if !sent {
            self.pause_prompt_queue_on_send_failure(lane);
        }
        sent
    }

    /// Tracks run activity timestamps and advances/pauses per-lane prompt queues on turn transitions.
    pub(crate) fn advance_prompt_queues(&mut self) -> bool {
        let now = now_ms();
        let mut changed = false;

        // 1. Update run elapsed/quiet trackers and collect status transitions.
        let snapshot: Vec<(LaneId, ThreadStatus, bool, usize, usize, Option<TsMs>)> = self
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
                    thread.status,
                    running,
                    items.len(),
                    tail_len,
                    thread.last_item_at,
                )
            })
            .collect();

        let mut transitions: Vec<(LaneId, bool, ThreadStatus, bool)> = Vec::new();
        for (lane, status, running, item_count, tail_len, last_item_at) in snapshot {
            let was_running = self
                .last_observed_lane_running
                .insert(lane.clone(), running)
                .unwrap_or(false);
            if running {
                if let Some(queue) = self.prompt_queues.get_mut(&lane)
                    && queue.dispatched_waiting_run
                {
                    queue.dispatched_waiting_run = false;
                }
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
            transitions.push((lane, was_running, status, running));
        }

        // 2. Drive queued prompts on lanes that are not running.
        let mut to_dispatch: Vec<(LaneId, u64)> = Vec::new();
        for (lane, was_running, status, running) in transitions {
            if running {
                continue;
            }
            let Some(queue) = self.prompt_queues.get_mut(&lane) else {
                continue;
            };
            if queue.is_empty() {
                continue;
            }
            if let Some(target_id) = queue.pending_stop_and_run {
                if queue.items.iter().any(|it| it.id == target_id) {
                    to_dispatch.push((lane, target_id));
                } else {
                    queue.pending_stop_and_run = None;
                }
                continue;
            }
            if status == ThreadStatus::Interrupted {
                if !queue.paused {
                    queue.paused = true;
                    queue.pause_reason = Some("本轮已中断，队列已暂停".to_owned());
                    queue.dispatched_waiting_run = false;
                    changed = true;
                }
                continue;
            }
            if status == ThreadStatus::Idle
                && was_running
                && !queue.paused
                && !queue.dispatched_waiting_run
                && let Some(first) = queue.items.first()
            {
                to_dispatch.push((lane, first.id));
            }
        }

        for (lane, id) in to_dispatch {
            if self.dispatch_specific_queued_item(&lane, id, true) {
                changed = true;
            }
        }
        changed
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
        self.run_activity_for_lane(&self.active_lane, now_ms())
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
            self.session
                .store
                .set_draft(self.active_lane.clone(), text);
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
                    self.session
                        .store
                        .set_draft(self.active_lane.clone(), text);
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
            let title = thread
                .title
                .clone()
                .unwrap_or_else(|| lane.0.clone());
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

        // Mark lane running so prompts queue instead of firing immediately.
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
        let id1 = q.items[0].id;
        let id2 = q.items[1].id;
        let id3 = q.items[2].id;

        // Reorder: move #2 above #1.
        assert!(app.move_queued_prompt(&lane, id2, -1));
        assert_eq!(
            app.active_prompt_queue().unwrap().items[0].id,
            id2,
            "moved item should be at front"
        );

        // Recall #3 back into composer for editing.
        assert!(app.recall_queued_prompt(&lane, id3));
        assert_eq!(app.composer.draft, "第三步更新文档");
        assert_eq!(app.active_prompt_queue().unwrap().items.len(), 2);
        app.set_composer_draft(String::new());

        // Steer #1 immediately into the running turn.
        assert!(app.steer_queued_prompt(&lane, id1));
        assert_eq!(app.active_prompt_queue().unwrap().items.len(), 1);
        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("第一步检查配置"))
        );

        // Normal completion (Running -> Idle) auto-dispatches the remaining queued item (#2).
        set_thread_status(&mut app, &lane, ThreadStatus::Idle, None);
        assert!(app.poll_events());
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

        // Manual stop also pauses any queued prompts.
        set_thread_status(&mut app, &lane, ThreadStatus::Running, Some("run_q3"));
        app.poll_events();
        app.set_composer_draft("手动停后别自动发".to_owned());
        assert!(app.enqueue_composer_prompt());
        app.stop_active_run();
        let q2 = app.active_prompt_queue().expect("paused after stop");
        assert!(q2.paused);
        assert!(q2.pause_reason.as_deref().unwrap_or("").contains("手动停止"));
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
        let target_id = app.active_prompt_queue().unwrap().items[1].id;

        assert!(app.stop_and_run_queued_prompt(&lane, target_id));
        // Once the hub reports the stopped turn as Interrupted, the chosen item dispatches immediately.
        set_thread_status(&mut app, &lane, ThreadStatus::Interrupted, None);
        app.poll_events();

        assert!(
            app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.text.as_deref() == Some("高优插队任务"))
        );
        // Remaining item stays in queue waiting for the new run rather than dumping immediately.
        let rem = app.active_prompt_queue().expect("other item stays queued");
        assert_eq!(rem.items.len(), 1);
        assert_eq!(rem.items[0].text, "普通后续");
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
        let lane_main = app
            .session
            .store
            .main_thread()
            .expect("main")
            .id
            .clone();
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
}
