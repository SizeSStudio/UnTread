//! S3 controller methods on [`DesktopAppState`]: owner-only chart & `self/` pages, five-ring
//! summary, and browser MCP discovery status.

use std::path::PathBuf;

use ut_protocol::api::Command;
use ut_protocol::api::views::{
    BrowserMcpStatusView, FiveRingsView, OwnerChartView, SelfPageContentView,
};

use super::board::BoardCardTarget;
use super::{DesktopAppState, DesktopRoute, PendingWriteAction, ProjectMode, ToastTone};

impl DesktopAppState {
    /// Opens the S3 cross-project 5-column Kanban board (`DesktopRoute::Board`).
    pub fn open_board(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Board;
        self.user_navigated_since_startup = true;
    }

    /// Opens the S3 Five-Ring (`办 / 读 / 参 / 觉 / 改`) overview and refreshes live metrics.
    pub fn open_five_rings(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::FiveRings;
        self.user_navigated_since_startup = true;
        self.refresh_five_rings();
    }

    /// Opens the S3 owner-only chart & `self/` workspace on the Bazi tab and refreshes live chart data.
    pub fn open_chart(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Chart;
        self.chart_tab_target = "bazi";
        self.chart_tab_seq = self.chart_tab_seq.wrapping_add(1);
        self.user_navigated_since_startup = true;
        self.refresh_owner_chart();
    }

    /// Atomically opens the S3 owner-only chart workspace directly on the `self/` reader tab and
    /// loads the requested `self/*.md` page without a race against synchronous route mounting.
    pub fn open_chart_self_page(&mut self, path: impl Into<String>) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Chart;
        self.chart_tab_target = "self";
        self.chart_tab_seq = self.chart_tab_seq.wrapping_add(1);
        self.user_navigated_since_startup = true;
        self.refresh_owner_chart();
        self.open_self_page(path);
    }

    /// Toggles the S3 collapsible bottom embedded PTY terminal drawer (`⌘J`).
    pub fn toggle_terminal(&mut self) {
        self.terminal_open = !self.terminal_open;
    }

    /// Closes the S3 embedded PTY terminal drawer.
    pub fn close_terminal(&mut self) {
        self.terminal_open = false;
    }

    /// Navigates from a card on the S3 cross-project Kanban board to its owning destination.
    pub fn open_board_target(&mut self, target: BoardCardTarget) {
        match target {
            BoardCardTarget::Thread(lane) => self.select_thread(lane),
            BoardCardTarget::Project(project_id) => {
                self.open_project(project_id, ProjectMode::Dossier);
            }
            BoardCardTarget::Outbox(outbox_id) => {
                self.open_outbox_inspector(outbox_id);
            }
            BoardCardTarget::Waiting => self.open_waiting(),
        }
    }

    /// Resolves the best working directory for the embedded PTY terminal from the active project
    /// (falling back to the current user's `$HOME` when outside a local project).
    pub fn active_terminal_cwd(&self) -> Option<PathBuf> {
        let project_id = match &self.route {
            DesktopRoute::Project { project_id, .. } => Some(project_id.clone()),
            _ => self
                .session
                .store
                .threads
                .get(&self.active_lane)
                .and_then(|t| t.project_id.clone()),
        };
        if let Some(pid) = project_id
            && let Some(proj) = self.session.store.projects.get(&pid)
            && let Some(path) = proj.dirs.iter().find_map(|dir| {
                let trimmed = dir.path.trim();
                if trimmed.is_empty() {
                    return None;
                }
                let p = PathBuf::from(trimmed);
                p.is_dir().then_some(p)
            })
        {
            return Some(path);
        }
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
    }

    /// Requests the owner's chart + `self/` page index (`Query::OwnerChart`).
    pub fn refresh_owner_chart(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.owner_chart_loading = true;
        self.owner_chart_error = None;
        if let Err(err) = self.session.load_owner_chart() {
            self.owner_chart_loading = false;
            self.owner_chart_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    /// Requests one `self/*.md` page (`Query::OwnerSelfPage`).
    pub fn open_self_page(&mut self, path: impl Into<String>) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        let path = path.into();
        self.owner_self_page_loading = true;
        self.owner_self_page_error = None;
        if let Err(err) = self.session.load_owner_self_page(path) {
            self.owner_self_page_loading = false;
            self.owner_self_page_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    /// Saves the owner's birth profile to `agent-home/self.yaml` and recomputes the chart.
    /// Requires an active connection so birth info is never queued offline into `cache.json`.
    pub fn save_owner_self_profile(
        &mut self,
        birth_date: String,
        birth_time: String,
        gender: String,
        timezone: Option<String>,
        place: Option<String>,
    ) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        if !self.session.connection.state().is_connected() {
            let msg = "当前离线，请在连接主端后再保存出生信息".to_owned();
            self.owner_chart_error = Some(msg.clone());
            self.push_toast(msg, ToastTone::Danger);
            return false;
        }
        match self.session.send_command(Command::OwnerSelfProfileSave {
            birth_date,
            birth_time,
            gender,
            timezone,
            place,
        }) {
            Ok(op_id) => {
                self.owner_chart_saving = true;
                self.owner_chart_error = None;
                self.pending_actions
                    .insert(op_id, PendingWriteAction::SaveOwnerSelfProfile);
                self.push_toast("正在保存并重算命盘…", ToastTone::Pending);
                self.poll_events();
                true
            }
            Err(err) => {
                self.owner_chart_error = Some(err.to_string());
                self.push_toast(format!("保存出生信息失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Requests the live five-ring overview (`Query::FiveRingsSummary`).
    pub fn refresh_five_rings(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.five_rings_loading = true;
        self.five_rings_error = None;
        if let Err(err) = self.session.load_five_rings_summary() {
            self.five_rings_loading = false;
            self.five_rings_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    /// Requests browser MCP integration & CLI availability status (`Query::BrowserMcpStatus`).
    pub fn refresh_browser_mcp_status(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.browser_mcp_loading = true;
        if self.session.load_browser_mcp_status().is_err() {
            self.browser_mcp_loading = false;
        } else {
            self.poll_events();
        }
    }

    pub(crate) fn apply_owner_chart_reply(&mut self, view: OwnerChartView) {
        self.owner_chart = Some(view);
        self.owner_chart_loading = false;
        self.owner_chart_saving = false;
        self.owner_chart_error = None;
    }

    pub(crate) fn apply_owner_self_page_reply(&mut self, page: SelfPageContentView) {
        self.owner_self_page = Some(page);
        self.owner_self_page_loading = false;
        self.owner_self_page_error = None;
    }

    pub(crate) fn apply_five_rings_reply(&mut self, view: FiveRingsView) {
        self.five_rings = Some(view);
        self.five_rings_loading = false;
        self.five_rings_error = None;
    }

    pub(crate) fn apply_browser_mcp_status_reply(&mut self, status: BrowserMcpStatusView) {
        self.browser_mcp_status = Some(status);
        self.browser_mcp_loading = false;
    }
}
