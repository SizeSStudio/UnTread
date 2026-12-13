//! UI-independent client data store, waiting aggregation, and G5 `hub_id`-isolated cache
//! (`docs/tech/12-rust-migration.md` §5.1, §7.2 G5, `v030/README.md` Q7).

use std::collections::{BTreeMap, HashMap};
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
    HubStatus, InputView, ItemKind, ItemStatus, NodeView, OutboxView, ProgressView,
    ProjectStatusPage, ProjectView, ReviewView, RolesView, RunView, SeatPhase, SeatView, TaskView,
    ThreadKind, ThreadView, TimelineItem, WaitingKind, WaitingView,
};
use ut_protocol::api::{Bootstrap, QueryResult};

use crate::write_queue::WriteQueue;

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
    stream_chunk_seq: HashMap<ItemId, u32>,
}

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
            stream_chunk_seq: HashMap::new(),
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
            QueryResult::BlobRead(_) => {}
            QueryResult::ProjectEvents(_)
            | QueryResult::TodayBriefing(_)
            | QueryResult::KbOverview(_)
            | QueryResult::KbSearch(_) => {}
        }
        Ok(())
    }

    fn upsert_entity(&mut self, view: EntityView) {
        match view {
            EntityView::Thread(t) => {
                self.threads.insert(t.id.clone(), t);
            }
            EntityView::Run(r) => {
                self.runs.insert(r.id.clone(), r);
            }
            EntityView::Input(i) => {
                let list = self.inputs_by_lane.entry(i.lane.clone()).or_default();
                if let Some(existing) = list.iter_mut().find(|x| x.id == i.id) {
                    *existing = i;
                } else {
                    list.push(i);
                    list.sort_by_key(|x| x.ts);
                }
            }
            EntityView::Item(item) => self.upsert_timeline_item(item),
            EntityView::Approval(a) => {
                self.approvals.insert(a.id.clone(), a);
            }
            EntityView::Outbox(o) => {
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

    fn upsert_timeline_item(&mut self, item: TimelineItem) {
        let lane = item.lane.clone();
        let list = self.items_by_lane.entry(lane).or_default();
        if let Some(existing) = list.iter_mut().find(|x| x.id == item.id) {
            // Preserve locally accumulated streaming text if a status-only update arrives empty.
            if item.text.is_none()
                && existing.text.is_some()
                && item.status == ItemStatus::Streaming
            {
                let prev_text = existing.text.clone();
                *existing = item;
                existing.text = prev_text;
            } else {
                *existing = item;
            }
        } else {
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
                WaitingKind::Approval | WaitingKind::OutboxConfirm | WaitingKind::AwaitingAuth => {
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

    /// Projects sorted alphabetically by name for deterministic sidebar order.
    pub fn projects_sorted(&self) -> Vec<&ProjectView> {
        let mut list: Vec<&ProjectView> = self.projects.values().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        list
    }

    /// Global main conversation lane (`kind == ThreadKind::Main`).
    pub fn main_thread(&self) -> Option<&ThreadView> {
        self.threads.values().find(|t| t.kind == ThreadKind::Main)
    }

    /// Threads belonging to `project_id`, pinned first then newest activity first.
    pub fn threads_for_project(&self, project_id: &ProjectId) -> Vec<&ThreadView> {
        let mut list: Vec<&ThreadView> = self
            .threads
            .values()
            .filter(|t| t.project_id.as_ref() == Some(project_id))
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
}
