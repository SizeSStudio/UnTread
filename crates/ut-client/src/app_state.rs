//! UI-independent desktop workbench controller backed by [`ClientSession`] and `/api/v1` types
//! (`docs/tech/12-rust-migration.md` §5.1).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ut_protocol::api::project::{ActionNodeKeyword, ActionNodeSel};
use ut_protocol::api::types::{
    ActionId, AgentId, AgentSlot, AgentSpec, BlobRef, ClientOpId, DeviceId, ItemId, LaneId,
    ProjectId,
};
use ut_protocol::api::views::{
    ChannelKind, Identity, OutboxStatus, PatrolStatus, ProjectView, SeatPhase, SeatView,
    ThreadStatus, ThreadView,
};
use ut_protocol::api::{Command, WriteResult};

use crate::blob_spool::{
    ChunkReader, DEFAULT_MAX_ATTACHMENT_BYTES, SpoolWriter, SpooledBlob, UploadWakeup,
};
use crate::connection::ConnectionState;
use crate::diff_parser::{ParsedFileDiff, parse_diff_payload};
use crate::platform;
use crate::session::{BlobPutOutcome, ClientSession, FakeHubTransport};
use crate::workbench::{AttachmentMeta, ComposerState, DEMO_STREAM_CHUNKS, DiffViewMode};
use crate::write_queue::WriteOutcome;

/// Maximum number of 64 KiB `BlobPut` chunks transmitted within a single [`DesktopAppState::poll_events`]
/// call so large uploads never monopolize a single UI event loop tick (Round 4 #1 / N7).
pub const MAX_UPLOAD_CHUNKS_PER_POLL: usize = 4;

/// A failed message (upload or send failure) preserved as a standalone unsent item in its owning
/// thread when the user has already switched threads or started typing a new message (Round 4 #3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedUnsentMessage {
    pub id: u64,
    pub lane: LaneId,
    pub text: String,
    pub attachments: Vec<AttachmentMeta>,
    pub error: String,
}

/// Four project workbench tabs defined in 12 §5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectTab {
    #[default]
    Threads,
    Status,
    Outbox,
    Actions,
}

impl ProjectTab {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Threads => "线程",
            Self::Status => "状态",
            Self::Outbox => "发件箱",
            Self::Actions => "动作",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::Threads => "tab-threads",
            Self::Status => "tab-status",
            Self::Outbox => "tab-outbox",
            Self::Actions => "tab-actions",
        }
    }
}

/// Top-level route active in the desktop main pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopRoute {
    /// Global main conversation (`console:main`).
    MainChat,
    /// Project workbench with its 4 operational tabs.
    Project {
        project_id: ProjectId,
        tab: ProjectTab,
    },
    /// Global waiting queue (`等你 N`).
    Waiting,
    /// Global seat & node status overview.
    Seat,
}

/// Follow-up UI transition triggered asynchronously when a write command's reply arrives.
#[derive(Debug, Clone)]
enum PendingWriteAction {
    OpenCreatedThread,
    OpenActionThread,
    OpenAddedProject,
    PatrolProject {
        project_id: ProjectId,
    },
    SendMessage {
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
    },
    SetThreadAgent {
        agent_id: Option<String>,
    },
    StopRun,
    ResumeRun,
}

enum AttachmentSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

enum UploadStage {
    Spooling {
        rx: mpsc::Receiver<Result<Vec<SpooledBlob>, String>>,
        wakeup: UploadWakeup,
    },
    Streaming {
        blobs: Vec<SpooledBlob>,
        current_idx: usize,
        reader: Option<ChunkReader>,
        awaiting_req_id: Option<u64>,
        completed_refs: Vec<BlobRef>,
    },
}

struct PendingMessageUpload {
    lane: LaneId,
    text: String,
    attachments: Vec<AttachmentMeta>,
    skipped_empty: usize,
    stage: UploadStage,
}

/// Complete desktop application state (pure Rust, zero nsh dependency).
pub struct DesktopAppState {
    pub session: ClientSession<FakeHubTransport>,
    /// True when connected to the built-in in-memory `FakeHub` demo instead of a live hub.
    pub is_demo_mode: bool,
    /// When `true`, exposes debug/demo simulation controls (hidden from normal UI by default).
    pub show_demo_controls: bool,
    /// Device id of this local machine's paired node (used when adding local directories via `rfd`).
    pub local_node_id: Option<DeviceId>,
    /// Configurable per-attachment upload size limit in bytes (default: 16 MiB).
    pub max_attachment_bytes: u64,
    pub route: DesktopRoute,
    pub active_lane: LaneId,
    /// Open concurrent threads pinned in the multi-thread tab strip (12 §5.1).
    pub open_threads: Vec<LaneId>,
    /// Whether the right-side Diff inspector is currently open on the thread screen.
    pub show_diff: bool,
    /// Currently selected file path inside the Diff inspector.
    pub selected_diff_file: Option<String>,
    /// Whether the collapsible Progress record (`Query::Progress`) is open.
    pub show_progress: bool,
    /// Tool call items expanded to show full input/locations/diff action.
    pub expanded_tools: HashSet<ItemId>,
    /// Last HTML artifact handed off to the OS browser (never embedded in app).
    pub last_opened_html: Option<String>,
    pub diff_mode: DiffViewMode,
    pub composer: ComposerState,
    /// Action waiting for explicit user confirmation (`action.confirm == true`).
    pub confirming_action: Option<(ProjectId, ActionId)>,
    /// Short factual feedback notice shown at top of workspace.
    pub notice: Option<String>,
    /// Per-lane draft attachments preserved in memory across thread switches (never in `cache.json`).
    draft_attachments: BTreeMap<LaneId, Vec<AttachmentMeta>>,
    /// Standalone failed unsent entries per lane (never mixed into a newer draft or another lane).
    failed_unsent_by_lane: BTreeMap<LaneId, Vec<FailedUnsentMessage>>,
    next_unsent_id: u64,
    pending_actions: HashMap<ClientOpId, PendingWriteAction>,
    active_uploads: Vec<PendingMessageUpload>,
}

impl DesktopAppState {
    /// Connects to the in-memory `/api/v1` `FakeHub` and loads initial global + project views.
    pub fn new_connected_demo() -> Self {
        let mut session = ClientSession::demo_fake();
        let _ = session.connect_and_bootstrap();

        let main_lane = session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        let _ = session.load_thread(main_lane.clone());

        let first_project = session
            .store
            .projects_sorted()
            .first()
            .map(|p| p.id.clone());
        let mut open_threads = Vec::new();
        if let Some(pid) = &first_project {
            let _ = session.load_project_status(pid.clone());
            let initial_lanes: Vec<LaneId> = session
                .store
                .threads_for_project(pid)
                .into_iter()
                .take(2)
                .map(|t| t.id.clone())
                .collect();
            for lid in initial_lanes {
                let _ = session.load_thread(lid.clone());
                let _ = session.load_diff(lid.clone());
                let _ = session.load_progress(lid.clone());
                open_threads.push(lid);
            }
        }

        let route = DesktopRoute::MainChat;
        Self {
            session,
            is_demo_mode: true,
            show_demo_controls: false,
            local_node_id: Some(DeviceId::from("node-mac-main")),
            max_attachment_bytes: DEFAULT_MAX_ATTACHMENT_BYTES,
            route,
            active_lane: main_lane,
            open_threads,
            show_diff: false,
            selected_diff_file: None,
            show_progress: false,
            expanded_tools: HashSet::new(),
            last_opened_html: None,
            diff_mode: DiffViewMode::Split,
            composer: ComposerState::default(),
            confirming_action: None,
            notice: None,
            draft_attachments: BTreeMap::new(),
            failed_unsent_by_lane: BTreeMap::new(),
            next_unsent_id: 1,
            pending_actions: HashMap::new(),
            active_uploads: Vec::new(),
        }
    }

    /// Returns standalone failed unsent messages preserved for `lane` (Round 4 #3).
    pub fn failed_unsent_for_lane(&self, lane: &LaneId) -> &[FailedUnsentMessage] {
        self.failed_unsent_by_lane
            .get(lane)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Retries a standalone failed unsent message in `lane` without touching the active composer.
    pub fn retry_failed_unsent(&mut self, lane: &LaneId, entry_id: u64) -> bool {
        if !self.session.store.can_send_to_lane(lane) {
            self.notice = Some("席位受阻，当前线程只读".to_owned());
            return false;
        }
        let Some(list) = self.failed_unsent_by_lane.get_mut(lane) else {
            return false;
        };
        let Some(pos) = list.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        let entry = list.remove(pos);
        if list.is_empty() {
            self.failed_unsent_by_lane.remove(lane);
        }
        self.submit_payload_to_lane(entry.lane, entry.text, entry.attachments, false)
    }

    /// Discards a standalone failed unsent message in `lane`.
    pub fn discard_failed_unsent(&mut self, lane: &LaneId, entry_id: u64) -> bool {
        let Some(list) = self.failed_unsent_by_lane.get_mut(lane) else {
            return false;
        };
        let before = list.len();
        list.retain(|e| e.id != entry_id);
        let removed = list.len() != before;
        if list.is_empty() {
            self.failed_unsent_by_lane.remove(lane);
        }
        if removed {
            self.notice = Some("已放弃未发出的消息".to_owned());
        }
        removed
    }

    /// Returns `true` while any attachment spooling/chunked upload is in progress.
    pub fn has_active_uploads(&self) -> bool {
        !self.active_uploads.is_empty()
    }

    /// Returns a wakeup handle for the earliest spooling upload so UI async tasks can await it.
    pub fn active_upload_wakeup(&self) -> Option<UploadWakeup> {
        self.active_uploads.iter().find_map(|u| match &u.stage {
            UploadStage::Spooling { wakeup, .. } => Some(wakeup.clone()),
            UploadStage::Streaming { .. } => None,
        })
    }

    /// Polls any pending asynchronous transport frames, background G3 attachment uploads, and
    /// write outcomes.
    ///
    /// Caps upload chunks sent per call to [`MAX_UPLOAD_CHUNKS_PER_POLL`] so large attachments
    /// never monopolize a single UI tick.
    ///
    /// Returns `true` if any frame, upload step, or write outcome was processed.
    pub fn poll_events(&mut self) -> bool {
        let mut chunk_budget = MAX_UPLOAD_CHUNKS_PER_POLL;
        let mut progressed = self.advance_uploads(&mut chunk_budget);
        let frames = self.session.drive_to_idle().unwrap_or(0);
        if frames > 0 {
            progressed = true;
        }
        if self.advance_uploads(&mut chunk_budget) {
            progressed = true;
        }
        let outcomes = self.session.take_write_outcomes();
        let had_outcomes = !outcomes.is_empty();
        for outcome in outcomes {
            self.handle_write_outcome(outcome);
        }
        progressed || had_outcomes
    }

    /// Switches to the global `主对话` lane (`console:main`).
    pub fn open_main_chat(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::MainChat;
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        self.switch_active_lane(main_lane);
    }

    /// Opens a project at a specific tab, preloading status or thread items as needed.
    pub fn open_project(&mut self, project_id: ProjectId, tab: ProjectTab) {
        if !self.session.store.projects.contains_key(&project_id) {
            return;
        }
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Project {
            project_id: project_id.clone(),
            tab,
        };
        match tab {
            ProjectTab::Threads => {
                let belongs = self
                    .session
                    .store
                    .threads
                    .get(&self.active_lane)
                    .is_some_and(|t| t.project_id.as_ref() == Some(&project_id));
                if !belongs
                    && let Some(first) = self
                        .session
                        .store
                        .threads_for_project(&project_id)
                        .first()
                        .map(|t| t.id.clone())
                {
                    self.switch_active_lane(first);
                } else {
                    let _ = self.session.load_thread(self.active_lane.clone());
                }
            }
            ProjectTab::Status => {
                let _ = self.session.load_project_status(project_id);
            }
            ProjectTab::Outbox | ProjectTab::Actions => {}
        }
    }

    /// Changes the active tab within the current project.
    pub fn select_project_tab(&mut self, tab: ProjectTab) {
        if let DesktopRoute::Project { project_id, .. } = self.route.clone() {
            self.open_project(project_id, tab);
        }
    }

    /// Selects a thread directly, syncing route and loading timeline/diff/progress.
    pub fn select_thread(&mut self, lane: LaneId) {
        let Some(thread) = self.session.store.threads.get(&lane).cloned() else {
            return;
        };
        self.save_active_draft();
        self.confirming_action = None;
        if let Some(pid) = thread.project_id {
            self.route = DesktopRoute::Project {
                project_id: pid,
                tab: ProjectTab::Threads,
            };
        } else {
            self.route = DesktopRoute::MainChat;
        }
        self.switch_active_lane(lane);
    }

    /// Opens the global `等你 N` route.
    pub fn open_waiting(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Waiting;
    }

    /// Opens the global seat status route.
    pub fn open_seat(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Seat;
    }

    /// Creates a new thread inside the currently active project and focuses it once confirmed.
    pub fn create_thread_in_active_project(&mut self, title: Option<String>) -> Option<LaneId> {
        let project_id = self.active_project_id()?;
        let prev_lane = self.active_lane.clone();
        if let Ok(op_id) = self.session.send_command(Command::ThreadCreate {
            project: Some(project_id),
            title,
            role: None,
            agent: None,
            workdir: None,
        }) {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenCreatedThread);
            self.poll_events();
        }
        if self.active_lane != prev_lane {
            Some(self.active_lane.clone())
        } else {
            None
        }
    }

    /// Submits the current composer draft and any attachments to `active_lane`.
    ///
    /// - Enforces `max_attachment_bytes` up front.
    /// - Spools & incrementally hashes attachments on a background thread (never blocking the UI
    ///   thread), then streams 64 KiB `Command::BlobPut` chunks over the ephemeral non-persistent
    ///   channel (never entering `WriteQueue` or `cache.json`) and only emits `Command::ThreadSend`
    ///   after every attachment receives `WriteResult::BlobStored { complete: true, blob }`.
    /// - On failure, restores into the composer only if the user is still on the same lane with
    ///   an empty composer; otherwise preserves the message + attachments as a standalone unsent
    ///   entry in that thread (Round 4 #3).
    pub fn submit_composer(&mut self) -> bool {
        if !self.can_send_active_lane() {
            self.notice = Some("席位受阻，当前线程只读".to_owned());
            return false;
        }
        let Some(submission) = self.composer.take_submission() else {
            return false;
        };
        let lane = self.active_lane.clone();
        self.session.store.set_draft(lane.clone(), String::new());
        self.draft_attachments.remove(&lane);
        self.submit_payload_to_lane(lane, submission.text, submission.attachments, true)
    }

    fn submit_payload_to_lane(
        &mut self,
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        from_composer: bool,
    ) -> bool {
        let mut sources = Vec::new();
        let mut skipped_empty = 0usize;
        for att in &attachments {
            let effective_len = if let Some(path) = &att.path {
                match std::fs::metadata(path) {
                    Ok(m) => m.len(),
                    Err(err) => {
                        let name = att.name.clone();
                        let msg = format!("无法读取附件「{name}」：{err}");
                        if from_composer {
                            self.restore_into_active_composer_exact(&lane, text, attachments);
                            self.notice = Some(msg);
                        } else {
                            self.record_failed_unsent(lane, text, attachments, msg.clone());
                            self.notice = Some(msg);
                        }
                        return false;
                    }
                }
            } else {
                att.bytes.len() as u64
            };
            if effective_len == 0 {
                skipped_empty += 1;
                continue;
            }
            if effective_len > self.max_attachment_bytes {
                let limit_mb = (self.max_attachment_bytes as f64) / (1024.0 * 1024.0);
                let name = att.name.clone();
                let msg = format!(
                    "附件「{name}」大小 {effective_len} 字节超过上限（{limit_mb:.1} MiB），未发送"
                );
                if from_composer {
                    self.restore_into_active_composer_exact(&lane, text, attachments);
                    self.notice = Some(msg);
                } else {
                    self.record_failed_unsent(lane, text, attachments, msg.clone());
                    self.notice = Some(msg);
                }
                return false;
            }
            if let Some(path) = &att.path {
                sources.push(AttachmentSource::File(path.clone()));
            } else {
                sources.push(AttachmentSource::Bytes(att.bytes.clone()));
            }
        }

        if text.is_empty() && sources.is_empty() {
            let msg = if skipped_empty > 0 {
                "未能读取附件内容，未发送消息".to_owned()
            } else {
                "消息为空，未发送".to_owned()
            };
            if from_composer {
                self.restore_into_active_composer_exact(&lane, text, attachments);
            } else {
                self.record_failed_unsent(lane, text, attachments, msg.clone());
            }
            self.notice = Some(msg);
            return false;
        }

        if sources.is_empty() {
            return self.send_thread_message(lane, text, Vec::new(), attachments, skipped_empty);
        }

        // G3: run 64 KiB file spooling + incremental SHA-256 off the UI thread.
        let max_bytes = self.max_attachment_bytes;
        let count = sources.len();
        let (tx, rx) = mpsc::channel();
        let wakeup = UploadWakeup::new();
        let wake_bg = wakeup.clone();
        std::thread::spawn(move || {
            let mut spooled = Vec::with_capacity(sources.len());
            for src in sources {
                let res = match src {
                    AttachmentSource::File(p) => SpoolWriter::spool_from_path(&p, max_bytes),
                    AttachmentSource::Bytes(b) => SpoolWriter::spool_from_bytes(&b, max_bytes),
                };
                match res {
                    Ok(blob) => spooled.push(blob),
                    Err(err) => {
                        let _ = tx.send(Err(err.to_string()));
                        wake_bg.notify();
                        return;
                    }
                }
            }
            let _ = tx.send(Ok(spooled));
            wake_bg.notify();
        });

        // Keep only lightweight restore metadata (strip large byte vecs if path-backed, keep bytes
        // for clipboard restore only if upload fails).
        self.active_uploads.push(PendingMessageUpload {
            lane,
            text,
            attachments,
            skipped_empty,
            stage: UploadStage::Spooling { rx, wakeup },
        });
        self.notice = Some(format!("正在后台分片上传 {count} 个附件…"));
        true
    }

    fn send_thread_message(
        &mut self,
        lane: LaneId,
        text: String,
        blob_refs: Vec<BlobRef>,
        restore_attachments: Vec<AttachmentMeta>,
        skipped_empty: usize,
    ) -> bool {
        match self.session.send_command(Command::ThreadSend {
            lane: lane.clone(),
            text: text.clone(),
            attachments: blob_refs,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SendMessage {
                        lane,
                        text,
                        attachments: restore_attachments,
                    },
                );
                if skipped_empty > 0 {
                    self.notice = Some(format!("有 {skipped_empty} 个未读取到内容的附件未附带"));
                }
                self.poll_events();
                // If an immediate failure occurred, handle_write_outcome set notice starting with error.message.
                !self.session.last_api_error().is_some_and(|e| {
                    self.notice
                        .as_deref()
                        .is_some_and(|n| n.contains(e.message.as_str()))
                })
            }
            Err(err) => {
                self.handle_failed_submission(
                    &lane,
                    text,
                    restore_attachments,
                    "消息发送失败",
                    err.to_string(),
                );
                false
            }
        }
    }

    /// Triggers a manual patrol run on `project_id` and refreshes its status page on success.
    pub fn trigger_patrol(&mut self, project_id: ProjectId) {
        match self.session.send_command(Command::ProjectPatrolNow {
            project: project_id.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::PatrolProject { project_id });
                self.notice = Some("已提交巡检请求…".to_owned());
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(format!("巡检请求失败：{err}"));
            }
        }
    }

    /// Invokes a project one-click action; asks for confirmation first when `action.confirm == true`.
    pub fn request_action(&mut self, project_id: ProjectId, action_id: ActionId) {
        let needs_confirm = self
            .session
            .store
            .projects
            .get(&project_id)
            .and_then(|p| p.actions.iter().find(|a| a.id == action_id))
            .is_some_and(|a| a.confirm);

        if needs_confirm {
            self.confirming_action = Some((project_id, action_id));
            return;
        }
        self.execute_action_now(project_id, action_id);
    }

    /// Confirms and executes the currently pending `confirm: true` action.
    pub fn confirm_pending_action(&mut self) {
        if let Some((project_id, action_id)) = self.confirming_action.take() {
            self.execute_action_now(project_id, action_id);
        }
    }

    /// Cancels a pending action confirmation prompt.
    pub fn cancel_pending_action(&mut self) {
        self.confirming_action = None;
    }

    /// Adds a local workspace directory as a new project (`Command::ProjectAdd`) bound to the
    /// local machine's node (NEVER the current seat holder, which may be a remote VPS fallback).
    pub fn add_project_directory(&mut self, path: String) -> Option<ProjectId> {
        let before: std::collections::HashSet<ProjectId> =
            self.session.store.projects.keys().cloned().collect();
        let node = self.local_node_id.clone();
        if let Ok(op_id) = self
            .session
            .send_command(Command::ProjectAdd { path, node })
        {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenAddedProject);
            self.poll_events();
        }
        self.active_project_id().filter(|pid| !before.contains(pid))
    }

    /// Currently active project id if on a project route.
    pub fn active_project_id(&self) -> Option<ProjectId> {
        match &self.route {
            DesktopRoute::Project { project_id, .. } => Some(project_id.clone()),
            _ => None,
        }
    }

    /// Currently active [`ProjectView`] if on a project route.
    pub fn active_project(&self) -> Option<&ProjectView> {
        let id = self.active_project_id()?;
        self.session.store.projects.get(&id)
    }

    /// Currently active [`ThreadView`].
    pub fn active_thread(&self) -> Option<&ThreadView> {
        self.session.store.threads.get(&self.active_lane)
    }

    /// Total waiting count for sidebar badge and tray.
    pub fn waiting_count(&self) -> usize {
        self.session.store.waiting_count()
    }

    /// Whether the active lane currently accepts new user messages.
    pub fn can_send_active_lane(&self) -> bool {
        self.session.store.can_send_to_lane(&self.active_lane)
    }

    /// Closes an open tab in the parallel multi-thread strip and focuses a neighbor if needed.
    pub fn close_open_thread(&mut self, lane: &LaneId) {
        self.open_threads.retain(|id| id != lane);
        if &self.active_lane == lane {
            if let Some(next) = self.open_threads.first().cloned() {
                self.select_thread(next);
            } else {
                self.open_main_chat();
            }
        }
    }

    /// Toggles the right-hand Diff inspector panel on the active thread.
    pub fn toggle_diff_panel(&mut self) {
        self.show_diff = !self.show_diff;
        if self.show_diff {
            let _ = self.session.load_diff(self.active_lane.clone());
            self.sync_selected_diff_file();
        }
    }

    /// Opens the Diff inspector focused on a specific file path (or first changed file).
    pub fn open_diff_for_file(&mut self, file: Option<String>) {
        self.show_diff = true;
        let _ = self.session.load_diff(self.active_lane.clone());
        if file.is_some() {
            self.selected_diff_file = file;
        } else {
            self.sync_selected_diff_file();
        }
    }

    /// Toggles `DiffView` between Split and Unified layouts.
    pub fn toggle_diff_mode(&mut self) {
        self.diff_mode = match self.diff_mode {
            DiffViewMode::Split => DiffViewMode::Unified,
            DiffViewMode::Unified => DiffViewMode::Split,
        };
    }

    /// Selects a specific file in the Diff inspector.
    pub fn select_diff_file(&mut self, path: String) {
        self.selected_diff_file = Some(path);
    }

    /// Returns parsed per-file diffs for the active lane.
    pub fn active_lane_diffs(&self) -> Vec<ParsedFileDiff> {
        self.session
            .store
            .diffs_by_lane
            .get(&self.active_lane)
            .map(parse_diff_payload)
            .unwrap_or_default()
    }

    /// Returns the currently selected parsed file diff for `DiffView`.
    pub fn selected_parsed_diff(&self) -> Option<ParsedFileDiff> {
        let diffs = self.active_lane_diffs();
        if let Some(target) = &self.selected_diff_file
            && let Some(found) = diffs.iter().find(|d| &d.path == target)
        {
            return Some(found.clone());
        }
        diffs.into_iter().next()
    }

    /// Toggles the collapsible Progress panel (`Query::Progress`).
    pub fn toggle_progress(&mut self) {
        self.show_progress = !self.show_progress;
        if self.show_progress {
            let _ = self.session.load_progress(self.active_lane.clone());
        }
    }

    /// Toggles expansion of a tool call item in the timeline.
    pub fn toggle_tool_expanded(&mut self, item_id: &ItemId) {
        if !self.expanded_tools.remove(item_id) {
            self.expanded_tools.insert(item_id.clone());
        }
    }

    /// Switches the agent for the active thread only (`None` resets to role default).
    pub fn set_active_thread_agent(&mut self, agent_id: Option<&str>) {
        let agent = agent_id.map(|id| AgentSpec {
            agent: AgentId::from(id),
            model: None,
        });
        match self.session.send_command(Command::ThreadSetAgent {
            lane: self.active_lane.clone(),
            agent,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SetThreadAgent {
                        agent_id: agent_id.map(str::to_owned),
                    },
                );
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Stops the active run on the current thread (`Command::RunStop`).
    pub fn stop_active_run(&mut self) {
        match self.session.send_command(Command::RunStop {
            lane: self.active_lane.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::StopRun);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Resumes an interrupted run on the current thread (`Command::RunResume`).
    pub fn resume_active_run(&mut self) {
        match self.session.send_command(Command::RunResume {
            lane: self.active_lane.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ResumeRun);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Feeds simulated streaming `Delta`/`Snapshot` frames on the active lane through `FakeHub`.
    pub fn simulate_live_stream_on_active_lane(&mut self) {
        let lane = self.active_lane.clone();
        let frames = self
            .session
            .transport
            .hub
            .emit_simulated_stream(&lane, DEMO_STREAM_CHUNKS);
        self.session.transport.push_server_frames(frames);
        let _ = self.session.poll_events();
    }

    /// Hands a local `.html`/`.htm` artifact off to the OS default browser (never embeds HTML).
    ///
    /// Targets with a URL scheme or `://` are routed through [`Self::open_external_url`] so D3's
    /// external URL whitelist always applies (N10). Local paths must be absolute, `.html`/`.htm`,
    /// and exist on disk.
    pub fn open_html_artifact(&mut self, path: &str, spawn_os_process: bool) -> bool {
        if platform::has_url_scheme(path) {
            return self.open_external_url(path, spawn_os_process);
        }
        let p = Path::new(path);
        let target = match platform::validate_html_file_target(p) {
            Ok(t) => t,
            Err(err) => {
                self.notice = Some(err.to_string());
                return false;
            }
        };
        if spawn_os_process {
            if let Err(err) = platform::open_html_file_in_os_browser(p) {
                self.notice = Some(err.to_string());
                return false;
            }
            self.last_opened_html = Some(target.clone());
            self.notice = Some(format!("已交由系统浏览器打开：{target}"));
        } else {
            self.last_opened_html = Some(target.clone());
            self.notice = Some(format!(
                "已交由系统浏览器打开：{target}（测试模式未启动进程）"
            ));
        }
        true
    }

    /// Opens an external URL (`https://`, `http://`, `mailto:`) directly in the OS browser (D3),
    /// rejecting `javascript:`, unauthorized `file:`, and `-` prefixes, and reflecting spawn status.
    pub fn open_external_url(&mut self, url: &str, spawn_os_process: bool) -> bool {
        let target = match platform::validate_opener_target(url) {
            Ok(t) if platform::can_open_in_os_browser(t) => t.to_owned(),
            Ok(_) => {
                self.notice = Some(format!("不允许打开不安全的链接：{url}"));
                return false;
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                return false;
            }
        };
        if spawn_os_process {
            if let Err(err) = platform::open_in_os_browser(&target) {
                self.notice = Some(err.to_string());
                return false;
            }
            self.notice = Some(format!("已用系统浏览器打开：{target}"));
        } else {
            self.notice = Some(format!(
                "已用系统浏览器打开：{target}（测试模式未启动进程）"
            ));
        }
        true
    }

    fn advance_uploads(&mut self, chunk_budget: &mut usize) -> bool {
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
                let _ = self.send_thread_message(
                    ready.lane,
                    ready.text,
                    ready.refs,
                    ready.attachments,
                    ready.skipped_empty,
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

    fn handle_write_outcome(&mut self, outcome: WriteOutcome) {
        let op_id = match &outcome {
            WriteOutcome::Committed { op_id, .. }
            | WriteOutcome::AckedPendingStream { op_id, .. }
            | WriteOutcome::Failed { op_id, .. }
            | WriteOutcome::OutcomeUnknown { op_id, .. } => op_id.clone(),
        };
        let action = self.pending_actions.remove(&op_id);
        match outcome {
            WriteOutcome::Committed { ack, .. } | WriteOutcome::AckedPendingStream { ack, .. } => {
                match (action, ack.result) {
                    (
                        Some(PendingWriteAction::OpenCreatedThread),
                        WriteResult::ThreadCreated { lane },
                    ) => {
                        self.select_thread(lane);
                        self.notice = Some("已新建线程".to_owned());
                    }
                    (
                        Some(PendingWriteAction::OpenActionThread),
                        WriteResult::ActionStarted { lane },
                    ) => {
                        self.select_thread(lane);
                        self.notice = Some("动作已运行，输出已打开".to_owned());
                    }
                    (
                        Some(PendingWriteAction::OpenAddedProject),
                        WriteResult::ProjectAdded { project },
                    ) => {
                        self.open_project(project, ProjectTab::Threads);
                        self.notice = Some("已添加项目".to_owned());
                    }
                    (Some(PendingWriteAction::PatrolProject { project_id }), _) => {
                        let _ = self.session.load_project_status(project_id);
                        self.notice = Some("已完成巡检并刷新状态页".to_owned());
                    }
                    (Some(PendingWriteAction::SetThreadAgent { agent_id }), _) => {
                        self.notice = Some(match agent_id {
                            Some(id) => format!("当前线程已切换 agent 为 {id}"),
                            None => "当前线程已恢复角色默认 agent".to_owned(),
                        });
                    }
                    (Some(PendingWriteAction::StopRun), _) => {
                        self.notice = Some("已发送停止指令".to_owned());
                    }
                    (Some(PendingWriteAction::ResumeRun), _) => {
                        self.notice = Some("已继续当前线程".to_owned());
                    }
                    (Some(PendingWriteAction::SendMessage { .. }), _) => {}
                    _ => {}
                }
            }
            WriteOutcome::Failed { error, .. } => match action {
                Some(PendingWriteAction::SendMessage {
                    lane,
                    text,
                    attachments,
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
                _ => {
                    self.notice = Some(error.message);
                }
            },
            WriteOutcome::OutcomeUnknown { message, .. } => {
                self.notice = Some(message);
            }
        }
    }

    fn load_attachments_into_composer(&mut self, attachments: Vec<AttachmentMeta>) {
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

    fn restore_into_active_composer_exact(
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

    fn record_failed_unsent(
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
    fn handle_failed_submission(
        &mut self,
        lane: &LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        kind_label: &str,
        error: String,
    ) {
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

    fn sync_selected_diff_file(&mut self) {
        let diffs = self.active_lane_diffs();
        let valid = self
            .selected_diff_file
            .as_ref()
            .is_some_and(|sel| diffs.iter().any(|d| &d.path == sel));
        if !valid {
            self.selected_diff_file = diffs.first().map(|d| d.path.clone());
        }
    }

    fn execute_action_now(&mut self, project_id: ProjectId, action_id: ActionId) {
        if let Ok(op_id) = self.session.send_command(Command::ActionRun {
            project: project_id,
            action: action_id,
        }) {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenActionThread);
            self.poll_events();
        }
    }

    fn save_active_draft(&mut self) {
        self.session
            .store
            .set_draft(self.active_lane.clone(), self.composer.draft.clone());
        if self.composer.attachments.is_empty() {
            self.draft_attachments.remove(&self.active_lane);
        } else {
            self.draft_attachments
                .insert(self.active_lane.clone(), self.composer.attachments.clone());
        }
    }

    fn switch_active_lane(&mut self, lane: LaneId) {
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
        self.composer.set_composition(false, "");
        let _ = self.session.load_thread(lane.clone());
        let _ = self.session.load_diff(lane.clone());
        let _ = self.session.load_progress(lane);
        self.sync_selected_diff_file();
    }
}

// ---------------------------------------------------------------- Plain factual display formatters

/// Short factual summary of the main agent seat for the persistent header/sidebar badge.
pub fn format_seat_badge(seat: Option<&SeatView>) -> String {
    let Some(s) = seat else {
        return "席位未知".to_owned();
    };
    let host = s.holder_name.as_deref().unwrap_or("无节点");
    let slot = match s.slot {
        AgentSlot::Primary => "主",
        AgentSlot::Fallback => "兜底",
    };
    match s.phase {
        SeatPhase::Active => format!("{host} · {slot} {}", s.agent.agent),
        SeatPhase::Draining => format!("{host} · 切换中"),
        SeatPhase::Blocked => format!("{host} · 受阻"),
        SeatPhase::Vacant => "无在线节点".to_owned(),
    }
}

pub fn format_patrol_status(status: PatrolStatus) -> &'static str {
    match status {
        PatrolStatus::Never => "未巡检",
        PatrolStatus::Running => "巡检中",
        PatrolStatus::Ok => "正常",
        PatrolStatus::Failed => "失败",
    }
}

pub fn format_thread_status(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Idle => "空闲",
        ThreadStatus::Queued => "排队",
        ThreadStatus::Running => "运行中",
        ThreadStatus::Waiting => "等你",
        ThreadStatus::Interrupted => "已中断",
        ThreadStatus::Archived => "已归档",
    }
}

pub fn format_action_node(sel: &ActionNodeSel) -> String {
    match sel {
        ActionNodeSel::Keyword(ActionNodeKeyword::Seat) => "跟随席位".to_owned(),
        ActionNodeSel::Keyword(ActionNodeKeyword::Any) => "任一在线节点".to_owned(),
        ActionNodeSel::Named(n) => format!("节点 {}", n.node),
    }
}

pub fn format_channel(ch: ChannelKind) -> &'static str {
    match ch {
        ChannelKind::FeishuChat => "飞书群",
        ChannelKind::FeishuDm => "飞书私聊",
        ChannelKind::Email => "邮件",
        ChannelKind::GithubComment => "GitHub 评论",
        ChannelKind::GitlabComment => "GitLab 评论",
    }
}

pub fn format_identity(id: Identity) -> &'static str {
    match id {
        Identity::Owner => "以我名义",
        Identity::Bot => "机器人名义",
    }
}

pub fn format_outbox_status(status: OutboxStatus) -> &'static str {
    match status {
        OutboxStatus::QueuedUnsent => "待确认",
        OutboxStatus::Approved => "已批待发",
        OutboxStatus::Rejected => "已拒绝",
        OutboxStatus::Sending => "发送中",
        OutboxStatus::Sent => "已发出",
        OutboxStatus::Failed => "发送失败",
        OutboxStatus::AwaitingAuth => "等待授权",
        OutboxStatus::Expired => "已过期",
        OutboxStatus::Unknown => "结果不明",
        OutboxStatus::Invalidated => "已失效",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_threads_preserves_per_lane_composer_drafts() {
        let mut app = DesktopAppState::new_connected_demo();
        app.composer.set_draft("主对话未发草稿");
        app.composer.add_attachment_with_bytes(
            "main-note.png".to_owned(),
            "image/png".to_owned(),
            4,
            vec![1, 2, 3, 4],
        );
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectTab::Threads);
        assert!(app.composer.draft.is_empty());
        assert!(app.composer.attachments.is_empty());

        app.composer.set_draft("项目线程草稿");
        app.composer.add_attachment_with_bytes(
            "proj-spec.bin".to_owned(),
            "application/octet-stream".to_owned(),
            3,
            vec![9, 8, 7],
        );
        app.open_main_chat();
        assert_eq!(app.composer.draft, "主对话未发草稿");
        assert_eq!(app.composer.attachments.len(), 1);
        assert_eq!(app.composer.attachments[0].name, "main-note.png");

        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectTab::Threads);
        assert_eq!(app.composer.draft, "项目线程草稿");
        assert_eq!(app.composer.attachments.len(), 1);
        assert_eq!(app.composer.attachments[0].name, "proj-spec.bin");
    }

    #[test]
    fn confirm_action_waits_for_confirmation_before_creating_action_thread() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        app.open_project(pid.clone(), ProjectTab::Actions);

        let before_threads = app.session.store.threads.len();
        app.request_action(pid.clone(), ActionId::from("sync-docs"));
        assert!(app.confirming_action.is_some());
        assert_eq!(app.session.store.threads.len(), before_threads);

        app.confirm_pending_action();
        assert!(app.confirming_action.is_none());
        assert_eq!(app.session.store.threads.len(), before_threads + 1);
        assert_eq!(
            app.route,
            DesktopRoute::Project {
                project_id: pid,
                tab: ProjectTab::Threads
            }
        );
    }

    #[test]
    fn deferred_thread_create_navigates_when_late_reply_arrives() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        app.open_project(pid, ProjectTab::Threads);
        let original_lane = app.active_lane.clone();

        app.session.transport.set_deferred(true);
        assert!(
            app.create_thread_in_active_project(Some("异步新线程".to_owned()))
                .is_none()
        );
        assert_eq!(app.active_lane, original_lane);

        app.session.transport.deliver_all();
        assert!(app.poll_events());
        assert_ne!(app.active_lane, original_lane);
        assert_eq!(
            app.active_thread().and_then(|t| t.title.as_deref()),
            Some("异步新线程")
        );
    }

    #[test]
    fn submit_composer_uploads_real_blob_attachments_and_restores_draft_on_failure() {
        let mut app = DesktopAppState::new_connected_demo();
        let payload = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A];
        app.composer.add_attachment_with_bytes(
            "shot.png".to_owned(),
            "image/png".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..200 {
            app.poll_events();
            if !app.has_active_uploads() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.has_active_uploads());
        let user_item = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .rev()
            .find(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .expect("user item");
        assert_eq!(user_item.attachments.len(), 1);
        assert!(user_item.attachments[0].0.starts_with("blob:"));

        // Simulate hub rejecting ThreadSend while seat is Blocked (bypassing local check by
        // sending before local store receives the Blocked durable update).
        let _ = app.session.transport.hub.set_seat_state(
            SeatPhase::Blocked,
            AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            vec![ut_protocol::api::views::SeatWait::PrimaryAgent],
            Vec::new(),
        );
        app.composer.set_draft("发送失败必须保留的文字");
        assert!(!app.submit_composer());
        assert_eq!(app.composer.draft, "发送失败必须保留的文字");
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("只读")));
    }

    /// Regression N7 + Round 4 #1: a >= 4 MiB file attachment MUST spool & hash off the UI thread,
    /// NEVER enter `WriteQueue` or `cache.json`, bound the chunks advanced per `poll_events()` call
    /// (verified deterministically with zero flaky wall-clock thresholds), and only emit `ThreadSend`
    /// after `WriteResult::BlobStored { complete: true }`.
    #[test]
    fn large_4mib_attachment_streams_off_ui_thread_never_bloats_cache_and_waits_for_complete_n7() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let cache = crate::store::HubCacheStore::new(dir.path().join("cache"));
        let transport = FakeHubTransport::demo();
        let hub_id = transport.hub.hub_id.clone();
        let profile = crate::connection::HubProfile {
            hub_id: hub_id.clone(),
            label: "N7 测试主".to_owned(),
            kind: crate::HubProfileKind::LocalSelfHosted,
            endpoint: crate::connection::HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let mut session = ClientSession::new(
            profile,
            crate::session::default_desktop_version(),
            transport,
            Some(cache.clone()),
        );
        session.connect_and_bootstrap().expect("connect");

        let mut app = DesktopAppState::new_connected_demo();
        app.session = session;
        app.active_lane = LaneId::from("console:main");

        // Write a real 4 MiB + 321 bytes file on disk (65 x 64 KiB chunks).
        let file_path = dir.path().join("large-4mib.bin");
        let total_size = 4 * 1024 * 1024 + 321;
        let raw: Vec<u8> = (0..total_size).map(|i| (i % 251) as u8).collect();
        std::fs::write(&file_path, &raw).expect("write 4 MiB file");

        app.composer.add_attachment_from_path(
            "large-4mib.bin".to_owned(),
            "application/octet-stream".to_owned(),
            file_path,
        );
        app.composer.set_draft("请查收 4 MiB 日志包");

        // Enable deferred transport so we deterministically verify off-UI-thread spooling and
        // per-poll chunk pacing without any machine-speed / wall-clock assertions.
        app.session.transport.set_deferred(true);
        assert!(app.submit_composer());
        assert!(app.has_active_uploads());
        // Spooling happens on a background thread, so zero BlobPut frames were sent synchronously.
        assert_eq!(app.session.transport.pending_outbound_count(), 0);

        // Wait for the background spool thread to finish and enqueue chunk 1 only.
        for _ in 0..20_000 {
            app.poll_events();
            if app.session.transport.pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            app.session.transport.pending_outbound_count(),
            1,
            "first poll after spool must enqueue only chunk 1, never all 65 chunks"
        );
        assert!(app.session.transport.hub.blobs.is_empty());

        // Deliver chunk 1 (complete=false) -> poll advances only to chunk 2; blob still incomplete.
        assert!(app.session.transport.deliver_next());
        assert!(app.poll_events());
        assert!(app.has_active_uploads());
        assert_eq!(app.session.transport.pending_outbound_count(), 1);
        assert!(app.session.transport.hub.blobs.is_empty());

        // Deliver chunk 2 and switch to immediate delivery to verify the per-poll chunk budget
        // (`MAX_UPLOAD_CHUNKS_PER_POLL`): remaining 63 chunks MUST span multiple poll_events() calls.
        assert!(app.session.transport.deliver_next());
        app.session.transport.set_deferred(false);
        let mut streaming_polls = 0usize;
        while app.has_active_uploads() {
            assert!(
                streaming_polls < 1000,
                "4 MiB streaming did not finish within 1000 bounded polls"
            );
            assert!(app.poll_events());
            streaming_polls += 1;
        }
        // Remaining 63 chunks / MAX_UPLOAD_CHUNKS_PER_POLL (4) requires at least 16 polls.
        let expected_min_polls = 63usize.div_ceil(MAX_UPLOAD_CHUNKS_PER_POLL);
        assert!(
            streaming_polls >= expected_min_polls,
            "single poll_events() exceeded per-poll chunk budget: finished 63 chunks in {streaming_polls} polls (expected >= {expected_min_polls})"
        );

        // Verify FakeHub received the exact 4 MiB blob and ThreadSend carries its BlobRef.
        assert_eq!(app.session.transport.hub.blobs.len(), 1);
        let (stored_sha, stored_bytes) = app
            .session
            .transport
            .hub
            .blobs
            .iter()
            .next()
            .expect("blob stored");
        assert_eq!(stored_bytes.len(), total_size);
        let user_item = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .rev()
            .find(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .expect("user item");
        assert_eq!(
            user_item.attachments,
            vec![BlobRef(format!("blob:{stored_sha}"))]
        );

        // Verify cache.json NEVER stored attachment chunks or BlobPut entries.
        let cache_path = cache.cache_path(&hub_id).expect("cache path");
        let cache_bytes = std::fs::read(&cache_path).expect("read cache.json");
        assert!(
            cache_bytes.len() < 256 * 1024,
            "cache.json unexpectedly bloated to {} bytes",
            cache_bytes.len()
        );
        let cache_text = String::from_utf8_lossy(&cache_bytes);
        assert!(!cache_text.contains("blob_put"));
    }

    /// Regression N7: deferred multi-chunk upload must NOT send ThreadSend until `complete: true`,
    /// and oversized attachments are rejected up front without losing draft text.
    #[test]
    fn deferred_blob_upload_waits_for_complete_and_enforces_size_limit_n7() {
        let mut app = DesktopAppState::new_connected_demo();
        app.max_attachment_bytes = 256 * 1024;

        // 1. Oversized attachment is rejected immediately while preserving composer draft.
        app.composer.set_draft("超限附件草稿");
        app.composer.add_attachment_with_bytes(
            "too-big.bin".to_owned(),
            "application/octet-stream".to_owned(),
            300 * 1024,
            vec![0x11; 300 * 1024],
        );
        assert!(!app.submit_composer());
        assert_eq!(app.composer.draft, "超限附件草稿");
        assert_eq!(app.composer.attachments.len(), 1);
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("上限")));
        app.composer.attachments.clear();

        // 2. Multi-chunk deferred upload (150 KiB = 3 chunks): ThreadSend only fires after chunk 3.
        app.session.transport.set_deferred(true);
        let payload = vec![0x5Au8; 150 * 1024];
        app.composer.set_draft("分片上传测试");
        app.composer.add_attachment_with_bytes(
            "parted.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        // Wait for background spooling thread to finish and enqueue chunk 1.
        for _ in 0..200 {
            app.poll_events();
            if app.session.transport.pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let user_count_before = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .count();

        // Chunk 1 -> complete == false -> ThreadSend NOT sent yet.
        assert!(app.session.transport.deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
                .count(),
            user_count_before
        );

        // Chunk 2 -> complete == false -> still waiting.
        assert!(app.session.transport.deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());

        // Chunk 3 -> complete == true -> ThreadSend enqueued and delivered.
        assert!(app.session.transport.deliver_next());
        app.poll_events();
        assert!(!app.has_active_uploads());
        assert!(app.session.transport.deliver_all() >= 1);
        app.poll_events();
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
                .count(),
            user_count_before + 1
        );
    }

    #[test]
    fn add_project_directory_registers_local_node_not_remote_seat_holder() {
        let mut app = DesktopAppState::new_connected_demo();
        // Move seat to VPS fallback; adding a local directory must still bind to local Mac node.
        let frames = app.session.transport.hub.set_seat_state(
            SeatPhase::Active,
            AgentSlot::Fallback,
            Some(("node-vps-fallback", "VPS 兜底节点", false)),
            None,
            Vec::new(),
            Vec::new(),
        );
        app.session.transport.push_server_frames(frames);
        app.poll_events();
        assert_eq!(
            app.session
                .store
                .seat
                .as_ref()
                .and_then(|s| s.holder.as_ref()),
            Some(&DeviceId::from("node-vps-fallback"))
        );

        let added = app
            .add_project_directory("/Users/demo/local-project".to_owned())
            .expect("project added");
        let proj = &app.session.store.projects[&added];
        assert_eq!(
            proj.dirs[0].node.as_ref(),
            Some(&DeviceId::from("node-mac-main"))
        );
    }

    /// Regression Round 3 #2: disconnecting mid-upload while a `BlobPut` chunk is in flight MUST
    /// fail the in-flight chunk, clear `pending_blob_puts`, restore composer text + attachments,
    /// and never emit `ThreadSend` or leave the upload stuck forever.
    #[test]
    fn upload_disconnect_mid_stream_fails_in_flight_chunks_and_restores_composer() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session.transport.set_deferred(true);

        let payload = vec![0x7Bu8; 150 * 1024]; // 3 x 64 KiB chunks
        app.composer.set_draft("断线后必须恢复的消息正文");
        app.composer.add_attachment_with_bytes(
            "report.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        let user_count_before = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .count();

        assert!(app.submit_composer());
        // Wait for background spooling to enqueue chunk 1.
        for _ in 0..200 {
            app.poll_events();
            if app.session.transport.pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Deliver chunk 1 (complete=false) -> app sends chunk 2 which stays in-flight.
        assert!(app.session.transport.deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Disconnect while chunk 2 is in flight -> pending_blob_puts cleared & failure emitted.
        app.session.on_disconnected("网络中断");
        assert_eq!(app.session.pending_blob_put_count(), 0);

        // Next poll_events() processes failure, clears active_uploads, and restores composer!
        assert!(app.poll_events());
        assert!(!app.has_active_uploads());
        assert_eq!(app.composer.draft, "断线后必须恢复的消息正文");
        assert_eq!(app.composer.attachments.len(), 1);
        assert_eq!(app.composer.attachments[0].name, "report.bin");
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("附件上传失败") && n.contains("网络中断")),
            "unexpected notice: {:?}",
            app.notice
        );
        // No ThreadSend was emitted or queued.
        assert_eq!(app.session.write_queue.active_count(), 0);
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
                .count(),
            user_count_before
        );
    }

    #[test]
    fn trigger_patrol_failure_reports_error_instead_of_claiming_success() {
        let mut app = DesktopAppState::new_connected_demo();
        app.trigger_patrol(ProjectId::from("proj-does-not-exist"));
        let notice = app.notice.as_deref().unwrap_or("");
        assert!(notice.contains("失败"), "unexpected notice: {notice}");
        assert!(!notice.contains("已完成巡检"));
        assert!(
            app.session.write_queue.entries().is_empty(),
            "entityless patrol failure must be dequeued immediately after notice"
        );
    }

    /// Regression Round 4 #3 (case 1: switch away then disconnect): if the user switches to
    /// another thread before an in-flight upload fails, the failed message + attachments MUST be
    /// preserved as a standalone「未发出」entry in the original thread (with one-click retry and
    /// discard), NEVER overwriting the active thread's composer or falsely claiming composer restore.
    #[test]
    fn upload_disconnect_after_switching_lane_keeps_unsent_entry_without_corrupting_active_composer()
     {
        let mut app = DesktopAppState::new_connected_demo();
        let lane_a = LaneId::from("console:main");
        app.session.transport.set_deferred(true);

        let payload = vec![0x33u8; 150 * 1024];
        app.composer.set_draft("线程A带附件消息");
        app.composer.add_attachment_with_bytes(
            "lane-a.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..2000 {
            app.poll_events();
            if app.session.transport.pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // User switches away to a project thread and types an unrelated draft there.
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectTab::Threads);
        let lane_b = app.active_lane.clone();
        assert_ne!(lane_a, lane_b);
        app.composer.set_draft("线程B的新输入");

        // Disconnect mid-upload!
        app.session.on_disconnected("切走后断线");
        assert!(app.poll_events());
        assert!(!app.has_active_uploads());

        // Active lane B composer is completely untouched.
        assert_eq!(app.active_lane, lane_b);
        assert_eq!(app.composer.draft, "线程B的新输入");
        assert!(app.composer.attachments.is_empty());

        // Lane A's own draft was NOT overwritten; instead a standalone「未发出」entry holds text + attachment.
        assert!(app.session.store.draft_for_lane(&lane_a).is_empty());
        let unsent = app.failed_unsent_for_lane(&lane_a);
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].text, "线程A带附件消息");
        assert_eq!(unsent[0].attachments.len(), 1);
        assert_eq!(unsent[0].attachments[0].name, "lane-a.bin");
        let entry_id = unsent[0].id;

        // Notice accurately states「未发出」instead of falsely claiming composer restore.
        let notice = app.notice.as_deref().unwrap_or("");
        assert!(notice.contains("未发出"), "unexpected notice: {notice}");
        assert!(!notice.contains("已恢复到当前输入框"));

        // Reconnect and one-click retry the unsent entry -> succeeds and leaves lane B composer untouched.
        app.session.transport.set_deferred(false);
        app.session.connect_and_bootstrap().expect("reconnect");
        assert!(app.retry_failed_unsent(&lane_a, entry_id));
        assert!(app.failed_unsent_for_lane(&lane_a).is_empty());
        for _ in 0..2000 {
            app.poll_events();
            if !app.has_active_uploads() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!app.has_active_uploads());
        assert_eq!(app.composer.draft, "线程B的新输入");
        let sent_item = app
            .session
            .store
            .items_for_lane(&lane_a)
            .iter()
            .rev()
            .find(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .expect("retried user item");
        assert_eq!(sent_item.text.as_deref(), Some("线程A带附件消息"));
        assert_eq!(sent_item.attachments.len(), 1);
    }

    /// Regression Round 4 #3 (case 2: type next message then disconnect): if the user starts typing
    /// a new message in the same thread before the previous upload fails, the failed attachment MUST
    /// NEVER be attached to the new draft; it becomes a standalone「未发出」entry that can be
    /// retried or discarded independently.
    #[test]
    fn upload_disconnect_after_typing_next_message_keeps_unsent_entry_without_mixing() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = LaneId::from("console:main");
        app.session.transport.set_deferred(true);

        let payload = vec![0x44u8; 150 * 1024];
        app.composer.set_draft("第一条带附件消息");
        app.composer.add_attachment_with_bytes(
            "first-only.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..2000 {
            app.poll_events();
            if app.session.transport.pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        // Stay on the same lane and start typing a second message (no attachments).
        app.composer.set_draft("第二条纯文字消息");

        // Disconnect mid-upload!
        app.session.on_disconnected("输入下一条后断线");
        assert!(app.poll_events());
        assert!(!app.has_active_uploads());

        // Second message in composer MUST remain untouched with ZERO mixed-in attachments!
        assert_eq!(app.composer.draft, "第二条纯文字消息");
        assert!(
            app.composer.attachments.is_empty(),
            "failed attachment from first message must NEVER mix into second message"
        );

        // First message + attachment is preserved as a standalone「未发出」entry.
        let unsent = app.failed_unsent_for_lane(&lane);
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].text, "第一条带附件消息");
        assert_eq!(unsent[0].attachments.len(), 1);
        assert_eq!(unsent[0].attachments[0].name, "first-only.bin");
        let entry_id = unsent[0].id;

        let notice = app.notice.as_deref().unwrap_or("");
        assert!(notice.contains("未发出"), "unexpected notice: {notice}");
        assert!(!notice.contains("已恢复到当前输入框"));

        // Discard works cleanly without touching the second message.
        assert!(app.discard_failed_unsent(&lane, entry_id));
        assert!(app.failed_unsent_for_lane(&lane).is_empty());
        assert_eq!(app.composer.draft, "第二条纯文字消息");
    }

    /// Regression Round 4 #6: the connection-state fallback in `advance_uploads` MUST NOT treat
    /// `HubFrame::Reset` (`Bootstrapping`) as a disconnect, AND MUST fire on `Reconnecting` or
    /// terminal `Refused` even when `session.on_disconnected()` was not invoked (deleting the
    /// fallback block makes part 2 of this test fail).
    #[test]
    fn upload_fallback_survives_reset_and_fires_on_terminal_refusal_without_disconnect_r4_6() {
        use ut_protocol::api::HubFrame;
        use ut_protocol::api::types::{HandshakeRefusal, RefusalReason};

        // Part 1: HubFrame::Reset (Connected -> Bootstrapping) must NOT abort an in-flight upload.
        let mut app = DesktopAppState::new_connected_demo();
        app.session.transport.set_deferred(true);
        let payload = vec![0x61u8; 100 * 1024]; // 2 chunks
        app.composer.set_draft("Reset 后应继续上传");
        app.composer.add_attachment_with_bytes(
            "survive-reset.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..2000 {
            app.poll_events();
            if app.session.transport.pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Hub sends Reset -> connection enters Bootstrapping (NOT connected, NOT reconnecting/terminal).
        app.session
            .transport
            .push_server_frames(vec![HubFrame::Reset]);
        app.poll_events();
        assert!(matches!(
            app.session.connection.state(),
            ConnectionState::Bootstrapping { .. }
        ));
        assert!(
            app.has_active_uploads(),
            "Reset resync (Bootstrapping) must NOT falsely abort an active upload"
        );
        assert!(app.composer.draft.is_empty());

        // Deliver Bootstrap + remaining upload chunks -> completes cleanly!
        app.session.transport.set_deferred(false);
        app.session.transport.deliver_all();
        for _ in 0..2000 {
            app.poll_events();
            if !app.has_active_uploads() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!app.has_active_uploads());
        assert_eq!(app.session.transport.hub.blobs.len(), 1);

        // Part 2 (mutation guard): Hub sends Refused(DeviceRevoked) mid-upload WITHOUT calling
        // `session.on_disconnected()`, so `blob_put_outcomes` is empty. Only the connection-state
        // fallback in `advance_uploads` can fail & exit this upload!
        let mut app2 = DesktopAppState::new_connected_demo();
        app2.session.transport.set_deferred(true);
        let payload2 = vec![0x62u8; 100 * 1024];
        app2.composer.set_draft("终态兜底必须触发");
        app2.composer.add_attachment_with_bytes(
            "refused-mid.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload2.len() as u64,
            payload2,
        );
        assert!(app2.submit_composer());
        for _ in 0..2000 {
            app2.poll_events();
            if app2.session.transport.pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app2.session.pending_blob_put_count(), 1);

        app2.session
            .transport
            .push_server_frames(vec![HubFrame::Refused(HandshakeRefusal {
                reason: RefusalReason::DeviceRevoked,
                message: "设备已吊销".to_owned(),
            })]);
        app2.poll_events();
        assert!(app2.session.connection.state().is_terminal());
        assert!(
            !app2.has_active_uploads(),
            "connection-state fallback must abort active upload on terminal Refused even without BlobPutOutcome"
        );
        assert_eq!(app2.composer.draft, "终态兜底必须触发");
        assert_eq!(app2.composer.attachments.len(), 1);
    }

    #[test]
    fn external_url_and_html_openers_enforce_d3_rules_and_reject_leading_dash() {
        let mut app = DesktopAppState::new_connected_demo();
        assert!(app.open_external_url("https://example.invalid/docs", false));
        assert!(!app.open_external_url("javascript:alert(1)", false));
        assert!(!app.open_external_url("file:///etc/passwd", false));
        assert!(!app.open_external_url("-a https://example.invalid", false));

        assert!(!app.open_html_artifact("-evil.html", false));
        assert!(!app.open_html_artifact("file:///tmp/x.html", false));
        assert!(!app.open_html_artifact("smb://evil.invalid/a.html", false));
        assert!(!app.open_html_artifact("relative/audit.html", false));
        assert!(!app.open_html_artifact("/nonexistent/audit.html", false));
        // Scheme URL with https:// routes through external URL D3 whitelist cleanly.
        assert!(app.open_html_artifact("https://example.invalid/audit.html", false));

        // Real existing absolute .html file passes local validation.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let real_html = dir.path().join("audit.html");
        std::fs::write(&real_html, "<html><body>ok</body></html>").expect("write html");
        let real_path = real_html.display().to_string();
        assert!(app.open_html_artifact(&real_path, false));
        assert_eq!(app.last_opened_html.as_deref(), Some(real_path.as_str()));
    }
}
