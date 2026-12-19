//! Reactive `Copy` store handle bridging `ut_client::app_state::DesktopAppState` into nsh views.
//!
//! Stores `DesktopAppState` inside `nsh_core::Stored` (zero full-state cloning and compatible with
//! non-`Clone` live network transports) paired with a monotonic revision `Signal<u64>` for tracking.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use nsh_core::prelude::*;
use ut_client::app_state::composer_assist::{ComposerMention, SlashCandidate};
use ut_client::app_state::{
    AssistTarget, DesktopAppState, DesktopRoute, DossierComposerMode, HtmlViewport, InspectorState,
    InspectorWidthPreset, PaletteTarget, ProjectMode, ProjectTimelineFilter, SettingsSection, ThreadArtifactTab, ToastTone, TodayProjectTab, WaitingFilter,
    event_follow_up_prompt,
};
use ut_client::preferences::{FontScale, LocalUpdateMode, NotificationMode, SendShortcut, ThemeMode};
use ut_client::blob_spool::UploadWakeup;
use ut_protocol::api::Decision;
use ut_protocol::api::types::{
    ActionId, ApprovalId, ClientOpId, DeviceId, ItemId, LaneId, OutboxId, ProjectId, RoleName,
};
use ut_protocol::api::views::{
    BodyEntryKindView, ChannelKind, CrosscheckSourcesView, HubSettingsPatch, LearningDomainView,
    OutlookHorizonView, OutlookItemView, PersonalReviewKindView, PersonalReviewStatusView,
    ProjectEventCategory, ProjectEventView, RevisitFeelingView, RuleDecision, SelfItemKindView,
    SelfItemPolarityView, SelfItemStatusView, SnoozePresetKind,
};

use crate::ui::controls::{pick_directory_async, pick_files_async};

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

/// The settings section hosting the soul groups (水位、学到的、夜间记忆沉淀).
pub(crate) const SOUL_SETTINGS_SECTION: SettingsSection = SettingsSection::General;

/// Reactive handle to [`DesktopAppState`] (`Copy` so event closures capture it freely).
#[derive(Clone, Copy)]
pub(crate) struct AppStore {
    pub owner: Owner,
    inner: Stored<DesktopAppState>,
    rev: Signal<u64>,
    /// Scoped revision for high-frequency composer draft / IME edits so keystrokes only
    /// re-evaluate composer & assist widgets instead of invalidating the sidebar and transcript.
    composer_rev: Signal<u64>,
    /// Set when something asks for the dossier composer's focus (`+ 新线程`, the sidebar `+`);
    /// the composer takes it as it renders and clears it.
    pub dossier_focus_request: Signal<bool>,
    /// Bumped when the thread composer should get the focus back (after a submit, a lane switch).
    pub composer_focus_tick: Signal<u64>,
    /// True while a composer multiline field holds keyboard focus (gates empty-composer `↑`/`↓` recall).
    pub composer_focused: Signal<bool>,
    /// Bumped when the in-thread `⌘F` find input should be focused.
    pub transcript_find_focus_tick: Signal<u64>,
    /// Bumped when `R` in `等你 N` asks to focus the active approval card's rejection-reason input.
    pub waiting_reject_focus_tick: Signal<u64>,
    /// Laid-out widths (pt) of the stage and the `活页`: where a divider drag starts from.
    pub stage_width: Signal<f32>,
    pub inspector_width_px: Signal<f32>,
    /// The global `⌘⇧N` 随手记 sheet. UI-only: the text never enters `DesktopAppState`, so a
    /// dismissed draft leaves nothing behind.
    pub quick_note_open: Signal<bool>,
    pub quick_note_draft: Signal<String>,
}

impl AppStore {
    /// The saved paired hub, live; the demo only while nothing is paired (#378).
    ///
    /// Startup default route (Direction A v8 / D26): unpaired live clients open `Pairing`; paired
    /// live clients and demo sessions land on `DesktopRoute::Today`.
    pub(crate) fn startup(show_demo_controls: bool) -> Self {
        let mut state = crate::create_startup_state();
        state.show_demo_controls = show_demo_controls && state.is_demo_mode;
        if state.is_unpaired() && !state.is_demo_mode {
            state.open_pairing();
        } else {
            state.route = DesktopRoute::Today;
        }
        // A pinned Light / Dark choice from `preferences.json` paints the very first frame; `System`
        // is already what the surface starts in.
        let theme_mode = state.preferences.theme_mode;
        if theme_mode != ThemeMode::System {
            crate::ui::apply_theme_mode(theme_mode);
        }
        Self {
            owner: Owner::current(),
            inner: stored(state),
            rev: signal(0),
            composer_rev: signal(0),
            dossier_focus_request: signal(false),
            composer_focus_tick: signal(0),
            composer_focused: signal(false),
            transcript_find_focus_tick: signal(0),
            waiting_reject_focus_tick: signal(0),
            stage_width: signal(0.0),
            inspector_width_px: signal(0.0),
            quick_note_open: signal(false),
            quick_note_draft: signal(String::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_state(state: DesktopAppState) -> Self {
        Self {
            owner: Owner::current(),
            inner: stored(state),
            rev: signal(0),
            composer_rev: signal(0),
            dossier_focus_request: signal(false),
            composer_focus_tick: signal(0),
            composer_focused: signal(false),
            transcript_find_focus_tick: signal(0),
            waiting_reject_focus_tick: signal(0),
            stage_width: signal(0.0),
            inspector_width_px: signal(0.0),
            quick_note_open: signal(false),
            quick_note_draft: signal(String::new()),
        }
    }

    /// Reads state reactively (tracks `rev` so `computed` / UI closures re-run on mutations).
    pub(crate) fn read<R>(self, f: impl FnOnce(&DesktopAppState) -> R) -> R {
        let _ = self.rev.get();
        self.inner.with(|app| f(app))
    }

    /// Reads composer / assist state reactively (tracks both `rev` and `composer_rev`).
    pub(crate) fn read_composer<R>(self, f: impl FnOnce(&DesktopAppState) -> R) -> R {
        let _ = self.rev.get();
        let _ = self.composer_rev.get();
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

    /// Mutates composer draft / IME state without invalidating non-composer views.
    pub(crate) fn mutate_composer<R>(self, f: impl FnOnce(&mut DesktopAppState) -> R) -> R {
        let result = self.inner.with(f);
        self.composer_rev.update(|v| *v = v.wrapping_add(1));
        result
    }

    /// One pump of inbound frames, write receipts and (on a live link) drops and redials. Notifies
    /// subscribers only when something changed, so an idle pump doesn't re-render.
    pub(crate) fn poll_events(self) {
        let changed = self.inner.with(DesktopAppState::poll_events);
        if changed {
            self.rev.update(|v| *v = v.wrapping_add(1));
        }
    }

    // ---------------------------------------------------------------- Routes & theme

    pub(crate) fn open_today(self) {
        self.mutate(DesktopAppState::open_today);
    }

    pub(crate) fn open_main_chat(self) {
        self.mutate(DesktopAppState::open_main_chat);
    }

    pub(crate) fn open_waiting_item(self, id: String) {
        self.mutate(|app| app.open_waiting_item(&id));
    }

    pub(crate) fn open_waiting(self) {
        self.mutate(DesktopAppState::open_waiting);
    }

    pub(crate) fn open_seat(self) {
        self.mutate(DesktopAppState::open_seat);
    }

    pub(crate) fn open_pairing(self) {
        self.mutate(DesktopAppState::open_pairing);
    }

    pub(crate) fn open_project(self, project_id: ProjectId, mode: ProjectMode) {
        self.mutate(|app| app.open_project(project_id, mode));
    }

    /// Sidebar project row: opens the dossier and reveals the project's threads (the chevron
    /// alone toggles them without leaving the page).
    pub(crate) fn open_project_from_sidebar(self, project_id: ProjectId) {
        self.mutate(|app| {
            if !app
                .session
                .store
                .threads_for_project(&project_id)
                .is_empty()
            {
                app.expanded_projects.insert(project_id.clone());
            }
            app.open_project(project_id, ProjectMode::Dossier);
        });
    }

    /// `+ 新线程` / sidebar `+`: the dossier composer switches to `派活开线程` and takes the focus,
    /// so the task is typed first and the thread is named after it.
    pub(crate) fn start_thread_intent(self, project_id: Option<ProjectId>) {
        self.mutate(|app| {
            if let Some(pid) = project_id {
                let on_dossier = matches!(
                    &app.route,
                    DesktopRoute::Project { project_id: cur, mode: ProjectMode::Dossier } if cur == &pid
                );
                if !on_dossier {
                    app.open_project(pid, ProjectMode::Dossier);
                }
            }
            app.set_dossier_composer_mode(DossierComposerMode::SpawnThread);
        });
        self.dossier_focus_request.set(true);
    }

    pub(crate) fn close_seat_modal(self) {
        self.mutate(DesktopAppState::close_seat_modal);
    }

    /// Shows a bound project directory in Finder / the file manager.
    pub(crate) fn open_project_directory(self, path: String) {
        let spawn_os = crate::should_spawn_os_browser();
        self.mutate(|app| {
            let _ = app.open_project_directory(&path, spawn_os);
        });
    }

    /// Composer `📎`: native multi-file picker; picked files stream from disk on send.
    pub(crate) fn pick_attachments(self) {
        self.owner.run(|| {
            pick_files_async("添加附件", move |paths| {
                self.mutate(|app| app.attach_local_files(paths));
            });
        });
    }

    /// `⌘\`: closes the `活页`, or opens what the current page has for it — the thread's Diff
    /// (else Progress), the dossier's first pending draft (else its latest blocker), or the first
    /// item waiting on me.
    pub(crate) fn toggle_inspector_shortcut(self) {
        enum Open {
            Close,
            Artifacts,
            Outbox(OutboxId),
            Event(Box<ProjectEventView>),
            Waiting,
            Nothing,
        }
        let what = self.read_untracked(|app| {
            if app.inspector.is_some() {
                return Open::Close;
            }
            match &app.route {
                DesktopRoute::MainChat
                | DesktopRoute::Project {
                    mode: ProjectMode::Thread,
                    ..
                } => Open::Artifacts,
                DesktopRoute::Project { project_id, .. } => {
                    if let Some(ob) = app.pending_outbox_for_project(project_id).first() {
                        Open::Outbox(ob.id.clone())
                    } else if let Some(ev) = app.latest_blocker_for_project(project_id) {
                        Open::Event(Box::new(ev.clone()))
                    } else {
                        Open::Artifacts
                    }
                }
                DesktopRoute::Today | DesktopRoute::Waiting => {
                    if app.waiting_count() == 0 {
                        Open::Nothing
                    } else {
                        Open::Waiting
                    }
                }
                DesktopRoute::Seat
                | DesktopRoute::Pairing
                | DesktopRoute::Settings(_)
                | DesktopRoute::Knowledge
                | DesktopRoute::Board
                | DesktopRoute::FiveRings
                | DesktopRoute::Chart => Open::Nothing,
            }
        });
        match what {
            Open::Close => self.close_inspector(),
            // `产物与文件` is the `活页`'s default; it points at the Diff when files changed.
            Open::Artifacts => self.open_files_inspector(),
            Open::Outbox(id) => self.open_outbox_inspector(id),
            Open::Event(ev) => self.open_event_inspector(*ev),
            Open::Waiting => {
                if let Some(w) = self.read_untracked(|app| {
                    if matches!(app.route, DesktopRoute::Waiting) {
                        app.selected_waiting()
                    } else {
                        app.today_waiting().into_iter().next()
                    }
                }) {
                    crate::views::today::open_waiting_in_inspector(self, &w);
                }
            }
            Open::Nothing => {}
        }
    }

    pub(crate) fn set_project_mode(self, mode: ProjectMode) {
        self.mutate(|app| app.set_project_mode(mode));
    }

    // ---------------------------------------------------------------- Direction A v8 folio

    pub(crate) fn refresh_briefing(self) {
        self.mutate(|app| {
            let _ = app.refresh_briefing();
        });
    }

    pub(crate) fn save_project_definition(self, project_id: ProjectId, summary: String) {
        self.mutate(|app| {
            let _ = app.save_project_definition(project_id, summary);
        });
    }

    pub(crate) fn add_project_note(
        self,
        project_id: ProjectId,
        text: String,
        category: ProjectEventCategory,
    ) {
        self.mutate(|app| {
            let _ = app.add_project_note(project_id, text, category);
        });
    }

    pub(crate) fn assign_misc_event(self, event_id: String, project_id: ProjectId) {
        self.mutate(|app| {
            let _ = app.assign_misc_event(event_id, project_id);
        });
    }

    pub(crate) fn dismiss_misc_event(self, event_id: String) {
        self.mutate(|app| {
            let _ = app.dismiss_misc_event(event_id);
        });
    }

    pub(crate) fn resolve_mail_event(self, event_id: i64, state: impl Into<String>) {
        let state = state.into();
        self.mutate(|app| {
            let _ = app.resolve_mail_event(event_id, state);
        });
    }

    pub(crate) fn promote_event_project(
        self,
        event_id: i64,
        name: String,
        group: Option<String>,
    ) {
        self.mutate(|app| {
            let _ = app.promote_event_project(event_id, name, group);
        });
    }

    pub(crate) fn run_project_automation(self, project_id: ProjectId, automation_id: String) {
        self.mutate(|app| {
            let _ = app.run_project_automation(project_id, automation_id);
        });
    }

    pub(crate) fn toggle_project_automation(
        self,
        project_id: ProjectId,
        automation_id: String,
        enabled: bool,
    ) {
        self.mutate(|app| {
            let _ = app.toggle_project_automation(project_id, automation_id, enabled);
        });
    }

    pub(crate) fn set_timeline_filter(self, filter: ProjectTimelineFilter) {
        self.mutate(|app| app.set_timeline_filter(filter));
    }

    pub(crate) fn set_dossier_composer_mode(self, mode: DossierComposerMode) {
        self.mutate(|app| app.set_dossier_composer_mode(mode));
    }

    pub(crate) fn open_event_inspector(self, event: ProjectEventView) {
        self.mutate(|app| app.open_event_inspector(event));
    }

    /// Dossier composer submit: `派活开线程` spawns a thread (on the picked branch / in its own
    /// worktree), `记一笔决定` records a timeline note. `Enter` on an open popover picks its row.
    pub(crate) fn submit_dossier_composer(self) {
        if self.confirm_assist_popover() {
            return;
        }
        let (mode, project) =
            self.read_untracked(|app| (app.dossier_composer_mode, app.active_project_id()));
        let Some(project_id) = project else {
            return;
        };
        let Some(text) = self.mutate(DesktopAppState::take_dossier_submission) else {
            return;
        };
        match mode {
            DossierComposerMode::SpawnThread => {
                let (branch, worktree) = self.mutate(DesktopAppState::take_dossier_thread_options);
                self.dispatch_project_thread_with(text, branch, worktree);
            }
            DossierComposerMode::RecordNote { category } => {
                self.add_project_note(project_id, text, category);
            }
        }
    }

    pub(crate) fn set_dossier_draft(self, text: String) {
        self.mutate_composer(|app| app.set_dossier_draft(text));
    }

    pub(crate) fn set_dossier_composition(self, composing: bool) {
        self.mutate_composer(|app| app.set_dossier_composition(composing));
    }

    pub(crate) fn toggle_dossier_worktree(self) {
        self.mutate(DesktopAppState::toggle_dossier_worktree);
    }

    pub(crate) fn set_dossier_branch(self, branch: Option<String>) {
        self.mutate(|app| app.set_dossier_branch(branch));
    }

    /// `开线程跟进`: opens the event's project and starts a thread seeded with the event context.
    /// `开线程跟进`: a filed event opens a new thread in its project; an unassigned one seeds the
    /// `主对话` draft with the event (the owner sends it, or files the event first).
    pub(crate) fn follow_up_event(self, event: ProjectEventView) {
        let Some(project_id) = event.project_id.clone() else {
            self.mutate(|app| {
                app.close_inspector();
                app.open_main_chat();
                app.prepare_event_follow_up(event_follow_up_prompt(&event));
            });
            return;
        };
        self.open_project(project_id, ProjectMode::Dossier);
        self.dispatch_project_thread(event_follow_up_prompt(&event));
    }

    pub(crate) fn select_thread(self, lane: LaneId) {
        self.mutate(|app| {
            app.running_popover_open = false;
            app.select_thread(lane);
        });
    }

    /// Reactive effective dark-mode check: pinned Light/Dark overrides, while `System` tracks
    /// `nsh`'s live `dark()` signal so switching back to `System` never reads a stale cached value.
    pub(crate) fn is_effective_dark(self) -> bool {
        match self.read(|app| app.preferences.theme_mode) {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => dark(),
        }
    }

    pub(crate) fn toggle_theme(self) {
        let next_dark = !self.is_effective_dark();
        self.mutate(|app| {
            let next = if next_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            app.set_theme_mode(next);
            app.theme_dark = next_dark;
        });
        crate::ui::apply_color_scheme(next_dark);
    }

    // ---------------------------------------------------------------- Settings, Preferences, Archive & Knowledge

    pub(crate) fn open_settings(self, section: SettingsSection) {
        self.close_quick_note();
        self.mutate(|app| {
            app.command_palette_open = false;
            app.create_project_modal.open = false;
            app.seat_modal_open = false;
            app.running_popover_open = false;
            app.inspector = None;
            app.open_settings(section);
        });
        if section == SOUL_SETTINGS_SECTION {
            self.refresh_soul_panel(None);
        }
    }

    pub(crate) fn close_settings(self) {
        self.mutate(|app| {
            app.settings_search.clear();
            app.close_settings();
        });
    }

    pub(crate) fn toggle_settings(self) {
        let in_settings = self.read_untracked(|app| matches!(app.route, DesktopRoute::Settings(_)));
        if in_settings {
            self.close_settings();
        } else {
            let sec = self.read_untracked(|app| app.settings_section);
            self.open_settings(sec);
        }
    }

    pub(crate) fn set_settings_section(self, section: SettingsSection) {
        self.mutate(|app| app.set_settings_section(section));
        if section == SOUL_SETTINGS_SECTION {
            self.refresh_soul_panel(None);
        }
    }

    pub(crate) fn set_settings_search(self, query: String) {
        self.mutate(|app| app.set_settings_search(query));
    }

    pub(crate) fn set_theme_mode(self, mode: ThemeMode) {
        self.mutate(|app| app.set_theme_mode(mode));
        crate::ui::apply_theme_mode(mode);
    }

    pub(crate) fn set_font_scale(self, scale: FontScale) {
        self.mutate(|app| app.set_font_scale(scale));
    }

    pub(crate) fn set_send_shortcut(self, shortcut: SendShortcut) {
        self.mutate(|app| app.set_send_shortcut(shortcut));
    }

    pub(crate) fn set_notification_mode(self, mode: NotificationMode) {
        self.mutate(|app| app.set_notification_mode(mode));
    }

    pub(crate) fn set_restore_last_route(self, enabled: bool) {
        self.mutate(|app| app.set_restore_last_route(enabled));
    }

    pub(crate) fn set_auto_open_inspector(self, enabled: bool) {
        self.mutate(|app| app.set_auto_open_inspector(enabled));
    }

    pub(crate) fn set_show_code_files_default(self, enabled: bool) {
        self.mutate(|app| app.set_show_code_files_default(enabled));
    }

    pub(crate) fn set_default_agent_preference(self, value: Option<String>) {
        self.mutate(|app| app.set_default_agent_preference(value));
    }

    pub(crate) fn set_default_thinking_preference(self, value: Option<String>) {
        self.mutate(|app| app.set_default_thinking_preference(value));
    }

    pub(crate) fn set_timeline_utc_offset_preference(self, offset_minutes: Option<i32>) {
        self.mutate(|app| app.set_timeline_utc_offset_preference(offset_minutes));
    }

    pub(crate) fn restore_default_preferences(self) {
        self.mutate(DesktopAppState::restore_default_preferences);
        crate::ui::apply_theme_mode(ThemeMode::System);
    }

    pub(crate) fn refresh_sources_status(self) {
        self.mutate(DesktopAppState::refresh_sources_status);
    }

    pub(crate) fn sync_sources_now(self, only: Option<String>) {
        self.mutate(|app| {
            let _ = app.sync_sources_now(only);
        });
    }

    pub(crate) fn refresh_hub_diagnostics(self) {
        self.mutate(DesktopAppState::refresh_hub_diagnostics);
    }

    pub(crate) fn refresh_hub_settings(self) {
        self.mutate(DesktopAppState::refresh_hub_settings);
    }

    pub(crate) fn update_hub_settings(self, patch: HubSettingsPatch) {
        self.mutate(|app| {
            let _ = app.update_hub_settings(patch);
        });
    }

    pub(crate) fn toggle_scheduled_job(self, name: String, enabled: bool) {
        self.mutate(|app| {
            let _ = app.toggle_scheduled_job(name, enabled);
        });
    }

    pub(crate) fn run_scheduled_job_now(self, name: String) {
        self.mutate(|app| {
            let _ = app.run_scheduled_job_now(name);
        });
    }

    pub(crate) fn update_role_binding(
        self,
        role: RoleName,
        agent: String,
        model: Option<String>,
        node: Option<String>,
    ) {
        self.mutate(|app| {
            let _ = app.update_role_binding(role, agent, model, node);
        });
    }

    pub(crate) fn update_node_settings(
        self,
        device: DeviceId,
        max_parallel: Option<u32>,
        seat_rank: Option<u32>,
    ) {
        self.mutate(|app| {
            let _ = app.update_node_settings(device, max_parallel, seat_rank);
        });
    }

    pub(crate) fn refresh_archived_items(self) {
        self.mutate(DesktopAppState::refresh_archived_items);
    }

    pub(crate) fn archive_project(self, project: ProjectId, archived: bool) {
        self.mutate(|app| {
            let _ = app.archive_project(project, archived);
        });
    }

    pub(crate) fn open_knowledge(self) {
        self.mutate(DesktopAppState::open_knowledge);
    }

    #[allow(dead_code)]
    pub(crate) fn set_knowledge_query(self, query: String) {
        self.mutate(|app| app.set_knowledge_query(query));
    }

    #[allow(dead_code)]
    pub(crate) fn set_kb_domain_filter(self, domain: Option<String>) {
        self.mutate(|app| app.set_kb_domain_filter(domain));
    }

    // ---------------------------------------------------------------- S3 Board, Five Rings, Chart & Terminal

    pub(crate) fn open_board(self) {
        self.mutate(DesktopAppState::open_board);
    }

    #[allow(dead_code)]
    pub(crate) fn open_board_target(self, target: ut_client::app_state::BoardCardTarget) {
        self.mutate(|app| app.open_board_target(target));
    }

    pub(crate) fn open_five_rings(self) {
        self.mutate(DesktopAppState::open_five_rings);
    }

    #[allow(dead_code)]
    pub(crate) fn refresh_five_rings(self) {
        self.mutate(DesktopAppState::refresh_five_rings);
    }

    pub(crate) fn open_chart(self) {
        self.mutate(DesktopAppState::open_chart);
    }

    pub(crate) fn open_chart_self_page(self, path: String) {
        self.mutate(|app| app.open_chart_self_page(path));
    }

    #[allow(dead_code)]
    pub(crate) fn refresh_owner_chart(self) {
        self.mutate(DesktopAppState::refresh_owner_chart);
    }

    #[allow(dead_code)]
    pub(crate) fn open_self_page(self, path: String) {
        self.mutate(|app| app.open_self_page(path));
    }

    #[allow(dead_code)]
    pub(crate) fn save_owner_self_profile(
        self,
        birth_date: String,
        birth_time: String,
        gender: String,
        timezone: Option<String>,
        place: Option<String>,
    ) -> bool {
        let mut ok = false;
        self.mutate(|app| {
            ok = app.save_owner_self_profile(birth_date, birth_time, gender, timezone, place);
        });
        ok
    }

    #[allow(dead_code)]
    pub(crate) fn refresh_browser_mcp_status(self) {
        self.mutate(DesktopAppState::refresh_browser_mcp_status);
    }

    pub(crate) fn toggle_terminal(self) {
        self.mutate(DesktopAppState::toggle_terminal);
    }

    pub(crate) fn close_terminal(self) {
        self.mutate(DesktopAppState::close_terminal);
    }

    #[allow(dead_code)]
    pub(crate) fn active_terminal_cwd(self) -> Option<std::path::PathBuf> {
        self.read_untracked(DesktopAppState::active_terminal_cwd)
    }

    // ---------------------------------------------------------------- Wave D: CLI escape hatch, external sessions & 2-pane split

    pub(crate) fn cli_resume_command_for_lane(self, lane: &LaneId) -> Option<String> {
        self.read_untracked(|app| app.cli_resume_command_for_lane(lane))
    }

    pub(crate) fn release_thread_session(self, lane: LaneId) {
        self.mutate(|app| {
            let _ = app.release_thread_session(lane);
        });
    }

    pub(crate) fn handoff_thread_to_terminal(self, lane: LaneId) {
        self.mutate(|app| {
            let _ = app.handoff_thread_to_terminal(lane);
        });
    }

    #[allow(dead_code)]
    pub(crate) fn take_pending_terminal_command(self) -> Option<(Option<std::path::PathBuf>, String)> {
        let mut out = None;
        self.mutate(|app| {
            out = app.take_pending_terminal_command();
        });
        out
    }

    pub(crate) fn open_external_sessions_modal(self, cwd_filter: Option<String>) {
        self.mutate(|app| app.open_external_sessions_modal(cwd_filter));
    }

    pub(crate) fn close_external_sessions_modal(self) {
        self.mutate(DesktopAppState::close_external_sessions_modal);
    }

    pub(crate) fn refresh_external_sessions(self, cwd_filter: Option<String>) {
        self.mutate(|app| app.refresh_external_sessions(cwd_filter));
    }

    pub(crate) fn attach_external_session(
        self,
        session: ut_protocol::api::views::ExternalSessionSummary,
    ) {
        self.mutate(|app| {
            let _ = app.attach_external_session(&session);
        });
    }

    pub(crate) fn open_in_secondary_pane(self, lane: LaneId) {
        self.mutate(|app| app.open_in_secondary_pane(lane));
    }

    pub(crate) fn close_secondary_pane(self) {
        self.mutate(DesktopAppState::close_secondary_pane);
    }

    pub(crate) fn swap_split_panes(self) {
        self.mutate(DesktopAppState::swap_split_panes);
    }

    pub(crate) fn set_split_ratio(self, ratio: f32) {
        self.mutate(|app| app.set_split_ratio(ratio));
    }

    pub(crate) fn set_secondary_composer_draft(self, draft: String) {
        self.mutate(|app| app.set_secondary_composer_draft(draft));
    }

    pub(crate) fn send_secondary_composer(self) {
        self.mutate(|app| {
            let _ = app.send_secondary_composer();
        });
    }

    // ---------------------------------------------------------------- High-concurrency sidebar & Today board

    pub(crate) fn set_sidebar_filter(self, filter: String) {
        self.mutate(|app| app.set_sidebar_filter(filter));
    }

    pub(crate) fn toggle_sidebar_active_only(self) {
        self.mutate(DesktopAppState::toggle_sidebar_active_only);
    }

    pub(crate) fn toggle_group_collapsed(self, group: String) {
        self.mutate(|app| app.toggle_group_collapsed(group));
    }

    pub(crate) fn toggle_project_expanded(self, project_id: ProjectId) {
        self.mutate(|app| app.toggle_project_expanded(project_id));
    }

    pub(crate) fn toggle_show_all_threads(self, project_id: ProjectId) {
        self.mutate(|app| app.toggle_show_all_threads(project_id));
    }

    pub(crate) fn toggle_running_popover(self) {
        self.mutate(DesktopAppState::toggle_running_popover);
    }

    pub(crate) fn set_today_board_tab(self, tab: TodayProjectTab) {
        self.mutate(|app| app.set_today_board_tab(tab));
    }

    pub(crate) fn set_project_group(self, project: ProjectId, group: Option<String>) {
        self.mutate(|app| {
            let _ = app.set_project_group(project, group);
        });
    }

    pub(crate) fn set_project_pinned(self, project: ProjectId, pinned: bool) {
        self.mutate(|app| {
            let _ = app.set_project_pinned(project, pinned);
        });
    }

    // ---------------------------------------------------------------- Right-hand `活页` (Inspector)

    pub(crate) fn open_outbox_inspector(self, id: OutboxId) {
        self.mutate(|app| app.open_outbox_inspector(id));
    }

    pub(crate) fn open_approval_inspector(self, id: ApprovalId) {
        self.mutate(|app| app.open_approval_inspector(id));
    }

    pub(crate) fn open_html_artifact_inspector(self, path: String) {
        self.mutate(|app| app.open_html_artifact_inspector(path));
    }

    pub(crate) fn open_diff_inspector(self, file: Option<String>) {
        self.mutate(|app| app.open_diff_inspector(file));
    }

    pub(crate) fn open_progress_inspector(self) {
        self.mutate(DesktopAppState::open_progress_inspector);
    }

    pub(crate) fn close_inspector(self) {
        self.mutate(DesktopAppState::close_inspector);
    }

    pub(crate) fn set_inspector_width(self, width: InspectorWidthPreset) {
        self.mutate(|app| app.set_inspector_width(width));
    }

    /// `活页` divider dragged: `width` pt, clamped against the stage as laid out.
    pub(crate) fn set_inspector_custom_width(self, width: f32) {
        let stage = self.stage_width.get_untracked();
        self.mutate(|app| app.set_inspector_custom_width(width, stage));
    }

    pub(crate) fn set_sidebar_width(self, width: f32) {
        self.mutate(|app| app.set_sidebar_width(width));
    }

    pub(crate) fn toggle_sidebar(self) {
        self.mutate(DesktopAppState::toggle_sidebar);
    }

    // ---------------------------------------------------------------- Outbox AI revise & one-click send

    pub(crate) fn set_outbox_ai_instruction(self, id: OutboxId, text: String) {
        self.mutate(|app| app.set_outbox_ai_instruction(id, text));
    }

    pub(crate) fn revise_outbox_with_ai(self, id: OutboxId, instruction: String) {
        self.mutate(|app| {
            let _ = app.revise_outbox_with_ai(id, instruction);
        });
    }

    #[allow(dead_code)]
    pub(crate) fn restore_outbox_revision(self, id: OutboxId, restore_version: u32) {
        self.mutate(|app| {
            let _ = app.restore_outbox_revision(id, restore_version);
        });
    }

    #[allow(dead_code)]
    pub(crate) fn open_project_view(self, project_id: ProjectId, view_id: String) {
        self.mutate(|app| {
            let _ = app.open_project_view(project_id, view_id);
        });
    }

    #[allow(dead_code)]
    pub(crate) fn refresh_open_project_view(self) {
        self.mutate(|app| {
            let _ = app.refresh_open_project_view();
        });
    }

    #[allow(dead_code)]
    pub(crate) fn probe_project_view_health(self, project_id: ProjectId, view_id: String) {
        self.mutate(|app| {
            let _ = app.probe_project_view_health(project_id, view_id);
        });
    }

    pub(crate) fn one_click_send_outbox(self, id: OutboxId) {
        self.mutate(|app| {
            let _ = app.one_click_send_outbox(id);
        });
    }

    pub(crate) fn one_click_send_outbox_with_allow_bot(
        self,
        id: OutboxId,
        allow_future_bot: bool,
    ) {
        self.mutate(|app| {
            let _ = app.one_click_send_outbox_with_allow_bot(id, allow_future_bot);
        });
    }

    pub(crate) fn refresh_bot_outbound_rules(self) {
        self.mutate(|app| {
            app.refresh_bot_outbound_rules();
        });
    }

    pub(crate) fn add_bot_outbound_rule(self, channel: ChannelKind, target: String) -> bool {
        let mut ok = false;
        self.mutate(|app| {
            ok = app.add_bot_outbound_rule(channel, target);
        });
        ok
    }

    pub(crate) fn toggle_bot_outbound_rule(self, rule_id: String, enabled: bool) {
        self.mutate(|app| {
            let _ = app.toggle_bot_outbound_rule(rule_id, enabled);
        });
    }

    pub(crate) fn delete_bot_outbound_rule(self, rule_id: String) {
        self.mutate(|app| {
            let _ = app.delete_bot_outbound_rule(rule_id);
        });
    }

    // ---------------------------------------------------------------- Wave 2 soul layer

    pub(crate) fn refresh_soul_status(self) {
        self.mutate(|app| {
            let _ = app.refresh_soul_status();
        });
    }

    pub(crate) fn refresh_learned_items(self, domain: Option<LearningDomainView>, include_vetoed: bool) {
        self.mutate(|app| {
            let _ = app.refresh_learned_items(domain, include_vetoed);
        });
    }

    pub(crate) fn refresh_dream_history(self, limit: Option<u32>) {
        self.mutate(|app| {
            let _ = app.refresh_dream_history(limit);
        });
    }

    pub(crate) fn refresh_rule_candidates(self) {
        self.mutate(|app| {
            app.refresh_rule_candidates();
        });
    }

    pub(crate) fn decide_rule_candidate(self, id: String, decision: RuleDecision) {
        self.mutate(|app| {
            app.decide_rule_candidate(id, decision);
        });
    }

    /// Refresh the memory and reminder settings together.
    pub(crate) fn refresh_soul_panel(self, domain: Option<LearningDomainView>) {
        if self.read_untracked(DesktopAppState::is_unpaired) {
            return;
        }
        self.refresh_soul_status();
        self.refresh_rule_candidates();
        self.refresh_learned_items(domain, false);
        self.refresh_dream_history(Some(10));
    }

    pub(crate) fn set_water_level(self, rest: bool) {
        self.mutate(|app| {
            let _ = app.set_water_level(rest);
        });
    }

    pub(crate) fn snooze_waiting_item(self, approval: ApprovalId, preset: SnoozePresetKind) {
        self.mutate(|app| {
            let _ = app.snooze_waiting_item(approval, preset);
        });
    }

    pub(crate) fn rollback_dream_run(self, run_id: String) {
        self.mutate(|app| {
            let _ = app.rollback_dream_run(run_id);
        });
    }

    pub(crate) fn forget_memory_entry(self, path: String, line: String, reason: String) {
        self.mutate(|app| {
            let _ = app.forget_memory_entry(path, line, reason);
        });
    }

    pub(crate) fn veto_learned_item(self, id: String, reason: Option<String>) {
        self.mutate(|app| {
            let _ = app.veto_learned_item(id, reason);
        });
    }

    // ---------------------------------------------------------------- Wave 3 life workbench

    pub(crate) fn refresh_life_workbench(self, limit: Option<u32>) {
        self.mutate(|app| {
            let _ = app.refresh_life_workbench(limit);
        });
    }

    pub(crate) fn cast_liuyao_reading(
        self,
        question: String,
        method: String,
        numbers: Option<Vec<u32>>,
        coins: Option<Vec<u8>>,
        matter_id: Option<String>,
    ) -> bool {
        self.mutate(|app| app.cast_liuyao_reading(question, method, numbers, coins, matter_id))
    }

    pub(crate) fn revisit_reading(
        self,
        id: String,
        feeling: RevisitFeelingView,
        owner_words: String,
    ) -> bool {
        self.mutate(|app| app.revisit_reading(id, feeling, owner_words))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_crosscheck(
        self,
        kind: String,
        question: String,
        sources: CrosscheckSourcesView,
        agreements: String,
        divergences: String,
        blind_spots: String,
        suggestion: String,
    ) -> bool {
        self.mutate(|app| {
            app.create_crosscheck(
                kind,
                question,
                sources,
                agreements,
                divergences,
                blind_spots,
                suggestion,
            )
        })
    }

    pub(crate) fn revisit_crosscheck(
        self,
        id: String,
        feeling: RevisitFeelingView,
        owner_words: String,
    ) -> bool {
        self.mutate(|app| app.revisit_crosscheck(id, feeling, owner_words))
    }

    pub(crate) fn create_outlook(
        self,
        horizon: OutlookHorizonView,
        period: String,
        intention_words: String,
        items: Vec<OutlookItemView>,
        reading_ids: Vec<String>,
    ) -> bool {
        self.mutate(|app| app.create_outlook(horizon, period, intention_words, items, reading_ids))
    }

    pub(crate) fn revisit_outlook(
        self,
        id: String,
        item_index: Option<u32>,
        feeling: RevisitFeelingView,
        owner_words: String,
    ) -> bool {
        self.mutate(|app| app.revisit_outlook(id, item_index, feeling, owner_words))
    }

    pub(crate) fn submit_personal_review(
        self,
        id: Option<String>,
        kind: PersonalReviewKindView,
        period: String,
        draft_facts: Option<String>,
        owner_reflection: Option<String>,
        status: Option<PersonalReviewStatusView>,
    ) -> bool {
        self.mutate(|app| {
            app.submit_personal_review(id, kind, period, draft_facts, owner_reflection, status)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn save_self_item(
        self,
        id: Option<String>,
        kind: SelfItemKindView,
        polarity: SelfItemPolarityView,
        title: String,
        detail: String,
        status: Option<SelfItemStatusView>,
        owner_words: Option<String>,
    ) -> bool {
        self.mutate(|app| app.save_self_item(id, kind, polarity, title, detail, status, owner_words))
    }

    pub(crate) fn record_noticing(
        self,
        self_item_id: String,
        first_by_owner: bool,
        prompted: bool,
        owner_words: Option<String>,
        ref_note: Option<String>,
    ) -> bool {
        self.mutate(|app| {
            app.record_noticing(self_item_id, first_by_owner, prompted, owner_words, ref_note)
        })
    }

    pub(crate) fn add_life_note(
        self,
        text: String,
        domain: Option<LearningDomainView>,
        surface: Option<String>,
        matter_id: Option<String>,
    ) -> bool {
        self.mutate(|app| app.add_life_note(text, domain, surface, matter_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_body_entry(
        self,
        date: Option<String>,
        kind: BodyEntryKindView,
        summary: String,
        sleep_minutes: Option<u32>,
        energy_level: Option<u8>,
        steps: Option<u32>,
        note: Option<String>,
    ) -> bool {
        self.mutate(|app| {
            app.add_body_entry(date, kind, summary, sleep_minutes, energy_level, steps, note)
        })
    }

    /// Opens the global 随手记 sheet with an empty field (ignored while unpaired; closes ⌘K so
    /// focus never collides underneath the modal backdrop).
    pub(crate) fn open_quick_note(self) {
        if self.read_untracked(|app| app.is_unpaired()) {
            return;
        }
        self.mutate(DesktopAppState::close_command_palette);
        self.quick_note_draft.set(String::new());
        self.quick_note_open.set(true);
    }

    /// Closes the sheet and drops whatever was typed, so no text lingers in memory.
    pub(crate) fn close_quick_note(self) {
        self.quick_note_draft.set(String::new());
        self.quick_note_open.set(false);
    }

    /// Sends the draft as a desktop 随手记, then clears and closes only when accepted; a blank
    /// draft simply closes.
    pub(crate) fn submit_quick_note(self) {
        let text = self.quick_note_draft.get_untracked().trim().to_owned();
        if text.is_empty() {
            self.close_quick_note();
            return;
        }
        if self.add_life_note(text, None, Some("desktop".into()), None) {
            self.close_quick_note();
        }
    }

    /// Bumps `rev` only when a heartbeat actually went out, so an offline retry never re-renders.
    pub(crate) fn send_presence_heartbeat(self, viewing_ref: Option<String>) -> bool {
        let sent = self
            .inner
            .with(|app| app.send_presence_heartbeat(viewing_ref));
        if sent {
            self.rev.update(|v| *v = v.wrapping_add(1));
        }
        sent
    }

    // ---------------------------------------------------------------- ⌘K command palette & toast

    pub(crate) fn open_command_palette(self) {
        self.close_quick_note();
        self.mutate(DesktopAppState::open_command_palette);
    }

    pub(crate) fn close_command_palette(self) {
        self.mutate(DesktopAppState::close_command_palette);
    }

    pub(crate) fn escape_command_palette(self) {
        self.mutate(|app| {
            app.escape_command_palette();
        });
    }

    pub(crate) fn toggle_command_palette(self) {
        if !self.read_untracked(|app| app.command_palette_open) {
            self.close_quick_note();
        }
        self.mutate(DesktopAppState::toggle_command_palette);
    }

    pub(crate) fn set_command_palette_query(self, query: String) {
        self.mutate(|app| app.set_command_palette_query(query));
    }

    pub(crate) fn select_palette_item(self, target: PaletteTarget) {
        self.mutate(|app| app.select_palette_item(target));
    }

    pub(crate) fn move_palette_selection(self, delta: isize) {
        self.mutate(|app| app.move_palette_selection(delta));
    }

    pub(crate) fn activate_palette_selection(self) {
        self.mutate(|app| {
            app.activate_palette_selection();
        });
    }

    pub(crate) fn dismiss_toast(self) {
        self.mutate(DesktopAppState::dismiss_toast);
    }

    pub(crate) fn dismiss_notice(self) {
        self.mutate(DesktopAppState::dismiss_notice);
    }

    // ---------------------------------------------------------------- Threads, composer, uploads

    /// Creates a new thread in the active project and dispatches `prompt` as its opening message.
    pub(crate) fn dispatch_project_thread(self, prompt: String) {
        self.dispatch_project_thread_with(prompt, None, false);
    }

    /// [`Self::dispatch_project_thread`] on `branch` / in an isolated worktree.
    pub(crate) fn dispatch_project_thread_with(
        self,
        prompt: String,
        branch: Option<String>,
        worktree: bool,
    ) {
        self.mutate(|app| app.dispatch_project_thread(prompt, branch, worktree));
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

    /// Both the thread button and submit key honor the action shown on the button.
    pub(crate) fn submit_or_confirm(self) {
        let confirm = self.read_untracked(|app| {
            if app.assist_target() != AssistTarget::Lane || app.composer.composing || app.is_unpaired() {
                return None;
            }
            Some(app.assist_submit_label().is_some())
        });
        match confirm {
            Some(true) => {
                self.confirm_assist_popover();
            }
            Some(false) => self.submit_composer(),
            None => {}
        }
    }

    pub(crate) fn submit_composer(self) {
        self.composer_focus_tick.update(|t| *t = t.wrapping_add(1));
        let wakeup = self.mutate(|app| {
            let _ = app.submit_composer();
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
    }

    pub(crate) fn enqueue_composer_prompt(self) {
        self.composer_focus_tick.update(|t| *t = t.wrapping_add(1));
        let wakeup = self.mutate(|app| {
            let _ = app.enqueue_composer_prompt();
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
    }

    pub(crate) fn steer_queued_prompt(
        self,
        lane: LaneId,
        id: ut_protocol::api::types::InputId,
    ) {
        let wakeup = self.mutate(|app| {
            let _ = app.steer_queued_prompt(&lane, &id);
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
    }

    pub(crate) fn stop_and_run_queued_prompt(
        self,
        lane: LaneId,
        id: ut_protocol::api::types::InputId,
    ) {
        let wakeup = self.mutate(|app| {
            let _ = app.stop_and_run_queued_prompt(&lane, &id);
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
    }

    pub(crate) fn move_queued_prompt(
        self,
        lane: LaneId,
        id: ut_protocol::api::types::InputId,
        delta: isize,
    ) {
        self.mutate(|app| {
            let _ = app.move_queued_prompt(&lane, &id, delta);
        });
    }

    pub(crate) fn recall_queued_prompt(
        self,
        lane: LaneId,
        id: ut_protocol::api::types::InputId,
    ) {
        self.composer_focus_tick.update(|t| *t = t.wrapping_add(1));
        self.mutate(|app| {
            let _ = app.recall_queued_prompt(&lane, &id);
        });
    }

    pub(crate) fn remove_queued_prompt(
        self,
        lane: LaneId,
        id: ut_protocol::api::types::InputId,
    ) {
        self.mutate(|app| {
            let _ = app.remove_queued_prompt(&lane, &id);
        });
    }

    pub(crate) fn rewind_thread(
        self,
        lane: LaneId,
        run: ut_protocol::api::types::RunId,
        restore_files: bool,
    ) {
        self.mutate(|app| {
            let _ = app.rewind_thread(lane, run, restore_files);
        });
    }

    pub(crate) fn fork_thread(
        self,
        lane: LaneId,
        run: Option<ut_protocol::api::types::RunId>,
        title: Option<String>,
        worktree: bool,
    ) {
        self.mutate(|app| {
            let _ = app.fork_thread(lane, run, title, worktree);
        });
    }

    pub(crate) fn resume_prompt_queue(self, lane: LaneId) {
        let wakeup = self.mutate(|app| {
            let _ = app.resume_prompt_queue(&lane);
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
    }

    pub(crate) fn clear_prompt_queue(self, lane: LaneId) {
        self.mutate(|app| {
            let _ = app.clear_prompt_queue(&lane);
        });
    }

    pub(crate) fn step_prompt_history(self, delta: isize) {
        self.mutate(|app| {
            let _ = app.step_prompt_history(delta);
        });
    }

    pub(crate) fn reuse_prompt_into_composer(self, prompt: String) {
        self.composer_focus_tick.update(|t| *t = t.wrapping_add(1));
        self.mutate(|app| {
            let _ = app.reuse_prompt_into_composer(prompt);
        });
    }

    pub(crate) fn open_transcript_find(self) {
        let opened = self.mutate(DesktopAppState::open_transcript_find);
        if opened {
            self.transcript_find_focus_tick
                .update(|t| *t = t.wrapping_add(1));
        }
    }

    pub(crate) fn close_transcript_find(self) {
        self.mutate(|app| {
            let _ = app.close_transcript_find();
        });
    }

    pub(crate) fn set_transcript_find_query(self, query: String) {
        self.mutate(|app| app.set_transcript_find_query(query));
    }

    pub(crate) fn step_transcript_find(self, delta: isize) {
        self.mutate(|app| {
            let _ = app.step_transcript_find(delta);
        });
    }

    pub(crate) fn toggle_transcript_find_only_matches(self) {
        self.mutate(DesktopAppState::toggle_transcript_find_only_matches);
    }

    pub(crate) fn toggle_shortcuts_sheet(self) {
        self.close_quick_note();
        self.mutate(DesktopAppState::toggle_shortcuts_sheet);
    }

    pub(crate) fn close_shortcuts_sheet(self) {
        self.mutate(|app| {
            let _ = app.close_shortcuts_sheet();
        });
    }

    pub(crate) fn step_waiting_selection(self, delta: isize) {
        self.mutate(|app| {
            let _ = app.step_waiting_selection(delta);
        });
    }

    pub(crate) fn keyboard_approve_selected_waiting(self) {
        self.mutate(|app| {
            let _ = app.keyboard_approve_selected_waiting();
        });
    }

    pub(crate) fn focus_waiting_reject_input(self) {
        self.waiting_reject_focus_tick
            .update(|t| *t = t.wrapping_add(1));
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

    pub(crate) fn open_create_project_modal(self, initial_group: Option<String>) {
        self.mutate(|app| app.open_create_project_modal(initial_group));
    }

    pub(crate) fn close_create_project_modal(self) {
        self.mutate(DesktopAppState::close_create_project_modal);
    }

    pub(crate) fn set_create_project_name(self, name: String) {
        self.mutate(|app| app.set_create_project_name(name));
    }

    pub(crate) fn set_create_project_group(self, group: Option<String>) {
        self.mutate(|app| app.set_create_project_group(group));
    }

    pub(crate) fn begin_create_project_new_group(self) {
        self.mutate(DesktopAppState::begin_create_project_new_group);
    }

    pub(crate) fn set_create_project_new_group_name(self, name: String) {
        self.mutate(|app| app.set_create_project_new_group_name(name));
    }

    pub(crate) fn set_create_project_path(self, path: String) {
        self.mutate(|app| app.set_create_project_path(path));
    }

    pub(crate) fn set_create_project_summary(self, summary: String) {
        self.mutate(|app| app.set_create_project_summary(summary));
    }

    pub(crate) fn pick_create_project_directory(self) {
        self.owner.run(|| {
            pick_directory_async("选择项目目录", move |dir| {
                self.mutate(|app| app.set_create_project_path(dir));
            });
        });
    }

    pub(crate) fn submit_create_project(self) {
        self.mutate(|app| {
            let _ = app.submit_create_project();
        });
    }

    /// Toggles the Diff view inside the unified right-hand `活页` inspector.
    pub(crate) fn toggle_diff_panel(self) {
        self.mutate(|app| {
            if matches!(
                app.inspector,
                Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff))
            ) {
                app.close_inspector();
            } else {
                app.open_diff_inspector(None);
            }
        });
    }

    pub(crate) fn toggle_diff_mode(self) {
        self.mutate(DesktopAppState::toggle_diff_mode);
    }

    pub(crate) fn select_diff_file(self, path: String) {
        self.mutate(|app| app.select_diff_file(path));
    }

    /// Toggles the `产物与文件` view inside the unified right-hand `活页` inspector.
    pub(crate) fn toggle_files_panel(self) {
        self.mutate(|app| {
            if matches!(
                app.inspector,
                Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Files))
            ) {
                app.close_inspector();
            } else {
                app.open_files_inspector();
            }
        });
    }

    /// Toggles the Progress view inside the unified right-hand `活页` inspector.
    pub(crate) fn toggle_progress(self) {
        self.mutate(|app| {
            if matches!(
                app.inspector,
                Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress))
            ) {
                app.close_inspector();
            } else {
                app.open_progress_inspector();
            }
        });
    }

    pub(crate) fn toggle_tool_expanded(self, item_id: ItemId) {
        self.mutate(|app| app.toggle_tool_expanded(&item_id));
    }

    /// Model picker value (`default`, `agent`, `agent:model`); keeps a thinking level it accepts.
    pub(crate) fn set_active_thread_model_value(self, value: &str) {
        self.mutate(|app| app.set_active_thread_model_value(value));
    }

    /// Thinking picker value (`default` or a level).
    pub(crate) fn set_active_thread_thinking(self, level: &str) {
        self.mutate(|app| app.set_active_thread_thinking(level));
    }

    pub(crate) fn stop_active_run(self) {
        self.mutate(DesktopAppState::stop_active_run);
    }

    pub(crate) fn resume_active_run(self) {
        self.mutate(DesktopAppState::resume_active_run);
    }

    pub(crate) fn set_thread_archived(self, lane: LaneId, archived: bool) {
        self.mutate(|app| {
            let _ = app.set_thread_archived(lane, archived);
        });
    }

    pub(crate) fn simulate_interrupted_turn(self) {
        self.mutate(DesktopAppState::simulate_interrupted_turn_on_active_lane);
    }

    pub(crate) fn simulate_live_stream(self) {
        self.mutate(DesktopAppState::simulate_live_stream_on_active_lane);
    }

    // ---------------------------------------------------------------- `/` `@` popovers, context, skills

    pub(crate) fn set_composer_draft(self, text: String) {
        self.mutate_composer(|app| {
            if !app.is_unpaired() {
                app.set_composer_draft(text);
            }
        });
    }

    /// `Enter` / `Tab` on an open `/` or `@` popover. `true` when a row was taken (never mid-IME).
    pub(crate) fn confirm_assist_popover(self) -> bool {
        let (slash, mention, composing) = self.read_untracked(|app| {
            (
                app.slash_popover_open(),
                app.mention_popover_open(),
                app.assist_composing(),
            )
        });
        if composing || !(slash || mention) {
            return false;
        }
        let wakeup = self.mutate(|app| {
            if slash {
                app.confirm_slash_selection();
            } else {
                app.confirm_mention_selection();
            }
            app.active_upload_wakeup()
        });
        self.drive_upload_pump(wakeup);
        self.refocus_composer();
        true
    }

    /// `↑` / `↓` on an open popover (ignored mid-IME).
    pub(crate) fn move_assist_selection(self, delta: isize) {
        self.mutate(|app| {
            if !app.move_slash_selection(delta) {
                app.move_mention_selection(delta);
            }
        });
    }

    pub(crate) fn apply_slash_candidate(self, cand: SlashCandidate) {
        self.mutate(|app| app.apply_slash_candidate(&cand));
        self.refocus_composer();
    }

    pub(crate) fn apply_mention_candidate(self, mention: ComposerMention) {
        self.mutate(|app| app.apply_mention_candidate(mention));
        self.refocus_composer();
    }

    pub(crate) fn toggle_slash_popover(self) {
        self.mutate(DesktopAppState::toggle_slash_popover);
        self.refocus_composer();
    }

    pub(crate) fn toggle_mention_popover(self) {
        self.mutate(DesktopAppState::toggle_mention_popover);
        self.refocus_composer();
    }

    pub(crate) fn remove_composer_mention(self, idx: usize) {
        self.mutate(|app| app.remove_composer_mention(idx));
    }

    pub(crate) fn refresh_workspace_files(self) {
        self.mutate(DesktopAppState::refresh_workspace_files);
    }

    /// `Esc` with a popover open: closes it. `true` when one was (never mid-IME).
    pub(crate) fn dismiss_assist_popovers(self) -> bool {
        let open = self.read_untracked(|app| {
            !app.assist_composing()
                && (app.slash_popover_open()
                    || app.mention_popover_open()
                    || app.context_popover_open())
        });
        open && self.mutate(DesktopAppState::dismiss_assist_popovers)
    }

    /// The visible composer takes the focus back (thread / `主对话`, or the dossier's).
    fn refocus_composer(self) {
        let dossier = self.read_untracked(|app| app.assist_target() == AssistTarget::Dossier);
        if dossier {
            self.dossier_focus_request.set(true);
        } else {
            self.composer_focus_tick.update(|t| *t = t.wrapping_add(1));
        }
    }

    /// `活页` file row `@`: the file becomes a chip in the visible composer.
    pub(crate) fn mention_file(self, path: String) {
        self.mutate(|app| {
            app.mention_file(&path);
        });
    }

    pub(crate) fn toggle_context_popover(self) {
        self.mutate(DesktopAppState::toggle_context_popover);
    }

    pub(crate) fn compact_active_thread(self) {
        self.mutate(|app| {
            app.compact_active_thread(None);
        });
    }

    pub(crate) fn handoff_active_thread(self) {
        self.mutate(|app| {
            app.handoff_active_thread(None);
        });
    }

    pub(crate) fn refresh_skills(self) {
        self.mutate(DesktopAppState::refresh_skills);
    }

    pub(crate) fn set_skills_filter(self, filter: String) {
        self.mutate(|app| app.set_skills_filter(filter));
    }

    /// `使用`: `/<name> ` into the visible composer, which takes the focus.
    pub(crate) fn use_skill(self, name: String) {
        self.mutate(|app| {
            // From Settings -> 技能与 MCP, go back to the page whose composer takes the skill.
            app.close_settings();
            app.use_skill(&name);
        });
        self.refocus_composer();
    }

    /// Copies `text` and says so.
    pub(crate) fn copy_text(self, text: String, what: &'static str) {
        // The write happens either way; whether the system took it does not matter here.
        drop(set_clipboard(text));
        self.mutate(|app| {
            app.push_toast(format!("已复制{what}"), ToastTone::Positive);
        });
    }

    /// `目录 ▾ → 在 Finder 打开` (recorded without spawning under tests).
    pub(crate) fn open_workdir_in_finder(self, path: String) {
        self.open_project_directory(path);
    }

    /// `目录 ▾ → 在终端打开` (recorded without spawning under tests).
    pub(crate) fn open_workdir_in_terminal(self, path: String) {
        let spawn_os = crate::should_spawn_os_browser();
        self.mutate(|app| {
            app.open_directory_in_terminal(&path, spawn_os);
        });
    }

    /// A file path in the chat or a tool call, opened in `活页 · 产物与文件`.
    pub(crate) fn open_file_in_inspector(self, raw: String) {
        self.mutate(|app| {
            app.open_file_in_inspector(&raw);
        });
    }

    /// A clicked Markdown link (`file://…`, local path, or external `http`/`https`/`mailto` URL).
    pub(crate) fn open_markdown_link(self, url: String, base_file: Option<String>) {
        let spawn_os = crate::should_spawn_os_browser();
        self.mutate(|app| {
            let _ = app.open_markdown_link(&url, base_file.as_deref(), spawn_os);
        });
    }

    /// Native file picker to open any local file (`.md`, `.html`, image, code) in `活页 · 产物与文件`.
    pub(crate) fn pick_and_preview_file(self) {
        self.owner.run(|| {
            pick_files_async("打开本地文件预览", move |paths| {
                if let Some(first) = paths.into_iter().next() {
                    let path = first.to_string_lossy().into_owned();
                    self.mutate(|app| app.open_file_preview(path));
                }
            });
        });
    }

    // ---------------------------------------------------------------- 产物与文件

    pub(crate) fn open_files_inspector(self) {
        self.mutate(DesktopAppState::open_files_inspector);
    }

    pub(crate) fn open_file_preview(self, path: String) {
        self.mutate(|app| app.open_file_preview(path));
    }

    pub(crate) fn close_file_preview(self) {
        self.mutate(DesktopAppState::close_file_preview);
    }

    pub(crate) fn reload_file_preview(self) {
        self.mutate(DesktopAppState::reload_file_preview);
    }

    pub(crate) fn browse_root(self, root: String) {
        self.mutate(|app| app.browse_root(root));
    }

    pub(crate) fn browse_dir(self, dir: String) {
        self.mutate(|app| app.browse_dir(dir));
    }

    pub(crate) fn browse_up(self) {
        self.mutate(DesktopAppState::browse_up);
    }

    pub(crate) fn browse_containing_dir(self, file: String) {
        self.mutate(|app| app.browse_containing_dir(&file));
    }

    pub(crate) fn refresh_file_listing(self) {
        self.mutate(DesktopAppState::refresh_file_listing);
    }

    pub(crate) fn set_file_filter(self, filter: String) {
        self.mutate(|app| app.set_file_filter(filter));
    }

    pub(crate) fn toggle_show_code_files(self) {
        self.mutate(DesktopAppState::toggle_show_code_files);
    }

    pub(crate) fn set_html_viewport(self, viewport: HtmlViewport) {
        self.mutate(|app| app.set_html_viewport(viewport));
    }

    /// `在 Finder 中显示` (recorded without spawning under tests).
    pub(crate) fn reveal_in_file_manager(self, path: String) {
        let spawn_os = crate::should_spawn_os_browser();
        self.mutate(|app| {
            let _ = app.reveal_in_file_manager(&path, spawn_os);
        });
    }

    pub(crate) fn notify_copied(self) {
        self.mutate(|app| {
            app.push_toast("已复制到剪贴板", ToastTone::Positive);
        });
    }

    pub(crate) fn open_html_in_browser(self, path: String) {
        let spawn_os = crate::should_spawn_os_browser();
        self.mutate(|app| {
            let _ = app.open_html_artifact(&path, spawn_os);
        });
    }

    // ---------------------------------------------------------------- Waiting, approvals, outbox, seat, pairing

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

    pub(crate) fn set_outbox_draft_card(
        self,
        id: OutboxId,
        card: ut_protocol::api::views::FeishuCardSpec,
    ) {
        self.mutate(|app| app.set_outbox_draft_card(id, card));
    }

    pub(crate) fn set_outbox_draft_mentions(self, id: OutboxId, mentions: Vec<String>) {
        self.mutate(|app| app.set_outbox_draft_mentions(id, mentions));
    }

    pub(crate) fn save_outbox_edit(self, id: OutboxId) {
        self.mutate(|app| app.save_outbox_edit(id));
    }

    pub(crate) fn sync_outbox_to_latest(self, id: OutboxId) {
        self.mutate(|app| app.sync_outbox_to_latest(&id));
    }

    pub(crate) fn run_outbox_preflight(self, id: OutboxId) {
        self.mutate(|app| app.run_outbox_preflight(id));
    }

    pub(crate) fn retry_outbox(self, id: OutboxId) {
        self.mutate(|app| {
            let _ = app.retry_outbox(id);
        });
    }

    pub(crate) fn discard_outbox(self, id: OutboxId) {
        self.mutate(|app| {
            let _ = app.discard_outbox(id);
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

    pub(crate) fn set_pairing_link_input(self, value: String) {
        self.mutate(|app| app.set_pairing_link_input(value));
    }

    pub(crate) fn set_pairing_device_name(self, value: String) {
        self.mutate(|app| app.set_pairing_device_name(value));
    }

    pub(crate) fn submit_pairing_link(self) {
        self.close_quick_note();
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
        self.close_quick_note();
        self.mutate(DesktopAppState::unpair_current_hub);
    }

    pub(crate) fn simulate_wrong_hub_refusal(self) {
        self.mutate(DesktopAppState::simulate_wrong_hub_refusal);
    }

    // ---------------------------------------------------------------- Local `main` Auto-Updater

    pub(crate) fn set_local_update_mode(self, mode: LocalUpdateMode) {
        self.mutate(|app| app.set_local_update_mode(mode));
    }

    pub(crate) fn check_local_updates(self) {
        self.mutate(|app| {
            let _ = app.check_local_updates();
        });
    }

    pub(crate) fn sync_local_updates(self) {
        self.mutate(|app| {
            let _ = app.sync_local_updates();
        });
    }

    pub(crate) fn apply_local_update(self, force: bool, app_only: bool) {
        self.mutate(|app| {
            let _ = app.apply_local_update(force, app_only);
        });
    }

    pub(crate) fn dismiss_local_update_banner(self) {
        self.mutate(DesktopAppState::dismiss_local_update_banner);
    }
}
