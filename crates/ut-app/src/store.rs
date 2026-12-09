//! Reactive `Copy` store handle bridging `ut_client::app_state::DesktopAppState` into nsh views.
//!
//! Stores `DesktopAppState` inside `nsh_core::Stored` (zero full-state cloning and compatible with
//! non-`Clone` live network transports) paired with a monotonic revision `Signal<u64>` for tracking.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use nsh_core::prelude::*;
use ut_client::app_state::{DesktopAppState, ProjectTab, WaitingFilter};
use ut_client::blob_spool::UploadWakeup;
use ut_protocol::api::Decision;
use ut_protocol::api::types::{
    ActionId, ApprovalId, ClientOpId, DeviceId, ItemId, LaneId, OutboxId, ProjectId,
};

use crate::ui::controls::pick_directory_async;

/// Yields once to the UI event loop between bounded upload chunk batches.
#[derive(Default)]
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// Reactive handle to [`DesktopAppState`] (`Copy` so event closures capture it freely).
#[derive(Clone, Copy)]
pub(crate) struct AppStore {
    pub owner: Owner,
    inner: Stored<DesktopAppState>,
    rev: Signal<u64>,
}

impl AppStore {
    /// The saved paired hub, live; the demo only while nothing is paired (#378).
    pub(crate) fn startup(show_demo_controls: bool) -> Self {
        let mut state = crate::create_startup_state();
        state.show_demo_controls = show_demo_controls && state.is_demo_mode;
        Self {
            owner: Owner::current(),
            inner: stored(state),
            rev: signal(0),
        }
    }

    /// Reads state reactively (tracks `rev` so `computed` / UI closures re-run on mutations).
    pub(crate) fn read<R>(self, f: impl FnOnce(&DesktopAppState) -> R) -> R {
        let _ = self.rev.get();
        self.inner.with(|app| f(app))
    }

    /// Reads state without subscribing to reactive updates (safe inside event handlers).
    pub(crate) fn read_untracked<R>(self, f: impl FnOnce(&DesktopAppState) -> R) -> R {
        self.inner.with(|app| f(app))
    }

    /// Mutates state in place and notifies all reactive subscribers.
    pub(crate) fn mutate<R>(self, f: impl FnOnce(&mut DesktopAppState) -> R) -> R {
        let result = self.inner.with(f);
        self.rev.update(|v| *v = v.wrapping_add(1));
        result
    }

    pub(crate) fn open_main_chat(self) {
        self.mutate(DesktopAppState::open_main_chat);
    }

    /// One pump of inbound frames, write receipts and (on a live link) drops and redials. Notifies
    /// subscribers only when something changed, so an idle pump doesn't re-render.
    pub(crate) fn poll_events(self) {
        if self.inner.with(DesktopAppState::poll_events) {
            self.rev.update(|v| *v = v.wrapping_add(1));
        }
    }

    pub(crate) fn open_waiting(self) {
        self.mutate(DesktopAppState::open_waiting);
    }

    pub(crate) fn open_seat(self) {
        self.mutate(DesktopAppState::open_seat);
    }

    pub(crate) fn open_project(self, project_id: ProjectId, tab: ProjectTab) {
        self.mutate(|app| app.open_project(project_id, tab));
    }

    pub(crate) fn select_project_tab(self, tab: ProjectTab) {
        self.mutate(|app| app.select_project_tab(tab));
    }

    pub(crate) fn select_thread(self, lane: LaneId) {
        self.mutate(|app| app.select_thread(lane));
    }

    pub(crate) fn create_project_thread(self) {
        self.mutate(|app| {
            let count = app.active_project_id().map_or(1, |pid| {
                app.session.store.threads_for_project(&pid).len() + 1
            });
            let _ = app.create_thread_in_active_project(Some(format!("新线程 #{count}")));
        });
    }

    fn drive_upload_pump(self, initial_wakeup: Option<UploadWakeup>) {
        if initial_wakeup.is_none() && !self.read_untracked(DesktopAppState::has_active_uploads) {
            return;
        }
        self.owner.run(|| {
            spawn(async move {
                let mut pending_wake = initial_wakeup;
                loop {
                    if let Some(wake) = pending_wake.take() {
                        wake.wait().await;
                    } else {
                        YieldOnce::default().await;
                    }
                    let (progressed, has_active, next_wake) = self.mutate(|app| {
                        let progressed = app.poll_events();
                        (
                            progressed,
                            app.has_active_uploads(),
                            app.active_upload_wakeup(),
                        )
                    });
                    if !has_active {
                        break;
                    }
                    if next_wake.is_some() {
                        pending_wake = next_wake;
                    } else if !progressed {
                        break;
                    }
                }
            });
        });
    }

    pub(crate) fn submit_composer(self) {
        let wakeup = self.mutate(|app| {
            let _ = app.submit_composer();
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
    }

    pub(crate) fn retry_failed_unsent(self, lane: LaneId, entry_id: u64) {
        let wakeup = self.mutate(|app| {
            let _ = app.retry_failed_unsent(&lane, entry_id);
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
    }

    pub(crate) fn discard_failed_unsent(self, lane: LaneId, entry_id: u64) {
        self.mutate(|app| {
            let _ = app.discard_failed_unsent(&lane, entry_id);
        });
    }

    pub(crate) fn trigger_patrol(self, project_id: ProjectId) {
        self.mutate(|app| app.trigger_patrol(project_id));
    }

    pub(crate) fn request_action(self, project_id: ProjectId, action_id: ActionId) {
        self.mutate(|app| app.request_action(project_id, action_id));
    }

    pub(crate) fn confirm_pending_action(self) {
        self.mutate(DesktopAppState::confirm_pending_action);
    }

    pub(crate) fn cancel_pending_action(self) {
        self.mutate(DesktopAppState::cancel_pending_action);
    }

    pub(crate) fn pick_and_add_project(self) {
        self.owner.run(|| {
            pick_directory_async("添加项目目录", move |dir| {
                self.mutate(|app| {
                    let _ = app.add_project_directory(dir);
                });
            });
        });
    }

    pub(crate) fn close_open_thread(self, lane: LaneId) {
        self.mutate(|app| app.close_open_thread(&lane));
    }

    pub(crate) fn toggle_diff_panel(self) {
        self.mutate(DesktopAppState::toggle_diff_panel);
    }

    pub(crate) fn open_diff_for_file(self, file: Option<String>) {
        self.mutate(|app| app.open_diff_for_file(file));
    }

    pub(crate) fn toggle_diff_mode(self) {
        self.mutate(DesktopAppState::toggle_diff_mode);
    }

    pub(crate) fn select_diff_file(self, path: String) {
        self.mutate(|app| app.select_diff_file(path));
    }

    pub(crate) fn toggle_progress(self) {
        self.mutate(DesktopAppState::toggle_progress);
    }

    pub(crate) fn toggle_tool_expanded(self, item_id: ItemId) {
        self.mutate(|app| app.toggle_tool_expanded(&item_id));
    }

    pub(crate) fn set_active_thread_agent(self, agent_id: Option<&'static str>) {
        self.mutate(|app| app.set_active_thread_agent(agent_id));
    }

    pub(crate) fn stop_active_run(self) {
        self.mutate(DesktopAppState::stop_active_run);
    }

    pub(crate) fn resume_active_run(self) {
        self.mutate(DesktopAppState::resume_active_run);
    }

    pub(crate) fn simulate_live_stream(self) {
        self.mutate(DesktopAppState::simulate_live_stream_on_active_lane);
    }

    pub(crate) fn open_html_in_browser(self, path: String) {
        let spawn_os = crate::should_spawn_os_browser();
        self.mutate(|app| {
            let _ = app.open_html_artifact(&path, spawn_os);
        });
    }

    pub(crate) fn set_waiting_filter(self, filter: WaitingFilter) {
        self.mutate(|app| app.set_waiting_filter(filter));
    }

    pub(crate) fn select_waiting_item(self, id: String) {
        self.mutate(|app| app.select_waiting_item(id));
    }

    pub(crate) fn set_approval_reply_draft(self, id: ApprovalId, text: String) {
        self.mutate(|app| app.set_approval_reply_draft(id, text));
    }

    pub(crate) fn set_approval_reject_reason(self, id: ApprovalId, text: String) {
        self.mutate(|app| app.set_approval_reject_reason(id, text));
    }

    pub(crate) fn decide_approval_at_version(
        self,
        id: ApprovalId,
        decision: Decision,
        rendered_version: Option<u32>,
    ) {
        self.mutate(|app| app.decide_approval(id, decision, rendered_version));
    }

    pub(crate) fn acknowledge_approval_version(self, id: ApprovalId, expected_banner_version: u32) {
        self.mutate(|app| {
            let _ = app.acknowledge_approval_version(&id, expected_banner_version);
        });
    }

    pub(crate) fn simulate_stale_conflict(self, outbox_id: OutboxId) {
        self.mutate(|app| app.simulate_stale_conflict_on_outbox(&outbox_id));
    }

    pub(crate) fn set_outbox_draft(self, id: OutboxId, text: String) {
        self.mutate(|app| app.set_outbox_draft(id, text));
    }

    pub(crate) fn save_outbox_edit(self, id: OutboxId) {
        self.mutate(|app| app.save_outbox_edit(id));
    }

    pub(crate) fn sync_outbox_to_latest(self, id: OutboxId) {
        self.mutate(|app| app.sync_outbox_to_latest(&id));
    }

    pub(crate) fn approve_outbox(self, id: OutboxId) {
        self.mutate(|app| {
            let _ = app.approve_outbox(&id);
        });
    }

    pub(crate) fn run_outbox_preflight(self, id: OutboxId) {
        self.mutate(|app| app.run_outbox_preflight(id));
    }

    pub(crate) fn retry_outbox(self, id: OutboxId) {
        self.mutate(|app| {
            let _ = app.retry_outbox(id);
        });
    }

    pub(crate) fn dismiss_failed_write(self, op_id: ClientOpId) {
        self.mutate(|app| {
            let _ = app.dismiss_failed_write(&op_id);
        });
    }

    pub(crate) fn simulate_seat_fallback(self) {
        self.mutate(DesktopAppState::simulate_seat_fallback);
    }

    pub(crate) fn simulate_seat_blocked(self) {
        self.mutate(DesktopAppState::simulate_seat_blocked);
    }

    pub(crate) fn simulate_seat_restore_primary(self) {
        self.mutate(DesktopAppState::simulate_seat_restore_primary);
    }

    pub(crate) fn open_pairing(self) {
        self.mutate(DesktopAppState::open_pairing);
    }

    pub(crate) fn set_pairing_link_input(self, value: String) {
        self.mutate(|app| app.set_pairing_link_input(value));
    }

    pub(crate) fn set_pairing_device_name(self, value: String) {
        self.mutate(|app| app.set_pairing_device_name(value));
    }

    pub(crate) fn submit_pairing_link(self) {
        self.mutate(|app| {
            let _ = app.submit_pairing_link();
        });
    }

    pub(crate) fn generate_pair_invite(self) {
        self.mutate(DesktopAppState::generate_pair_invite);
    }

    pub(crate) fn remove_device(self, device: DeviceId) {
        self.mutate(|app| app.remove_device(device));
    }

    pub(crate) fn unpair_current_hub(self) {
        self.mutate(DesktopAppState::unpair_current_hub);
    }

    pub(crate) fn simulate_wrong_hub_refusal(self) {
        self.mutate(DesktopAppState::simulate_wrong_hub_refusal);
    }
}
