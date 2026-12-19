use super::*;

impl DesktopAppState {
    /// Connects to the in-memory `/api/v1` `FakeHub` and loads initial global + project views.
    pub fn new_connected_demo() -> Self {
        Self::new_connected_demo_inner(None)
    }

    /// Creates a demo desktop state backed by an explicit G5-isolated [`HubCacheStore`].
    pub fn new_connected_demo_with_cache(cache_store: HubCacheStore) -> Self {
        Self::new_connected_demo_inner(Some(cache_store))
    }

    pub(crate) fn new_connected_demo_inner(cache_store: Option<HubCacheStore>) -> Self {
        let transport = FakeHubTransport::demo();
        let hub_id = transport.hub.hub_id.clone();
        let profile = crate::connection::HubProfile {
            hub_id: hub_id.clone(),
            label: "演示模式（本机内存假主）".to_owned(),
            kind: crate::HubProfileKind::LocalSelfHosted,
            endpoint: crate::connection::HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let mut session = ClientSession::new(
            profile,
            default_desktop_version(),
            DesktopTransport::from(transport),
            cache_store.clone(),
        );
        session.set_challenge_signer(Box::new(|ch, h| {
            crate::fake_hub::sign_challenge_with_seed(
                DeviceId::from("dev-desktop-main"),
                &DEMO_DEVICE_SEED,
                h,
                ch,
            )
        }));
        let _ = session.connect_and_bootstrap();

        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain)
            .expect("in-memory mock keyring must initialize");
        let demo_kp = DeviceKeypair::from_seed(DEMO_DEVICE_SEED);
        let _ = key_store.store_if_absent(&hub_id, &demo_kp);

        // Pre-register a second fictitious demo hub endpoint so pairing switches hubs over a
        // dedicated connection without reusing the current session's transport.
        let mut hub_b = FakeHub::demo();
        hub_b.hub_id = HubId::from(DEMO_SECOND_HUB_ID);
        hub_b
            .active_invites
            .insert("demo-invite-secret-02".to_owned(), DeviceRole::Client);
        let mut hub_endpoints = BTreeMap::new();
        hub_endpoints.insert(DEMO_SECOND_HUB_URL.to_owned(), hub_b);

        let mut app = Self {
            session,
            is_demo_mode: true,
            show_demo_controls: false,
            local_node_id: Some(DeviceId::from("node-mac-main")),
            max_attachment_bytes: DEFAULT_MAX_ATTACHMENT_BYTES,
            offline_approval_ttl_ms: DEFAULT_OFFLINE_APPROVAL_TTL_MS,
            cache_store,
            hub_endpoints,
            route: DesktopRoute::MainChat,
            active_lane: LaneId::from("console:main"),
            open_threads: Vec::new(),
            reconnector: None,
            runtime: None,
            profile_store: None,
            live_keys: None,
            live_keys_error: None,
            stale_saved_hub_id: None,
            pairing: None,
            pairing_target_hub_id: None,
            show_diff: false,
            selected_diff_file: None,
            show_progress: false,
            expanded_tools: HashSet::new(),
            last_opened_html: None,
            diff_mode: DiffViewMode::Split,
            composer: ComposerState::default(),
            waiting_filter: WaitingFilter::All,
            selected_waiting_id: None,
            approval_reply_drafts: BTreeMap::new(),
            approval_reject_reasons: BTreeMap::new(),
            viewed_approvals: BTreeMap::new(),
            stale_approval_banners: BTreeMap::new(),
            outbox_drafts: BTreeMap::new(),
            conflict_notice: None,
            key_store,
            pairing_link_input: Zeroizing::new(String::new()),
            pairing_device_name: if cfg!(target_os = "android") {
                "我的安卓手机".to_owned()
            } else {
                "我的桌面设备".to_owned()
            },
            generated_invite_link: None,
            confirming_action: None,
            notice: None,
            inspector: None,
            inspector_width: InspectorWidthPreset::Half,
            inspector_custom_width: None,
            artifact_browser: ArtifactBrowser::default(),
            sidebar_width: SIDEBAR_DEFAULT_WIDTH,
            sidebar_collapsed: false,
            theme_dark: false,
            sidebar_filter: String::new(),
            sidebar_active_only: false,
            collapsed_groups: BTreeSet::new(),
            expanded_projects: BTreeSet::new(),
            show_all_threads: BTreeSet::new(),
            running_popover_open: false,
            seat_modal_open: false,
            seat_modal_tab: SeatModalTab::default(),
            create_project_modal: CreateProjectModalState::default(),
            today_board_tab: TodayProjectTab::Attention,
            today_briefing: None,
            briefing_refreshing: false,
            project_events: BTreeMap::new(),
            project_status_snapshots: BTreeMap::new(),
            unassigned_events: Vec::new(),
            kb_overview: None,
            kb_search_query: String::new(),
            kb_search_reply: None,
            kb_search_loading: false,
            kb_search_error: None,
            timeline_filter: ProjectTimelineFilter::All,
            dossier_composer_mode: DossierComposerMode::SpawnThread,
            timeline_utc_offset_minutes: DEFAULT_TIMELINE_UTC_OFFSET_MINUTES,
            command_palette_open: false,
            command_palette_query: String::new(),
            command_palette_selected: 0,
            toast: None,
            outbox_ai_instructions: BTreeMap::new(),
            outbox_ai_hunks: BTreeMap::new(),
            source_stack_expanded: false,
            source_filter: SourceFilter::All,
            outbox_ai_pending: BTreeSet::new(),
            draft_attachments: BTreeMap::new(),
            failed_unsent_by_lane: BTreeMap::new(),
            next_unsent_id: 1,
            optimistic_sends: Vec::new(),
            next_optimistic_id: 1,
            next_toast_id: 1,
            pending_actions: HashMap::new(),
            created_threads: BTreeMap::new(),
            pending_save_syncs: BTreeMap::new(),
            pending_ai_revise_syncs: BTreeMap::new(),
            active_uploads: Vec::new(),
            assist: ComposerAssistState::default(),
            pending_key_load: None,
            preferences: crate::preferences::UserPreferences::default(),
            preferences_store: None,
            settings_section: SettingsSection::default(),
            settings_search: String::new(),
            route_before_settings: None,
            sources_status: None,
            sources_loading: false,
            sources_syncing: false,
            sources_error: None,
            hub_diagnostics: None,
            diagnostics_loading: false,
            hub_settings: None,
            hub_settings_loading: false,
            hub_settings_saving: false,
            hub_settings_error: None,
            bot_outbound_rules: Vec::new(),
            bot_outbound_rules_loading: false,
            bot_outbound_rules_saving: false,
            bot_outbound_rules_error: None,
            job_running: BTreeSet::new(),
            role_saving: None,
            node_settings_saving: BTreeSet::new(),
            archived_projects: Vec::new(),
            archived_loading: false,
            kb_domain_filter: None,
            kb_explorer_query: String::new(),
            kb_explorer_reply: None,
            kb_explorer_loading: false,
            kb_explorer_error: None,
            owner_chart: None,
            owner_chart_loading: false,
            owner_chart_saving: false,
            owner_chart_error: None,
            owner_chart_save_seq: 0,
            chart_tab_target: "bazi",
            chart_tab_seq: 0,
            owner_self_page: None,
            owner_self_page_loading: false,
            owner_self_page_error: None,
            five_rings: None,
            five_rings_loading: false,
            five_rings_error: None,
            browser_mcp_status: None,
            browser_mcp_loading: false,
            terminal_open: false,
            terminal_launch_nonce: 0,
            terminal_pending_cwd: None,
            terminal_pending_command: None,
            external_sessions_open: false,
            external_sessions: Vec::new(),
            external_sessions_loading: false,
            external_sessions_error: None,
            secondary_lane: None,
            split_ratio: 0.5,
            secondary_composer_draft: String::new(),
            project_view_content: None,
            project_view_loading: false,
            project_view_error: None,
            project_view_health: HashMap::new(),
            project_view_health_loading: BTreeSet::new(),
            soul_status: None,
            soul_loading: false,
            rule_candidates: Vec::new(),
            rule_candidates_loading: false,
            learned_items: Vec::new(),
            learned_loading: false,
            dream_history: Vec::new(),
            dream_loading: false,
            life_workbench: None,
            life_workbench_loading: false,
            last_liuyao_cast: None,
            fcm_server_enabled: None,
            fcm_token_registered: false,
            fcm_token_updating: false,
            shared_ingress_draft: None,
            user_navigated_since_startup: false,
            local_update: None,
            local_update_available: false,
            dismissed_update_sha: None,
            local_updater: None,
            last_observed_lane_running: BTreeMap::new(),
            run_started_at: BTreeMap::new(),
            run_last_activity: BTreeMap::new(),
            composer_history_cursor: None,
            composer_history_saved_draft: None,
            transcript_find_open: false,
            transcript_find_query: String::new(),
            transcript_find_index: 0,
            transcript_find_only_matches: false,
            shortcuts_sheet_open: false,
        };
        app.hydrate_initial_views_from_session();
        app
    }

    /// Desktop startup (#378): the saved paired hub, connected live (keys from the OS keychain);
    /// the in-memory demo only while nothing is paired.
    pub fn startup() -> Self {
        let store = crate::profile_store::PairedProfileStore::default_dir()
            .map(crate::profile_store::PairedProfileStore::new);
        Self::startup_with(store, DeviceKeyStore::open_native())
    }

    /// [`Self::startup`] with an explicit profile dir and keychain backend (tests inject a
    /// `TempDir` profile store and an in-memory mock keychain, or a simulated `KeystoreError`).
    pub fn startup_with(
        store: Option<crate::profile_store::PairedProfileStore>,
        live_keys: Result<DeviceKeyStore, KeystoreError>,
    ) -> Self {
        let mut app = Self::new_connected_demo_inner(None);
        app.runtime = LiveRuntime::new().map(std::sync::Arc::new);
        match live_keys {
            Ok(keys) => {
                app.live_keys = Some(keys);
                app.live_keys_error = None;
            }
            Err(err) => {
                app.live_keys = None;
                app.live_keys_error = Some(err.to_string());
            }
        }
        let saved = store.as_ref().and_then(|s| s.load());
        if let Some(s) = &store {
            let pstore = s.preferences_store();
            app.preferences = pstore.load();
            app.preferences_store = Some(pstore);
            app.apply_preferences_to_runtime();
        }
        app.profile_store = store;
        if let Some(updater) = crate::local_updater::LocalUpdaterClient::default_live() {
            app.local_updater = Some(updater);
            app.local_update_available = true;
            let _ = app.poll_local_update(true);
        }
        // A saved hub that can't be used falls back cleanly to demo/unpaired mode, remembers
        // `stale_saved_hub_id` so unpair can clear both paired-hub.json and any leftover key,
        // and explains why (never leaving a deadlock).
        if let Some(profile) = saved {
            let saved_hub_id = profile.hub_id.clone();
            if let Err(e) = app.go_live(profile) {
                app.is_demo_mode = true;
                app.reconnector = None;
                app.stale_saved_hub_id = Some(saved_hub_id);
                app.notice = Some(format!("已保存的主无法使用：{e}"));
            }
        }
        app
    }

    /// Switches to the live link for `profile`: a session over a socketless transport whose
    /// reconnector dials at once (offline at startup just means redialling with backoff).
    pub(crate) fn go_live(&mut self, profile: crate::connection::HubProfile) -> Result<(), String> {
        let rt = self.runtime.clone().ok_or("后台网络运行时没起来")?;
        let keys = self
            .live_keys
            .clone()
            .ok_or_else(|| match &self.live_keys_error {
                Some(err) => format!("系统钥匙串不可用（{err}）"),
                None => "系统钥匙串不可用".to_owned(),
            })?;
        let device = profile
            .device_id
            .clone()
            .ok_or("配对档案缺设备号，请重新配对")?;
        if !matches!(
            profile.endpoint,
            crate::connection::HubEndpoint::Relay { .. }
        ) {
            return Err("配对档案没有中继地址和主公钥，请重新配对".to_owned());
        }
        let cache = self
            .profile_store
            .as_ref()
            .map(|s| HubCacheStore::new(s.cache_dir()));
        let mut session = ClientSession::new(
            profile.clone(),
            default_desktop_version(),
            DesktopTransport::Offline,
            cache.clone(),
        );
        let mut rec = crate::hub_link::Reconnector::new(
            rt.handle(),
            profile.endpoint,
            profile.hub_id.clone(),
            crate::transport::TransportTimeouts::default(),
        );
        let async_load = if keys.is_mock() {
            let kp = keys
                .load(&profile.hub_id)
                .map_err(|e| format!("钥匙串里没有这台主的设备私钥（{e}），请重新配对"))?;
            session.set_challenge_signer(Box::new(move |ch, h| {
                kp.sign_challenge(device.clone(), h, ch)
                    .map_err(|e| e.to_string())
            }));
            rec.dial_now();
            None
        } else {
            // Real OS keychains (macOS SecKeychain) may show an authorization dialog; load off
            // the UI thread so Frame 1 renders immediately from cache instead of hanging white.
            let (tx, rx) = mpsc::channel();
            let keys_bg = keys.clone();
            let hub_bg = profile.hub_id.clone();
            rt.handle().spawn_blocking(move || {
                let res = keys_bg
                    .load(&hub_bg)
                    .map_err(|e| format!("钥匙串里没有这台主的设备私钥（{e}），请重新配对"));
                let _ = tx.send(res);
            });
            Some(PendingKeyLoad {
                hub_id: profile.hub_id,
                device,
                rx,
                started_at: Instant::now(),
            })
        };
        self.cache_store = cache;
        self.key_store = keys;
        self.stale_saved_hub_id = None;
        self.hub_endpoints.clear();
        self.attach_live(session, rec);
        self.pending_key_load = async_load.map(|mut pending| {
            pending.started_at = Instant::now();
            pending
        });
        Ok(())
    }

    /// Completes an async OS-keychain lookup started by [`Self::go_live`].
    fn take_pending_key_load(&mut self) -> bool {
        let Some(pending) = &self.pending_key_load else {
            return false;
        };
        let outcome = match pending.rx.try_recv() {
            Ok(res) => res,
            Err(mpsc::TryRecvError::Empty)
                if pending.started_at.elapsed() < KEYCHAIN_LOAD_TIMEOUT => return false,
            Err(mpsc::TryRecvError::Empty) => Err(
                "系统钥匙串读取超时，请检查钥匙串权限后重新配对".to_owned(),
            ),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("钥匙串后台读取意外中止，请重新配对".to_owned())
            }
        };
        let PendingKeyLoad { hub_id, device, .. } = self.pending_key_load.take().unwrap();
        match outcome {
            Ok(kp) => {
                self.session.set_challenge_signer(Box::new(move |ch, h| {
                    kp.sign_challenge(device.clone(), h, ch)
                        .map_err(|e| e.to_string())
                }));
                if let Some(rec) = &mut self.reconnector {
                    rec.dial_now();
                }
            }
            Err(e) => {
                self.is_demo_mode = true;
                self.reconnector = None;
                self.stale_saved_hub_id = Some(hub_id);
                let msg = format!("已保存的主无法使用：{e}");
                self.notice = Some(msg.clone());
                self.push_toast(msg, ToastTone::Danger);
            }
        }
        true
    }

    /// `true` while a live pairing is in flight.
    pub fn is_pairing(&self) -> bool {
        self.pairing.is_some()
    }

    /// `true` when there is a stale saved hub / orphaned keychain entry that `unpair_current_hub`
    /// can clear even if the demo session itself is already unpaired.
    pub fn has_pending_unpair_cleanup(&self) -> bool {
        self.stale_saved_hub_id.is_some()
    }

    /// A finished live pairing: save the profile, go live on it.
    pub(crate) fn take_pairing_result(&mut self) -> bool {
        let Some(result) = self.pairing.as_ref().and_then(|t| t.try_take()) else {
            return false;
        };
        self.pairing = None;
        let target_hub = self.pairing_target_hub_id.take();
        match result {
            Ok(paired) => {
                self.pairing_link_input.zeroize();
                let hub_id = paired.profile.hub_id.clone();
                let saved = self.profile_store.as_ref().map(|s| s.save(&paired.profile));
                let device = paired.device_id.clone();
                match self.go_live(paired.profile) {
                    Ok(()) => {
                        self.notice = Some(match saved {
                            Some(Err(e)) => format!(
                                "配对成功（设备 {device}），但没能保存配对档案（{e}），下次启动要重新配对"
                            ),
                            _ => format!("配对成功（设备 {device}，私钥已存入系统钥匙串）"),
                        });
                    }
                    Err(e) => {
                        self.stale_saved_hub_id = Some(hub_id);
                        self.notice = Some(format!("配对成功但连接失败：{e}"));
                    }
                }
            }
            Err(e) => {
                if matches!(e, PairingError::Keystore(KeystoreError::KeyAlreadyExists)) {
                    self.stale_saved_hub_id = target_hub;
                }
                self.notice = Some(e.to_string());
            }
        }
        true
    }

    /// Registers a fictitious target hub endpoint URL for pairing / hub-switch flows.
    pub fn register_demo_hub_endpoint(&mut self, url: impl Into<String>, hub: FakeHub) {
        self.hub_endpoints.insert(url.into(), hub);
    }

    pub(crate) fn hydrate_initial_views_from_session(&mut self) {
        let _ = self.session.take_bootstrapped();
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        if self.session.connection.state().is_connected() {
            let _ = self.session.load_thread(main_lane.clone());
        }
        self.active_lane = main_lane;

        self.open_threads.clear();
        let first_project = self
            .session
            .store
            .projects_sorted()
            .first()
            .map(|p| p.id.clone());
        if let Some(pid) = &first_project {
            if self.session.connection.state().is_connected() {
                let _ = self.session.load_project_status(pid.clone());
            }
            let initial_lanes: Vec<LaneId> = self
                .session
                .store
                .threads_for_project(pid)
                .into_iter()
                .take(2)
                .map(|t| t.id.clone())
                .collect();
            for lid in initial_lanes {
                if self.session.connection.state().is_connected() {
                    let _ = self.session.load_thread(lid.clone());
                    let _ = self.session.load_diff(lid.clone());
                    let _ = self.session.load_progress(lid.clone());
                }
                self.open_threads.push(lid);
            }
        }

        self.selected_waiting_id = self
            .session
            .store
            .waiting_sorted()
            .first()
            .map(|w| w.id.clone());
        self.outbox_drafts = self
            .session
            .store
            .outbox
            .iter()
            .map(|(id, o)| (id.clone(), OutboxDraftBuffer::from_outbox(o)))
            .collect();
        self.viewed_approvals = self
            .session
            .store
            .approvals
            .iter()
            .map(|(id, a)| {
                (
                    id.clone(),
                    ViewedApprovalSnapshot {
                        version: a.draft_version,
                        detail: a.detail.clone(),
                    },
                )
            })
            .collect();
        self.stale_approval_banners.clear();
        let restored_draft = self
            .session
            .store
            .draft_for_lane(&self.active_lane)
            .to_owned();
        self.composer = ComposerState::default();
        self.composer.set_draft(restored_draft);
        self.restore_pending_action_intents();
        self.refresh_folio_views();
        self.sync_unread_state();
        if self.session.connection.state().is_connected() {
            self.ensure_skills_loaded();
            match self.route {
                DesktopRoute::Chart => self.refresh_owner_chart(),
                DesktopRoute::FiveRings => self.refresh_five_rings(),
                _ => {}
            }
        }
    }

    /// Hydrates the active thread timeline and initial project views once a live `Bootstrap` lands
    /// (live startup initially attaches `DesktopTransport::Offline` before the first dial succeeds).
    pub(crate) fn hydrate_views_after_bootstrap(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        if self.active_lane.0.is_empty() {
            self.active_lane = main_lane.clone();
        }
        let _ = self.session.load_thread(self.active_lane.clone());
        if self.active_lane != main_lane {
            let _ = self.session.load_thread(main_lane);
        }
        if self.open_threads.is_empty()
            && let Some(pid) = self
                .session
                .store
                .projects_sorted()
                .first()
                .map(|p| p.id.clone())
        {
            let _ = self.session.load_project_status(pid.clone());
            let initial_lanes: Vec<LaneId> = self
                .session
                .store
                .threads_for_project(&pid)
                .into_iter()
                .take(2)
                .map(|t| t.id.clone())
                .collect();
            for lid in initial_lanes {
                let _ = self.session.load_thread(lid.clone());
                let _ = self.session.load_diff(lid.clone());
                let _ = self.session.load_progress(lid.clone());
                self.open_threads.push(lid);
            }
        }
        if self.selected_waiting_id.is_none() {
            self.selected_waiting_id = self
                .session
                .store
                .waiting_sorted()
                .first()
                .map(|w| w.id.clone());
        }
        self.refresh_folio_views();
        if let DesktopRoute::Project { project_id, .. } = self.route.clone() {
            self.load_project_events(project_id);
        }
        // A fresh link: re-read skills rather than trusting the offline fallback.
        self.assist.skills.clear();
        self.assist.skills_loading = false;
        self.ensure_skills_loaded();
        match self.route {
            DesktopRoute::Chart => self.refresh_owner_chart(),
            DesktopRoute::FiveRings => self.refresh_five_rings(),
            _ => {}
        }
        self.sync_unread_state();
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
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，请重新配对后再发送".to_owned());
            return false;
        }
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

    /// Switches to a live hub: `session` runs over a [`crate::hub_link::RelayHubTransport`] and
    /// `reconnector` keeps it connected. The demo hub and its controls are left behind.
    pub fn attach_live(
        &mut self,
        session: ClientSession<DesktopTransport>,
        reconnector: crate::hub_link::Reconnector,
    ) {
        self.save_active_draft();
        self.persist_pending_action_intents();
        self.session.persist_cache();
        self.session = session;
        self.reconnector = Some(reconnector);
        self.pending_key_load = None;
        self.is_demo_mode = false;
        self.show_demo_controls = false;
        self.reset_per_hub_ui_state();
        self.hydrate_initial_views_from_session();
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
        let paired = self.take_pairing_result();
        let key_loaded = self.take_pending_key_load();
        let update_changed = self.poll_local_update(false);
        let scan_changed = self.poll_workspace_scans();
        let mut progressed = self.advance_uploads(&mut chunk_budget)
            || paired
            || key_loaded
            || update_changed
            || scan_changed;
        let frames = match &mut self.reconnector {
            // Live: a transport error is a drop (writes back to Pending, backoff, redial), not lost.
            Some(r) => match r.pump(&mut self.session) {
                crate::hub_link::Pumped::Frames(n) => n,
                crate::hub_link::Pumped::Dropped(_) => 1,
                crate::hub_link::Pumped::Redialling | crate::hub_link::Pumped::Terminal => 0,
            },
            None => self.session.drive_to_idle().unwrap_or(0),
        };
        if frames > 0 {
            progressed = true;
        }
        if !self.session.connection.state().is_connected()
            && self.clear_disconnected_loading_flags()
        {
            progressed = true;
        }
        if self.session.take_cache_error().is_some_and(|error| {
            self.push_toast(format!("客户端缓存读写失败：{error}"), ToastTone::Danger);
            true
        }) {
            progressed = true;
        }
        if self.reconnector.is_some() && self.session.take_bootstrapped() {
            self.hydrate_views_after_bootstrap();
            self.restore_pending_action_intents();
            self.maybe_restore_last_route_after_bootstrap();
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
        if !self.created_threads.is_empty() && self.dispatch_created_threads() {
            progressed = true;
        }
        if self.resolve_pending_save_syncs() {
            progressed = true;
        }
        if self.resolve_pending_ai_revise_syncs() {
            progressed = true;
        }
        if self.ingest_view_replies() {
            progressed = true;
        }
        // Populate initial snapshots for brand-new outbox/approval entities without overwriting
        // already-viewed versions (so external Durable updates surface as stale conflicts!).
        for (id, ob) in &self.session.store.outbox {
            self.outbox_drafts
                .entry(id.clone())
                .or_insert_with(|| OutboxDraftBuffer::from_outbox(ob));
        }
        for (id, appr) in &self.session.store.approvals {
            self.viewed_approvals
                .entry(id.clone())
                .or_insert_with(|| ViewedApprovalSnapshot {
                    version: appr.draft_version,
                    detail: appr.detail.clone(),
                });
            let is_stale = appr.status == ApprovalStatus::Pending
                && self
                    .viewed_approvals
                    .get(id)
                    .is_some_and(|v| v.version != appr.draft_version);
            if is_stale {
                // Pin the banner version & detail when stale first surfaces so a subsequent
                // Durable v3 cannot silently change what "我已看过最新版" confirms (Round 3 #8).
                self.stale_approval_banners
                    .entry(id.clone())
                    .or_insert_with(|| ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    });
            } else {
                self.stale_approval_banners.remove(id);
            }
        }
        if progressed || had_outcomes {
            self.ensure_waiting_selection();
        }
        if self.sync_unread_state() {
            progressed = true;
        }
        if self.advance_prompt_queues() {
            progressed = true;
        }
        let toast_expired = self.expire_toast_at(now_ms());
        progressed || had_outcomes || toast_expired
    }

    /// Opens the global `今日` decision & cross-project overview board (no bottom chat composer).
    pub fn open_today(&mut self) {
        self.close_inspector();
        self.close_transcript_find();
        self.shortcuts_sheet_open = false;
        self.artifact_browser = Default::default();
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Today;
        self.user_navigated_since_startup = true;
        if self.session.connection.state().is_connected() {
            self.session.set_cached_active_location(None, None);
        }
    }

    /// Switches to the global `主对话` lane (`console:main`).
    pub fn open_main_chat(&mut self) {
        self.close_inspector();
        self.artifact_browser = Default::default();
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::MainChat;
        self.user_navigated_since_startup = true;
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        self.switch_active_lane(main_lane.clone());
        self.session.set_cached_active_location(None, Some(main_lane));
    }

    // ---------------------------------------------------------------- Right-hand `活页` (Inspector)

    /// Opens an outbox draft in the right-hand `活页` inspector, initializing its draft buffer and
    /// linked `viewed_approvals` snapshot if not yet tracked.
    pub fn open_outbox_inspector(&mut self, id: OutboxId) {
        if let Some(ob) = self.session.store.outbox.get(&id).cloned() {
            self.outbox_drafts
                .entry(id.clone())
                .or_insert_with(|| OutboxDraftBuffer::from_outbox(&ob));
            if let Some(aid) = ob.approval_id
                && let Some(appr) = self.session.store.approvals.get(&aid)
            {
                self.viewed_approvals
                    .entry(aid)
                    .or_insert_with(|| ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    });
            }
        }
        self.inspector = Some(InspectorState::Outbox(id));
    }

    /// Opens an approval card in the right-hand `活页` inspector, recording its `viewed_approvals`
    /// snapshot (and linked outbox buffer when present).
    pub fn open_approval_inspector(&mut self, id: ApprovalId) {
        if let Some(appr) = self.session.store.approvals.get(&id).cloned() {
            self.viewed_approvals
                .entry(id.clone())
                .or_insert_with(|| ViewedApprovalSnapshot {
                    version: appr.draft_version,
                    detail: appr.detail.clone(),
                });
            if let Some(ob_id) = appr.outbox_id
                && let Some(ob) = self.session.store.outbox.get(&ob_id)
            {
                self.outbox_drafts
                    .entry(ob_id)
                    .or_insert_with(|| OutboxDraftBuffer::from_outbox(ob));
            }
        }
        self.inspector = Some(InspectorState::Approval(id));
    }

    /// Safely validates a local standalone `.html`/`.htm` artifact (regular file, ≤ 64 MiB, no
    /// traversal, no symlink target outside `.html`/`.htm`) into the right-hand `活页` inspector
    /// while preserving any `?query` / `#hash` suffix from `file://` URLs (Issue #483).
    pub fn open_html_artifact_inspector(&mut self, path: String) {
        let url_suffix = artifacts::extract_url_suffix(&path);
        let normalized = if path
            .trim()
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
            || url_suffix.is_some()
        {
            normalize_file_target(&path).unwrap_or(path)
        } else {
            path
        };
        let tab = match read_local_html_preview(&normalized) {
            Ok(html) => ThreadArtifactTab::HtmlPreview {
                path: normalized,
                url_suffix,
                html: Some(html),
                error: None,
            },
            Err(err) => {
                self.push_toast(err.clone(), ToastTone::Danger);
                ThreadArtifactTab::HtmlPreview {
                    path: normalized,
                    url_suffix,
                    html: None,
                    error: Some(err),
                }
            }
        };
        self.inspector = Some(InspectorState::ThreadArtifact(tab));
    }

    /// Opens the Diff tab inside the right-hand `活页` inspector (optionally focusing `file`).
    pub fn open_diff_inspector(&mut self, file: Option<String>) {
        self.open_diff_for_file(file);
        self.inspector = Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff));
    }

    /// Opens the Progress tab inside the right-hand `活页` inspector.
    pub fn open_progress_inspector(&mut self) {
        self.show_progress = true;
        let _ = self.session.load_progress(self.active_lane.clone());
        self.inspector = Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress));
    }

    /// Closes the right-hand `活页` inspector.
    pub fn close_inspector(&mut self) {
        match self.inspector.take() {
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff)) => {
                self.show_diff = false;
            }
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress)) => {
                self.show_progress = false;
            }
            _ => {}
        }
    }

    /// Sets the right-hand `活页` inspector width preset (`Half` or `TwoThirds`); a dragged width
    /// gives way to the preset (the buttons snap).
    pub fn set_inspector_width(&mut self, width: InspectorWidthPreset) {
        self.inspector_width = width;
        self.inspector_custom_width = None;
    }

    /// The `活页` was dragged to `width` pt on a stage `stage_width` pt wide.
    pub fn set_inspector_custom_width(&mut self, width: f32, stage_width: f32) {
        self.inspector_custom_width = Some(clamp_inspector_width(width, stage_width));
    }

    /// Which preset button shows as selected: none while a dragged width is in effect.
    pub fn inspector_preset_selected(&self, preset: InspectorWidthPreset) -> bool {
        self.inspector_custom_width.is_none() && self.inspector_width == preset
    }

    /// The sidebar was dragged to `width` pt.
    pub fn set_sidebar_width(&mut self, width: f32) {
        self.sidebar_width = width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
    }

    /// `⌘B` / the rail button: fold the sidebar to a rail, or open it at its last width.
    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    // ---------------------------------------------------------------- High-concurrency UI & ⌘K

    /// Toggles dark / light graphite theme (in-memory only).
    pub fn toggle_theme(&mut self) {
        self.theme_dark = !self.theme_dark;
    }

    /// Updates the left sidebar filter query (matches project name, group name, or thread title).
    pub fn set_sidebar_filter(&mut self, filter: impl Into<String>) {
        self.sidebar_filter = filter.into();
    }

    /// Toggles the left sidebar「仅看活跃」filter.
    pub fn toggle_sidebar_active_only(&mut self) {
        self.sidebar_active_only = !self.sidebar_active_only;
    }

    /// Collapses or expands a project group header in the left sidebar.
    pub fn toggle_group_collapsed(&mut self, group: impl Into<String>) {
        let group = group.into();
        if !self.collapsed_groups.remove(&group) {
            self.collapsed_groups.insert(group);
        }
    }

    /// Independently toggles thread-tree expansion for a project in the left sidebar.
    pub fn toggle_project_expanded(&mut self, project_id: ProjectId) {
        if !self.expanded_projects.remove(&project_id) {
            self.expanded_projects.insert(project_id);
        }
    }

    /// Toggles showing all threads (> 4 fold threshold) under `project_id`.
    pub fn toggle_show_all_threads(&mut self, project_id: ProjectId) {
        if !self.show_all_threads.remove(&project_id) {
            self.show_all_threads.insert(project_id);
        }
    }

    /// Toggles the sidebar running/pending-review quick-jump popover.
    pub fn toggle_running_popover(&mut self) {
        self.running_popover_open = !self.running_popover_open;
    }

    /// Switches the active tab on the `今日` cross-project overview board.
    pub fn set_today_board_tab(&mut self, tab: TodayProjectTab) {
        self.today_board_tab = tab;
    }

    /// Opens the `⌘K` global command palette.
    pub fn open_command_palette(&mut self) {
        self.shortcuts_sheet_open = false;
        self.command_palette_open = true;
        if self.session.connection.state().is_connected() {
            let _ = self.session.load_archived_threads(None);
        }
    }

    /// Closes the `⌘K` global command palette and clears its search query.
    pub fn close_command_palette(&mut self) {
        self.command_palette_open = false;
        self.command_palette_query.clear();
        self.command_palette_selected = 0;
        self.clear_kb_search();
    }

    /// Every `⌘K` row in display order: navigation results, then knowledge-base hits once the
    /// query is long enough to search.
    pub fn palette_targets(&self) -> Vec<PaletteTarget> {
        let mut out: Vec<PaletteTarget> = self
            .command_palette_results()
            .into_iter()
            .map(|i| i.target)
            .collect();
        if self.command_palette_query.trim().chars().count() >= KB_SEARCH_MIN_CHARS
            && let Some(reply) = &self.kb_search_reply
        {
            out.extend(reply.hits.iter().cloned().map(PaletteTarget::KbHit));
        }
        out
    }

    /// The highlighted `⌘K` row, clamped to what is listed now.
    pub fn palette_selected_index(&self) -> Option<usize> {
        let n = self.palette_targets().len();
        (n > 0).then(|| self.command_palette_selected.min(n - 1))
    }

    /// Moves the `⌘K` highlight by `delta` rows, wrapping at both ends.
    pub fn move_palette_selection(&mut self, delta: isize) {
        let n = self.palette_targets().len();
        if n == 0 {
            self.command_palette_selected = 0;
            return;
        }
        let cur = self.command_palette_selected.min(n - 1) as isize;
        self.command_palette_selected = (cur + delta).rem_euclid(n as isize) as usize;
    }

    /// Opens the highlighted `⌘K` row (`Enter`). Returns `false` when nothing is listed.
    pub fn activate_palette_selection(&mut self) -> bool {
        let targets = self.palette_targets();
        let Some(target) = self
            .palette_selected_index()
            .and_then(|i| targets.into_iter().nth(i))
        else {
            return false;
        };
        self.select_palette_item(target);
        true
    }

    /// Handles the palette's two-stage Escape behavior. A non-empty query is cleared first.
    pub fn escape_command_palette(&mut self) -> bool {
        if !self.command_palette_open {
            return false;
        }
        if !self.command_palette_query.is_empty() {
            self.command_palette_query.clear();
            self.command_palette_selected = 0;
            self.clear_kb_search();
        } else {
            self.close_command_palette();
        }
        true
    }

    pub fn toggle_source_stack(&mut self) {
        self.source_stack_expanded = !self.source_stack_expanded;
    }

    pub fn set_source_filter(&mut self, filter: SourceFilter) {
        self.source_filter = filter;
    }

    /// Returns the three approval queue groups. Empty groups are absent by construction.
    pub fn approval_queue_groups(&self) -> Vec<ApprovalQueueGroup> {
        let running = self
            .session
            .store
            .threads
            .values()
            .filter(|t| self.thread_is_running(t))
            .count();
        let done = self
            .session
            .store
            .outbox
            .values()
            .filter(|o| matches!(o.status, OutboxStatus::Sent | OutboxStatus::Rejected))
            .count();
        [
            ("needs-you", "需要我决定", self.waiting_count()),
            ("running", "正在运行", running),
            ("done", "已处理的外发", done),
        ]
        .into_iter()
        .filter(|(_, _, count)| *count > 0)
        .map(|(id, title, count)| ApprovalQueueGroup { id, title, count })
        .collect()
    }

    pub fn ai_hunks_for_outbox(&self, id: &OutboxId) -> &[DraftHunk] {
        self.outbox_ai_hunks
            .get(id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn remaining_ai_hunks(&self, id: &OutboxId) -> usize {
        self.ai_hunks_for_outbox(id)
            .iter()
            .filter(|h| h.accepted.is_none())
            .count()
    }

    pub fn set_ai_hunks(&mut self, id: OutboxId, before: &str, after: &str) {
        self.outbox_ai_hunks
            .insert(id, split_draft_hunks(before, after));
    }

    pub fn decide_ai_hunk(&mut self, id: &OutboxId, hunk_id: usize, accept: bool) -> bool {
        let Some(hunks) = self.outbox_ai_hunks.get_mut(id) else {
            return false;
        };
        let Some(hunk) = hunks.iter_mut().find(|h| h.id == hunk_id) else {
            return false;
        };
        hunk.accepted = Some(accept);
        true
    }

    pub fn decide_all_ai_hunks(&mut self, id: &OutboxId, accept: bool) -> bool {
        let Some(hunks) = self.outbox_ai_hunks.get_mut(id) else {
            return false;
        };
        for hunk in hunks {
            hunk.accepted = Some(accept);
        }
        true
    }

    /// Applies reviewed hunks to the local editor, then uses the existing versioned save path.
    pub fn save_reviewed_ai_hunks(&mut self, id: OutboxId) -> bool {
        let Some(hunks) = self.outbox_ai_hunks.get(&id).cloned() else {
            return false;
        };
        if hunks.iter().any(|h| h.accepted.is_none()) {
            return false;
        }
        let text = hunks
            .into_iter()
            .map(|h| {
                if h.accepted == Some(true) {
                    h.after
                } else {
                    h.before
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        self.set_outbox_draft(id.clone(), text);
        self.save_outbox_edit(id.clone());
        self.outbox_ai_hunks.remove(&id);
        true
    }

    pub fn source_stack_for_project(&self, project_id: &ProjectId) -> Vec<SourceStackItem> {
        let mut items = Vec::new();
        if let Some(page) = self.session.store.status_pages.get(project_id) {
            for source in &page.sources_read {
                items.push(source_read_stack_item(source));
            }
        }
        if let Some(project) = self.session.store.projects.get(project_id) {
            for source in &project.sources {
                if !items
                    .iter()
                    .any(|item: &SourceStackItem| item.id == source.id.0)
                {
                    items.push(source_view_stack_item(source));
                }
            }
        }
        items
    }

    pub fn filtered_source_stack_for_project(
        &self,
        project_id: &ProjectId,
    ) -> Vec<SourceStackItem> {
        self.source_stack_for_project(project_id)
            .into_iter()
            .filter(|item| source_kind_matches(&item.kind, self.source_filter))
            .collect()
    }

    pub fn filtered_source_stack_for_active_context(&self) -> Vec<SourceStackItem> {
        if let Some(project_id) = self.active_project_id() {
            return self.filtered_source_stack_for_project(&project_id);
        }
        let mut items = Vec::new();
        for project in self.session.store.projects_sorted() {
            for item in self.source_stack_for_project(&project.id) {
                if source_kind_matches(&item.kind, self.source_filter)
                    && !items
                        .iter()
                        .any(|existing: &SourceStackItem| existing.id == item.id)
                {
                    items.push(item);
                }
            }
        }
        items
    }

    /// Toggles the `⌘K` global command palette.
    pub fn toggle_command_palette(&mut self) {
        if self.command_palette_open {
            self.close_command_palette();
        } else {
            self.open_command_palette();
        }
    }

    /// Updates the `⌘K` global command palette search query.
    /// Updates the `⌘K` query and searches `ut-kb` live once it is long enough.
    pub fn set_command_palette_query(&mut self, query: impl Into<String>) {
        self.command_palette_query = query.into();
        self.command_palette_selected = 0;
        let q = self.command_palette_query.clone();
        self.search_kb(&q, None, Some(8));
    }

    /// Navigates to a selected `⌘K` command palette target and closes the palette.
    pub fn select_palette_item(&mut self, target: PaletteTarget) {
        self.close_command_palette();
        match target {
            PaletteTarget::Today => self.open_today(),
            PaletteTarget::MainChat => self.open_main_chat(),
            PaletteTarget::Seat => self.open_seat(),
            PaletteTarget::Knowledge => self.open_knowledge(),
            PaletteTarget::Board => self.open_board(),
            PaletteTarget::FiveRings => self.open_five_rings(),
            PaletteTarget::Chart => self.open_chart(),
            PaletteTarget::Terminal => self.toggle_terminal(),
            PaletteTarget::Project(project_id) => {
                self.open_project(project_id, ProjectMode::Dossier);
            }
            PaletteTarget::Thread(lane) => self.select_thread(lane),
            PaletteTarget::ThreadMessage { lane, query } => {
                self.select_thread(lane);
                self.open_transcript_find_with_query(query);
            }
            PaletteTarget::WaitingItem(waiting_id) => self.select_waiting_item(waiting_id),
            PaletteTarget::KbHit(hit) => self.open_kb_hit_inspector(hit),
        }
    }

    /// Rebuilds durable snapshots for lightweight one-click and auto-approval intents.
    pub(crate) fn persist_pending_action_intents(&mut self) {
        let actions =
            self.pending_actions
                .iter()
                .filter_map(|(op_id, action)| match action {
                    PendingWriteAction::PreflightOutbox {
                        outbox_id,
                        draft_version,
                        auto_approve_after_preflight: Some(approval_id),
                        allow_future_bot,
                    } => self.session.store.outbox.get(outbox_id).map(|outbox| {
                        PendingActionSnapshot {
                            op_id: op_id.0.clone(),
                            kind: PendingActionKind::OneClickSend {
                                outbox_id: outbox_id.clone(),
                                draft_version: *draft_version,
                                content_hash: outbox.content_hash.clone(),
                                approval_id: approval_id.clone(),
                                allow_future_bot: *allow_future_bot,
                            },
                            created_at: now_ms(),
                        }
                    }),
                    PendingWriteAction::DecideApproval {
                        approval_id,
                        is_send_approve: true,
                        ..
                    } => self
                        .session
                        .store
                        .approvals
                        .get(approval_id)
                        .map(|approval| PendingActionSnapshot {
                            op_id: op_id.0.clone(),
                            kind: PendingActionKind::AutoApprove {
                                approval_id: approval_id.clone(),
                                draft_version: approval.draft_version,
                            },
                            created_at: now_ms(),
                        }),
                    _ => None,
                })
                .collect();
        self.session.set_pending_actions(actions);
    }

    /// Replaces the single-slot toast notice in place. Toasts are transient (they expire on their
    /// own, see [`ToastTone::ttl_ms`]); they never write the persistent `notice` bar, which is kept for
    /// connection, keystore and auth state that must stay visible until resolved.
    pub fn push_toast(&mut self, text: impl Into<String>, tone: ToastTone) -> u64 {
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        self.toast = Some(ToastNotice {
            id,
            text: text.into(),
            tone,
            expires_at: Some(now_ms() + tone.ttl_ms()),
        });
        id
    }

    /// Dismisses the active toast notice.
    pub fn dismiss_toast(&mut self) {
        self.toast = None;
    }

    /// Clears the toast once `now` passes its expiry. Returns `true` if it was cleared.
    pub fn expire_toast_at(&mut self, now: TsMs) -> bool {
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.expires_at.is_some_and(|at| now >= at))
        {
            self.toast = None;
            return true;
        }
        false
    }

    /// Dismisses the persistent workspace notice bar.
    pub fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    /// Projects grouped by `project.group` (pinned projects hoisted first under `"已置顶"`,
    /// empty/blank grouped under `"未分组"` placed last), filtered by `sidebar_filter`
    /// (case-insensitive match on project name, group name, or any thread title in the project)
    /// and `sidebar_active_only` (pinned projects always stay visible even when inactive).
    pub fn grouped_projects(&self) -> Vec<(String, Vec<&ProjectView>)> {
        self.project_groups(self.sidebar_filter.trim(), self.sidebar_active_only)
    }

    pub fn all_project_groups(&self) -> Vec<(String, Vec<&ProjectView>)> {
        self.project_groups("", false)
    }

    fn project_groups(&self, query: &str, active_only: bool) -> Vec<(String, Vec<&ProjectView>)> {
        let query = query.to_lowercase();
        let mut pinned: Vec<&ProjectView> = Vec::new();
        let mut named: BTreeMap<String, Vec<&ProjectView>> = BTreeMap::new();
        let mut ungrouped: Vec<&ProjectView> = Vec::new();

        for project in self.session.store.projects_sorted() {
            if active_only && !project.pinned && !self.project_is_active(project) {
                continue;
            }
            let group_label = normalized_group_label(project.group.as_deref());
            if !query.is_empty()
                && !self.project_matches_filter(project, group_label, &query)
                && !(project.pinned && PINNED_PROJECT_LABEL.to_lowercase().contains(&query))
            {
                continue;
            }
            if project.pinned {
                pinned.push(project);
            } else if group_label == UNGROUPED_PROJECT_LABEL {
                ungrouped.push(project);
            } else {
                named
                    .entry(group_label.to_owned())
                    .or_default()
                    .push(project);
            }
        }

        let mut result: Vec<(String, Vec<&ProjectView>)> = Vec::new();
        if !pinned.is_empty() {
            result.push((PINNED_PROJECT_LABEL.to_owned(), pinned));
        }
        result.extend(named);
        if !ungrouped.is_empty() {
            result.push((UNGROUPED_PROJECT_LABEL.to_owned(), ungrouped));
        }
        result
    }

    /// Projects displayed on the `今日` cross-project overview board for the active tab.
    pub fn today_board_projects(&self) -> Vec<&ProjectView> {
        self.today_tab_projects(self.today_board_tab)
    }

    /// Returns the lane currently visible to the owner, or `None` when on `今日` / `等你` / a
    /// project dossier (so background replies in any thread are flagged unread).
    pub fn currently_viewed_lane(&self) -> Option<LaneId> {
        match &self.route {
            DesktopRoute::MainChat | DesktopRoute::Project {
                mode: ProjectMode::Thread,
                ..
            } => Some(self.active_lane.clone()),
            DesktopRoute::Today
            | DesktopRoute::Waiting
            | DesktopRoute::Seat
            | DesktopRoute::Pairing
            | DesktopRoute::Settings(_)
            | DesktopRoute::Knowledge
            | DesktopRoute::Board
            | DesktopRoute::FiveRings
            | DesktopRoute::Chart
            | DesktopRoute::Project {
                mode: ProjectMode::Dossier,
                ..
            } => None,
        }
    }

    /// Reconciles live replies, completed runs, and offline `last_item_at` advances into
    /// `store.unread_threads` and `store.thread_read_at`, clearing the lane currently being viewed.
    pub(crate) fn sync_unread_state(&mut self) -> bool {
        let viewing = self.currently_viewed_lane();
        let mut changed = false;

        // 1. Live reply items or finished runs that arrived while the owner was elsewhere.
        let pending = self.session.store.take_pending_reply_lanes();
        for lane in pending {
            let live_non_archived = self
                .session
                .store
                .threads
                .get(&lane)
                .is_some_and(|t| t.status != ThreadStatus::Archived);
            if live_non_archived && viewing.as_ref() != Some(&lane) {
                changed |= self.session.store.unread_threads.insert(lane);
            }
        }

        // 2. Baseline initialization & offline/reconnect catch-up for every live thread.
        let snapshot: Vec<(LaneId, TsMs, Option<TsMs>, bool)> = self
            .session
            .store
            .threads
            .values()
            .filter(|t| t.status != ThreadStatus::Archived)
            .map(|t| {
                (
                    t.id.clone(),
                    t.last_item_at.unwrap_or(t.created_at),
                    t.last_item_at,
                    self.thread_is_running(t),
                )
            })
            .collect();
        for (lane, activity_ts, last_item_at, is_running) in snapshot {
            if let Some(&read_ts) = self.session.store.thread_read_at.get(&lane) {
                if !is_running
                    && viewing.as_ref() != Some(&lane)
                    && last_item_at.is_some_and(|ts| ts > read_ts)
                {
                    changed |= self.session.store.unread_threads.insert(lane);
                }
            } else {
                // First time seeing this thread (initial upgrade or fresh bootstrap): seed the
                // baseline so historical threads do not all light up as unread at once.
                self.session.store.thread_read_at.insert(lane, activity_ts);
                changed = true;
            }
        }

        // 3. Prune archived/deleted threads from unread state.
        let before = self.session.store.unread_threads.len();
        self.session.store.unread_threads.retain(|lane| {
            self.session
                .store
                .threads
                .get(lane)
                .is_some_and(|t| t.status != ThreadStatus::Archived)
        });
        if self.session.store.unread_threads.len() != before {
            changed = true;
        }

        // 4. The lane currently on screen is always read.
        if let Some(lane) = viewing
            && self.session.store.mark_lane_read(&lane)
        {
            changed = true;
        }

        if changed {
            self.session.persist_cache();
        }
        changed
    }

    /// Returns `true` when `lane` has an unread new reply or finished turn waiting for review.
    /// While a thread is still actively running, it shows the running state rather than unread.
    pub fn is_thread_unread(&self, lane: &LaneId) -> bool {
        self.session.store.threads.get(lane).is_some_and(|t| {
            t.status != ThreadStatus::Archived
                && !self.thread_is_running(t)
                && self.session.store.unread_threads.contains(lane)
        })
    }

    /// All non-archived threads with unread replies, newest activity first.
    pub fn unread_threads(&self) -> Vec<&ThreadView> {
        let mut threads: Vec<&ThreadView> = self
            .session
            .store
            .threads
            .values()
            .filter(|t| self.is_thread_unread(&t.id))
            .collect();
        threads.sort_by(|a, b| {
            let ta = a.last_item_at.unwrap_or(a.created_at);
            let tb = b.last_item_at.unwrap_or(b.created_at);
            tb.cmp(&ta).then_with(|| a.id.cmp(&b.id))
        });
        threads
    }

    /// Total number of threads with unread replies across `主对话` and all projects.
    pub fn unread_thread_count(&self) -> usize {
        self.session
            .store
            .threads
            .values()
            .filter(|t| self.is_thread_unread(&t.id))
            .count()
    }

    /// Number of unread threads belonging to `project_id`.
    pub fn project_unread_count(&self, project_id: &ProjectId) -> usize {
        self.session
            .store
            .threads_for_project(project_id)
            .into_iter()
            .filter(|t| self.is_thread_unread(&t.id))
            .count()
    }

    /// Returns `true` when the global `主对话` lane has an unread reply.
    pub fn main_chat_unread(&self) -> bool {
        self.session
            .store
            .main_thread()
            .is_some_and(|t| self.is_thread_unread(&t.id))
    }

    /// Explicitly marks `lane` read and persists the updated cache.
    pub fn mark_thread_read(&mut self, lane: &LaneId) {
        if self.session.store.mark_lane_read(lane) {
            self.session.persist_cache();
        }
    }

    /// Threads surfaced in the sidebar quick-jump popover: unread replies first, then running
    /// turns, then pending reviews.
    pub fn sidebar_attention_threads(&self) -> Vec<&ThreadView> {
        let mut threads: Vec<&ThreadView> = self
            .session
            .store
            .threads
            .values()
            .filter(|t| {
                self.is_thread_unread(&t.id)
                    || self.thread_is_running(t)
                    || self.thread_has_pending_review(&t.id)
            })
            .collect();
        let rank = |t: &ThreadView| -> u8 {
            if self.is_thread_unread(&t.id) {
                0
            } else if self.thread_is_running(t) {
                1
            } else {
                2
            }
        };
        threads.sort_by(|a, b| {
            rank(a)
                .cmp(&rank(b))
                .then_with(|| {
                    let ta = a.last_item_at.unwrap_or(a.created_at);
                    let tb = b.last_item_at.unwrap_or(b.created_at);
                    tb.cmp(&ta)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        threads
    }

    /// All threads across the workspace that currently have an active run (`current_run.is_some()`
    /// or `status == ThreadStatus::Running`) or a pending review (`ReviewView`), ordered with
    /// running threads first then most recently active.
    pub fn running_and_review_threads(&self) -> Vec<&ThreadView> {
        let mut threads: Vec<&ThreadView> = self
            .session
            .store
            .threads
            .values()
            .filter(|t| self.thread_is_running(t) || self.thread_has_pending_review(&t.id))
            .collect();
        threads.sort_by(|a, b| {
            self.thread_is_running(b)
                .cmp(&self.thread_is_running(a))
                .then_with(|| {
                    let ta = a.last_item_at.unwrap_or(a.created_at);
                    let tb = b.last_item_at.unwrap_or(b.created_at);
                    tb.cmp(&ta)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        threads
    }

    /// Search results for the `⌘K` global command palette covering fixed routes (`今日`, `主对话`,
    /// `席位与连接`), all projects, all threads, and all waiting items (`WaitingView`).
    pub fn command_palette_results(&self) -> Vec<PaletteItem> {
        let tokens: Vec<String> = self
            .command_palette_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let matches = |haystack: &str| -> bool {
            if tokens.is_empty() {
                return true;
            }
            let lower = haystack.to_lowercase();
            tokens.iter().all(|tok| lower.contains(tok))
        };

        let mut out = Vec::new();

        // 1. Fixed global entries.
        let fixed = [
            (
                "route:today",
                "今日",
                format!("待定夺 {} 项 · 跨项目总览", self.waiting_count()),
                PaletteTarget::Today,
                "今日 today 总览 待定夺",
            ),
            (
                "route:main_chat",
                "主对话",
                format_seat_badge(self.session.store.seat.as_ref()),
                PaletteTarget::MainChat,
                "主对话 main chat console:main 对话",
            ),
            (
                "route:seat",
                "席位与连接",
                format!(
                    "{} · {}",
                    format_seat_badge(self.session.store.seat.as_ref()),
                    self.connection_status_label()
                ),
                PaletteTarget::Seat,
                "席位与连接 席位 节点 连接 配对 seat pairing",
            ),
            (
                "route:knowledge",
                "知识库",
                "检索与浏览个人与工作知识文档".to_owned(),
                PaletteTarget::Knowledge,
                "知识库 knowledge kb 文档 检索",
            ),
            (
                "route:board",
                "跨项目看板",
                "待定夺 · 进行中 · 等待中 · 待复核 · 近期完成".to_owned(),
                PaletteTarget::Board,
                "看板 board kanban 跨项目 进度",
            ),
            (
                "route:five_rings",
                "五环视图",
                "办 · 读 · 参 · 觉 · 改 五环态势总览".to_owned(),
                PaletteTarget::FiveRings,
                "五环 five rings 态势 总览",
            ),
            (
                "route:chart",
                "命盘与自我档案",
                "仅本人可见 · 四柱八字 · 十二宫盘 · 复盘前瞻".to_owned(),
                PaletteTarget::Chart,
                "命盘 八字 十二宫 self chart 个人档案",
            ),
            (
                "route:terminal",
                "内置终端（⌘J）",
                "打开或收起底部交互式命令行抽屉".to_owned(),
                PaletteTarget::Terminal,
                "终端 terminal shell pty 命令行 cmdj",
            ),
        ];
        for (id, title, subtitle, target, extra) in fixed {
            let haystack = format!("{title} {subtitle} {extra}");
            if matches(&haystack) {
                out.push(PaletteItem {
                    id: id.to_owned(),
                    title: title.to_owned(),
                    subtitle,
                    category: "入口",
                    target,
                });
            }
        }

        // 2. All projects.
        for proj in self.session.store.projects_sorted() {
            let group_label = normalized_group_label(proj.group.as_deref());
            let subtitle = match &proj.patrol.summary {
                Some(sum) if !sum.is_empty() => format!("{group_label} · {sum}"),
                _ => group_label.to_owned(),
            };
            let haystack = format!("{} {} {} {}", proj.name, group_label, proj.id.0, subtitle);
            if matches(&haystack) {
                out.push(PaletteItem {
                    id: format!("project:{}", proj.id.0),
                    title: proj.name.clone(),
                    subtitle,
                    category: "项目",
                    target: PaletteTarget::Project(proj.id.clone()),
                });
            }
        }

        // 3. All threads (urgency-first: waiting -> unread -> running -> pinned -> recent -> archived).
        let mut threads: Vec<&ThreadView> = self.session.store.threads.values().collect();
        threads.sort_by(|a, b| {
            self.palette_thread_urgency(a)
                .cmp(&self.palette_thread_urgency(b))
                .then_with(|| {
                    let ta = a.last_item_at.unwrap_or(a.created_at);
                    let tb = b.last_item_at.unwrap_or(b.created_at);
                    tb.cmp(&ta)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut matched_lanes = HashSet::new();
        for thread in threads {
            let title = thread.title.clone().unwrap_or_else(|| thread.id.0.clone());
            let proj_name = thread
                .project_id
                .as_ref()
                .and_then(|pid| self.session.store.projects.get(pid))
                .map(|p| p.name.as_str())
                .unwrap_or("全局");
            let mut subtitle = format!("{} · {}", proj_name, format_thread_status(thread.status));
            if self.is_thread_unread(&thread.id) {
                subtitle.push_str(" · 新回复");
            }
            if let Some(q) = self.prompt_queue_for_lane(&thread.id) {
                subtitle.push_str(&format!(" · 队列 {}", q.items.len()));
            }
            let haystack = format!("{title} {subtitle} {}", thread.id.0);
            if matches(&haystack) {
                matched_lanes.insert(thread.id.clone());
                out.push(PaletteItem {
                    id: format!("thread:{}", thread.id.0),
                    title,
                    subtitle,
                    category: "线程",
                    target: PaletteTarget::Thread(thread.id.clone()),
                });
            }
        }

        // 4. Local thread transcript matches (from 2 chars on, skipping lanes already matched by title).
        out.extend(self.palette_transcript_hits(&tokens, &matched_lanes));

        // 5. All waiting items (`WaitingView`).
        for waiting in self.waiting_items(WaitingFilter::All) {
            let kind_label = self.waiting_label(&waiting);
            let proj_label = waiting
                .project_id
                .as_ref()
                .and_then(|pid| self.session.store.projects.get(pid))
                .map(|p| p.name.as_str());
            let subtitle = match proj_label {
                Some(name) => format!("{kind_label} · {name}"),
                None => kind_label.to_owned(),
            };
            let haystack = format!("{} {subtitle} {}", waiting.title, waiting.id);
            if matches(&haystack) {
                out.push(PaletteItem {
                    id: format!("waiting:{}", waiting.id),
                    title: waiting.title.clone(),
                    subtitle,
                    category: "待定夺",
                    target: PaletteTarget::WaitingItem(waiting.id.clone()),
                });
            }
        }

        out
    }

    pub(crate) fn thread_is_running(&self, thread: &ThreadView) -> bool {
        thread.status != ThreadStatus::Archived
            && (thread.current_run.is_some() || thread.status == ThreadStatus::Running)
    }

    /// Whether `thread` can be archived or unarchived from the UI (excludes `console:main`,
    /// Feishu mirrors, and actively running turns).
    pub fn can_toggle_thread_archive(&self, thread: &ThreadView) -> bool {
        !matches!(thread.kind, ThreadKind::Main | ThreadKind::Feishu)
            && !self.thread_is_running(thread)
    }

    pub(crate) fn thread_has_pending_review(&self, lane: &LaneId) -> bool {
        let has_review =
            self.session.store.reviews.values().any(|r| {
                if &r.lane != lane {
                    return false;
                }
                if matches!(
                    r.status,
                    ReviewStatus::Pending | ReviewStatus::Running | ReviewStatus::Paused
                ) {
                    return true;
                }
                if let Some(aid) = &r.approval_id
                    && self
                        .session
                        .store
                        .approvals
                        .get(aid)
                        .is_some_and(|a| a.status == ApprovalStatus::Pending)
                {
                    return true;
                }
                self.session.store.approvals.values().any(|a| {
                    a.status == ApprovalStatus::Pending && a.review_id.as_ref() == Some(&r.id)
                })
            });
        if has_review {
            return true;
        }
        self.session.store.approvals.values().any(|a| {
            &a.origin_lane == lane
                && a.kind == ApprovalKind::Review
                && a.status == ApprovalStatus::Pending
        })
    }

    pub(crate) fn project_has_pending_outbox(&self, project: &ProjectView) -> bool {
        project.outbox_pending > 0
            || self
                .session
                .store
                .outbox_for_project(&project.id)
                .into_iter()
                .any(|o| {
                    matches!(
                        o.status,
                        OutboxStatus::QueuedUnsent
                            | OutboxStatus::Approved
                            | OutboxStatus::AwaitingAuth
                            | OutboxStatus::Failed
                            | OutboxStatus::Unknown
                    )
                })
    }

    pub(crate) fn project_running_or_review_count(&self, project_id: &ProjectId) -> usize {
        self.session
            .store
            .threads_for_project(project_id)
            .into_iter()
            .filter(|t| self.thread_is_running(t) || self.thread_has_pending_review(&t.id))
            .count()
    }

    pub(crate) fn project_is_active(&self, project: &ProjectView) -> bool {
        self.project_unread_count(&project.id) > 0
            || self.project_running_or_review_count(&project.id) > 0
            || self.project_has_pending_outbox(project)
            || !self
                .session
                .store
                .waiting_for_project(&project.id)
                .is_empty()
            || project.patrol.status == PatrolStatus::Running
    }

    /// The one status signal a project row shows (Direction A v8 colour restraint: idle projects
    /// get no dot at all).
    pub fn project_signal(&self, project: &ProjectView) -> ProjectSignal {
        if project.patrol.status == PatrolStatus::Failed || project.config.error.is_some() {
            return ProjectSignal::Danger;
        }
        if self.project_has_pending_outbox(project)
            || !self
                .session
                .store
                .waiting_for_project(&project.id)
                .is_empty()
            || self.project_has_active_blocker_event(&project.id)
            || project
                .patrol
                .summary
                .as_deref()
                .is_some_and(summary_has_blocker_hint)
        {
            return ProjectSignal::Attention;
        }
        if self.project_running_or_review_count(&project.id) > 0
            || project.patrol.status == PatrolStatus::Running
        {
            return ProjectSignal::Running;
        }
        ProjectSignal::Idle
    }

    /// Returns `true` when `project` has any live, non-dismissed `Blocker` event in its timeline.
    pub fn project_has_active_blocker_event(&self, project_id: &ProjectId) -> bool {
        self.project_events
            .get(project_id)
            .is_some_and(|events| {
                events
                    .iter()
                    .any(|ev| ev.category == ProjectEventCategory::Blocker)
            })
    }

    /// Unified project health verdict shared across Today, Sidebar, and Project Dossier so
    /// `"需关注"` never disagrees between screens.
    pub fn project_health_label(&self, project: &ProjectView) -> (&'static str, ProjectSignal) {
        if project.patrol.status == PatrolStatus::Failed || project.config.error.is_some() {
            return ("配置或巡检异常", ProjectSignal::Danger);
        }
        if self.project_has_pending_outbox(project)
            || !self
                .session
                .store
                .waiting_for_project(&project.id)
                .is_empty()
            || self.project_has_active_blocker_event(&project.id)
            || project
                .patrol
                .summary
                .as_deref()
                .is_some_and(summary_has_blocker_hint)
        {
            return ("需关注", ProjectSignal::Attention);
        }
        if self.project_running_or_review_count(&project.id) > 0
            || project.patrol.status == PatrolStatus::Running
        {
            return ("进行中", ProjectSignal::Running);
        }
        if project.patrol.status == PatrolStatus::Never {
            return ("待巡检", ProjectSignal::Idle);
        }
        ("正常", ProjectSignal::Idle)
    }

    pub fn project_needs_attention(&self, project: &ProjectView) -> bool {
        self.project_is_active(project)
            || self.project_has_active_blocker_event(&project.id)
            || project.patrol.status == PatrolStatus::Failed
            || project.config.error.is_some()
            || project
                .patrol
                .summary
                .as_deref()
                .is_some_and(summary_has_blocker_hint)
    }

    pub(crate) fn project_attention_sort_key(
        &self,
        project: &ProjectView,
    ) -> (u8, usize, u32, usize, u8) {
        let has_error = u8::from(
            project.patrol.status == PatrolStatus::Failed || project.config.error.is_some(),
        );
        let waiting_cnt = self.session.store.waiting_for_project(&project.id).len();
        let active_threads = self.project_running_or_review_count(&project.id);
        let blocker_hint = u8::from(
            project
                .patrol
                .summary
                .as_deref()
                .is_some_and(summary_has_blocker_hint),
        );
        (
            has_error,
            waiting_cnt,
            project.outbox_pending,
            active_threads,
            blocker_hint,
        )
    }

    pub(crate) fn project_matches_filter(
        &self,
        project: &ProjectView,
        group_label: &str,
        query_lower: &str,
    ) -> bool {
        if project.name.to_lowercase().contains(query_lower)
            || group_label.to_lowercase().contains(query_lower)
        {
            return true;
        }
        self.session
            .store
            .threads_for_project(&project.id)
            .into_iter()
            .any(|t| {
                t.title
                    .as_deref()
                    .is_some_and(|title| title.to_lowercase().contains(query_lower))
            })
    }

    /// Opens a project's dossier (status page + event timeline) or its thread workbench (the
    /// active lane if it belongs to the project, else its first thread).
    pub fn open_project(&mut self, project_id: ProjectId, mode: ProjectMode) {
        if !self.session.store.projects.contains_key(&project_id) {
            return;
        }
        self.save_active_draft();
        self.confirming_action = None;
        self.shortcuts_sheet_open = false;
        if mode == ProjectMode::Dossier {
            self.close_transcript_find();
        }
        self.user_navigated_since_startup = true;
        if !matches!(&self.route, DesktopRoute::Project { project_id: id, mode: m }
            if id == &project_id && *m == mode)
        {
            self.close_inspector();
            self.artifact_browser = Default::default();
        }
        match mode {
            ProjectMode::Thread => {
                let belongs = self
                    .session
                    .store
                    .threads
                    .get(&self.active_lane)
                    .is_some_and(|t| t.project_id.as_ref() == Some(&project_id));
                let first = self
                    .session
                    .store
                    .threads_for_project(&project_id)
                    .first()
                    .map(|t| t.id.clone());
                if !belongs && first.is_none() {
                    // Nothing to show in a thread workbench yet: stay on the dossier.
                    return self.open_project(project_id, ProjectMode::Dossier);
                }
                self.route = DesktopRoute::Project {
                    project_id: project_id.clone(),
                    mode: ProjectMode::Thread,
                };
                match first {
                    Some(first) if !belongs => self.switch_active_lane(first),
                    _ => {
                        let _ = self.session.load_thread(self.active_lane.clone());
                    }
                }
                self.session
                    .set_cached_active_location(Some(project_id), Some(self.active_lane.clone()));
            }
            ProjectMode::Dossier => {
                self.switch_dossier_draft(&project_id);
                self.route = DesktopRoute::Project {
                    project_id: project_id.clone(),
                    mode: ProjectMode::Dossier,
                };
                self.session
                    .set_cached_active_location(Some(project_id.clone()), None);
                let _ = self.session.load_project_status(project_id.clone());
                if self.session.connection.state().is_connected() {
                    let _ = self.session.load_archived_threads(Some(project_id.clone()));
                }
                self.load_project_events(project_id);
                self.ensure_dossier_branches();
            }
        }
        self.ensure_skills_loaded();
    }

    /// Switches the current project between its dossier and thread workbench.
    pub fn set_project_mode(&mut self, mode: ProjectMode) {
        if let DesktopRoute::Project { project_id, .. } = self.route.clone() {
            self.open_project(project_id, mode);
        }
    }

    /// Selects a thread directly, syncing route and loading timeline/diff/progress.
    pub fn select_thread(&mut self, lane: LaneId) {
        let Some(thread) = self.session.store.threads.get(&lane).cloned() else {
            return;
        };
        self.save_active_draft();
        self.confirming_action = None;
        self.shortcuts_sheet_open = false;
        self.user_navigated_since_startup = true;
        if self.currently_viewed_lane().as_ref() != Some(&lane) {
            // Progress follows sibling switches, but a file or diff belongs to its original lane.
            let follows = matches!(self.inspector, Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress)))
                && matches!(&self.route, DesktopRoute::Project { project_id, mode: ProjectMode::Thread }
                    if thread.project_id.as_ref() == Some(project_id));
            if !follows { self.close_inspector(); }
            self.artifact_browser = Default::default();
        }
        let cached_project = thread.project_id.clone();
        if let Some(pid) = thread.project_id {
            // As in the prototype's `jumpToThread`: reveal the thread in its project's tree.
            self.expanded_projects.insert(pid.clone());
            self.route = DesktopRoute::Project {
                project_id: pid,
                mode: ProjectMode::Thread,
            };
        } else {
            self.route = DesktopRoute::MainChat;
        }
        self.switch_active_lane(lane.clone());
        self.session
            .set_cached_active_location(cached_project, Some(lane));
        self.ensure_skills_loaded();
    }

    /// Opens the global `等你 N` route.
    pub fn open_waiting(&mut self) {
        self.close_inspector();
        self.close_transcript_find();
        self.shortcuts_sheet_open = false;
        self.user_navigated_since_startup = true;
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Waiting;
        self.refresh_rule_candidates();
    }

    /// Consolidated in Wave E: routes directly to the canonical `Settings` section (no duplicate
    /// floating modal shell), preserving the unpaired onboarding screen when unpaired.
    pub fn open_seat_modal(&mut self, tab: SeatModalTab) {
        self.running_popover_open = false;
        self.command_palette_open = false;
        self.seat_modal_tab = tab;
        self.seat_modal_open = false;
        match tab {
            SeatModalTab::Seat => self.open_settings(SettingsSection::Seat),
            SeatModalTab::Pairing => self.open_pairing(),
            SeatModalTab::Rules => self.open_settings(SettingsSection::Rules),
            SeatModalTab::Skills => self.open_settings(SettingsSection::Skills),
        }
    }

    /// Closes Settings if opened via `open_seat_modal`, restoring the previous route.
    pub fn close_seat_modal(&mut self) {
        self.seat_modal_open = false;
        if matches!(self.route, DesktopRoute::Settings(_)) {
            self.close_settings();
        }
    }

    /// Switches directly to the matching canonical `Settings` section.
    pub fn set_seat_modal_tab(&mut self, tab: SeatModalTab) {
        self.open_seat_modal(tab);
    }

    /// The active thread stopped mid-turn and can pick the turn back up (`Command::RunResume`):
    /// interrupted by a restart, or its latest run was stopped / interrupted and nothing runs now.
    pub fn can_resume_active_thread(&self) -> bool {
        let Some(thread) = self.active_thread() else {
            return false;
        };
        if thread.delegate_status.is_some() {
            return thread.status == ThreadStatus::Interrupted;
        }
        if thread.status == ThreadStatus::Interrupted {
            return true;
        }
        if thread.current_run.is_some()
            || matches!(thread.status, ThreadStatus::Running | ThreadStatus::Queued)
        {
            return false;
        }
        self.session
            .store
            .runs
            .values()
            .filter(|r| r.lane == thread.id)
            .max_by_key(|r| r.started_at)
            .is_some_and(|r| {
                matches!(
                    r.status,
                    ut_protocol::api::views::RunStatus::Stopped
                        | ut_protocol::api::views::RunStatus::Interrupted
                )
            })
    }

    /// Latest blocker on a project's timeline (newest first), for the `今日` board `卡点` column.
    pub fn latest_blocker_for_project(&self, project_id: &ProjectId) -> Option<&ProjectEventView> {
        self.events_for_project(project_id)
            .iter()
            .find(|e| e.category == ProjectEventCategory::Blocker)
    }

    /// Threads of a project with a run going.
    pub fn running_threads_in_project(&self, project_id: &ProjectId) -> usize {
        self.session
            .store
            .threads_for_project(project_id)
            .into_iter()
            .filter(|t| t.current_run.is_some() || t.status == ThreadStatus::Running)
            .count()
    }

    /// Distinct named project groups, sorted (`未分组` is not one).
    pub fn project_group_names(&self) -> Vec<String> {
        let names: BTreeSet<String> = self
            .session
            .store
            .projects
            .values()
            .filter_map(|p| p.group.as_deref().map(str::trim))
            .filter(|g| !g.is_empty())
            .map(str::to_owned)
            .collect();
        names.into_iter().collect()
    }

    /// Opens a project's bound directory in the OS file manager (Finder on macOS). Directories on
    /// another machine do not exist here: say so instead of failing silently.
    pub fn open_project_directory(&mut self, path: &str, spawn_os_process: bool) -> bool {
        let dir = Path::new(path);
        let target = match platform::validate_directory_target(dir) {
            Ok(t) => t,
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                return false;
            }
        };
        if spawn_os_process && let Err(err) = platform::open_directory_in_file_manager(dir) {
            self.push_toast(err.to_string(), ToastTone::Danger);
            return false;
        }
        self.push_toast(
            format!("已在文件管理器中打开：{target}"),
            ToastTone::Positive,
        );
        true
    }

    /// Attaches files picked with the composer's `📎` (streamed from disk on send, never read here).
    pub fn attach_local_files(&mut self, paths: Vec<PathBuf>) {
        if self.is_unpaired() {
            return;
        }
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment")
                .to_owned();
            let mime = platform::attachment_mime_for_path(&path).to_owned();
            self.composer.add_attachment_from_path(name, mime, path);
        }
    }

    /// Opens canonical `Settings → 席位与节点` (consolidated in Wave E).
    pub fn open_seat(&mut self) {
        self.open_settings(SettingsSection::Seat);
    }

    /// Opens the unpaired onboarding screen when unpaired, or canonical `Settings → 配对与设备`
    /// once paired (consolidated in Wave E).
    pub fn open_pairing(&mut self) {
        if self.is_unpaired() {
            self.close_inspector();
            self.close_transcript_find();
            self.shortcuts_sheet_open = false;
            self.user_navigated_since_startup = true;
            self.save_active_draft();
            self.confirming_action = None;
            self.route = DesktopRoute::Pairing;
        } else {
            self.open_settings(SettingsSection::Pairing);
        }
    }

    /// Updates the pasted pairing link input buffer.
    pub fn set_pairing_link_input(&mut self, value: String) {
        self.pairing_link_input.zeroize();
        self.pairing_link_input = Zeroizing::new(value);
    }

    /// Updates the device name input buffer for pairing.
    pub fn set_pairing_device_name(&mut self, value: String) {
        self.pairing_device_name = value;
    }

    /// Parses `pairing_link_input`, opens a dedicated pairing transport to the invite's own
    /// endpoint (never reusing the active session's transport), executes pairing, and on success
    /// rebuilds `ClientSession` and clears all per-hub state strictly isolated to the new `hub_id` (G5).
    pub fn submit_pairing_link(&mut self) -> bool {
        let invite = match parse_invite_link(&self.pairing_link_input) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.notice = Some(err.to_string());
                return false;
            }
        };
        let target_url = invite.endpoint.url().to_owned();
        // A real link (not one of the demo's in-memory hubs): pair over the live link off the UI
        // thread; `poll_events` picks up the result, saves the profile and connects.
        if !self.hub_endpoints.contains_key(&target_url) {
            if let (Some(rt), Some(keys)) = (self.runtime.clone(), self.live_keys.clone()) {
                if self.pairing.is_some() {
                    self.notice = Some("正在配对，请稍候".to_owned());
                    return false;
                }
                let name = if self.pairing_device_name.trim().is_empty() {
                    "桌面设备".to_owned()
                } else {
                    self.pairing_device_name.trim().to_owned()
                };
                self.pairing_target_hub_id = Some(invite.hub_id.clone());
                self.pairing = Some(crate::hub_link::PairingTask::start(
                    &rt.handle(),
                    invite,
                    name,
                    std::env::consts::OS.to_owned(),
                    keys,
                    LIVE_PAIRING_TIMEOUT,
                ));
                self.notice = Some("正在配对…".to_owned());
                return true;
            }
            if self.live_keys_error.is_some() || self.runtime.is_some() {
                if self.live_keys.is_none() {
                    let detail = self
                        .live_keys_error
                        .as_deref()
                        .unwrap_or("未初始化系统钥匙串");
                    self.notice = Some(format!(
                        "系统钥匙串不可用（{detail}），拒绝明文落盘保存设备私钥，无法配对真主"
                    ));
                } else {
                    self.notice = Some("后台网络运行时不可用，无法配对真主".to_owned());
                }
                return false;
            }
        }
        let Some(target_hub) = self.hub_endpoints.get(&target_url).cloned() else {
            self.notice = Some(format!(
                "无法连接配对链接中的目标地址（未注册该演示端点）：{target_url}"
            ));
            return false;
        };

        let name = if self.pairing_device_name.trim().is_empty() {
            "桌面设备".to_owned()
        } else {
            self.pairing_device_name.trim().to_owned()
        };

        let mut pair_transport = FakeHubTransport::new(target_hub);
        match execute_pairing(
            invite,
            name,
            std::env::consts::OS.to_owned(),
            &self.key_store,
            &mut pair_transport,
        ) {
            Ok(paired) => {
                // Persist the old hub's state strictly under its own G5 cache dir before switching.
                self.save_active_draft();
                self.persist_pending_action_intents();
                self.session.persist_cache();

                // Update registered endpoint state (preserving consumed invite & registered device key).
                self.hub_endpoints
                    .insert(target_url, pair_transport.hub.clone());

                // Build a brand-new ClientSession isolated to `paired.profile.hub_id` (fresh Store + WriteQueue).
                let new_hub_id = paired.profile.hub_id.clone();
                let new_device_id = paired.device_id.clone();
                let mut new_session = ClientSession::new(
                    paired.profile,
                    default_desktop_version(),
                    DesktopTransport::from(pair_transport),
                    self.cache_store.clone(),
                );
                if let Ok(kp) = self.key_store.load(&new_hub_id) {
                    let dev_id = new_device_id.clone();
                    new_session.set_challenge_signer(Box::new(move |ch, h| {
                        kp.sign_challenge(dev_id.clone(), h, ch)
                            .map_err(|e| e.to_string())
                    }));
                }
                let _ = new_session.connect_and_bootstrap();

                // Swap session and wipe all per-hub UI buffers so nothing from Hub A leaks to Hub B.
                self.session = new_session;
                self.pairing_link_input.zeroize();
                self.reset_per_hub_ui_state();
                self.hydrate_initial_views_from_session();

                self.notice = Some(if self.key_store.is_mock() {
                    format!(
                        "配对成功（演示模式 · 设备 {}，私钥存于内存模拟存储）",
                        new_device_id
                    )
                } else {
                    format!("配对成功（设备 {}，私钥已存入系统钥匙串）", new_device_id)
                });
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Requests a one-time pairing invite link from the hub (`Command::PairInvite`).
    pub fn generate_pair_invite(&mut self) {
        match self.session.send_command(Command::PairInvite {
            role: DeviceRole::Client,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ShowInviteLink);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Revokes/removes a paired device on the hub (`Command::DeviceRemove`).
    pub fn remove_device(&mut self, device: DeviceId) {
        match self.session.send_command(Command::DeviceRemove { device }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::RemoveDevice);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Unpairs this desktop client from the current hub: deletes `paired-hub.json`, private key(s)
    /// (including any stale saved hub / orphaned live key), and G5 cache directory, stops live
    /// reconnection, clears in-memory state, and moves connection into terminal `Unpaired`.
    pub fn unpair_current_hub(&mut self) {
        let hub_id = self.session.store.hub_id.clone();
        let stale_hub = self.stale_saved_hub_id.take();
        let had_stale = stale_hub.is_some();
        self.reconnector = None;
        self.pairing = None;
        self.pairing_target_hub_id = None;
        self.session.cancel_pending_cache_writes();

        let mut errors: Vec<String> = Vec::new();
        if let Err(err) = unpair_hub(&hub_id, &self.key_store, self.session.cache_store()) {
            errors.push(err.to_string());
        }
        if let Some(stale_id) = stale_hub {
            if let Some(live) = &self.live_keys {
                let cache = self
                    .profile_store
                    .as_ref()
                    .map(|s| HubCacheStore::new(s.cache_dir()));
                if let Err(err) = unpair_hub(&stale_id, live, cache.as_ref()) {
                    errors.push(err.to_string());
                }
            }
        } else if !self.is_demo_mode
            && let Some(live) = &self.live_keys
            && let Err(err) = live.delete(&hub_id)
        {
            errors.push(err.to_string());
        }
        if let Some(store) = &self.profile_store
            && let Err(err) = store.clear()
        {
            errors.push(format!("清除配对档案失败：{err}"));
        }

        self.session.mark_unpaired("已解除本机配对");
        self.reset_per_hub_ui_state();
        if errors.is_empty() {
            self.notice = Some(if !had_stale && self.key_store.is_mock() {
                "已解除配对并清除本机演示密钥与缓存".to_owned()
            } else if had_stale {
                "已解除配对并清除残留配对档案、本机私钥与缓存".to_owned()
            } else {
                "已解除配对并从钥匙串删除本机私钥与缓存".to_owned()
            });
        } else {
            self.notice = Some(errors.join("；"));
        }
    }

    /// Simulates a G5 `WrongHub` refusal from the transport so UI & Headless tests verify that
    /// the client stops immediately and never silently switches hubs.
    pub fn simulate_wrong_hub_refusal(&mut self) {
        let refusal = HandshakeRefusal {
            reason: RefusalReason::WrongHub {
                hub_id: HubId::from("99999999999999999999999999999999"),
            },
            message: format!(
                "目标主标识不匹配（期望 {DEMO_HUB_ID}，对方 99999999999999999999999999999999）；已断开且不会自动切换"
            ),
        };
        let _ = self
            .session
            .connection
            .on_hub_frame(HubFrame::Refused(refusal), |_| unreachable!());
        self.notice = Some("G5 防脑裂触发：主不匹配，已断开连接".to_owned());
    }

    /// Returns whether the current connection is blocked by a G5 refusal.
    pub fn is_connection_refused(&self) -> bool {
        self.session.connection.state().is_refused()
    }

    /// Returns whether this desktop client is in terminal `Unpaired` state (N9).
    pub fn is_unpaired(&self) -> bool {
        self.session.connection.state().is_unpaired()
    }

    /// Human-readable label for the active keystore backend (never claims OS keychain for mock).
    pub fn keystore_label(&self) -> &'static str {
        if self.key_store.is_mock() {
            return "演示模式（内存模拟存储，未写入系统钥匙串）";
        }
        match self.key_store.backend() {
            KeystoreBackend::MacOsKeychain => "macOS 系统钥匙串（keyring-core）",
            KeystoreBackend::WindowsDpapi => "Windows DPAPI 凭据库（keyring-core）",
            KeystoreBackend::LinuxSecretService => "Linux Secret Service（keyring-core）",
            KeystoreBackend::AndroidHardwareKeystore => "Android Keystore",
            KeystoreBackend::PlaintextOrUnavailable => "不可用（拒绝明文）",
        }
    }

    /// Current connection state label.
    pub fn connection_status_label(&self) -> String {
        self.session.connection.state().status_label()
    }

    /// Refusal detail message when in [`ConnectionState::Refused`].
    pub fn refusal_message(&self) -> Option<String> {
        match self.session.connection.state() {
            ConnectionState::Refused(r) => Some(r.message.clone()),
            _ => None,
        }
    }

    pub(crate) fn reset_per_hub_ui_state(&mut self) {
        self.open_threads.clear();
        self.inspector = None;
        self.artifact_browser = ArtifactBrowser::default();
        self.show_diff = false;
        self.selected_diff_file = None;
        self.show_progress = false;
        self.expanded_tools.clear();
        self.sidebar_filter.clear();
        self.sidebar_active_only = false;
        self.collapsed_groups.clear();
        self.expanded_projects.clear();
        self.show_all_threads.clear();
        self.running_popover_open = false;
        self.command_palette_open = false;
        self.command_palette_query.clear();
        self.create_project_modal = CreateProjectModalState::default();
        self.clear_kb_search();
        self.today_briefing = None;
        self.briefing_refreshing = false;
        self.project_events.clear();
        self.project_status_snapshots.clear();
        self.unassigned_events.clear();
        self.kb_overview = None;
        self.timeline_filter = ProjectTimelineFilter::All;
        self.dossier_composer_mode = DossierComposerMode::SpawnThread;
        self.toast = None;
        self.composer = ComposerState::default();
        self.selected_waiting_id = None;
        self.approval_reply_drafts.clear();
        self.approval_reject_reasons.clear();
        self.viewed_approvals.clear();
        self.stale_approval_banners.clear();
        self.outbox_drafts.clear();
        self.outbox_ai_instructions.clear();
        self.outbox_ai_hunks.clear();
        self.source_stack_expanded = false;
        self.source_filter = SourceFilter::All;
        self.outbox_ai_pending.clear();
        self.draft_attachments.clear();
        self.failed_unsent_by_lane.clear();
        self.conflict_notice = None;
        self.generated_invite_link = None;
        self.confirming_action = None;
        self.pending_actions.clear();
        self.created_threads.clear();
        self.pending_save_syncs.clear();
        self.pending_ai_revise_syncs.clear();
        self.active_uploads.clear();
        self.assist = ComposerAssistState::default();
        // Clear owner-only & S3 per-hub snapshots so switching hubs / unpairing never leaks
        // prior personal birth data, `self/*.md` pages, five-ring metrics or MCP status.
        self.owner_chart = None;
        self.owner_chart_loading = false;
        self.owner_chart_saving = false;
        self.owner_chart_error = None;
        self.owner_chart_save_seq = 0;
        self.chart_tab_target = "bazi";
        self.chart_tab_seq = self.chart_tab_seq.wrapping_add(1);
        self.owner_self_page = None;
        self.owner_self_page_loading = false;
        self.owner_self_page_error = None;
        self.five_rings = None;
        self.five_rings_loading = false;
        self.five_rings_error = None;
        self.browser_mcp_status = None;
        self.browser_mcp_loading = false;
        self.hub_settings = None;
        self.hub_settings_loading = false;
        self.hub_settings_saving = false;
        self.hub_settings_error = None;
        self.job_running.clear();
        self.role_saving = None;
        self.node_settings_saving.clear();
        self.project_view_content = None;
        self.project_view_loading = false;
        self.project_view_error = None;
        self.project_view_health.clear();
        self.project_view_health_loading.clear();
        self.soul_status = None;
        self.soul_loading = false;
        self.rule_candidates.clear();
        self.rule_candidates_loading = false;
        self.learned_items.clear();
        self.learned_loading = false;
        self.dream_history.clear();
        self.dream_loading = false;
        self.life_workbench = None;
        self.life_workbench_loading = false;
        self.last_liuyao_cast = None;
        self.fcm_server_enabled = None;
        self.fcm_token_registered = false;
        self.fcm_token_updating = false;
        self.shared_ingress_draft = None;
    }

    /// Clears transient query `*_loading` flags while disconnected so refresh controls never stay
    /// stuck disabled if a link drops while a query was in flight.
    pub(crate) fn clear_disconnected_loading_flags(&mut self) -> bool {
        let mut changed = false;
        for flag in [
            &mut self.owner_chart_loading,
            &mut self.owner_self_page_loading,
            &mut self.five_rings_loading,
            &mut self.browser_mcp_loading,
            &mut self.kb_explorer_loading,
            &mut self.sources_loading,
            &mut self.diagnostics_loading,
            &mut self.hub_settings_loading,
            &mut self.archived_loading,
            &mut self.project_view_loading,
            &mut self.soul_loading,
            &mut self.rule_candidates_loading,
            &mut self.learned_loading,
            &mut self.dream_loading,
            &mut self.life_workbench_loading,
            &mut self.fcm_token_updating,
        ] {
            if *flag {
                *flag = false;
                changed = true;
            }
        }
        if !self.project_view_health_loading.is_empty() {
            self.project_view_health_loading.clear();
            changed = true;
        }
        changed
    }

    /// Opens a declarative project view (`ut-project.yaml views:`, Issue #464) in the Inspector
    /// and immediately loads its HTML content (`html_file`) or probes its loopback health
    /// (`loopback_app`).
    pub fn open_project_view(&mut self, project_id: ProjectId, view_id: String) -> bool {
        let Some(entry) = self
            .session
            .store
            .projects
            .get(&project_id)
            .and_then(|p| p.views.iter().find(|v| v.id == view_id).cloned())
        else {
            return false;
        };
        self.inspector = Some(InspectorState::ProjectView {
            project_id: project_id.clone(),
            view_id: view_id.clone(),
        });
        match entry.kind {
            ut_protocol::api::views::ProjectViewKind::HtmlFile => {
                self.project_view_error = None;
                self.project_view_loading = true;
                if self
                    .project_view_content
                    .as_ref()
                    .is_some_and(|c| c.project_id != project_id || c.view_id != view_id)
                {
                    self.project_view_content = None;
                }
                if let Err(err) = self.session.load_project_view_content(project_id, view_id) {
                    self.project_view_loading = false;
                    self.project_view_error = Some(err.to_string());
                } else {
                    self.poll_events();
                }
            }
            ut_protocol::api::views::ProjectViewKind::LoopbackApp => {
                self.probe_project_view_health(project_id, view_id);
            }
        }
        true
    }

    /// Reloads the currently open project view (HTML content or loopback health).
    pub fn refresh_open_project_view(&mut self) -> bool {
        let Some(InspectorState::ProjectView {
            project_id,
            view_id,
        }) = self.inspector.clone()
        else {
            return false;
        };
        self.open_project_view(project_id, view_id)
    }

    /// Probes loopback health (`Query::ProjectViewHealth`) for a `loopback_app` project view.
    pub fn probe_project_view_health(&mut self, project_id: ProjectId, view_id: String) -> bool {
        let key = (project_id.clone(), view_id.clone());
        self.project_view_health_loading.insert(key.clone());
        match self.session.load_project_view_health(project_id, view_id) {
            Ok(()) => {
                self.poll_events();
                true
            }
            Err(err) => {
                self.project_view_health_loading.remove(&key);
                self.project_view_error = Some(err.to_string());
                false
            }
        }
    }

    /// Loads S28 rule candidates for the owner desktop card. The reply stays in memory only.
    pub fn refresh_rule_candidates(&mut self) -> bool {
        if self.rule_review_busy() {
            return false;
        }
        self.rule_candidates_loading = true;
        if self
            .session
            .query(ut_protocol::api::Query::RuleCandidates)
            .is_err()
        {
            self.rule_candidates_loading = false;
            self.rule_candidates.clear();
            self.push_toast("读取规则候选失败", ToastTone::Danger);
            return false;
        }
        self.ingest_view_replies();
        true
    }

    pub fn rule_review_busy(&self) -> bool {
        self.rule_candidates_loading
            || !self.session.connection.state().is_connected()
            || self
                .pending_actions
                .values()
                .any(|a| matches!(a, PendingWriteAction::RuleDecision { .. }))
    }

    /// Applies one owner decision to a daily rule candidate.
    pub fn decide_rule_candidate(
        &mut self,
        id: String,
        decision: ut_protocol::api::views::RuleDecision,
    ) -> bool {
        use ut_protocol::api::views::RuleDecision;
        if !self.require_paired_for_write()
            || self.rule_review_busy()
            || !self.rule_candidates.iter().any(|item| {
                item.id == id && item.accepted == matches!(decision, RuleDecision::Undo)
            })
            || matches!(&decision, RuleDecision::Rewrite { text } if text.trim().is_empty())
        {
            return false;
        }
        match self.session.send_command(Command::RuleDecision {
            id: id.clone(),
            decision,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::RuleDecision { id });
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Loads Wave 2 soul status (`Query::SoulStatus`).
    pub fn refresh_soul_status(&mut self) -> bool {
        self.soul_loading = true;
        match self.session.load_soul_status() {
            Ok(()) => {
                self.poll_events();
                true
            }
            Err(_) => {
                self.soul_loading = false;
                false
            }
        }
    }

    /// Loads learned style notes & few-shot examples (`Query::LearnedList`).
    pub fn refresh_learned_items(
        &mut self,
        domain: Option<ut_protocol::api::views::LearningDomainView>,
        include_vetoed: bool,
    ) -> bool {
        self.learned_loading = true;
        match self.session.load_learned_list(domain, include_vetoed) {
            Ok(()) => {
                self.poll_events();
                true
            }
            Err(_) => {
                self.learned_loading = false;
                false
            }
        }
    }

    /// Loads nightly `dream` run history (`Query::DreamHistory`).
    pub fn refresh_dream_history(&mut self, limit: Option<u32>) -> bool {
        self.dream_loading = true;
        match self.session.load_dream_history(limit) {
            Ok(()) => {
                self.poll_events();
                true
            }
            Err(_) => {
                self.dream_loading = false;
                false
            }
        }
    }

    /// Switches owner water level (`Normal` / `Rest`, DESIGN §寸6).
    pub fn set_water_level(&mut self, rest: bool) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::WaterLevelSet { rest }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::WaterLevelSet { rest });
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Applies 3-tier snooze (`Tonight` / `TomorrowMorning` / `NextMonday`) to a pending approval card.
    pub fn snooze_waiting_item(
        &mut self,
        approval: ApprovalId,
        preset: ut_protocol::api::views::SnoozePresetKind,
    ) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::WaitingSnooze {
            approval: approval.clone(),
            preset,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::WaitingSnooze);
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Rolls back a nightly `dream` run by `run_id` (`Command::DreamRollback`, DESIGN §读1.3).
    pub fn rollback_dream_run(&mut self, run_id: String) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::DreamRollback {
            run_id: run_id.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::DreamRollback { run_id });
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Owner explicit memory forget (`Command::MemoryForget`, DESIGN §读1.3).
    pub fn forget_memory_entry(&mut self, path: String, line: String, reason: String) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::MemoryForget {
            path: path.clone(),
            line,
            reason,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::MemoryForget { path });
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Vetoes a learned item immediately (`Command::LearnedVeto`, DESIGN §进3.2).
    pub fn veto_learned_item(&mut self, id: String, reason: Option<String>) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::LearnedVeto {
            id: id.clone(),
            reason,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::LearnedVeto { id });
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Reports foreground client presence heartbeat (`Command::PresenceHeartbeat`, DESIGN §触1.1).
    /// Ephemeral: never enters `WriteQueue` or `cache.json`.
    pub fn send_presence_heartbeat(&mut self, viewing_ref: Option<String>) -> bool {
        if self.is_unpaired() || !self.session.connection.state().is_connected() {
            return false;
        }
        if self.session.send_ephemeral_heartbeat(viewing_ref).is_ok() {
            self.poll_events();
            true
        } else {
            false
        }
    }

    // ---------------------------------------------------------------- Wave 3 Five-Rings Life Workbench

    /// Loads the owner-only Wave 3 life workbench (`Query::LifeWorkbench`).
    pub fn refresh_life_workbench(&mut self, limit: Option<u32>) -> bool {
        self.life_workbench_loading = true;
        match self.session.load_life_workbench(limit) {
            Ok(()) => {
                self.poll_events();
                true
            }
            Err(_) => {
                self.life_workbench_loading = false;
                false
            }
        }
    }

    fn send_life_command(&mut self, command: Command, action: PendingWriteAction) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(command) {
            Ok(op_id) => {
                self.pending_actions.insert(op_id, action);
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    pub fn cast_liuyao_reading(
        &mut self,
        question: String,
        method: String,
        numbers: Option<Vec<u32>>,
        coins: Option<Vec<u8>>,
        matter_id: Option<String>,
    ) -> bool {
        self.send_life_command(
            Command::ReadingCastLiuyao {
                question,
                method,
                numbers,
                coins,
                matter_id,
            },
            PendingWriteAction::LifeCastLiuyao,
        )
    }

    pub fn revisit_reading(
        &mut self,
        id: String,
        feeling: ut_protocol::api::views::RevisitFeelingView,
        owner_words: String,
    ) -> bool {
        self.send_life_command(
            Command::ReadingRevisit {
                id,
                feeling,
                owner_words,
            },
            PendingWriteAction::LifeRevisit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_crosscheck(
        &mut self,
        kind: String,
        question: String,
        sources: ut_protocol::api::views::CrosscheckSourcesView,
        agreements: String,
        divergences: String,
        blind_spots: String,
        suggestion: String,
    ) -> bool {
        self.send_life_command(
            Command::CrosscheckCreate {
                kind,
                question,
                sources,
                agreements,
                divergences,
                blind_spots,
                suggestion,
            },
            PendingWriteAction::LifeCrosscheckCreate,
        )
    }

    pub fn revisit_crosscheck(
        &mut self,
        id: String,
        feeling: ut_protocol::api::views::RevisitFeelingView,
        owner_words: String,
    ) -> bool {
        self.send_life_command(
            Command::CrosscheckRevisit {
                id,
                feeling,
                owner_words,
            },
            PendingWriteAction::LifeRevisit,
        )
    }

    pub fn create_outlook(
        &mut self,
        horizon: ut_protocol::api::views::OutlookHorizonView,
        period: String,
        intention_words: String,
        items: Vec<ut_protocol::api::views::OutlookItemView>,
        reading_ids: Vec<String>,
    ) -> bool {
        self.send_life_command(
            Command::OutlookCreate {
                horizon,
                period,
                intention_words,
                items,
                reading_ids,
            },
            PendingWriteAction::LifeOutlookCreate,
        )
    }

    pub fn revisit_outlook(
        &mut self,
        id: String,
        item_index: Option<u32>,
        feeling: ut_protocol::api::views::RevisitFeelingView,
        owner_words: String,
    ) -> bool {
        self.send_life_command(
            Command::OutlookRevisit {
                id,
                item_index,
                feeling,
                owner_words,
            },
            PendingWriteAction::LifeRevisit,
        )
    }

    pub fn submit_personal_review(
        &mut self,
        id: Option<String>,
        kind: ut_protocol::api::views::PersonalReviewKindView,
        period: String,
        draft_facts: Option<String>,
        owner_reflection: Option<String>,
        status: Option<ut_protocol::api::views::PersonalReviewStatusView>,
    ) -> bool {
        self.send_life_command(
            Command::PersonalReviewSubmit {
                id,
                kind,
                period,
                draft_facts,
                owner_reflection,
                status,
            },
            PendingWriteAction::LifeReviewSubmit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_self_item(
        &mut self,
        id: Option<String>,
        kind: ut_protocol::api::views::SelfItemKindView,
        polarity: ut_protocol::api::views::SelfItemPolarityView,
        title: String,
        detail: String,
        status: Option<ut_protocol::api::views::SelfItemStatusView>,
        owner_words: Option<String>,
    ) -> bool {
        self.send_life_command(
            Command::SelfItemSave {
                id,
                kind,
                polarity,
                title,
                detail,
                status,
                owner_words,
            },
            PendingWriteAction::LifeSelfItemSave,
        )
    }

    pub fn record_noticing(
        &mut self,
        self_item_id: String,
        first_by_owner: bool,
        prompted: bool,
        owner_words: Option<String>,
        ref_note: Option<String>,
    ) -> bool {
        self.send_life_command(
            Command::NoticingRecord {
                self_item_id,
                first_by_owner,
                prompted,
                has_new_facts: false,
                owner_words,
                ref_note,
            },
            PendingWriteAction::LifeNoticingRecord,
        )
    }

    pub fn add_life_note(
        &mut self,
        text: String,
        domain: Option<ut_protocol::api::views::LearningDomainView>,
        surface: Option<String>,
        matter_id: Option<String>,
    ) -> bool {
        self.send_life_command(
            Command::LifeNoteAdd {
                text,
                domain,
                surface,
                matter_id,
            },
            PendingWriteAction::LifeNoteAdd,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_body_entry(
        &mut self,
        date: Option<String>,
        kind: ut_protocol::api::views::BodyEntryKindView,
        summary: String,
        sleep_minutes: Option<u32>,
        energy_level: Option<u8>,
        steps: Option<u32>,
        note: Option<String>,
    ) -> bool {
        self.send_life_command(
            Command::BodyEntryAdd {
                date,
                kind,
                summary,
                sleep_minutes,
                energy_level,
                steps,
                note,
            },
            PendingWriteAction::LifeBodyEntryAdd,
        )
    }

    // ---------------------------------------------------------------- Wave 4 Android S2 Push & Share Ingress

    /// Registers or clears this device's FCM push token (`Command::DevicePushTokenSet`).
    /// Never persists raw tokens to `cache.json` (`WriteQueue::without_sensitive_commands` strips it).
    /// Passing `None` both clears any stored token and probes the hub's `fcm_enabled` status.
    pub fn set_device_push_token(&mut self, token: Option<String>) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        let normalized = match token {
            None => None,
            Some(raw) => {
                let t = raw.trim().to_owned();
                if t.is_empty() {
                    self.push_toast("推送令牌不能为空", ToastTone::Danger);
                    return false;
                }
                Some(t)
            }
        };
        let clearing = normalized.is_none();
        self.fcm_token_updating = true;
        match self
            .session
            .send_command(Command::DevicePushTokenSet { token: normalized })
        {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::SetDevicePushToken { clearing });
                self.poll_events();
                true
            }
            Err(err) => {
                self.fcm_token_updating = false;
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Captures a text/URL payload delivered by Android `ACTION_SEND` into an in-memory ingress draft.
    pub fn ingest_shared_payload(&mut self, text: String) {
        let trimmed: String = text.trim().chars().take(8192).collect();
        if !trimmed.is_empty() {
            self.shared_ingress_draft = Some(trimmed);
        }
    }

    /// Clears the pending Android `ACTION_SEND` share ingress draft without sending.
    pub fn dismiss_shared_ingress(&mut self) {
        self.shared_ingress_draft = None;
    }

    /// Saves the pending Android `ACTION_SEND` draft directly as a personal 3-second `随手记`.
    pub fn submit_shared_to_life_note(&mut self) -> bool {
        let Some(text) = self.shared_ingress_draft.take() else {
            return false;
        };
        let ok = self.add_life_note(
            text.clone(),
            Some(ut_protocol::api::views::LearningDomainView::Personal),
            Some("android".to_owned()),
            None,
        );
        if !ok {
            self.shared_ingress_draft = Some(text);
        }
        ok
    }

    /// Sends explicit text straight to the owner's `console:main` thread (used by mobile share ingress).
    pub fn send_text_to_main_chat(&mut self, text: String) -> bool {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() || !self.require_paired_for_write() {
            return false;
        }
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        self.open_main_chat();
        self.send_thread_message_with_mode(main_lane, trimmed, Vec::new(), Vec::new(), 0, None)
    }

    /// Sends the pending Android `ACTION_SEND` draft to the owner's `console:main` thread.
    pub fn submit_shared_to_main_chat(&mut self) -> bool {
        let Some(text) = self.shared_ingress_draft.take() else {
            return false;
        };
        let ok = self.send_text_to_main_chat(text.clone());
        if !ok {
            self.shared_ingress_draft = Some(text);
        }
        ok
    }

    /// Creates a new thread inside the currently active project and focuses it once confirmed.
    pub fn create_thread_in_active_project(&mut self, title: Option<String>) -> Option<LaneId> {
        self.create_thread_in_active_project_with(title, None, false)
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
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，输入已禁用，请先重新配对".to_owned());
            return false;
        }
        if !self.can_send_active_lane() {
            self.notice = Some("席位受阻，当前线程只读".to_owned());
            return false;
        }
        // `@` chips go out as reference lines ahead of the text.
        let saved_mentions = self.take_mentions_into_draft();
        let Some(submission) = self.composer.take_submission() else {
            if let Some((original, mentions)) = saved_mentions {
                self.composer.set_draft(original);
                self.assist.mentions = mentions;
            }
            return false;
        };
        let lane = self.active_lane.clone();
        self.reset_composer_history();
        self.session.store.set_draft(lane.clone(), String::new());
        self.draft_attachments.remove(&lane);
        let sent = self.submit_payload_to_lane(
            lane.clone(),
            submission.text,
            submission.attachments,
            true,
        );
        if !sent && let Some(saved) = saved_mentions {
            self.restore_mentions_after_failed_send(&lane, saved);
        }
        sent
    }

    pub(crate) fn submit_payload_to_lane(
        &mut self,
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        from_composer: bool,
    ) -> bool {
        self.submit_payload_to_lane_with_mode(lane, text, attachments, from_composer, None)
    }

    pub(crate) fn submit_payload_to_lane_with_mode(
        &mut self,
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        from_composer: bool,
        mode: Option<ut_protocol::api::types::SendMode>,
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

        // Show the message in the timeline at once for direct sends; queued prompts render in the
        // queue strip instead so they never appear twice.
        if mode != Some(ut_protocol::api::types::SendMode::Queue) {
            self.show_optimistic_send(&lane, &text, &attachments);
        }

        if sources.is_empty() {
            return self.send_thread_message_with_mode(
                lane,
                text,
                Vec::new(),
                attachments,
                skipped_empty,
                mode,
            );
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
            mode,
            stage: UploadStage::Spooling { rx, wakeup },
        });
        self.notice = Some(format!("正在后台分片上传 {count} 个附件…"));
        true
    }

    pub(crate) fn send_thread_message(
        &mut self,
        lane: LaneId,
        text: String,
        blob_refs: Vec<BlobRef>,
        restore_attachments: Vec<AttachmentMeta>,
        skipped_empty: usize,
    ) -> bool {
        self.send_thread_message_with_mode(lane, text, blob_refs, restore_attachments, skipped_empty, None)
    }

    pub(crate) fn send_thread_message_with_mode(
        &mut self,
        lane: LaneId,
        text: String,
        blob_refs: Vec<BlobRef>,
        restore_attachments: Vec<AttachmentMeta>,
        skipped_empty: usize,
        mode: Option<ut_protocol::api::types::SendMode>,
    ) -> bool {
        self.session
            .write_queue
            .clear_failed_or_unknown_for_lane(&lane);
        let optimistic = if mode == Some(ut_protocol::api::types::SendMode::Queue) {
            None
        } else {
            Some(self.show_optimistic_send(&lane, &text, &restore_attachments))
        };
        match self.session.send_command(Command::ThreadSend {
            lane: lane.clone(),
            text: text.clone(),
            attachments: blob_refs,
            mode,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SendMessage {
                        lane,
                        text,
                        attachments: restore_attachments,
                        optimistic,
                    },
                );
                if skipped_empty > 0 {
                    self.notice = Some(format!("有 {skipped_empty} 个未读取到内容的附件未附带"));
                }
                self.poll_events();
                // If an immediate failure occurred, handle_write_outcome set notice containing error.message.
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

    /// The optimistic bubble for `(lane, text)`: reuses the one shown when an upload started,
    /// otherwise inserts it now. Attachment names ride along in the text until the hub's entry
    /// (with real blob refs) replaces the bubble.
    pub(crate) fn show_optimistic_send(
        &mut self,
        lane: &LaneId,
        text: &str,
        attachments: &[AttachmentMeta],
    ) -> ItemId {
        if let Some((_, _, id)) = self
            .optimistic_sends
            .iter()
            .find(|(l, t, _)| l == lane && t == text)
        {
            return id.clone();
        }
        let local = format!("{}", self.next_optimistic_id);
        self.next_optimistic_id += 1;
        let mut shown = text.to_owned();
        for att in attachments {
            if !shown.is_empty() {
                shown.push('\n');
            }
            shown.push_str(&format!("📎 {}", att.name));
        }
        let id = self
            .session
            .store
            .insert_optimistic_user_item(lane, &local, &shown, now_ms());
        self.optimistic_sends
            .push((lane.clone(), text.to_owned(), id.clone()));
        id
    }

    /// The send for `(lane, text)` failed: its bubble goes (the composer or「未发出」takes over).
    pub(crate) fn drop_optimistic_send(&mut self, lane: &LaneId, text: &str) {
        if let Some(pos) = self
            .optimistic_sends
            .iter()
            .position(|(l, t, _)| l == lane && t == text)
        {
            let (_, _, id) = self.optimistic_sends.remove(pos);
            self.session.store.remove_optimistic_user_item(&id);
        }
    }

    /// The hub queued the send as `input`: the bubble becomes that input's timeline entry.
    pub(crate) fn resolve_optimistic_send(&mut self, id: &ItemId, input: &InputId) {
        self.optimistic_sends.retain(|(_, _, x)| x != id);
        self.session.store.resolve_optimistic_user_item(id, input);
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

    /// Opens the centered `新建项目` modal, optionally pre-filled with a sidebar group.
    pub fn open_create_project_modal(&mut self, initial_group: Option<String>) {
        self.running_popover_open = false;
        self.command_palette_open = false;
        self.seat_modal_open = false;
        let normalized = initial_group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty() && *g != UNGROUPED_PROJECT_LABEL)
            .map(str::to_owned);
        self.create_project_modal = CreateProjectModalState {
            open: true,
            group: normalized,
            ..CreateProjectModalState::default()
        };
    }

    /// Closes the centered `新建项目` modal.
    pub fn close_create_project_modal(&mut self) {
        self.create_project_modal = CreateProjectModalState::default();
    }

    pub fn set_create_project_name(&mut self, name: String) {
        self.create_project_modal.name = name;
        self.create_project_modal.error = None;
    }

    pub fn set_create_project_group(&mut self, group: Option<String>) {
        self.create_project_modal.creating_new_group = false;
        self.create_project_modal.new_group_name.clear();
        self.create_project_modal.group = group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty() && *g != UNGROUPED_PROJECT_LABEL)
            .map(str::to_owned);
        self.create_project_modal.error = None;
    }

    pub fn begin_create_project_new_group(&mut self) {
        self.create_project_modal.creating_new_group = true;
        self.create_project_modal.error = None;
    }

    pub fn set_create_project_new_group_name(&mut self, name: String) {
        self.create_project_modal.new_group_name = name;
        self.create_project_modal.error = None;
    }

    pub fn set_create_project_path(&mut self, path: String) {
        let trimmed = path.trim();
        if self.create_project_modal.name.trim().is_empty()
            && !trimmed.is_empty()
            && let Some(base) = trimmed.rsplit(['/', '\\']).find(|s| !s.is_empty())
        {
            self.create_project_modal.name = base.to_owned();
        }
        self.create_project_modal.path = path;
        self.create_project_modal.error = None;
    }

    pub fn set_create_project_summary(&mut self, summary: String) {
        self.create_project_modal.summary = summary;
    }

    /// Suggests a local directory for a newly created project when the user leaves the path blank.
    /// Reuses the parent directory of existing projects in the same group when available (e.g.
    /// `~/personal/<name>`), otherwise falls back to `$HOME/UnTreadProjects/<name>`.
    pub fn suggested_project_dir(&self, name: &str, group: Option<&str>) -> String {
        let folder = sanitize_project_folder_name(name);
        let group_norm = group
            .map(str::trim)
            .filter(|g| !g.is_empty() && *g != UNGROUPED_PROJECT_LABEL);
        if let Some(target_group) = group_norm {
            for proj in self.session.store.projects.values() {
                let same_group = proj
                    .group
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|g| g == target_group);
                if same_group
                    && let Some(first_dir) = proj.dirs.first()
                    && let Some(parent) = Path::new(&first_dir.path).parent()
                    && !parent.as_os_str().is_empty()
                {
                    return parent.join(&folder).to_string_lossy().into_owned();
                }
            }
        }
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            return Path::new(&home)
                .join("UnTreadProjects")
                .join(&folder)
                .to_string_lossy()
                .into_owned();
        }
        format!("/tmp/ut-projects/{folder}")
    }

    /// Validates and submits the centered `新建项目` modal, creating the local directory if needed
    /// (in live mode) and issuing `Command::ProjectAdd` with explicit name, group and summary.
    pub fn submit_create_project(&mut self) -> Option<ProjectId> {
        if self.is_unpaired() {
            self.create_project_modal.error = Some("本机尚未配对，无法创建项目".to_owned());
            return None;
        }
        let raw_name = self.create_project_modal.name.trim().to_owned();
        let raw_path = self.create_project_modal.path.trim().to_owned();
        if raw_name.is_empty() && raw_path.is_empty() {
            self.create_project_modal.error = Some("请填写项目名称，或选择一个已有目录".to_owned());
            return None;
        }
        let group = if self.create_project_modal.creating_new_group {
            let g = self.create_project_modal.new_group_name.trim();
            if g.is_empty() {
                self.create_project_modal.error = Some("请输入新分组名称".to_owned());
                return None;
            }
            Some(g.to_owned())
        } else {
            self.create_project_modal.group.clone()
        };
        let resolved_name = if raw_name.is_empty() {
            raw_path
                .rsplit(['/', '\\'])
                .find(|s| !s.is_empty())
                .unwrap_or("新项目")
                .to_owned()
        } else {
            raw_name
        };
        let resolved_path = if raw_path.is_empty() {
            self.suggested_project_dir(&resolved_name, group.as_deref())
        } else {
            expand_tilde_path(&raw_path)
        };
        if !self.is_demo_mode {
            let dir = Path::new(&resolved_path);
            if !dir.exists()
                && let Err(err) = std::fs::create_dir_all(dir)
            {
                self.create_project_modal.error =
                    Some(format!("无法创建工作目录（{resolved_path}）：{err}"));
                return None;
            }
        }
        let summary = {
            let s = self.create_project_modal.summary.trim();
            (!s.is_empty()).then(|| s.to_owned())
        };
        if let Some(g) = &group {
            self.collapsed_groups.remove(g);
        }
        let before: HashSet<ProjectId> = self.session.store.projects.keys().cloned().collect();
        let node = self.local_node_id.clone();
        match self.session.send_command(Command::ProjectAdd {
            path: resolved_path,
            node,
            name: Some(resolved_name),
            group,
            summary,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::OpenAddedProject);
                self.create_project_modal = CreateProjectModalState::default();
                self.poll_events();
                self.active_project_id().filter(|pid| !before.contains(pid))
            }
            Err(err) => {
                self.create_project_modal.error = Some(format!("发送创建命令失败：{err}"));
                None
            }
        }
    }

    /// Adds a local workspace directory as a new project (`Command::ProjectAdd`) bound to the
    /// local machine's node (never the remote seat holder).
    pub fn add_project_directory(&mut self, path: String) -> Option<ProjectId> {
        let before: HashSet<ProjectId> = self.session.store.projects.keys().cloned().collect();
        let node = self.local_node_id.clone();
        if let Ok(op_id) = self.session.send_command(Command::ProjectAdd {
            path,
            node,
            name: None,
            group: None,
            summary: None,
        }) {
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
        self.session.store.waiting_count() + self.unlisted_failures().count()
    }

    /// Whether the active lane currently accepts new user messages.
    pub fn can_send_active_lane(&self) -> bool {
        !self.is_unpaired() && self.session.store.can_send_to_lane(&self.active_lane)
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

    /// Returns parsed per-file diffs for the active lane: the hub's `Query::Diff` reply when it has
    /// files, otherwise every tool-edit diff on the lane's timeline (oldest first, one entry per path).
    /// Files the active lane changed, counted from the diff stats without parsing hunks (the
    /// `活页` toggle's badge re-reads it on every event).
    pub fn active_lane_changed_files(&self) -> usize {
        if let Some(payload) = self.session.store.diffs_by_lane.get(&self.active_lane)
            && !payload.files.is_empty()
        {
            return payload.files.len();
        }
        let paths: BTreeSet<&str> = self
            .session
            .store
            .items_for_lane(&self.active_lane)
            .iter()
            .filter_map(|i| i.tool.as_ref().and_then(|t| t.diff.as_ref()))
            .flat_map(|d| d.files.iter().map(|f| f.path.as_str()))
            .collect();
        paths.len()
    }

    pub fn active_lane_diffs(&self) -> Vec<ParsedFileDiff> {
        if let Some(payload) = self.session.store.diffs_by_lane.get(&self.active_lane)
            && !(payload.files.is_empty() && payload.unified.as_deref().is_none_or(str::is_empty))
        {
            return parse_diff_payload(payload);
        }
        let mut items: Vec<&ut_protocol::api::views::TimelineItem> = self
            .session
            .store
            .items_for_lane(&self.active_lane)
            .iter()
            .filter(|i| i.tool.as_ref().is_some_and(|t| t.diff.is_some()))
            .collect();
        items.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
        let mut out: Vec<ParsedFileDiff> = Vec::new();
        for item in items {
            let Some(diff) = item.tool.as_ref().and_then(|t| t.diff.as_ref()) else {
                continue;
            };
            for file in parse_diff_payload(diff) {
                // Repeated edits of one file fold into one picker entry.
                match out.iter_mut().find(|f| f.path == file.path) {
                    Some(prev) => {
                        for (acc, add) in [
                            (&mut prev.old_text, &file.old_text),
                            (&mut prev.new_text, &file.new_text),
                        ] {
                            if !add.is_empty() {
                                if !acc.is_empty() {
                                    acc.push_str("\n…\n");
                                }
                                acc.push_str(add);
                            }
                        }
                        prev.added = prev.added.saturating_add(file.added);
                        prev.removed = prev.removed.saturating_add(file.removed);
                    }
                    None => out.push(file),
                }
            }
        }
        out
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
        self.set_active_thread_agent_spec(agent_id.map(|id| AgentSpec {
            agent: AgentId::from(id),
            model: None,
            thinking: None,
        }));
    }

    /// Switches agent and model for the active thread only (`None` resets to role default).
    pub fn set_active_thread_agent_spec(&mut self, agent: Option<AgentSpec>) {
        let label = agent.as_ref().map(|a| agent_spec_label(Some(a)));
        match self.session.send_command(Command::ThreadSetAgent {
            lane: self.active_lane.clone(),
            agent,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SetThreadAgent { agent_id: label },
                );
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Stops the active run on the current thread (`Command::RunStop`); the hub pauses any queued
    /// follow-up prompts on that lane so nothing fires automatically after an explicit stop.
    pub fn stop_active_run(&mut self) {
        let lane = self.active_lane.clone();
        match self.session.send_command(Command::RunStop { lane }) {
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

    /// Archives or restores `lane` (`Command::ThreadUpdate { archived }`).
    pub fn set_thread_archived(&mut self, lane: LaneId, archived: bool) -> bool {
        if self.is_unpaired() {
            return false;
        }
        let Some(thread) = self.session.store.threads.get(&lane).cloned() else {
            return false;
        };
        if archived && !self.can_toggle_thread_archive(&thread) {
            return false;
        }
        match self.session.send_command(Command::ThreadUpdate {
            lane: lane.clone(),
            title: None,
            pinned: None,
            archived: Some(archived),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ArchiveThread { lane, archived });
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(
                    format!(
                        "{}失败：{err}",
                        if archived {
                            "归档线程"
                        } else {
                            "恢复线程"
                        }
                    ),
                    ToastTone::Danger,
                );
                false
            }
        }
    }

    /// Triggers one immediate run of a project-level long-running automation.
    pub fn run_project_automation(&mut self, project: ProjectId, automation_id: String) -> bool {
        if self.is_unpaired() {
            return false;
        }
        match self.session.send_command(Command::ProjectAutomationRun {
            project,
            automation_id,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::RunProjectAutomation);
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(format!("触发运行机制失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Pauses or resumes a project-level long-running automation.
    pub fn toggle_project_automation(
        &mut self,
        project: ProjectId,
        automation_id: String,
        enabled: bool,
    ) -> bool {
        if self.is_unpaired() {
            return false;
        }
        match self.session.send_command(Command::ProjectAutomationToggle {
            project,
            automation_id,
            enabled,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::ToggleProjectAutomation { enabled },
                );
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(
                    format!("{}机制失败：{err}", if enabled { "恢复" } else { "暂停" }),
                    ToastTone::Danger,
                );
                false
            }
        }
    }

    /// Demo control: the active thread's turn is cut off, so `继续本轮` shows.
    pub fn simulate_interrupted_turn_on_active_lane(&mut self) {
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let lane = self.active_lane.clone();
        let frames = fake.hub.simulate_interrupted_turn(&lane);
        fake.push_server_frames(frames);
        let _ = self.poll_events();
    }

    /// Feeds simulated streaming `Delta`/`Snapshot` frames on the active lane through `FakeHub`.
    pub fn simulate_live_stream_on_active_lane(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let lane = self.active_lane.clone();
        let frames = fake.hub.emit_simulated_stream(&lane, DEMO_STREAM_CHUNKS);
        fake.push_server_frames(frames);
        let _ = self.poll_events();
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

    /// Opens an external URL (`https://`, `http://`, `mailto:`) directly in the OS browser (D3).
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
}

fn sanitize_project_folder_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in raw.trim().chars() {
        if out.chars().count() >= 48 {
            break;
        }
        let is_cjk = matches!(ch as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF);
        if ch.is_ascii_alphanumeric() || is_cjk {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "new-project".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn expand_tilde_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty())
    {
        return Path::new(&home).join(rest).to_string_lossy().into_owned();
    }
    trimmed.to_owned()
}

#[cfg(test)]
mod life_isolation_tests {
    use super::*;

    #[test]
    fn reset_per_hub_ui_state_wipes_life_workbench_cast_and_soul_status() {
        let mut app = DesktopAppState::new_connected_demo();
        assert!(app.refresh_life_workbench(Some(20)));
        app.poll_events();
        assert!(app.cast_liuyao_reading(
            "切换主端清理测试".into(),
            "time".into(),
            None,
            None,
            None,
        ));
        app.poll_events();
        assert!(app.life_workbench.is_some());
        assert!(app.last_liuyao_cast.is_some());

        app.reset_per_hub_ui_state();
        assert!(app.life_workbench.is_none());
        assert!(app.last_liuyao_cast.is_none());
        assert!(app.soul_status.is_none());
        assert!(!app.life_workbench_loading);
    }
}
