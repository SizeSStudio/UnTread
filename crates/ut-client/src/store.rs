//! UI-independent client data store, waiting aggregation, and G5 `hub_id`-isolated cache
//! (`docs/tech/12-rust-migration.md` §5.1, §7.2 G5, `v030/README.md` Q7).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use ut_protocol::api::policy;
use ut_protocol::api::stream::{Beat, Change, Delta, Durable, Snapshot};
use ut_protocol::api::types::{
    ApprovalId, ClientOpId, DeviceId, HubId, ItemId, LaneId, OutboxId, ProjectId, ReviewId, RunId,
    Seq, TaskId, TsMs,
};
use ut_protocol::api::views::{
    ApprovalStatus, ApprovalView, DeviceView, DiffPayload, EntityKind, EntityView, HubInfo,
    HubStatus, InputStatus, InputView, ItemKind, ItemStatus, NodeView, OutboxView, ProgressView,
    ProjectStatusPage, ProjectView, ReviewView, RolesView, RunStatus, RunView, SeatPhase, SeatView,
    TaskView, ThreadKind, ThreadStatus, ThreadView, TimelineItem, WaitingKind, WaitingView,
};
use ut_protocol::api::{Bootstrap, QueryResult};

use crate::write_queue::WriteQueue;

pub(crate) fn waiting_outbox_id(
    item: &WaitingView,
    approvals: &BTreeMap<ApprovalId, ApprovalView>,
) -> Option<OutboxId> {
    match item.target.entity {
        EntityKind::Outbox => Some(OutboxId(item.target.id.clone())),
        EntityKind::Approval => approvals
            .get(&ApprovalId(item.target.id.clone()))
            .and_then(|approval| approval.outbox_id.clone()),
        _ => None,
    }
}

// A missing delivery receipt may outlive the approval that originally listed the message.
pub(crate) fn unlisted_failures<'a>(
    waiting: &'a BTreeMap<String, WaitingView>,
    approvals: &'a BTreeMap<ApprovalId, ApprovalView>,
    outbox: &'a BTreeMap<OutboxId, OutboxView>,
) -> impl Iterator<Item = &'a OutboxView> {
    use ut_protocol::api::views::OutboxStatus;
    let mut listed = None;
    outbox.values().filter(move |o| {
        matches!(o.status, OutboxStatus::Failed | OutboxStatus::Unknown)
            && !listed
                .get_or_insert_with(|| {
                    waiting
                        .values()
                        .filter_map(|w| waiting_outbox_id(w, approvals))
                        .collect::<HashSet<_>>()
                })
                .contains(&o.id)
    })
}

/// Result of applying a streaming [`Delta`] frame to [`ClientStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaApplyOutcome {
    Applied,
    /// `chunk_seq` was not `last + 1`; dropped so the caller waits for a full [`Snapshot`].
    GapDropped,
    /// Target item is not yet in the store; caller should wait for `Snapshot` or `Durable`.
    UnknownItem,
}

/// Waiting items grouped by user-facing bucket (server computes each [`WaitingView`] per Q7;
/// `ut-client` sorts by `rank DESC, since ASC` and groups for UI rendering).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WaitingGroups<'a> {
    /// Approvals (`Approval`) and outbox confirmations (`OutboxConfirm`, `AwaitingAuth`).
    pub approvals_and_outbox: Vec<&'a WaitingView>,
    /// Agent questions (`Ask`) and permission/glance prompts (`Glance`).
    pub asks_and_glances: Vec<&'a WaitingView>,
    /// Fallback review verdicts (`ReviewVerdict`) and not-yet-installed fixes (`NotInstalled`).
    pub reviews_and_deliveries: Vec<&'a WaitingView>,
    /// Seat alerts (`SeatAlert`) and stalled tasks (`NeedsYou`).
    pub seat_and_tasks: Vec<&'a WaitingView>,
}

/// Serializable per-`hub_id` cache saved to disk (G5: strictly isolated per hub).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubCacheSnapshot {
    pub hub_id: HubId,
    pub last_seq: Seq,
    #[serde(default)]
    pub drafts: BTreeMap<LaneId, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_thread_id: Option<LaneId>,
    pub write_queue: WriteQueue,
    /// UI follow-ups for writes whose replies have not arrived yet. Kept in the cache so a
    /// restart can explain or safely resume a one-click flow instead of silently losing intent.
    #[serde(default)]
    pub pending_actions: Vec<PendingActionSnapshot>,
    /// Per-lane last-read activity timestamp (Unix ms), isolated per hub (G5).
    #[serde(default)]
    pub thread_read_at: BTreeMap<LaneId, TsMs>,
    /// Lanes that received a new reply or finished running while not being viewed.
    #[serde(default)]
    pub unread_threads: BTreeSet<LaneId>,
}

/// Persisted intent attached to a queued write. The server remains authoritative: the client
/// revalidates the current entity version, hash, and approval state before resuming it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingActionSnapshot {
    pub op_id: String,
    pub kind: PendingActionKind,
    pub created_at: TsMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingActionKind {
    OneClickSend {
        outbox_id: OutboxId,
        draft_version: u32,
        content_hash: String,
        approval_id: ApprovalId,
    },
    AutoApprove {
        approval_id: ApprovalId,
        draft_version: u32,
    },
}

impl PendingActionSnapshot {
    pub fn op_id(&self) -> ClientOpId {
        ClientOpId(self.op_id.clone())
    }
}

/// Errors loading or saving the G5 `hub_id`-isolated cache.
#[derive(Debug, Error)]
pub enum CacheError {
    #[error("缓存读写失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("缓存序列化失败：{0}")]
    Json(#[from] serde_json::Error),
    #[error("缓存 hub_id 不匹配（期望 {expected}，读到 {actual}）")]
    HubIdMismatch { expected: HubId, actual: HubId },
    #[error("非法的 hub_id（期望 32 位小写十六进制）：{0}")]
    InvalidHubId(HubId),
}

/// Validates that `raw` is a canonical 32-character lowercase hexadecimal `hub_id` (G5).
pub fn is_valid_hub_id(raw: &str) -> bool {
    raw.len() == 32 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Filesystem cache isolated under `<root>/hubs/<hub_id>/cache.json` (12 §7.2 G5).
#[derive(Debug, Clone)]
pub struct HubCacheStore {
    root: PathBuf,
}

impl HubCacheStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Directory dedicated exclusively to `hub_id` (validated 32-char lowercase hex used verbatim).
    pub fn hub_dir(&self, hub_id: &HubId) -> Result<PathBuf, CacheError> {
        if !is_valid_hub_id(&hub_id.0) {
            return Err(CacheError::InvalidHubId(hub_id.clone()));
        }
        Ok(self.root.join("hubs").join(&hub_id.0))
    }

    /// Cache file path for `hub_id`.
    pub fn cache_path(&self, hub_id: &HubId) -> Result<PathBuf, CacheError> {
        Ok(self.hub_dir(hub_id)?.join("cache.json"))
    }

    /// Loads `hub_id`'s cached drafts, cursor, and pending writes, rejecting any hub mismatch.
    pub fn load(&self, hub_id: &HubId) -> Result<Option<HubCacheSnapshot>, CacheError> {
        let path = self.cache_path(hub_id)?;
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        let snapshot: HubCacheSnapshot = serde_json::from_str(&raw)?;
        if &snapshot.hub_id != hub_id {
            return Err(CacheError::HubIdMismatch {
                expected: hub_id.clone(),
                actual: snapshot.hub_id,
            });
        }
        Ok(Some(snapshot))
    }

    /// Atomically persists `snapshot` under its own owner-only `hub_id` directory (`0700` / `0600`).
    pub fn save(&self, snapshot: &HubCacheSnapshot) -> Result<(), CacheError> {
        use std::io::Write as _;
        let dir = self.hub_dir(&snapshot.hub_id)?;
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let owner_dir = fs::Permissions::from_mode(0o700);
            let _ = fs::set_permissions(&self.root, owner_dir.clone());
            fs::set_permissions(&dir, owner_dir)?;
        }
        let path = dir.join("cache.json");
        let bytes = serde_json::to_vec_pretty(snapshot)?;
        // NamedTempFile is created 0600 on unix.
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path).map_err(|e| e.error)?;
        Ok(())
    }

    /// Deletes the isolated cache directory for `hub_id` (e.g. on unpair).
    pub fn remove(&self, hub_id: &HubId) -> Result<(), CacheError> {
        let dir = self.hub_dir(hub_id)?;
        if dir.exists() {
            fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    /// Returns the base directory managed by this store.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Latest-wins background writer for [`HubCacheStore`] that coalesces bursts off the UI thread
/// so `sync_all()` (`fsync`) never stalls frame rendering, while supporting immediate synchronous
/// flush (`flush_now`) and cancellation (`cancel_and_stop`) on unpair/shutdown.
pub struct AsyncCacheWriter {
    shared: std::sync::Arc<(std::sync::Mutex<CacheWriterState>, std::sync::Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct CacheWriterState {
    pending: Option<HubCacheSnapshot>,
    pending_version: u64,
    flushed_version: u64,
    immediate: bool,
    stopped: bool,
    last_error: Option<String>,
}

const CACHE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(1_500);

impl AsyncCacheWriter {
    /// Spawns a single background persistence thread bound to `store`.
    pub fn new(store: HubCacheStore) -> Self {
        let shared = std::sync::Arc::new((
            std::sync::Mutex::new(CacheWriterState {
                pending: None,
                pending_version: 0,
                flushed_version: 0,
                immediate: false,
                stopped: false,
                last_error: None,
            }),
            std::sync::Condvar::new(),
        ));
        let worker_shared = std::sync::Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("ut-cache-writer".to_owned())
            .spawn(move || {
                let (lock, cv) = &*worker_shared;
                loop {
                    let (snap, target_ver) = {
                        let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
                        while st.pending.is_none() && !st.stopped {
                            st = cv.wait(st).unwrap_or_else(|p| p.into_inner());
                        }
                        if st.pending.is_none() && st.stopped {
                            break;
                        }
                        // Coalesce bursty incoming frames unless an immediate flush or shutdown was requested.
                        if !st.immediate && !st.stopped {
                            let deadline = std::time::Instant::now() + CACHE_DEBOUNCE;
                            while !st.immediate && !st.stopped {
                                let now = std::time::Instant::now();
                                if now >= deadline {
                                    break;
                                }
                                let (guard, _) = cv
                                    .wait_timeout(st, deadline.saturating_duration_since(now))
                                    .unwrap_or_else(|p| p.into_inner());
                                st = guard;
                            }
                        }
                        let Some(snap) = st.pending.take() else {
                            if st.stopped {
                                break;
                            }
                            continue;
                        };
                        st.immediate = false;
                        (snap, st.pending_version)
                    };
                    let err = store.save(&snap).err().map(|e| e.to_string());
                    let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
                    st.flushed_version = st.flushed_version.max(target_ver);
                    st.last_error = err;
                    cv.notify_all();
                    if st.stopped && st.pending.is_none() {
                        break;
                    }
                }
            })
            .ok();
        Self { shared, handle }
    }

    /// Enqueues `snapshot` for debounced background persistence without blocking the caller.
    pub fn schedule(&self, snapshot: HubCacheSnapshot) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
        if st.stopped {
            return;
        }
        st.pending_version = st.pending_version.wrapping_add(1);
        st.pending = Some(snapshot);
        cv.notify_all();
    }

    /// Persists `snapshot` immediately on the background thread and waits for completion.
    pub fn flush_now(&self, snapshot: HubCacheSnapshot) -> Option<String> {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
        if st.stopped {
            return st.last_error.clone();
        }
        st.pending_version = st.pending_version.wrapping_add(1);
        let target = st.pending_version;
        st.pending = Some(snapshot);
        st.immediate = true;
        cv.notify_all();
        while st.flushed_version < target && !st.stopped {
            st = cv.wait(st).unwrap_or_else(|p| p.into_inner());
        }
        st.last_error.clone()
    }

    /// Drops any unsaved snapshot and stops the writer thread so a directory wipe cannot race it.
    pub fn cancel_and_stop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
            st.pending = None;
            st.stopped = true;
            st.immediate = true;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    /// Returns the most recent background persistence error, if any.
    pub fn last_error(&self) -> Option<String> {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|p| p.into_inner())
            .last_error
            .clone()
    }
}

impl Drop for AsyncCacheWriter {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
            st.stopped = true;
            st.immediate = true;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Complete UI-independent `/api/v1` client state synchronized with one `hub_id`.
#[derive(Debug, Clone)]
pub struct ClientStore {
    pub hub_id: HubId,
    pub hub_info: Option<HubInfo>,
    pub last_seq: Seq,
    pub projects: BTreeMap<ProjectId, ProjectView>,
    pub threads: BTreeMap<LaneId, ThreadView>,
    pub runs: BTreeMap<RunId, RunView>,
    pub items_by_lane: BTreeMap<LaneId, Vec<TimelineItem>>,
    pub inputs_by_lane: BTreeMap<LaneId, Vec<InputView>>,
    pub approvals: BTreeMap<ApprovalId, ApprovalView>,
    pub outbox: BTreeMap<OutboxId, OutboxView>,
    pub tasks: BTreeMap<TaskId, TaskView>,
    pub reviews: BTreeMap<ReviewId, ReviewView>,
    pub progress_by_lane: BTreeMap<LaneId, ProgressView>,
    pub status_pages: BTreeMap<ProjectId, ProjectStatusPage>,
    pub diffs_by_lane: BTreeMap<LaneId, DiffPayload>,
    pub waiting: BTreeMap<String, WaitingView>,
    pub seat: Option<SeatView>,
    pub devices: BTreeMap<DeviceId, DeviceView>,
    pub nodes: BTreeMap<DeviceId, NodeView>,
    pub roles: Option<RolesView>,
    pub hub_status: Option<HubStatus>,
    /// Per-lane composer draft text isolated by `hub_id` (G5).
    pub drafts: BTreeMap<LaneId, String>,
    /// Per-lane last-read timestamp (Unix ms), persisted per hub so unread replies survive restarts.
    pub thread_read_at: BTreeMap<LaneId, TsMs>,
    /// Lanes currently marked as having unread replies / completed turns.
    pub unread_threads: BTreeSet<LaneId>,
    /// Lanes that received an assistant/notice item or finished a run since the last UI reconciliation.
    pending_reply_lanes: BTreeSet<LaneId>,
    /// Lanes explicitly stopped by the user (`RunStatus::Stopped`), so a trailing `Thread(Idle)`
    /// update does not falsely mark a user-cancelled turn as an unread reply.
    stopped_lanes: HashSet<LaneId>,
    stream_chunk_seq: HashMap<ItemId, u32>,
    /// `in:<id>` items built locally from an `input` preview or a resolved optimistic bubble;
    /// the hub's own item for the same id replaces them.
    input_fallbacks: HashSet<ItemId>,
}

/// Id prefix of a not-yet-acknowledged owner message ([`ClientStore::insert_optimistic_user_item`]).
pub const OPTIMISTIC_ITEM_PREFIX: &str = "optimistic:";

impl ClientStore {
    /// Creates an empty store bound to `hub_id`.
    pub fn new(hub_id: HubId) -> Self {
        Self {
            hub_id,
            hub_info: None,
            last_seq: 0,
            projects: BTreeMap::new(),
            threads: BTreeMap::new(),
            runs: BTreeMap::new(),
            items_by_lane: BTreeMap::new(),
            inputs_by_lane: BTreeMap::new(),
            approvals: BTreeMap::new(),
            outbox: BTreeMap::new(),
            tasks: BTreeMap::new(),
            reviews: BTreeMap::new(),
            progress_by_lane: BTreeMap::new(),
            status_pages: BTreeMap::new(),
            diffs_by_lane: BTreeMap::new(),
            waiting: BTreeMap::new(),
            seat: None,
            devices: BTreeMap::new(),
            nodes: BTreeMap::new(),
            roles: None,
            hub_status: None,
            drafts: BTreeMap::new(),
            thread_read_at: BTreeMap::new(),
            unread_threads: BTreeSet::new(),
            pending_reply_lanes: BTreeSet::new(),
            stopped_lanes: HashSet::new(),
            stream_chunk_seq: HashMap::new(),
            input_fallbacks: HashSet::new(),
        }
    }

    /// Exports a G5-isolated cache snapshot for persistence.
    pub fn export_cache(
        &self,
        active_project_id: Option<ProjectId>,
        active_thread_id: Option<LaneId>,
        write_queue: WriteQueue,
    ) -> HubCacheSnapshot {
        self.export_cache_with_pending_actions(
            active_project_id,
            active_thread_id,
            write_queue,
            Vec::new(),
        )
    }

    /// Exports a cache snapshot including lightweight UI follow-up intents.
    pub fn export_cache_with_pending_actions(
        &self,
        active_project_id: Option<ProjectId>,
        active_thread_id: Option<LaneId>,
        write_queue: WriteQueue,
        pending_actions: Vec<PendingActionSnapshot>,
    ) -> HubCacheSnapshot {
        HubCacheSnapshot {
            hub_id: self.hub_id.clone(),
            last_seq: self.last_seq,
            drafts: self.drafts.clone(),
            active_project_id,
            active_thread_id,
            write_queue,
            pending_actions,
            thread_read_at: self.thread_read_at.clone(),
            unread_threads: self.unread_threads.clone(),
        }
    }

    /// Restores drafts and cursor from a previously persisted `HubCacheSnapshot`.
    pub fn restore_cache(&mut self, cache: &HubCacheSnapshot) -> Result<(), CacheError> {
        if cache.hub_id != self.hub_id {
            return Err(CacheError::HubIdMismatch {
                expected: self.hub_id.clone(),
                actual: cache.hub_id.clone(),
            });
        }
        self.last_seq = cache.last_seq;
        self.drafts = cache.drafts.clone();
        self.thread_read_at = cache.thread_read_at.clone();
        self.unread_threads = cache.unread_threads.clone();
        self.pending_reply_lanes.clear();
        self.stopped_lanes.clear();
        Ok(())
    }

    /// Replaces synchronized snapshots from a fresh `QueryResult::Bootstrap`.
    ///
    /// Rejects any `Bootstrap` whose `hub.hub_id` does not match `self.hub_id` (G5: never silently
    /// overwrite the store's bound hub identity).
    pub fn apply_bootstrap(&mut self, boot: Bootstrap) -> Result<(), CacheError> {
        if boot.hub.hub_id != self.hub_id {
            return Err(CacheError::HubIdMismatch {
                expected: self.hub_id.clone(),
                actual: boot.hub.hub_id,
            });
        }
        self.hub_info = Some(boot.hub);
        self.last_seq = boot.seq;

        self.projects = boot
            .projects
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        self.threads = boot
            .threads
            .into_iter()
            .map(|t| (t.id.clone(), t))
            .collect();
        self.runs = boot
            .active_runs
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();
        self.waiting = boot
            .waiting
            .into_iter()
            .map(|w| (w.id.clone(), w))
            .collect();
        self.approvals = boot
            .approvals
            .into_iter()
            .map(|a| (a.id.clone(), a))
            .collect();
        self.outbox = boot.outbox.into_iter().map(|o| (o.id.clone(), o)).collect();
        self.tasks = boot.tasks.into_iter().map(|t| (t.id.clone(), t)).collect();
        self.reviews = boot
            .reviews
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();
        self.seat = Some(boot.seat);
        self.devices = boot
            .devices
            .into_iter()
            .map(|d| (d.id.clone(), d))
            .collect();
        self.nodes = boot
            .nodes
            .into_iter()
            .map(|n| (n.device_id.clone(), n))
            .collect();
        self.roles = Some(boot.roles);
        self.hub_status = Some(boot.status);
        // Hydrate server-authoritative queued inputs per lane in dispatch order.
        for list in self.inputs_by_lane.values_mut() {
            list.retain(|i| i.status != InputStatus::Received);
        }
        for input in boot.queued_inputs {
            let list = self.inputs_by_lane.entry(input.lane.clone()).or_default();
            if let Some(existing) = list.iter_mut().find(|x| x.id == input.id) {
                *existing = input;
            } else {
                list.push(input);
            }
        }
        Ok(())
    }

    /// Applies an idempotent durable entity upsert or delete event.
    pub fn apply_durable(&mut self, durable: Durable) {
        if durable.seq > self.last_seq {
            self.last_seq = durable.seq;
        }
        match durable.change {
            Change::Upsert { data } => self.upsert_entity(*data),
            Change::Delete { entity, id } => self.delete_entity(entity, &id),
        }
    }

    /// Applies an ephemeral streaming token delta, dropping out-of-order chunks per spec.
    pub fn apply_delta(&mut self, delta: Delta) -> DeltaApplyOutcome {
        let expected = self.stream_chunk_seq.get(&delta.item).copied().unwrap_or(0) + 1;
        let Some(item) = self
            .items_by_lane
            .values_mut()
            .find_map(|items| items.iter_mut().find(|item| item.id == delta.item))
        else {
            return DeltaApplyOutcome::UnknownItem;
        };
        if delta.chunk_seq != expected {
            return DeltaApplyOutcome::GapDropped;
        }
        self.stream_chunk_seq.insert(delta.item, delta.chunk_seq);
        item.text
            .get_or_insert_with(String::new)
            .push_str(&delta.text);
        item.status = ItemStatus::Streaming;
        DeltaApplyOutcome::Applied
    }

    /// Applies a full running-item snapshot (recovers from missed deltas or late expand).
    pub fn apply_snapshot(&mut self, snapshot: Snapshot) {
        self.stream_chunk_seq
            .insert(snapshot.item.clone(), snapshot.chunk_seq);
        if let Some(item) = self.find_item_mut(&snapshot.item) {
            item.text = Some(snapshot.text);
            item.status = ItemStatus::Streaming;
        } else if let Some(run) = self.runs.get(&snapshot.run).cloned() {
            let lane = run.lane.clone();
            let item = TimelineItem {
                id: snapshot.item,
                lane: lane.clone(),
                run_id: Some(snapshot.run),
                kind: if snapshot.tool.is_some() {
                    ItemKind::Tool
                } else {
                    ItemKind::Assistant
                },
                status: ItemStatus::Streaming,
                ts: run.started_at,
                ended_at: None,
                author: Some(run.agent),
                text: Some(snapshot.text),
                truncated: false,
                tool: None,
                origin: Some(run.origin),
                input: None,
                attachments: Vec::new(),
                linked_lane: None,
                linked_status: None,
            };
            self.upsert_timeline_item(item);
        }
    }

    /// Applies a periodic heartbeat frame (advances cursor and refreshes optional `HubStatus`).
    pub fn apply_beat(&mut self, beat: Beat) {
        if beat.seq > self.last_seq {
            self.last_seq = beat.seq;
        }
        if let Some(status) = beat.status {
            self.hub_status = Some(status);
        }
    }

    /// Integrates any on-demand [`QueryResult`] into the store.
    pub fn apply_query_result(
        &mut self,
        query: &ut_protocol::api::Query,
        result: QueryResult,
    ) -> Result<(), CacheError> {
        match result {
            QueryResult::Bootstrap(boot) => return self.apply_bootstrap(*boot),
            QueryResult::ThreadItems(page) => {
                for item in page.items {
                    self.upsert_timeline_item(item);
                }
            }
            QueryResult::ItemGet(item) => self.upsert_timeline_item(item),
            QueryResult::ProjectStatus(page) => {
                self.status_pages.insert(page.project_id.clone(), page);
            }
            QueryResult::OutboxGet(o) => {
                self.outbox.insert(o.id.clone(), o);
            }
            QueryResult::Diff(diff) => {
                if let ut_protocol::api::Query::Diff { lane } = query {
                    self.diffs_by_lane.insert(lane.clone(), diff);
                }
            }
            QueryResult::Progress(progress) => {
                self.progress_by_lane
                    .insert(progress.lane.clone(), progress);
            }
            QueryResult::ThreadList(page) => {
                for t in page.threads {
                    self.threads.insert(t.id.clone(), t);
                }
            }
            QueryResult::ThreadGet(t) => {
                self.threads.insert(t.id.clone(), t);
            }
            QueryResult::ApprovalList(page) => {
                for a in page.approvals {
                    self.approvals.insert(a.id.clone(), a);
                }
            }
            QueryResult::ApprovalGet(a) => {
                self.approvals.insert(a.id.clone(), a);
            }
            QueryResult::OutboxList(page) => {
                for o in page.outbox {
                    self.outbox.insert(o.id.clone(), o);
                }
            }
            QueryResult::TaskList(page) => {
                for t in page.tasks {
                    self.tasks.insert(t.id.clone(), t);
                }
            }
            QueryResult::TaskGet(t) => {
                self.tasks.insert(t.id.clone(), t);
            }
            QueryResult::ReviewList(page) => {
                for r in page.reviews {
                    self.reviews.insert(r.id.clone(), r);
                }
            }
            QueryResult::ReviewGet(r) => {
                self.reviews.insert(r.id.clone(), r);
            }
            QueryResult::LaneInputs(reply) => {
                if let ut_protocol::api::Query::LaneInputs { lane } = query {
                    let list = self.inputs_by_lane.entry(lane.clone()).or_default();
                    // Keep non-received historical inputs, replace received slice in server order.
                    list.retain(|i| i.status != InputStatus::Received);
                    list.extend(reply.inputs);
                }
            }
            QueryResult::LaneRuns(reply) => {
                for r in reply.runs {
                    self.runs.insert(r.id.clone(), r);
                }
            }
            QueryResult::NodeExternalSessions(_) => {}
            QueryResult::BlobRead(_) => {}
            QueryResult::ProjectEvents(_)
            | QueryResult::TodayBriefing(_)
            | QueryResult::KbOverview(_)
            | QueryResult::KbSearch(_)
            | QueryResult::SkillsList(_)
            | QueryResult::ProjectList(_)
            | QueryResult::SourcesStatus(_)
            | QueryResult::HubDiagnostics(_)
            | QueryResult::OwnerChart(_)
            | QueryResult::OwnerSelfPage(_)
            | QueryResult::FiveRingsSummary(_)
            | QueryResult::BrowserMcpStatus(_)
            | QueryResult::HubSettings(_)
            | QueryResult::ProjectViewContent(_)
            | QueryResult::ProjectViewHealth(_)
            | QueryResult::SoulStatus(_)
            | QueryResult::RuleCandidates(_)
            | QueryResult::LearnedList(_)
            | QueryResult::DreamHistory(_)
            | QueryResult::LifeWorkbench(_)
            | QueryResult::WeeklyWorkCheckup(_) => {}
        }
        Ok(())
    }

    fn upsert_entity(&mut self, view: EntityView) {
        match view {
            EntityView::Thread(t) => {
                let was_running = self.threads.get(&t.id).is_some_and(|old| {
                    old.status != ThreadStatus::Archived
                        && (old.current_run.is_some() || old.status == ThreadStatus::Running)
                });
                let now_running = t.current_run.is_some() || t.status == ThreadStatus::Running;
                if now_running {
                    self.stopped_lanes.remove(&t.id);
                } else if was_running
                    && t.status != ThreadStatus::Archived
                    && !self.stopped_lanes.remove(&t.id)
                {
                    self.pending_reply_lanes.insert(t.id.clone());
                }
                if t.status == ThreadStatus::Archived {
                    self.unread_threads.remove(&t.id);
                    self.pending_reply_lanes.remove(&t.id);
                }
                self.threads.insert(t.id.clone(), t);
            }
            EntityView::Run(r) => {
                let lane = r.lane.clone();
                let run_id = r.id.clone();
                let run_status = r.status;
                let was_active = self.runs.get(&run_id).is_some_and(|prev| {
                    matches!(prev.status, RunStatus::Starting | RunStatus::Running)
                }) || self.threads.get(&lane).is_some_and(|t| {
                    t.current_run.as_ref() == Some(&run_id) || t.status == ThreadStatus::Running
                });
                self.runs.insert(r.id.clone(), r);
                self.sync_thread_from_run(&lane, &run_id, run_status);
                if matches!(run_status, RunStatus::Starting | RunStatus::Running) {
                    self.stopped_lanes.remove(&lane);
                } else if run_status == RunStatus::Stopped {
                    self.stopped_lanes.insert(lane);
                } else if matches!(
                    run_status,
                    RunStatus::Done | RunStatus::Failed | RunStatus::Interrupted
                ) && was_active
                {
                    self.stopped_lanes.remove(&lane);
                    self.pending_reply_lanes.insert(lane);
                }
            }
            EntityView::Input(i) => {
                if i.origin.kind == ut_protocol::api::types::OriginKind::Owner
                    && !self.unread_threads.contains(&i.lane)
                {
                    let entry = self.thread_read_at.entry(i.lane.clone()).or_insert(i.ts);
                    if i.ts > *entry {
                        *entry = i.ts;
                    }
                }
                let is_queue_only_received = i.status == InputStatus::Received
                    && i.mode == Some(ut_protocol::api::types::SendMode::Queue);
                if !is_queue_only_received {
                    self.upsert_input_fallback_item(&i);
                }
                let list = self.inputs_by_lane.entry(i.lane.clone()).or_default();
                if let Some(existing) = list.iter_mut().find(|x| x.id == i.id) {
                    *existing = i;
                } else {
                    list.push(i);
                }
            }
            EntityView::Item(item) => {
                if matches!(item.kind, ItemKind::Assistant | ItemKind::Notice) {
                    self.pending_reply_lanes.insert(item.lane.clone());
                } else if item.kind == ItemKind::User
                    && item
                        .origin
                        .as_ref()
                        .is_none_or(|o| o.kind == ut_protocol::api::types::OriginKind::Owner)
                    && !self.unread_threads.contains(&item.lane)
                {
                    let entry = self
                        .thread_read_at
                        .entry(item.lane.clone())
                        .or_insert(item.ts);
                    if item.ts > *entry {
                        *entry = item.ts;
                    }
                }
                self.upsert_timeline_item(item);
            }
            EntityView::Approval(a) => {
                if a.status != ApprovalStatus::Pending {
                    self.waiting.remove(&format!("approval:{}", a.id.0));
                }
                self.approvals.insert(a.id.clone(), a);
            }
            EntityView::Outbox(o) => {
                if o.status != ut_protocol::api::views::OutboxStatus::AwaitingAuth {
                    self.waiting.remove(&format!("outbox:{}", o.id.0));
                }
                self.outbox.insert(o.id.clone(), o);
            }
            EntityView::Task(t) => {
                self.tasks.insert(t.id.clone(), t);
            }
            EntityView::Project(p) => {
                self.projects.insert(p.id.clone(), p);
            }
            EntityView::Seat(s) => {
                self.seat = Some(s);
            }
            EntityView::Device(d) => {
                self.devices.insert(d.id.clone(), d);
            }
            EntityView::Node(n) => {
                self.nodes.insert(n.device_id.clone(), n);
            }
            EntityView::Waiting(w) => {
                self.waiting.insert(w.id.clone(), w);
            }
            EntityView::Progress(p) => {
                self.progress_by_lane.insert(p.lane.clone(), p);
            }
            EntityView::Review(r) => {
                self.reviews.insert(r.id.clone(), r);
            }
        }
    }

    fn delete_entity(&mut self, entity: EntityKind, id: &str) {
        match entity {
            EntityKind::Thread => {
                let key = LaneId(id.to_owned());
                self.threads.remove(&key);
                self.items_by_lane.remove(&key);
                self.unread_threads.remove(&key);
                self.thread_read_at.remove(&key);
                self.pending_reply_lanes.remove(&key);
            }
            EntityKind::Run => {
                self.runs.remove(&RunId(id.to_owned()));
            }
            EntityKind::Input => {
                let key = ut_protocol::api::types::InputId(id.to_owned());
                for list in self.inputs_by_lane.values_mut() {
                    list.retain(|x| x.id != key);
                }
            }
            EntityKind::Item => {
                let key = ItemId(id.to_owned());
                self.stream_chunk_seq.remove(&key);
                self.input_fallbacks.remove(&key);
                for list in self.items_by_lane.values_mut() {
                    list.retain(|x| x.id != key);
                }
            }
            EntityKind::Approval => {
                self.approvals.remove(&ApprovalId(id.to_owned()));
            }
            EntityKind::Outbox => {
                self.outbox.remove(&OutboxId(id.to_owned()));
            }
            EntityKind::Task => {
                self.tasks.remove(&TaskId(id.to_owned()));
            }
            EntityKind::Project => {
                let key = ProjectId(id.to_owned());
                self.projects.remove(&key);
                self.status_pages.remove(&key);
            }
            EntityKind::Seat => {
                self.seat = None;
            }
            EntityKind::Device => {
                self.devices.remove(&DeviceId(id.to_owned()));
            }
            EntityKind::Node => {
                self.nodes.remove(&DeviceId(id.to_owned()));
            }
            EntityKind::Waiting => {
                self.waiting.remove(id);
            }
            EntityKind::Progress => {
                self.progress_by_lane.remove(&LaneId(id.to_owned()));
            }
            EntityKind::Review => {
                self.reviews.remove(&ReviewId(id.to_owned()));
            }
        }
    }

    /// The timeline only renders `items_by_lane`, so an input must show up there even when the
    /// hub's `item in:<id>` change has not arrived (older hub, or the `input` row came first). The
    /// stand-in carries the truncated `preview`; the authoritative item (full text) replaces it and
    /// is never downgraded by a later `input` status change.
    fn upsert_input_fallback_item(&mut self, i: &InputView) {
        let id = ItemId(format!("in:{}", i.id.0));
        let authoritative = self
            .items_by_lane
            .get(&i.lane)
            .and_then(|items| items.iter().find(|x| x.id == id))
            .is_some_and(|x| !self.input_fallbacks.contains(&x.id));
        if authoritative {
            return;
        }
        self.input_fallbacks.insert(id.clone());
        self.put_item(TimelineItem {
            id,
            lane: i.lane.clone(),
            run_id: i.run_id.clone(),
            kind: ItemKind::User,
            status: match i.status {
                InputStatus::Failed | InputStatus::Dropped => ItemStatus::Failed,
                InputStatus::Withdrawn => ItemStatus::Cancelled,
                _ => ItemStatus::Done,
            },
            ts: i.ts,
            ended_at: None,
            author: None,
            text: Some(i.preview.clone()),
            truncated: false,
            tool: None,
            origin: Some(i.origin.clone()),
            input: Some(i.id.clone()),
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        });
    }

    /// Returns server-authoritative queued (`Received`) owner inputs for `lane` in dispatch order.
    pub fn queued_inputs_for_lane(&self, lane: &LaneId) -> Vec<&InputView> {
        self.inputs_by_lane
            .get(lane)
            .map(|list| {
                list.iter()
                    .filter(|i| {
                        i.status == InputStatus::Received
                            && i.origin.kind == ut_protocol::api::types::OriginKind::Owner
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns runs recorded for `lane`, newest first (carrying snapshot checkpoints).
    pub fn runs_for_lane(&self, lane: &LaneId) -> Vec<&RunView> {
        let mut out: Vec<&RunView> = self.runs.values().filter(|r| &r.lane == lane).collect();
        out.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        out
    }

    /// Shows the owner's message in the timeline the moment it is sent (before the hub replies).
    /// `local_id` is unique per client session; the bubble is replaced once the hub's `in:<id>`
    /// item lands ([`Self::resolve_optimistic_user_item`]) or removed when the send fails.
    pub fn insert_optimistic_user_item(
        &mut self,
        lane: &LaneId,
        local_id: &str,
        text: &str,
        ts: TsMs,
    ) -> ItemId {
        let id = ItemId(format!("{OPTIMISTIC_ITEM_PREFIX}{local_id}"));
        // Hub and client clocks differ; never sort the new bubble above what is already shown.
        let newest = self
            .items_by_lane
            .get(lane)
            .and_then(|items| items.iter().map(|x| x.ts).max())
            .unwrap_or(ts);
        self.put_item(TimelineItem {
            id: id.clone(),
            lane: lane.clone(),
            run_id: None,
            kind: ItemKind::User,
            status: ItemStatus::Streaming,
            ts: ts.max(newest),
            ended_at: None,
            author: None,
            text: Some(text.to_owned()),
            truncated: false,
            tool: None,
            origin: Some(ut_protocol::api::types::Origin {
                kind: ut_protocol::api::types::OriginKind::Owner,
                label: "owner@desktop".to_owned(),
            }),
            input: None,
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        });
        id
    }

    /// Drops an optimistic bubble (send failed; the composer or「未发出」entry takes over).
    pub fn remove_optimistic_user_item(&mut self, id: &ItemId) {
        for list in self.items_by_lane.values_mut() {
            list.retain(|x| &x.id != id);
        }
    }

    /// The hub queued the message as `input`: the optimistic bubble becomes the `in:<input>` entry
    /// (unless the authoritative item already arrived, in which case the bubble just goes).
    pub fn resolve_optimistic_user_item(
        &mut self,
        id: &ItemId,
        input: &ut_protocol::api::types::InputId,
    ) {
        let real = ItemId(format!("in:{}", input.0));
        let Some(lane) = self
            .items_by_lane
            .iter()
            .find(|(_, items)| items.iter().any(|x| &x.id == id))
            .map(|(lane, _)| lane.clone())
        else {
            return;
        };
        let list = self.items_by_lane.entry(lane).or_default();
        let has_real = list.iter().any(|x| x.id == real);
        let Some(pos) = list.iter().position(|x| &x.id == id) else {
            return;
        };
        if has_real {
            list.remove(pos);
            return;
        }
        let mut item = list.remove(pos);
        item.id = real.clone();
        item.input = Some(input.clone());
        item.status = ItemStatus::Done;
        self.input_fallbacks.insert(real);
        self.put_item(item);
    }

    /// An item from the hub (stream, `ThreadItems`, `ItemGet`): authoritative over local stand-ins.
    fn upsert_timeline_item(&mut self, item: TimelineItem) {
        if item.kind == ItemKind::User && item.id.0.starts_with("in:") {
            self.input_fallbacks.remove(&item.id);
            // The hub's entry can land before our write receipt: retire the matching optimistic
            // bubble so the message is not shown twice.
            if let Some(list) = self.items_by_lane.get_mut(&item.lane)
                && let Some(pos) = list
                    .iter()
                    .position(|x| x.id.0.starts_with(OPTIMISTIC_ITEM_PREFIX) && x.text == item.text)
            {
                list.remove(pos);
            }
        }
        self.put_item(item);
    }

    /// Inserts or merges `item` into its lane, keeping `(ts, id)` order.
    fn put_item(&mut self, item: TimelineItem) {
        let lane = item.lane.clone();
        let list = self.items_by_lane.entry(lane).or_default();
        if let Some(existing) = list.iter_mut().find(|x| x.id == item.id) {
            // Preserve locally accumulated streaming text if a status-only update arrives empty,
            // or if a periodic SQLite flush `Durable` trails ahead-of-flush live `Delta` chunks.
            if item.status == ItemStatus::Streaming && existing.status == ItemStatus::Streaming {
                let keep_existing = match (existing.text.as_deref(), item.text.as_deref()) {
                    (Some(_), None) => true,
                    (Some(cur), Some(inc)) => cur.len() > inc.len() && cur.starts_with(inc),
                    _ => false,
                };
                if keep_existing {
                    let prev_text = existing.text.clone();
                    *existing = item;
                    existing.text = prev_text;
                } else {
                    *existing = item;
                }
            } else {
                if item.status != ItemStatus::Streaming {
                    self.stream_chunk_seq.remove(&item.id);
                }
                *existing = item;
            }
        } else {
            if item.status != ItemStatus::Streaming {
                self.stream_chunk_seq.remove(&item.id);
            }
            list.push(item);
            list.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
        }
    }

    fn find_item_mut(&mut self, id: &ItemId) -> Option<&mut TimelineItem> {
        self.items_by_lane
            .values_mut()
            .find_map(|items| items.iter_mut().find(|item| &item.id == id))
    }

    // ---------------------------------------------------------------- Read selectors

    /// Returns all waiting items sorted by `rank DESC, since ASC, id ASC`.
    pub fn waiting_sorted(&self) -> Vec<&WaitingView> {
        let mut list: Vec<&WaitingView> = self.waiting.values().collect();
        list.sort_by(|a, b| {
            b.rank
                .cmp(&a.rank)
                .then_with(|| a.since.cmp(&b.since))
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// Total count for the global `等你 N` badge and system tray.
    pub fn waiting_count(&self) -> usize {
        self.waiting.len()
    }

    /// Groups sorted waiting items into operational buckets.
    pub fn waiting_groups(&self) -> WaitingGroups<'_> {
        let mut groups = WaitingGroups::default();
        for item in self.waiting_sorted() {
            match item.kind {
                WaitingKind::Approval
                | WaitingKind::OutboxConfirm
                | WaitingKind::AwaitingAuth
                | WaitingKind::MailDeadline => {
                    groups.approvals_and_outbox.push(item);
                }
                WaitingKind::Ask | WaitingKind::Glance => {
                    groups.asks_and_glances.push(item);
                }
                WaitingKind::ReviewVerdict | WaitingKind::NotInstalled => {
                    groups.reviews_and_deliveries.push(item);
                }
                WaitingKind::SeatAlert | WaitingKind::NeedsYou => {
                    groups.seat_and_tasks.push(item);
                }
            }
        }
        groups
    }

    /// Waiting items belonging to a specific project, ordered by priority.
    pub fn waiting_for_project(&self, project_id: &ProjectId) -> Vec<&WaitingView> {
        self.waiting_sorted()
            .into_iter()
            .filter(|w| w.project_id.as_ref() == Some(project_id))
            .collect()
    }

    /// Projects sorted with pinned projects first, then alphabetically by name for deterministic order.
    pub fn projects_sorted(&self) -> Vec<&ProjectView> {
        let mut list: Vec<&ProjectView> = self.projects.values().collect();
        list.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// Global main conversation lane (`kind == ThreadKind::Main`).
    pub fn main_thread(&self) -> Option<&ThreadView> {
        self.threads.values().find(|t| t.kind == ThreadKind::Main)
    }

    /// Reconciles `self.threads[lane]` when an `EntityView::Run` update arrives (even if a
    /// hub build omits a paired `EntityView::Thread` frame or frames arrive out of order).
    fn sync_thread_from_run(&mut self, lane: &LaneId, run_id: &RunId, run_status: RunStatus) {
        let other_active = if matches!(run_status, RunStatus::Starting | RunStatus::Running) {
            None
        } else {
            self.runs
                .values()
                .find(|other| {
                    &other.lane == lane
                        && &other.id != run_id
                        && matches!(other.status, RunStatus::Starting | RunStatus::Running)
                })
                .map(|other| other.id.clone())
        };
        let Some(thread) = self.threads.get_mut(lane) else {
            return;
        };
        if matches!(run_status, RunStatus::Starting | RunStatus::Running) {
            thread.current_run = Some(run_id.clone());
            if !matches!(
                thread.status,
                ThreadStatus::Archived | ThreadStatus::Waiting
            ) {
                thread.status = ThreadStatus::Running;
            }
            return;
        }
        let matches_current = thread.current_run.as_ref() == Some(run_id)
            || (thread.current_run.is_none()
                && matches!(thread.status, ThreadStatus::Running | ThreadStatus::Waiting));
        if !matches_current {
            return;
        }
        if let Some(active_id) = other_active {
            thread.current_run = Some(active_id);
            if !matches!(
                thread.status,
                ThreadStatus::Archived | ThreadStatus::Waiting
            ) {
                thread.status = ThreadStatus::Running;
            }
        } else {
            thread.current_run = None;
            if thread.status != ThreadStatus::Archived {
                thread.status = if run_status == RunStatus::Interrupted {
                    ThreadStatus::Interrupted
                } else if thread.queued_inputs > 0 {
                    ThreadStatus::Queued
                } else {
                    ThreadStatus::Idle
                };
            }
        }
    }

    /// Active (non-archived) threads belonging to `project_id`, pinned first then newest activity first.
    pub fn threads_for_project(&self, project_id: &ProjectId) -> Vec<&ThreadView> {
        let mut list: Vec<&ThreadView> = self
            .threads
            .values()
            .filter(|t| {
                t.project_id.as_ref() == Some(project_id) && t.status != ThreadStatus::Archived
            })
            .collect();
        list.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| {
                    let ta = a.last_item_at.unwrap_or(a.created_at);
                    let tb = b.last_item_at.unwrap_or(b.created_at);
                    tb.cmp(&ta)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// Archived threads belonging to `project_id`, newest activity first.
    pub fn archived_threads_for_project(&self, project_id: &ProjectId) -> Vec<&ThreadView> {
        let mut list: Vec<&ThreadView> = self
            .threads
            .values()
            .filter(|t| {
                t.project_id.as_ref() == Some(project_id) && t.status == ThreadStatus::Archived
            })
            .collect();
        list.sort_by(|a, b| {
            let ta = a.last_item_at.unwrap_or(a.created_at);
            let tb = b.last_item_at.unwrap_or(b.created_at);
            tb.cmp(&ta).then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// Outbox items belonging to `project_id`, newest updated first.
    pub fn outbox_for_project(&self, project_id: &ProjectId) -> Vec<&OutboxView> {
        let mut list: Vec<&OutboxView> = self
            .outbox
            .values()
            .filter(|o| o.project_id.as_ref() == Some(project_id))
            .collect();
        list.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// All outbox items across projects, newest updated first.
    pub fn outbox_all(&self) -> Vec<&OutboxView> {
        let mut list: Vec<&OutboxView> = self.outbox.values().collect();
        list.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// Pending approval cards ordered newest first.
    pub fn approvals_pending(&self) -> Vec<&ApprovalView> {
        let mut list: Vec<&ApprovalView> = self
            .approvals
            .values()
            .filter(|a| a.status == ApprovalStatus::Pending)
            .collect();
        list.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// Timeline items cached for `lane`.
    pub fn items_for_lane(&self, lane: &LaneId) -> &[TimelineItem] {
        self.items_by_lane
            .get(lane)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Drains lanes that received a reply item or finished a run since the last check.
    pub fn take_pending_reply_lanes(&mut self) -> BTreeSet<LaneId> {
        std::mem::take(&mut self.pending_reply_lanes)
    }

    /// Marks `lane` as read up to its latest known activity timestamp. Returns `true` if either
    /// `unread_threads` or `thread_read_at` changed.
    pub fn mark_lane_read(&mut self, lane: &LaneId) -> bool {
        let mut changed = self.unread_threads.remove(lane);
        let thread_ts = self
            .threads
            .get(lane)
            .map(|t| t.last_item_at.unwrap_or(t.created_at))
            .unwrap_or(0);
        let item_ts = self
            .items_by_lane
            .get(lane)
            .and_then(|items| items.iter().map(|i| i.ended_at.unwrap_or(i.ts)).max())
            .unwrap_or(0);
        let latest = thread_ts.max(item_ts);
        let entry = self.thread_read_at.entry(lane.clone()).or_insert(0);
        if latest > *entry {
            *entry = latest;
            changed = true;
        }
        changed
    }

    /// Returns `true` when `lane` exists, is not archived, and is flagged as having unread replies.
    pub fn is_lane_unread(&self, lane: &LaneId) -> bool {
        self.unread_threads.contains(lane)
            && self
                .threads
                .get(lane)
                .is_some_and(|t| t.status != ThreadStatus::Archived)
    }

    /// Per-lane draft text (empty string when none saved).
    pub fn draft_for_lane(&self, lane: &LaneId) -> &str {
        self.drafts.get(lane).map(String::as_str).unwrap_or("")
    }

    /// Updates per-lane draft text; removes empty entries to keep cache compact.
    pub fn set_draft(&mut self, lane: LaneId, text: String) {
        if text.is_empty() {
            self.drafts.remove(&lane);
        } else {
            self.drafts.insert(lane, text);
        }
    }

    /// Returns `true` when the main agent seat is currently `Blocked`.
    pub fn is_seat_blocked(&self) -> bool {
        self.seat
            .as_ref()
            .is_some_and(|s| s.phase == SeatPhase::Blocked)
    }

    /// Returns `false` if sending to `lane` is currently disallowed because the seat is `Blocked`
    /// and `lane` is a seat lane (`seat-state-machine.md` S12).
    pub fn can_send_to_lane(&self, lane: &LaneId) -> bool {
        if self.threads.get(lane).is_some_and(|t| {
            t.delegate_status == Some(ut_protocol::api::views::TaskStatus::Cancelled)
        }) {
            return false;
        }
        if !self.is_seat_blocked() {
            return true;
        }
        self.threads
            .get(lane)
            .is_none_or(|t| !policy::is_seat_lane(t.kind, t.role))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use ut_protocol::api::views::EntityRef;

    fn durable_upsert(seq: Seq, view: EntityView) -> Durable {
        Durable {
            seq,
            ts: 0,
            change: Change::Upsert {
                data: Box::new(view),
            },
        }
    }

    fn input_view(id: &str, lane: &str, preview: &str, status: InputStatus) -> InputView {
        InputView {
            id: ut_protocol::api::types::InputId(id.into()),
            lane: LaneId(lane.into()),
            origin: ut_protocol::api::types::Origin {
                kind: ut_protocol::api::types::OriginKind::Owner,
                label: "owner@desktop".into(),
            },
            status,
            ts: 100,
            preview: preview.into(),
            interject_applied: None,
            run_id: None,
            text: Some(preview.into()),
            mode: None,
            attachments: Vec::new(),
        }
    }

    fn user_item(id: &str, lane: &str, text: &str) -> TimelineItem {
        TimelineItem {
            id: ItemId(id.into()),
            lane: LaneId(lane.into()),
            run_id: None,
            kind: ItemKind::User,
            status: ItemStatus::Done,
            ts: 100,
            ended_at: None,
            author: None,
            text: Some(text.into()),
            truncated: false,
            tool: None,
            origin: None,
            input: Some(ut_protocol::api::types::InputId(
                id.trim_start_matches("in:").into(),
            )),
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        }
    }

    #[test]
    fn input_entity_shows_in_timeline_and_full_item_replaces_it() {
        let mut store = ClientStore::new(HubId::from("hub"));
        let lane = LaneId("th_1".into());
        // An `input` change alone (no `item` yet) still puts the message in the timeline.
        store.apply_durable(durable_upsert(
            1,
            EntityView::Input(input_view(
                "7",
                "th_1",
                "long message…",
                InputStatus::Received,
            )),
        ));
        let items = store.items_for_lane(&lane);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.0, "in:7");
        assert_eq!(items[0].kind, ItemKind::User);
        assert_eq!(items[0].text.as_deref(), Some("long message…"));

        // The hub's item (full text) replaces the preview stand-in …
        let full = "long message with the whole untruncated body";
        store.apply_durable(durable_upsert(
            2,
            EntityView::Item(user_item("in:7", "th_1", full)),
        ));
        assert_eq!(store.items_for_lane(&lane).len(), 1);
        assert_eq!(store.items_for_lane(&lane)[0].text.as_deref(), Some(full));

        // … and a later `input` status change never downgrades it back to the preview.
        store.apply_durable(durable_upsert(
            3,
            EntityView::Input(input_view(
                "7",
                "th_1",
                "long message…",
                InputStatus::Processing,
            )),
        ));
        assert_eq!(store.items_for_lane(&lane).len(), 1);
        assert_eq!(store.items_for_lane(&lane)[0].text.as_deref(), Some(full));
    }

    #[test]
    fn optimistic_bubble_is_retired_by_the_hub_item_or_resolved_by_receipt() {
        let mut store = ClientStore::new(HubId::from("hub"));
        let lane = LaneId("th_1".into());
        // Hub item arrives before the receipt: the matching bubble goes, no duplicate.
        let a = store.insert_optimistic_user_item(&lane, "1", "hello", 50);
        assert_eq!(store.items_for_lane(&lane)[0].id, a);
        assert_eq!(store.items_for_lane(&lane)[0].kind, ItemKind::User);
        store.apply_durable(durable_upsert(
            1,
            EntityView::Item(user_item("in:1", "th_1", "hello")),
        ));
        let ids: Vec<_> = store
            .items_for_lane(&lane)
            .iter()
            .map(|i| i.id.0.clone())
            .collect();
        assert_eq!(ids, ["in:1"]);
        store.resolve_optimistic_user_item(&a, &ut_protocol::api::types::InputId("1".into()));
        assert_eq!(store.items_for_lane(&lane).len(), 1);

        // Receipt first: the bubble becomes `in:<id>` and the later hub item replaces it in place.
        let b = store.insert_optimistic_user_item(&lane, "2", "second", 60);
        store.resolve_optimistic_user_item(&b, &ut_protocol::api::types::InputId("2".into()));
        let ids: Vec<_> = store
            .items_for_lane(&lane)
            .iter()
            .map(|i| i.id.0.clone())
            .collect();
        assert_eq!(ids, ["in:1", "in:2"]);
        store.apply_durable(durable_upsert(
            2,
            EntityView::Item(user_item("in:2", "th_1", "second")),
        ));
        assert_eq!(store.items_for_lane(&lane).len(), 2);

        // Failed send: the bubble is removed.
        let c = store.insert_optimistic_user_item(&lane, "3", "oops", 70);
        store.remove_optimistic_user_item(&c);
        assert_eq!(store.items_for_lane(&lane).len(), 2);
    }

    fn sample_waiting(id: &str, kind: WaitingKind, rank: i32, since: i64) -> WaitingView {
        WaitingView {
            id: id.to_owned(),
            kind,
            title: id.to_owned(),
            target: EntityRef {
                entity: EntityKind::Approval,
                id: id.to_owned(),
            },
            lane: None,
            project_id: None,
            since,
            rank,
            due_at: None,
            silent_consent: false,
            suggested_project: None,
            detail: None,
            source_path: None,
            snoozed_until: None,
            snooze_options: Vec::new(),
        }
    }

    #[test]
    fn waiting_items_sort_by_rank_desc_then_since_asc_and_group_cleanly() {
        let mut store = ClientStore::new(HubId::from("hub-1"));
        for w in [
            sample_waiting("ask-1", WaitingKind::Ask, 50, 200),
            sample_waiting("appr-old", WaitingKind::Approval, 100, 100),
            sample_waiting("appr-new", WaitingKind::Approval, 100, 300),
            sample_waiting("rev-1", WaitingKind::ReviewVerdict, 40, 150),
            sample_waiting("seat-1", WaitingKind::SeatAlert, 80, 120),
        ] {
            store.waiting.insert(w.id.clone(), w);
        }

        let ordered: Vec<&str> = store
            .waiting_sorted()
            .into_iter()
            .map(|w| w.id.as_str())
            .collect();
        assert_eq!(
            ordered,
            vec!["appr-old", "appr-new", "seat-1", "ask-1", "rev-1"]
        );

        let groups = store.waiting_groups();
        assert_eq!(groups.approvals_and_outbox.len(), 2);
        assert_eq!(groups.asks_and_glances.len(), 1);
        assert_eq!(groups.reviews_and_deliveries.len(), 1);
        assert_eq!(groups.seat_and_tasks.len(), 1);
    }

    #[test]
    fn hub_cache_store_isolates_drafts_and_cursors_by_hub_id_g5() {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());

        let hub_a = HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let hub_b = HubId::from("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");

        let mut store_a = ClientStore::new(hub_a.clone());
        store_a.last_seq = 120;
        store_a.set_draft(LaneId::from("console:main"), "草稿 A".to_owned());
        cache
            .save(&store_a.export_cache(None, None, WriteQueue::new(hub_a.clone())))
            .expect("save a");
        assert!(
            dir.path()
                .join("hubs")
                .join(&hub_a.0)
                .join("cache.json")
                .exists()
        );

        let mut store_b = ClientStore::new(hub_b.clone());
        store_b.last_seq = 5;
        store_b.set_draft(LaneId::from("console:main"), "草稿 B".to_owned());
        cache
            .save(&store_b.export_cache(None, None, WriteQueue::new(hub_b.clone())))
            .expect("save b");

        let loaded_a = cache.load(&hub_a).expect("load a").expect("present a");
        let loaded_b = cache.load(&hub_b).expect("load b").expect("present b");
        assert_eq!(loaded_a.last_seq, 120);
        assert_eq!(
            loaded_a
                .drafts
                .get(&LaneId::from("console:main"))
                .map(String::as_str),
            Some("草稿 A")
        );
        assert_eq!(loaded_b.last_seq, 5);
        assert_eq!(
            loaded_b
                .drafts
                .get(&LaneId::from("console:main"))
                .map(String::as_str),
            Some("草稿 B")
        );

        // Cross-hub restore must fail explicitly.
        let mut fresh_b = ClientStore::new(hub_b);
        assert!(matches!(
            fresh_b.restore_cache(&loaded_a),
            Err(CacheError::HubIdMismatch { .. })
        ));

        // Non-32-lowercase-hex hub_ids (traversal, uppercase, short) are rejected.
        for bad in [
            "../evil",
            "hub-alpha",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "0123456789abcdef",
        ] {
            assert!(matches!(
                cache.hub_dir(&HubId::from(bad)),
                Err(CacheError::InvalidHubId(_))
            ));
        }
    }

    #[test]
    fn apply_bootstrap_rejects_wrong_hub_without_overwriting_hub_id() {
        let hub_a = HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let hub_b = HubId::from("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        let mut store = ClientStore::new(hub_a.clone());
        let mut fake = crate::fake_hub::FakeHub::demo();
        fake.hub_id = hub_b.clone();
        let reply = fake.handle_frame(ut_protocol::api::ClientFrame::Query {
            id: 1,
            query: ut_protocol::api::Query::Bootstrap,
        });
        let boot = match reply.into_iter().next().expect("reply") {
            ut_protocol::api::HubFrame::Reply { reply, .. } => match *reply {
                ut_protocol::api::Reply::Ok {
                    result: QueryResult::Bootstrap(b),
                } => *b,
                other => panic!("unexpected reply: {other:?}"),
            },
            other => panic!("unexpected frame: {other:?}"),
        };

        assert!(matches!(
            store.apply_bootstrap(boot),
            Err(CacheError::HubIdMismatch { expected, actual })
            if expected == hub_a && actual == hub_b
        ));
        assert_eq!(store.hub_id, hub_a);
        assert!(store.projects.is_empty());
    }

    #[test]
    fn delta_gap_is_dropped_and_snapshot_recovers() {
        let mut store = ClientStore::new(HubId::from("hub-1"));
        let lane = LaneId::from("th_1");
        let item_id = ItemId::from("it_1");
        let run_id = RunId::from("run_1");
        store.upsert_timeline_item(TimelineItem {
            id: item_id.clone(),
            lane: lane.clone(),
            run_id: Some(run_id.clone()),
            kind: ItemKind::Assistant,
            status: ItemStatus::Streaming,
            ts: 1,
            ended_at: None,
            author: None,
            text: Some(String::new()),
            truncated: false,
            tool: None,
            origin: None,
            input: None,
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        });

        assert_eq!(
            store.apply_delta(Delta {
                run: run_id.clone(),
                item: item_id.clone(),
                chunk_seq: 1,
                text: "第一段".to_owned(),
            }),
            DeltaApplyOutcome::Applied
        );
        // Chunk 3 skips 2 -> dropped.
        assert_eq!(
            store.apply_delta(Delta {
                run: run_id.clone(),
                item: item_id.clone(),
                chunk_seq: 3,
                text: "错乱".to_owned(),
            }),
            DeltaApplyOutcome::GapDropped
        );
        assert_eq!(
            store.items_for_lane(&lane)[0].text.as_deref(),
            Some("第一段")
        );

        // Snapshot recovers full text and advances chunk_seq to 3.
        store.apply_snapshot(Snapshot {
            run: run_id.clone(),
            item: item_id.clone(),
            text: "第一段第二段第三段".to_owned(),
            tool: None,
            chunk_seq: 3,
        });
        assert_eq!(
            store.apply_delta(Delta {
                run: run_id,
                item: item_id,
                chunk_seq: 4,
                text: "第四段".to_owned(),
            }),
            DeltaApplyOutcome::Applied
        );
        assert_eq!(
            store.items_for_lane(&lane)[0].text.as_deref(),
            Some("第一段第二段第三段第四段")
        );
    }

    #[cfg(unix)]
    #[test]
    fn hub_cache_store_tightens_dir_and_file_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cache = HubCacheStore::new(dir.path().join("cache"));
        let hub_id = HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let snap = HubCacheSnapshot {
            hub_id: hub_id.clone(),
            last_seq: 1,
            drafts: BTreeMap::new(),
            write_queue: WriteQueue::new(hub_id.clone()),
            active_project_id: None,
            active_thread_id: None,
            pending_actions: Vec::new(),
            thread_read_at: BTreeMap::new(),
            unread_threads: BTreeSet::new(),
        };
        cache.save(&snap).expect("save cache");
        let root_mode = fs::metadata(cache.root()).unwrap().permissions().mode();
        assert_eq!(root_mode & 0o077, 0, "cache root must be 0700");
        let hub_dir_mode = fs::metadata(cache.hub_dir(&hub_id).unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(hub_dir_mode & 0o077, 0, "hub cache dir must be 0700");
        let file_mode = fs::metadata(cache.cache_path(&hub_id).unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(file_mode & 0o077, 0, "cache.json must be 0600");
    }

    #[test]
    fn run_upsert_syncs_thread_running_and_idle_without_thread_frame() {
        use ut_protocol::api::types::{AgentId, AgentSpec, Origin, OriginKind, RoleName};

        let mut store = ClientStore::new(HubId::from("hub-sync"));
        let lane = LaneId::from("th_sync");
        let run_id = RunId::from("r_sync_1");
        store.threads.insert(
            lane.clone(),
            ThreadView {
                relation: None,
                parent_lane: None,
                parent_run: None,
                children_summary: None,
                last_run_status: None,
                delegate_status: None,
                delegate_agent: None,
                id: lane.clone(),
                kind: ThreadKind::General,
                domain: ut_protocol::api::types::Domain::Work,
                title: Some("同步状态测试".into()),
                project_id: Some(ProjectId::from("pj_1")),
                role: RoleName::Main,
                agent_override: None,
                status: ThreadStatus::Idle,
                pinned: false,
                created_at: 1,
                last_item_at: Some(1),
                task_id: None,
                workdir: None,
                current_run: None,
                queued_inputs: 0,
                context_used: None,
                context_size: None,
                available_commands: Vec::new(),
                queue_paused: false,
                session_ref: None,
                session_node: None,
                session_agent: None,
                resolved_cwd: None,
            },
        );

        let mk_run = |status: RunStatus| RunView {
            id: run_id.clone(),
            lane: lane.clone(),
            status,
            origin: Origin {
                kind: OriginKind::Owner,
                label: "owner@desktop".into(),
            },
            agent: AgentSpec {
                agent: AgentId::from("agent"),
                model: None,
                thinking: None,
            },
            requested_agent: None,
            effective_agent: None,
            effective_agent_status: None,
            effective_agent_source: None,
            node: None,
            epoch: None,
            attempt: 1,
            started_at: 10,
            ended_at: (!matches!(status, RunStatus::Starting | RunStatus::Running)).then_some(20),
            stop_reason: (status == RunStatus::Done).then(|| "end_turn".into()),
            native_tools_unrestricted: false,
            snapshot_ref: None,
            snapshot_commit: None,
        };

        store.upsert_entity(EntityView::Run(mk_run(RunStatus::Running)));
        let t = store.threads.get(&lane).unwrap();
        assert_eq!(t.status, ThreadStatus::Running);
        assert_eq!(t.current_run.as_ref(), Some(&run_id));

        store.upsert_entity(EntityView::Run(mk_run(RunStatus::Done)));
        let t = store.threads.get(&lane).unwrap();
        assert_eq!(t.status, ThreadStatus::Idle);
        assert_eq!(t.current_run, None);

        store.upsert_entity(EntityView::Run(mk_run(RunStatus::Running)));
        store.upsert_entity(EntityView::Run(mk_run(RunStatus::Interrupted)));
        let t = store.threads.get(&lane).unwrap();
        assert_eq!(t.status, ThreadStatus::Interrupted);
        assert_eq!(t.current_run, None);
    }

    #[test]
    fn threads_for_project_excludes_archived_and_lists_separately() {
        use ut_protocol::api::types::RoleName;

        let mut store = ClientStore::new(HubId::from("hub-arch"));
        let pid = ProjectId::from("pj_a");
        let mk_thread = |id: &str, status: ThreadStatus| ThreadView {
            relation: None,
            parent_lane: None,
            parent_run: None,
            children_summary: None,
            last_run_status: None,
            delegate_status: None,
            delegate_agent: None,
            id: LaneId::from(id),
            kind: ThreadKind::General,
            domain: ut_protocol::api::types::Domain::Work,
            title: Some(id.into()),
            project_id: Some(pid.clone()),
            role: RoleName::Main,
            agent_override: None,
            status,
            pinned: false,
            created_at: 1,
            last_item_at: Some(2),
            task_id: None,
            workdir: None,
            current_run: None,
            queued_inputs: 0,
            context_used: None,
            context_size: None,
            available_commands: Vec::new(),
            queue_paused: false,
            session_ref: None,
            session_node: None,
            session_agent: None,
            resolved_cwd: None,
        };
        store.threads.insert(
            LaneId::from("th_active"),
            mk_thread("th_active", ThreadStatus::Idle),
        );
        store.threads.insert(
            LaneId::from("th_archived"),
            mk_thread("th_archived", ThreadStatus::Archived),
        );

        let mut parent = mk_thread("th_active", ThreadStatus::Idle);
        parent.children_summary = Some(ut_protocol::api::views::ChildrenSummary {
            total: 1,
            running: 1,
            ..Default::default()
        });
        store.upsert_entity(EntityView::Thread(parent.clone()));
        assert_eq!(store.threads[&parent.id], parent);
        assert!(!store.unread_threads.contains(&parent.id));
        assert!(!store.pending_reply_lanes.contains(&parent.id));

        let active = store.threads_for_project(&pid);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id.0, "th_active");

        let archived = store.archived_threads_for_project(&pid);
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].id.0, "th_archived");
    }

    #[test]
    fn streaming_durable_flush_never_rewinds_ahead_of_flush_deltas() {
        let mut store = ClientStore::new(HubId::from("hub-stream"));
        let lane = LaneId::from("console:main");
        let run = RunId::from("r_1");
        let item_id = ItemId::from("99");

        // Chunk 1 arrives via Durable(Item) with Streaming status.
        store.apply_durable(Durable {
            seq: 1,
            ts: 100,
            change: Change::Upsert {
                data: Box::new(EntityView::Item(TimelineItem {
                    id: item_id.clone(),
                    lane: lane.clone(),
                    run_id: Some(run.clone()),
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Streaming,
                    ts: 100,
                    ended_at: None,
                    author: None,
                    text: Some("hello ".into()),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                })),
            },
        });

        // Chunks 2 and 3 arrive live via Delta before the 1.5s SQLite flush.
        assert_eq!(
            store.apply_delta(Delta {
                run: run.clone(),
                item: item_id.clone(),
                chunk_seq: 1,
                text: "world".into(),
            }),
            DeltaApplyOutcome::Applied
        );
        assert_eq!(
            store.apply_delta(Delta {
                run: run.clone(),
                item: item_id.clone(),
                chunk_seq: 2,
                text: "!".into(),
            }),
            DeltaApplyOutcome::Applied
        );

        // Now an older SQLite flush Durable arrives carrying only "hello world" (trailing chunk 3).
        store.apply_durable(Durable {
            seq: 2,
            ts: 200,
            change: Change::Upsert {
                data: Box::new(EntityView::Item(TimelineItem {
                    id: item_id.clone(),
                    lane: lane.clone(),
                    run_id: Some(run.clone()),
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Streaming,
                    ts: 100,
                    ended_at: None,
                    author: None,
                    text: Some("hello world".into()),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                })),
            },
        });
        assert_eq!(
            store.items_for_lane(&lane)[0].text.as_deref(),
            Some("hello world!"),
            "older flush Durable must not rewind ahead-of-flush live Delta text"
        );

        // Final Done Durable always wins authoritatively.
        store.apply_durable(Durable {
            seq: 3,
            ts: 300,
            change: Change::Upsert {
                data: Box::new(EntityView::Item(TimelineItem {
                    id: item_id.clone(),
                    lane: lane.clone(),
                    run_id: Some(run),
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts: 100,
                    ended_at: Some(300),
                    author: None,
                    text: Some("hello world (final)".into()),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                })),
            },
        });
        assert_eq!(
            store.items_for_lane(&lane)[0].text.as_deref(),
            Some("hello world (final)")
        );
    }

    #[test]
    fn async_cache_writer_flushes_and_cancels_cleanly() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let store = HubCacheStore::new(dir.path());
        let hub_id = HubId::from("0123456789abcdef0123456789abcdef");
        let mut writer = AsyncCacheWriter::new(store.clone());

        let mut snap = ClientStore::new(hub_id.clone()).export_cache(
            None,
            None,
            WriteQueue::new(hub_id.clone()),
        );
        snap.last_seq = 77;
        assert_eq!(writer.flush_now(snap), None);

        let loaded = store.load(&hub_id).expect("load").expect("present");
        assert_eq!(loaded.last_seq, 77);

        writer.cancel_and_stop();
        store.remove(&hub_id).expect("remove");
        assert!(store.load(&hub_id).expect("load after remove").is_none());
    }
}
