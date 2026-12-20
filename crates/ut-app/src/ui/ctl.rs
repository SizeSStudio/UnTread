//! Opt-in local Unix-domain inspection/control IPC for live end-to-end verification (`ui-cli` style).
//!
//! Strictly disabled by default: only activated when explicitly configured via `--ctl-socket <path>`
//! or `UT_CTL_SOCKET=<path>`. Binds an owner-only (`0600`) local Unix socket with zero network
//! exposure and never accesses credentials or private keys.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use ut_client::app_state::{
    DesktopAppState, DesktopRoute, InspectorState, ProjectMode, SettingsSection,
};
use ut_protocol::api::types::{LaneId, ProjectId};
use ut_protocol::api::views::ThreadStatus;

use crate::store::AppStore;

static CTL_SOCKET_PATH: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn socket_slot() -> &'static Mutex<Option<PathBuf>> {
    CTL_SOCKET_PATH.get_or_init(|| Mutex::new(None))
}

/// Configures the opt-in local control socket path (called from `main()` for `--ctl-socket`).
pub fn set_ctl_socket_path(path: Option<PathBuf>) {
    *socket_slot().lock().unwrap_or_else(|p| p.into_inner()) = path;
}

fn configured_socket_path() -> Option<PathBuf> {
    if let Some(p) = socket_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
    {
        return Some(p);
    }
    std::env::var_os("UT_CTL_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CtlRequest {
    /// Snapshot of current UI route, connection state, active lane, counts, and diff summary.
    State,
    /// Timeline items of `lane` (defaults to the active lane).
    Timeline {
        #[serde(default)]
        lane: Option<String>,
    },
    /// Navigates the UI to a route or thread.
    Navigate {
        route: String,
        #[serde(default)]
        lane: Option<String>,
        #[serde(default)]
        project: Option<String>,
    },
    /// Sets composer text on the active lane and submits it.
    Send { text: String },
    /// Opens `活页 · Diff` for the active lane and returns the current diff payload summary.
    InspectDiff,
}

#[derive(Debug, Serialize)]
pub struct CtlResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CtlResponse {
    fn ok(data: serde_json::Value) -> Self {
        Self {
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(msg.into()),
        }
    }
}

fn route_label(route: &DesktopRoute) -> String {
    match route {
        DesktopRoute::Today => "today".to_owned(),
        DesktopRoute::MainChat => "main_chat".to_owned(),
        DesktopRoute::Project {
            project_id,
            mode: ProjectMode::Dossier,
        } => format!("project:{}:dossier", project_id.0),
        DesktopRoute::Project {
            project_id,
            mode: ProjectMode::Thread,
        } => format!("project:{}:thread", project_id.0),
        DesktopRoute::Waiting => "waiting".to_owned(),
        DesktopRoute::Seat => "seat".to_owned(),
        DesktopRoute::Pairing => "pairing".to_owned(),
        DesktopRoute::Settings(sec) => format!("settings:{sec:?}"),
        DesktopRoute::Knowledge => "knowledge".to_owned(),
        DesktopRoute::Board => "board".to_owned(),
        DesktopRoute::FiveRings => "five_rings".to_owned(),
        DesktopRoute::Chart => "chart".to_owned(),
    }
}

pub(crate) fn execute_request(store: AppStore, req: CtlRequest) -> CtlResponse {
    match req {
        CtlRequest::State => {
            let snap = store.read_untracked(snapshot_state);
            CtlResponse::ok(snap)
        }
        CtlRequest::Timeline { lane } => {
            let snap = store.read_untracked(|app| {
                let target = lane.map(LaneId).unwrap_or_else(|| app.active_lane.clone());
                let items: Vec<serde_json::Value> = app
                    .session
                    .store
                    .items_for_lane(&target)
                    .iter()
                    .map(|it| {
                        serde_json::json!({
                            "id": it.id.0,
                            "kind": it.kind,
                            "status": it.status,
                            "text_len": it.text.as_deref().map_or(0, str::len),
                            "text": it.text,
                            "has_tool_diff": it.tool.as_ref().and_then(|t| t.diff.as_ref()).is_some(),
                        })
                    })
                    .collect();
                serde_json::json!({
                    "lane": target.0,
                    "count": items.len(),
                    "items": items,
                })
            });
            CtlResponse::ok(snap)
        }
        CtlRequest::Navigate {
            route,
            lane,
            project,
        } => {
            if let Some(lane_id) = lane {
                store.select_thread(LaneId(lane_id));
            } else {
                match route.as_str() {
                    "today" => store.open_today(),
                    "main_chat" => store.open_main_chat(),
                    "waiting" => store.open_waiting(),
                    "settings" => store.open_settings(SettingsSection::General),
                    "knowledge" => store.open_knowledge(),
                    "board" => store.open_board(),
                    "project" => {
                        let Some(pid) = project else {
                            return CtlResponse::err("navigate route=project requires `project`");
                        };
                        store.open_project(ProjectId(pid), ProjectMode::Dossier);
                    }
                    other => return CtlResponse::err(format!("unknown route: {other}")),
                }
            }
            CtlResponse::ok(store.read_untracked(snapshot_state))
        }
        CtlRequest::Send { text } => {
            store.set_composer_draft(text);
            store.submit_or_confirm();
            CtlResponse::ok(store.read_untracked(snapshot_state))
        }
        CtlRequest::InspectDiff => {
            store.open_diff_inspector(None);
            let diff = store.read_untracked(|app| {
                let d = app.session.store.diffs_by_lane.get(&app.active_lane);
                let parsed = app.active_lane_diffs();
                serde_json::json!({
                    "lane": app.active_lane.0,
                    "inspector_open": matches!(app.inspector, Some(InspectorState::ThreadArtifact(_))),
                    "file_count": parsed.len(),
                    "has_unified": d.and_then(|p| p.unified.as_deref()).is_some_and(|u| !u.is_empty()),
                    "unified_len": d.and_then(|p| p.unified.as_deref()).map_or(0, str::len),
                })
            });
            CtlResponse::ok(diff)
        }
    }
}

fn snapshot_state(app: &DesktopAppState) -> serde_json::Value {
    let running_lanes: Vec<&str> = app
        .session
        .store
        .threads
        .values()
        .filter(|t| t.current_run.is_some() || t.status == ThreadStatus::Running)
        .map(|t| t.id.0.as_str())
        .collect();
    let diff = app.session.store.diffs_by_lane.get(&app.active_lane);
    serde_json::json!({
        "route": route_label(&app.route),
        "active_lane": app.active_lane.0,
        "connected": app.session.connection.state().is_connected(),
        "demo": app.is_demo_mode,
        "thread_count": app.session.store.threads.len(),
        "project_count": app.session.store.projects.len(),
        "waiting_count": app.session.store.waiting_count(),
        "running_lanes": running_lanes,
        "composer_draft": app.composer.draft,
        "active_diff_files": app.active_lane_diffs().len(),
        "active_diff_has_unified": diff.and_then(|d| d.unified.as_deref()).is_some_and(|u| !u.is_empty()),
    })
}

/// Live IPC bridge polled on the desktop UI interval pump.
pub(crate) struct CtlServer {
    #[cfg(unix)]
    rx: std::sync::mpsc::Receiver<(CtlRequest, std::sync::mpsc::SyncSender<CtlResponse>)>,
    #[cfg(unix)]
    socket_path: PathBuf,
}

impl CtlServer {
    /// Starts the opt-in Unix socket listener if `--ctl-socket` / `UT_CTL_SOCKET` was configured.
    pub(crate) fn start_if_configured() -> Option<Self> {
        #[cfg(unix)]
        {
            use std::io::{BufRead as _, BufReader, Write as _};
            use std::os::unix::fs::PermissionsExt as _;
            use std::os::unix::net::UnixListener;

            let path = configured_socket_path()?;
            let _ = std::fs::remove_file(&path);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let listener = match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("ut-app ctl socket bind failed ({}): {err}", path.display());
                    return None;
                }
            };
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            let (tx, rx) =
                std::sync::mpsc::channel::<(CtlRequest, std::sync::mpsc::SyncSender<CtlResponse>)>(
                );
            let _ = std::thread::Builder::new()
                .name("ut-app-ctl".to_owned())
                .spawn(move || {
                    for stream in listener.incoming() {
                        let Ok(mut stream) = stream else { break };
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
                        let Ok(reader_stream) = stream.try_clone() else {
                            continue;
                        };
                        let mut reader = BufReader::new(reader_stream);
                        let mut line = String::new();
                        while reader.read_line(&mut line).unwrap_or(0) > 0 {
                            let resp = match serde_json::from_str::<CtlRequest>(line.trim()) {
                                Ok(req) => {
                                    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                                    if tx.send((req, reply_tx)).is_err() {
                                        break;
                                    }
                                    reply_rx
                                        .recv_timeout(std::time::Duration::from_secs(5))
                                        .unwrap_or_else(|_| CtlResponse::err("ui thread timeout"))
                                }
                                Err(err) => CtlResponse::err(format!("invalid json: {err}")),
                            };
                            if let Ok(mut out) = serde_json::to_vec(&resp) {
                                out.push(b'\n');
                                if stream.write_all(&out).is_err() {
                                    break;
                                }
                            }
                            line.clear();
                        }
                    }
                });
            Some(Self {
                rx,
                socket_path: path,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = configured_socket_path();
            None
        }
    }

    /// Drains pending IPC requests on the UI thread (non-blocking).
    pub(crate) fn poll(&self, store: AppStore) {
        #[cfg(unix)]
        {
            while let Ok((req, reply_tx)) = self.rx.try_recv() {
                let resp = execute_request(store, req);
                let _ = reply_tx.send(resp);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = store;
        }
    }
}

#[cfg(unix)]
impl Drop for CtlServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::prelude::*;
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    #[component]
    fn CtlTestApp() -> impl IntoElement {
        let store = AppStore::from_state(DesktopAppState::new_connected_demo());

        let st = execute_request(store, CtlRequest::State);
        assert!(st.ok);
        assert_eq!(st.data.as_ref().unwrap()["connected"], true);

        let nav = execute_request(
            store,
            CtlRequest::Navigate {
                route: "main_chat".into(),
                lane: None,
                project: None,
            },
        );
        assert!(nav.ok);
        assert_eq!(nav.data.as_ref().unwrap()["route"], "main_chat");

        let sent = execute_request(
            store,
            CtlRequest::Send {
                text: "ctl smoke ping".into(),
            },
        );
        assert!(sent.ok);

        let tl = execute_request(store, CtlRequest::Timeline { lane: None });
        assert!(tl.ok);
        assert!(
            tl.data.as_ref().unwrap()["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|it| it["text"].as_str() == Some("ctl smoke ping"))
        );

        let diff = execute_request(store, CtlRequest::InspectDiff);
        assert!(diff.ok);
        assert_eq!(diff.data.as_ref().unwrap()["inspector_open"], true);

        view().w_full().h_full().child(text("ok").test_id("ctl-ok"))
    }

    #[test]
    fn ctl_execute_request_inspects_navigates_and_sends() {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(640.0), Points(480.0)),
            ..EngineConfig::new(Root::of::<CtlTestApp>())
        })
        .expect("headless start");
        app.wait_for("id:ctl-ok").expect("ctl test mounted");
    }
}
