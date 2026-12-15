//! S3 controller methods on [`DesktopAppState`]: owner-only chart & `self/` pages, five-ring
//! summary, and browser MCP discovery status.

use ut_protocol::api::Command;
use ut_protocol::api::views::{
    BrowserMcpStatusView, FiveRingsView, OwnerChartView, SelfPageContentView,
};

use super::{DesktopAppState, PendingWriteAction, ToastTone};

impl DesktopAppState {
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
