    use super::*;
    use crate::fake_hub::DEMO_HUB_STATIC_PUB;
    use tempfile::TempDir;

    #[test]
    fn waiting_queue_includes_missing_receipts_once_and_selects_across_filters() {
        let mut app = DesktopAppState::new_connected_demo();
        let unknown = OutboxId::from("ob_harbor_unknown_4");
        let first = app.today_waiting().remove(0);
        assert_eq!(app.waiting_outbox_id(&first), Some(unknown.clone()));
        assert_eq!(app.waiting_count(), 6);
        assert_eq!(app.filtered_waiting().len(), 6);
        assert_eq!(app.approval_queue_groups()[0].count, 6);
        app.set_waiting_filter(WaitingFilter::AsksAndGlances);
        assert!(!app.filtered_waiting().contains(&first));
        app.select_waiting_item(first.id.clone());
        assert_eq!(app.selected_waiting(), Some(first.clone()));
        // A direct target and a pending approval each already cover their own outbox item.
        app.session.store.waiting.insert(first.id.clone(), first);
        let vendor = OutboxId::from("ob_harbor_vendor_2");
        app.session.store.outbox.get_mut(&vendor).unwrap().status = OutboxStatus::Failed;
        assert_eq!(app.waiting_count(), 6);
        assert_eq!(app.today_waiting().len(), 6);
        app.session.store.waiting.clear();
        app.set_waiting_filter(WaitingFilter::ApprovalsAndOutbox);
        assert_eq!(app.filtered_waiting().len(), 2);
        for id in [unknown, vendor] {
            app.session.store.outbox.get_mut(&id).unwrap().status = OutboxStatus::Sent;
        }
        assert_eq!(app.waiting_count(), 0);
        assert!(app.selected_waiting().is_none());
    }

    #[test]
    fn dossier_draft_restores_mentions_branch_and_worktree_only_in_its_project() {
        let mut app = DesktopAppState::new_connected_demo();
        let harbor = ProjectId::from("proj-harbor-roster");
        app.open_project(harbor.clone(), ProjectMode::Dossier);
        app.set_dossier_draft("排班".to_owned());
        app.assist.dossier_mentions.push(composer_assist::ComposerMention::Kb {
            artifact_id: "schedule".to_owned(),
            title: "值班表".to_owned(),
        });
        app.toggle_dossier_worktree();
        app.set_dossier_branch(Some("shift".to_owned()));
        app.open_project(ProjectId::from("proj-ops-handbook"), ProjectMode::Dossier);
        assert!(app.assist.dossier_mentions.is_empty());
        assert_eq!(app.take_dossier_thread_options(), (None, false));
        assert_eq!(app.take_dossier_submission(), None);
        app.open_project(harbor, ProjectMode::Dossier);
        assert_eq!(app.assist.dossier_draft, "排班");
        assert_eq!(app.assist.dossier_mentions.len(), 1);
        assert_eq!(app.take_dossier_thread_options(), (Some("shift".to_owned()), true));
    }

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
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectMode::Thread);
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

        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectMode::Thread);
        assert_eq!(app.composer.draft, "项目线程草稿");
        assert_eq!(app.composer.attachments.len(), 1);
        assert_eq!(app.composer.attachments[0].name, "proj-spec.bin");
    }

    #[test]
    fn confirm_action_waits_for_confirmation_before_creating_action_thread() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        app.open_project(pid.clone(), ProjectMode::Dossier);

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
                mode: ProjectMode::Thread
            }
        );
    }

    #[test]
    fn deferred_thread_create_navigates_when_late_reply_arrives() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        app.open_project(pid, ProjectMode::Thread);
        let original_lane = app.active_lane.clone();

        app.session.transport.expect_fake().set_deferred(true);
        assert!(
            app.create_thread_in_active_project(Some("异步新线程".to_owned()))
                .is_none()
        );
        assert_eq!(app.active_lane, original_lane);

        app.session.transport.expect_fake().deliver_all();
        assert!(app.poll_events());
        assert_ne!(app.active_lane, original_lane);
        assert_eq!(
            app.active_thread().and_then(|t| t.title.as_deref()),
            Some("异步新线程")
        );
    }

    #[test]
    fn deferred_pair_invite_shows_link_when_late_reply_arrives() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session.transport.expect_fake().set_deferred(true);
        app.generate_pair_invite();
        assert!(app.generated_invite_link.is_none());

        app.session.transport.expect_fake().deliver_all();
        assert!(app.poll_events());
        assert!(
            app.generated_invite_link
                .as_ref()
                .map(|l| l.0.as_str())
                .is_some_and(|l| l.contains(DEMO_HUB_ID) && l.contains("&pub="))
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

        let _ = app.session.transport.expect_fake().hub.set_seat_state(
            SeatPhase::Blocked,
            AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            vec![SeatWait::PrimaryAgent],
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
            DesktopTransport::from(transport),
            Some(cache.clone()),
        );
        session.set_challenge_signer(Box::new(|ch, h| {
            crate::fake_hub::sign_challenge_with_seed(
                DeviceId::from("dev-desktop-main"),
                &DEMO_DEVICE_SEED,
                h,
                ch,
            )
        }));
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
        app.session.transport.expect_fake().set_deferred(true);
        assert!(app.submit_composer());
        assert!(app.has_active_uploads());
        // Spooling happens on a background thread, so zero BlobPut frames were sent synchronously.
        assert_eq!(
            app.session.transport.expect_fake().pending_outbound_count(),
            0
        );

        // Wait for the background spool thread to finish and enqueue chunk 1 only.
        for _ in 0..20_000 {
            app.poll_events();
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            app.session.transport.expect_fake().pending_outbound_count(),
            1,
            "first poll after spool must enqueue only chunk 1, never all 65 chunks"
        );
        assert!(app.session.transport.expect_fake().hub.blobs.is_empty());

        // Deliver chunk 1 (complete=false) -> poll advances only to chunk 2; blob still incomplete.
        assert!(app.session.transport.expect_fake().deliver_next());
        assert!(app.poll_events());
        assert!(app.has_active_uploads());
        assert_eq!(
            app.session.transport.expect_fake().pending_outbound_count(),
            1
        );
        assert!(app.session.transport.expect_fake().hub.blobs.is_empty());

        // Deliver chunk 2 and switch to immediate delivery to verify the per-poll chunk budget
        // (`MAX_UPLOAD_CHUNKS_PER_POLL`): remaining 63 chunks MUST span multiple poll_events() calls.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.session.transport.expect_fake().set_deferred(false);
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
        assert_eq!(app.session.transport.expect_fake().hub.blobs.len(), 1);
        let (stored_sha, stored_bytes) = app
            .session
            .transport
            .expect_fake()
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
        app.session.transport.expect_fake().set_deferred(true);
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
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // The optimistic bubble shows at once (while chunks upload); count only hub entries.
        let is_hub_user = |i: &&ut_protocol::api::views::TimelineItem| {
            i.kind == ut_protocol::api::views::ItemKind::User
                && !i.id.0.starts_with(crate::store::OPTIMISTIC_ITEM_PREFIX)
        };
        assert!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .any(|i| i.id.0.starts_with(crate::store::OPTIMISTIC_ITEM_PREFIX)
                    && i.text.as_deref().is_some_and(|t| t.starts_with("分片上传测试")))
        );
        let user_count_before = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .filter(is_hub_user)
            .count();

        // Chunk 1 -> complete == false -> ThreadSend NOT sent yet.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(is_hub_user)
                .count(),
            user_count_before
        );

        // Chunk 2 -> complete == false -> still waiting.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());

        // Chunk 3 -> complete == true -> ThreadSend enqueued and delivered.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.poll_events();
        assert!(!app.has_active_uploads());
        assert!(app.session.transport.expect_fake().deliver_all() >= 1);
        app.poll_events();
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(is_hub_user)
                .count(),
            user_count_before + 1
        );
        assert!(
            !app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .any(|i| i.id.0.starts_with(crate::store::OPTIMISTIC_ITEM_PREFIX)),
            "the bubble is replaced by the hub's entry, not shown twice"
        );
    }

    #[test]
    fn add_project_directory_registers_local_node_not_remote_seat_holder() {
        let mut app = DesktopAppState::new_connected_demo();
        app.simulate_seat_fallback();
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
        app.session.transport.expect_fake().set_deferred(true);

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
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Deliver chunk 1 (complete=false) -> app sends chunk 2 which stays in-flight.
        assert!(app.session.transport.expect_fake().deliver_next());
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
        app.session.transport.expect_fake().set_deferred(true);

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
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // User switches away to a project thread and types an unrelated draft there.
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectMode::Thread);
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
        app.session.transport.expect_fake().set_deferred(false);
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
        app.session.transport.expect_fake().set_deferred(true);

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
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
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
        app.session.transport.expect_fake().set_deferred(true);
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
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Hub sends Reset -> connection enters Bootstrapping (NOT connected, NOT reconnecting/terminal).
        app.session
            .transport
            .expect_fake()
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
        app.session.transport.expect_fake().set_deferred(false);
        app.session.transport.expect_fake().deliver_all();
        for _ in 0..2000 {
            app.poll_events();
            if !app.has_active_uploads() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!app.has_active_uploads());
        assert_eq!(app.session.transport.expect_fake().hub.blobs.len(), 1);

        // Part 2 (mutation guard): Hub sends Refused(DeviceRevoked) mid-upload WITHOUT calling
        // `session.on_disconnected()`, so `blob_put_outcomes` is empty. Only the connection-state
        // fallback in `advance_uploads` can fail & exit this upload!
        let mut app2 = DesktopAppState::new_connected_demo();
        app2.session.transport.expect_fake().set_deferred(true);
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
            if app2
                .session
                .transport
                .expect_fake()
                .pending_outbound_count()
                > 0
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app2.session.pending_blob_put_count(), 1);

        app2.session
            .transport
            .expect_fake()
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

    /// Helper: delivers any held batch-2 Durable events when running in split mode.
    fn flush_split_events(app: &mut DesktopAppState) {
        if app.session.transport.expect_fake().held_event_count() > 0 {
            app.session.transport.expect_fake().deliver_held_events();
            app.poll_events();
        }
    }

    /// Regression 3A (both combined & split reply/events modes): editing an outbox draft without
    /// saving MUST block approval instead of silently approving the old server text.
    #[test]
    fn outbox_unsaved_edit_blocks_approval_of_old_server_draft_3a() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            assert!(app.can_approve_outbox(&ob_id));

            app.set_outbox_draft(ob_id.clone(), "我刚改过但还没保存的新正文".to_owned());
            assert!(app.outbox_has_unsaved_edits(&ob_id));
            assert!(!app.can_approve_outbox(&ob_id));

            assert!(!app.approve_outbox(&ob_id));
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
        }
    }

    /// Regression 3B (both combined & split modes): when another surface edits the draft to v2 and
    /// Durable arrives on the client, the outbox editor AND waiting card still show v1 -> approving
    /// or saving MUST hit Conflict and NEVER approve unseen v2 or silently overwrite v2!
    #[test]
    fn outbox_and_waiting_external_durable_v2_prevents_unseen_approval_and_silent_overwrite_3b() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            let frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "别处改的 v2 正文（我还没看过）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(frames);
            app.poll_events();

            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
            assert_eq!(app.outbox_rendered_version(&ob_id), Some(1));
            assert!(app.outbox_is_stale(&ob_id));
            assert!(!app.can_approve_outbox(&ob_id));
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));

            app.set_outbox_draft(ob_id.clone(), "我基于 v1 的改稿".to_owned());
            app.save_outbox_edit(ob_id.clone());
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].text,
                "别处改的 v2 正文（我还没看过）"
            );
            assert_eq!(app.outbox_draft_text(&ob_id), "我基于 v1 的改稿");

            assert!(!app.approve_outbox(&ob_id));
            flush_split_events(&mut app);
            assert!(app.conflict_notice.is_some());
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );

            app.decide_approval(
                appr_id.clone(),
                Decision::Approve { text: None },
                app.approval_rendered_version(&appr_id),
            );
            flush_split_events(&mut app);
            assert!(app.conflict_notice.is_some());
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );

            app.sync_outbox_to_latest(&ob_id);
            assert!(!app.outbox_is_stale(&ob_id));
            assert!(!app.approval_is_stale(&appr_id));
            assert!(app.can_approve_outbox(&ob_id));
            assert_eq!(
                app.outbox_draft_text(&ob_id),
                "别处改的 v2 正文（我还没看过）"
            );
            let _ = app.approve_outbox(&ob_id);
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
        }
    }

    /// Regression N1 (both combined & split modes): when my save (v1->v2) succeeds on hub, then
    /// another device immediately edits v2->v3 and v3 reaches my store before/when my save reply
    /// is processed, my save reply MUST NOT adopt v3 as my saved draft!
    #[test]
    fn n1_save_reply_never_adopts_external_v3_as_my_saved_draft() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            app.session.transport.expect_fake().set_deferred(true);
            app.set_outbox_draft(ob_id.clone(), "我提交的 v2 文本".to_owned());
            app.save_outbox_edit(ob_id.clone());

            // Hub processes my v1->v2 edit, THEN before I finish syncing the durable stream,
            // someone else edits v2->v3 on the hub!
            assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
            let v3_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "别人紧接着改的 v3 文本（我没看过）");
            if split {
                // Batch 1: Reply(v2) arrives before any Durable -> editor keeps my v2 text.
                app.poll_events();
                assert_eq!(app.outbox_draft_text(&ob_id), "我提交的 v2 文本");
                // Batch 2: Durable(v2) followed in order by Durable(v3) arrive together.
                app.session.transport.expect_fake().deliver_held_events();
                app.session
                    .transport
                    .expect_fake()
                    .push_server_frames(v3_frames);
                app.poll_events();
            } else {
                // Combined batch: Reply(v2), Durable(v2), and Durable(v3) arrive before outcome runs.
                app.session
                    .transport
                    .expect_fake()
                    .push_server_frames(v3_frames);
                app.poll_events();
            }

            // Store is at v3, but my editor buffer MUST still hold my v2 text & stay stale (not v3!),
            // and viewed_approvals MUST NOT jump to v3.
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
            assert_eq!(app.outbox_draft_text(&ob_id), "我提交的 v2 文本");
            assert_eq!(app.outbox_rendered_version(&ob_id), Some(1));
            assert!(app.outbox_is_stale(&ob_id));
            assert!(!app.can_approve_outbox(&ob_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert!(app.approval_is_stale(&appr_id));
        }
    }

    /// Regression N4: when Reply arrives in batch 1 BEFORE Durable arrives in batch 2, the editor
    /// MUST NOT snap back to old v1 text; once batch 2 Durable(v2) arrives, buffer & approval sync
    /// cleanly to v2.
    #[test]
    fn n4_split_batch_save_reply_before_durable_never_snaps_editor_back_to_v1() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session
            .transport
            .expect_fake()
            .set_split_reply_and_events(true);
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");

        app.set_outbox_draft(ob_id.clone(), "我修改后的 v2 正式稿".to_owned());
        app.save_outbox_edit(ob_id.clone());

        // Batch 1 delivered Reply ONLY; Durable v2 is still held in batch 2.
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 1);
        assert!(app.session.transport.expect_fake().held_event_count() >= 1);
        // Editor MUST keep my v2 text (NOT snap back to old v1!) and block approval until synced.
        assert_eq!(app.outbox_draft_text(&ob_id), "我修改后的 v2 正式稿");
        assert!(!app.can_approve_outbox(&ob_id));

        // Batch 2 arrives with Durable v2 -> editor and viewed approval snapshot sync to v2.
        flush_split_events(&mut app);
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
        assert_eq!(app.outbox_rendered_version(&ob_id), Some(2));
        assert_eq!(app.outbox_draft_text(&ob_id), "我修改后的 v2 正式稿");
        assert!(!app.outbox_has_unsaved_edits(&ob_id));
        assert!(!app.outbox_is_stale(&ob_id));
        assert_eq!(app.approval_rendered_version(&appr_id), Some(2));
        assert!(app.can_approve_outbox(&ob_id));
    }

    /// Regression N2 (both combined & split modes): when the conflict banner displays v2 and a
    /// Durable v3 arrives before the user clicks confirm, confirmation MUST refuse to acknowledge
    /// v3, refresh the banner to v3, and keep approval blocked until the user confirms v3!
    #[test]
    fn n2_conflict_banner_v2_confirm_refuses_to_ack_v3_and_refreshes_banner() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            // External edit v1 -> v2 (without pushing Durable), user clicks approve v1 -> Conflict v2 banner.
            app.simulate_stale_conflict_on_outbox(&ob_id);
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            flush_split_events(&mut app);
            assert_eq!(
                app.conflict_notice.as_ref().map(|c| c.server_version),
                Some(2)
            );
            assert_eq!(app.approval_banner_version(&appr_id), Some(2));

            // Before user clicks confirm, another external edit v2 -> v3 Durable arrives!
            let v3_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部再次修改 v3 正文（我尚未看过）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v3_frames);
            app.poll_events();
            assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);

            // User clicks confirm on the v2 banner -> MUST NOT confirm v3; refreshes banner to v3!
            assert!(!app.acknowledge_approval_version(&appr_id, 2));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(
                app.conflict_notice.as_ref().map(|c| c.server_version),
                Some(3)
            );
            assert_eq!(
                app.conflict_notice.as_ref().map(|c| c.server_text.as_str()),
                Some("外部再次修改 v3 正文（我尚未看过）")
            );

            // Only after viewing the refreshed v3 banner and confirming v3 is approval unblocked.
            assert!(app.acknowledge_approval_version(&appr_id, 3));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(3));
            assert!(app.conflict_notice.is_none());
            assert!(!app.approval_is_stale(&appr_id));

            // Now approve v3 and assert split-batch window invariants BEFORE Durable arrives!
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(3));
            if split {
                assert!(app.session.transport.expect_fake().held_event_count() >= 1);
                assert_eq!(
                    app.session.store.approvals[&appr_id].status,
                    ApprovalStatus::Pending
                );
                assert!(app.is_approval_in_flight(&appr_id));
                assert!(app.is_approval_busy(&appr_id));
                assert!(!app.can_approve_outbox(&ob_id));
            }
            flush_split_events(&mut app);
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Approved
            );
            assert!(!app.is_approval_busy(&appr_id));
        }
    }

    /// Regression N2 + Round 3 #8 (both combined & split modes): on the non-conflict STALE banner
    /// path (Durable v2 arrives -> banner shows v2 -> Durable v3 arrives before user clicks confirm),
    /// confirming via either `acknowledge_approval_latest` or the rendered banner version MUST refuse
    /// to confirm v3, keep approval stale/blocked, and refresh the banner to v3!
    #[test]
    fn n2_stale_banner_path_v2_confirm_refuses_to_ack_v3_and_refreshes_banner() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            // External Durable v2 arrives directly (NO ConflictNotice — pure stale-banner path!).
            let v2_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部更新 v2（过期横幅路径）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v2_frames);
            app.poll_events();
            assert!(app.conflict_notice.is_none());
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert_eq!(app.approval_banner_version(&appr_id), Some(2));
            let rendered_v2 = app
                .approval_banner_version(&appr_id)
                .expect("banner pinned at v2");

            // Before user clicks confirm, external Durable v3 arrives!
            let v3_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部更新 v3（用户未看过）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v3_frames);
            app.poll_events();
            assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);
            // Pinned banner MUST STILL report v2 (NOT silently jump to v3!).
            assert_eq!(app.approval_banner_version(&appr_id), Some(2));

            // Clicking confirm with either the rendered v2 OR `acknowledge_approval_latest` MUST fail!
            assert!(!app.acknowledge_approval_version(&appr_id, rendered_v2));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(app.approval_banner_version(&appr_id), Some(3));

            // Confirming the refreshed v3 banner succeeds and unblocks approval.
            assert!(app.acknowledge_approval_latest(&appr_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(3));
            assert!(!app.approval_is_stale(&appr_id));
            assert!(app.approval_banner_version(&appr_id).is_none());
        }
    }

    /// Regression N3a & N3b (both combined & split modes):
    /// - N3a: retry is disabled when buffer has unsaved edits or is stale; sends `draft_version`.
    /// - N3b: FakeHub rejects retry when `draft_version` is missing (`None`), stale, or when the
    ///   current draft version is NOT approved.
    #[test]
    fn n3_retry_checks_buffer_sends_draft_version_and_hub_enforces_approved_current_version() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_auth_3");

            // Initially ob_harbor_auth_3 is AwaitingAuth at approved v1 -> retryable.
            assert!(app.can_retry_outbox(&ob_id));

            // N3a-1: unsaved local edit disables retry and refuses to send old v1!
            app.set_outbox_draft(ob_id.clone(), "我改了字但还没保存".to_owned());
            assert!(!app.can_retry_outbox(&ob_id));
            assert!(!app.retry_outbox(ob_id.clone()));
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::AwaitingAuth
            );

            // Revert unsaved edit -> retryable again.
            app.sync_outbox_to_latest(&ob_id);
            assert!(app.can_retry_outbox(&ob_id));

            // N3b-1: FakeHub rejects old client omitting draft_version (`None`).
            let no_ver = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 901,
                    client_op_id: ClientOpId::from("op-n3-no-ver"),
                    command: Command::OutboxRetry {
                        outbox: ob_id.clone(),
                        draft_version: None,
                        confirm_maybe_sent: None,
                    },
                },
            );
            assert!(matches!(
                &no_ver[0],
                ut_protocol::api::HubFrame::Reply { reply, .. }
                if matches!(
                    reply.as_ref(),
                    ut_protocol::api::Reply::Error(ut_protocol::api::ApiError {
                        code: ErrorCode::BadRequest,
                        ..
                    })
                )
            ));

            // N3a-2: external edit bumps server to v2 (approval now Pending, unapproved!) -> stale.
            let v2_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部更新 v2 未获批");
            // Simulate a server card whose status is Failed at v2 while approval is Pending v2.
            if let Some(ob) = app
                .session
                .transport
                .expect_fake()
                .hub
                .outbox
                .get_mut(&ob_id)
            {
                ob.status = OutboxStatus::Failed;
            }
            if let Some(appr) = app
                .session
                .transport
                .expect_fake()
                .hub
                .approvals
                .get_mut(&ApprovalId::from("ap_send_auth"))
            {
                appr.status = ApprovalStatus::Pending;
            }
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v2_frames);
            app.poll_events();

            assert!(app.outbox_is_stale(&ob_id));
            assert!(!app.can_retry_outbox(&ob_id));
            assert!(!app.retry_outbox(ob_id.clone()));

            // N3b-2: even if a client directly sends OutboxRetry with draft_version=Some(2),
            // FakeHub MUST reject because v2 is NOT approved!
            let unapproved_retry = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 902,
                    client_op_id: ClientOpId::from("op-n3-unapproved"),
                    command: Command::OutboxRetry {
                        outbox: ob_id.clone(),
                        draft_version: Some(2),
                        confirm_maybe_sent: None,
                    },
                },
            );
            assert!(matches!(
                &unapproved_retry[0],
                ut_protocol::api::HubFrame::Reply { reply, .. }
                if matches!(
                    reply.as_ref(),
                    ut_protocol::api::Reply::Error(ut_protocol::api::ApiError {
                        code: ErrorCode::Conflict,
                        ..
                    })
                )
            ));

            // Now approve v2 properly, fail delivery once, and retry v2 -> succeeds cleanly!
            let approve_v2 = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 903,
                    client_op_id: ClientOpId::from("op-n3-approve-v2"),
                    command: Command::ApprovalDecide {
                        approval: ApprovalId::from("ap_send_auth"),
                        draft_version: 2,
                        decision: Decision::Approve { text: None },
                    },
                },
            );
            app.session
                .transport
                .expect_fake()
                .push_server_frames(approve_v2);
            app.session
                .transport
                .expect_fake()
                .hub
                .set_outbox_delivery_outcome(
                    ob_id.clone(),
                    crate::fake_hub::OutboxDeliveryOutcome::Failed("临时故障".to_owned()),
                );
            let s1 = app
                .session
                .transport
                .expect_fake()
                .hub
                .step_outbox_delivery(&ob_id);
            let s2 = app
                .session
                .transport
                .expect_fake()
                .hub
                .step_outbox_delivery(&ob_id);
            app.session.transport.expect_fake().push_server_frames(s1);
            app.session.transport.expect_fake().push_server_frames(s2);
            app.poll_events();
            app.sync_outbox_to_latest(&ob_id);

            assert!(app.can_retry_outbox(&ob_id));
            assert!(app.retry_outbox(ob_id.clone()));
            if split {
                // Split-batch window: Reply arrived before Durable -> store still shows Failed,
                // retry stays busy/in-flight (AckedWaitingStream) and blocks duplicate clicks!
                assert!(app.session.transport.expect_fake().held_event_count() >= 1);
                assert_eq!(
                    app.session.store.outbox[&ob_id].status,
                    OutboxStatus::Failed
                );
                assert!(app.is_outbox_retry_in_flight(&ob_id));
                assert!(app.is_outbox_retry_busy(&ob_id));
                assert!(!app.can_retry_outbox(&ob_id));
                assert!(!app.retry_outbox(ob_id.clone()));
            }
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert!(!app.is_outbox_retry_busy(&ob_id));
        }
    }

    /// Regression N8 (both combined & split modes):
    /// 1. In-flight approval counts as busy (blocks duplicate clicks).
    /// 2. Conflict on an already-decided approval is reported as "已在别处处理" (not version drift).
    /// 3. Online ApprovalDecide ALSO carries a deadline; if sent once, reply lost, and expired,
    ///    it marks "结果不明", never resends, and never claims "未发出".
    #[test]
    fn n8_in_flight_approval_busy_already_decided_distinction_and_sent_once_expiry_unknown() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let appr_id = ApprovalId::from("ap_send_vendor");
            let ob_id = OutboxId::from("ob_harbor_vendor_2");

            // This race exercises ApprovalDecide itself, after the dry run has succeeded.
            app.run_outbox_preflight(ob_id.clone());
            flush_split_events(&mut app);
            // 1. In-flight approval marks busy and rejects duplicate click.
            app.session.transport.expect_fake().set_deferred(true);
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.is_approval_in_flight(&appr_id));
            assert!(app.is_approval_busy(&appr_id));
            assert!(!app.can_approve_outbox(&ob_id));
            assert_eq!(
                app.session.transport.expect_fake().pending_outbound_count(),
                1
            );

            // Second click while in flight is ignored (no second outbound frame!).
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert_eq!(
                app.session.transport.expect_fake().pending_outbound_count(),
                1
            );

            // 2. While in flight, someone else decides the card on Feishu -> our reply gets
            //    Conflict with status=Approved -> reported as "已在别处处理" (no ConflictNotice!).
            let _ = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 950,
                    client_op_id: ClientOpId::from("op-other-device"),
                    command: Command::ApprovalDecide {
                        approval: appr_id.clone(),
                        draft_version: 1,
                        decision: Decision::Approve { text: None },
                    },
                },
            );
            assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
            app.poll_events();
            if split {
                // Split-batch window: Conflict reply already arrived before any trailing events,
                // so "已在别处处理" is immediately surfaced with no ConflictNotice!
                assert!(app.conflict_notice.is_none());
                assert!(
                    app.notice
                        .as_deref()
                        .is_some_and(|n| n.contains("已在别处处理"))
                );
            }
            flush_split_events(&mut app);
            assert!(app.conflict_notice.is_none());
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("已在别处处理"))
            );

            // 2b. Verify a successful approval in split-batch mode stays busy during the window
            //     between batch-1 Reply and batch-2 Durable, blocking duplicate clicks.
            let ask_id = ApprovalId::from("ap_ask_shift");
            app.session.transport.expect_fake().set_deferred(false);
            app.decide_approval(
                ask_id.clone(),
                Decision::Reply {
                    text: "按起算日".to_owned(),
                },
                Some(1),
            );
            if split {
                assert!(app.session.transport.expect_fake().held_event_count() >= 1);
                assert_eq!(
                    app.session.store.approvals[&ask_id].status,
                    ApprovalStatus::Pending
                );
                assert!(app.is_approval_in_flight(&ask_id));
                assert!(app.is_approval_busy(&ask_id));
                // Duplicate click during window is rejected!
                app.decide_approval(
                    ask_id.clone(),
                    Decision::Reply {
                        text: "重复点击".to_owned(),
                    },
                    Some(1),
                );
                assert!(
                    app.notice
                        .as_deref()
                        .is_some_and(|n| n.contains("请勿重复点击"))
                );
            }
            flush_split_events(&mut app);
            assert_eq!(
                app.session.store.approvals[&ask_id].status,
                ApprovalStatus::Approved
            );
            assert!(!app.is_approval_busy(&ask_id));

            // 3. Online ApprovalDecide ALSO carries a deadline -> sent once, disconnect loses reply,
            //    TTL expires -> marked "结果不明" and NOT resent on reconnect.
            let appr2 = ApprovalId::from("ap_send_team");
            let ob2 = OutboxId::from("ob_harbor_team_1");
            app.run_outbox_preflight(ob2.clone());
            flush_split_events(&mut app);
            app.offline_approval_ttl_ms = 5_000;
            app.session.transport.expect_fake().set_deferred(true);
            app.decide_approval(appr2.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.is_approval_in_flight(&appr2));
            // Verify online write carries an explicit expires_at deadline.
            let queued = app
                .session
                .write_queue
                .entries()
                .iter()
                .find(|e| {
                    matches!(
                        &e.command,
                        Command::ApprovalDecide { approval, .. } if approval == &appr2
                    )
                })
                .expect("queued approval");
            assert!(queued.expires_at.is_some());
            assert!(queued.sent_once);

            // Simulate socket drop before reply returns, then deadline passes before reconnect.
            app.session.on_disconnected("socket dropped mid-flight");
            app.session
                .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
            app.poll_events();
            assert!(app.is_approval_outcome_unknown(&appr2));
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("结果不明") && !n.contains("未自动发出"))
            );
            // Reconnect must NOT resend the expired sent-once approval.
            app.session.transport.expect_fake().set_deferred(false);
            let _ = app.session.connect_and_bootstrap();
            app.poll_events();
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob2].status,
                OutboxStatus::QueuedUnsent
            );
        }
    }

    #[test]
    fn deferred_conflict_reply_surfaces_conflict_notice_asynchronously() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");
            app.simulate_stale_conflict_on_outbox(&ob_id);

            app.session.transport.expect_fake().set_deferred(true);
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.conflict_notice.is_none());

            app.session.transport.expect_fake().deliver_all();
            assert!(app.poll_events());
            flush_split_events(&mut app);
            assert!(
                app.conflict_notice
                    .as_ref()
                    .is_some_and(|c| c.approval_id == appr_id && c.server_version == 2)
            );
        }
    }

    #[test]
    fn offline_approval_queues_with_ttl_and_expires_instead_of_auto_sending_after_deadline() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let appr_id = ApprovalId::from("ap_send_vendor");
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            app.offline_approval_ttl_ms = 5_000;

            app.session.on_disconnected("offline");
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.is_approval_queued_offline(&appr_id));
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("待联网后发出"))
            );

            // Expire past TTL before reconnect: must fail locally and NOT approve on reconnect.
            app.session
                .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
            assert!(!app.is_approval_queued_offline(&appr_id));
            let _ = app.session.connect_and_bootstrap();
            app.poll_events();
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
        }
    }

    /// Regression Round 3 #3: `retry_outbox` MUST carry a deadline (`expires_at`), mark in-flight
    /// busy (blocking double clicks), queue offline with "待联网后发出", and not resend after TTL.
    #[test]
    fn retry_outbox_enforces_deadline_in_flight_busy_and_offline_queue_r3_3() {
        for split in [false, true] {
            // 1. Offline click retry: queues with deadline + "待联网后发出", blocks second click,
            //    and does NOT resend once expired before reconnect.
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_auth_3");
            app.offline_approval_ttl_ms = 5_000;

            app.session.on_disconnected("offline");
            assert!(app.retry_outbox(ob_id.clone()));
            assert!(app.is_outbox_retry_queued_offline(&ob_id));
            assert!(app.is_outbox_retry_busy(&ob_id));
            assert!(!app.can_retry_outbox(&ob_id));
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("待联网后发出"))
            );
            // Second click while queued offline is rejected.
            assert!(!app.retry_outbox(ob_id.clone()));
            let queued = app
                .session
                .write_queue
                .entries()
                .iter()
                .find(|e| matches!(&e.command, Command::OutboxRetry { outbox, .. } if outbox == &ob_id))
                .expect("queued retry");
            assert!(queued.expires_at.is_some());

            // Expire before reconnect -> must NOT send on reconnect.
            app.session
                .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
            app.poll_events();
            assert!(!app.is_outbox_retry_queued_offline(&ob_id));
            let _ = app.session.connect_and_bootstrap();
            app.poll_events();
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::AwaitingAuth
            );

            // 2. Online double-click while in flight (deferred): only 1 outbound frame emitted,
            //    button disabled while in flight, deadline attached.
            let mut app2 = DesktopAppState::new_connected_demo();
            app2.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            app2.session.transport.expect_fake().set_deferred(true);
            assert!(app2.retry_outbox(ob_id.clone()));
            assert!(app2.is_outbox_retry_in_flight(&ob_id));
            assert!(app2.is_outbox_retry_busy(&ob_id));
            assert!(!app2.can_retry_outbox(&ob_id));
            assert_eq!(
                app2.session
                    .transport
                    .expect_fake()
                    .pending_outbound_count(),
                1
            );

            // Second click ignored while in flight!
            assert!(!app2.retry_outbox(ob_id.clone()));
            assert_eq!(
                app2.session
                    .transport
                    .expect_fake()
                    .pending_outbound_count(),
                1
            );

            // Deliver reply -> succeeds cleanly.
            assert_eq!(app2.session.transport.expect_fake().deliver_all(), 1);
            app2.poll_events();
            flush_split_events(&mut app2);
            assert_eq!(
                app2.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert!(!app2.is_outbox_retry_busy(&ob_id));
        }
    }

    /// Regression Round 3 #5: a late `Conflict` reply carrying an older `latest` version (v2)
    /// MUST NEVER overwrite a store already holding v3 (for SaveOutboxEdit, RetryOutbox, and DecideApproval).
    #[test]
    fn conflict_reply_with_older_latest_never_regresses_store_r3_5() {
        let mut app = DesktopAppState::new_connected_demo();
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");

        // Bump hub to v2 (capture v2 snapshot), then bump hub to v3 and sync v3 to client store.
        let _ = app
            .session
            .transport
            .expect_fake()
            .hub
            .simulate_external_outbox_edit(&ob_id, "v2 正文");
        let ob_v2 = app.session.transport.expect_fake().hub.outbox[&ob_id].clone();
        let appr_v2 = app.session.transport.expect_fake().hub.approvals[&appr_id].clone();
        let v3_frames = app
            .session
            .transport
            .expect_fake()
            .hub
            .simulate_external_outbox_edit(&ob_id, "v3 最新正文");
        app.session
            .transport
            .expect_fake()
            .push_server_frames(v3_frames);
        app.poll_events();
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
        assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);

        // 1. Late SaveOutboxEdit Conflict carrying v2 must keep store at v3.
        let op1 = ClientOpId::from("op-r3-5-save");
        app.pending_actions.insert(
            op1.clone(),
            PendingWriteAction::SaveOutboxEdit {
                outbox_id: ob_id.clone(),
                base_version: 1,
                submitted_text: "old".to_owned(),
                submitted_card: None,
                submitted_mentions: None,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op1,
            command: Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 1,
                text: "old".to_owned(),
                feishu_card: None,
                mentions: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_v2.clone())),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
        assert_eq!(app.session.store.outbox[&ob_id].text, "v3 最新正文");

        // 2. Late RetryOutbox Conflict carrying v2 must keep store at v3.
        let op2 = ClientOpId::from("op-r3-5-retry");
        app.pending_actions.insert(
            op2.clone(),
            PendingWriteAction::RetryOutbox {
                outbox_id: ob_id.clone(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op2,
            command: Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_v2)),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
        assert_eq!(app.session.store.outbox[&ob_id].text, "v3 最新正文");

        // 3. Late DecideApproval Conflict carrying v2 must keep store & conflict_notice at v3!
        let op3 = ClientOpId::from("op-r3-5-appr");
        app.pending_actions.insert(
            op3.clone(),
            PendingWriteAction::DecideApproval {
                approval_id: appr_id.clone(),
                is_send_approve: true,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op3,
            command: Command::ApprovalDecide {
                approval: appr_id.clone(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Approval(appr_v2)),
            }),
        });
        assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);
        assert_eq!(
            app.conflict_notice.as_ref().map(|c| c.server_version),
            Some(3)
        );
    }

    /// Regression Round 3 #6: `OutcomeUnknown` and `Failed` entries MUST clear via:
    /// (a) UI `dismiss_failed_write`, (b) user acting again, and (c) entity reaching terminal state.
    #[test]
    fn failed_and_unknown_queue_entries_clear_on_terminal_entity_reaction_or_dismiss_r3_6() {
        // (a) Dismiss clears OutcomeUnknown cleanly.
        let mut app = DesktopAppState::new_connected_demo();
        let appr_id = ApprovalId::from("ap_send_team");
        app.offline_approval_ttl_ms = 5_000;
        app.session.transport.expect_fake().set_deferred(true);
        app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
        app.session.on_disconnected("drop");
        app.session
            .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
        app.poll_events();
        let (op_id, is_unknown, _) = app
            .failed_or_unknown_write_for_approval(&appr_id)
            .expect("unknown entry visible to UI");
        assert!(is_unknown);
        assert!(app.dismiss_failed_write(&op_id));
        assert!(app.failed_or_unknown_write_for_approval(&appr_id).is_none());

        // (b) Acting again clears prior OutcomeUnknown entry automatically.
        app.session.transport.expect_fake().set_deferred(false);
        let _ = app.session.connect_and_bootstrap();
        app.session.transport.expect_fake().set_deferred(true);
        app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
        app.session.on_disconnected("drop2");
        app.session
            .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
        app.poll_events();
        assert!(app.is_approval_outcome_unknown(&appr_id));
        app.session.transport.expect_fake().set_deferred(false);
        let _ = app.session.connect_and_bootstrap();
        app.decide_approval(
            appr_id.clone(),
            Decision::Reject {
                reason: Some("改期".to_owned()),
            },
            Some(1),
        );
        assert!(!app.is_approval_outcome_unknown(&appr_id));
        assert!(app.failed_or_unknown_write_for_approval(&appr_id).is_none());

        // (c) Entity reaching terminal state via Durable clears OutcomeUnknown automatically.
        let appr2 = ApprovalId::from("ap_send_vendor");
        app.session.transport.expect_fake().set_deferred(true);
        app.decide_approval(appr2.clone(), Decision::Approve { text: None }, Some(1));
        app.session.on_disconnected("drop3");
        app.session
            .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
        app.poll_events();
        assert!(app.is_approval_outcome_unknown(&appr2));
        app.session.transport.expect_fake().set_deferred(false);
        let _ = app.session.connect_and_bootstrap();
        // Someone else approves appr2 -> Durable pushes Approved -> OutcomeUnknown cleared!
        let frames = app.session.transport.expect_fake().hub.handle_frame(
            ut_protocol::api::ClientFrame::Write {
                id: 999,
                client_op_id: ClientOpId::from("op-other-clears-unknown"),
                command: Command::ApprovalDecide {
                    approval: appr2.clone(),
                    draft_version: 1,
                    decision: Decision::Approve { text: None },
                },
            },
        );
        app.session
            .transport
            .expect_fake()
            .push_server_frames(frames);
        app.poll_events();
        assert!(!app.is_approval_outcome_unknown(&appr2));
        assert!(app.failed_or_unknown_write_for_approval(&appr2).is_none());
    }

    /// Regression Round 4 #7: a `Conflict` reply carrying the SAME `draft_version` with an older
    /// lifecycle status MUST NOT overwrite a newer status already in `store` (e.g. `Sent` vs
    /// `QueuedUnsent`, `Sending` vs `Approved`, `Approved` vs `Pending`), while a strictly newer
    /// status on the same version (e.g. `Pending` -> `Approved`) IS applied.
    #[test]
    fn conflict_reply_same_version_older_status_never_regresses_store_r4_7() {
        let mut app = DesktopAppState::new_connected_demo();
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");

        // 1. Outbox is at v1, status = Sent (attempts = 1); late Conflict carries v1 QueuedUnsent.
        let mut ob_sent = app.session.store.outbox[&ob_id].clone();
        ob_sent.draft_version = 1;
        ob_sent.status = OutboxStatus::Sent;
        ob_sent.attempts = 1;
        app.session
            .store
            .outbox
            .insert(ob_id.clone(), ob_sent.clone());

        let mut ob_stale_same_v = ob_sent.clone();
        ob_stale_same_v.status = OutboxStatus::QueuedUnsent;
        ob_stale_same_v.attempts = 0;

        let op1 = ClientOpId::from("op-r4-7-ob-edit");
        app.pending_actions.insert(
            op1.clone(),
            PendingWriteAction::SaveOutboxEdit {
                outbox_id: ob_id.clone(),
                base_version: 1,
                submitted_text: "edit".to_owned(),
                submitted_card: None,
                submitted_mentions: None,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op1,
            command: Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 1,
                text: "edit".to_owned(),
                feishu_card: None,
                mentions: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_stale_same_v.clone())),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].status, OutboxStatus::Sent);

        // Same for RetryOutbox conflict: must not regress Sending (attempts=1) back to Approved.
        let mut ob_sending = ob_sent.clone();
        ob_sending.status = OutboxStatus::Sending;
        ob_sending.attempts = 1;
        app.session
            .store
            .outbox
            .insert(ob_id.clone(), ob_sending.clone());
        let mut ob_approved = ob_sent.clone();
        ob_approved.status = OutboxStatus::Approved;
        ob_approved.attempts = 0;
        let op2 = ClientOpId::from("op-r4-7-ob-retry");
        app.pending_actions.insert(
            op2.clone(),
            PendingWriteAction::RetryOutbox {
                outbox_id: ob_id.clone(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op2,
            command: Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_approved)),
            }),
        });
        assert_eq!(
            app.session.store.outbox[&ob_id].status,
            OutboxStatus::Sending
        );

        // Newer status on the same version (Sending -> Sent) DOES advance store.
        let op2b = ClientOpId::from("op-r4-7-ob-advance");
        app.pending_actions.insert(
            op2b.clone(),
            PendingWriteAction::RetryOutbox {
                outbox_id: ob_id.clone(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op2b,
            command: Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "already sent".to_owned(),
                latest: Some(EntityView::Outbox(ob_sent)),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].status, OutboxStatus::Sent);

        // 2. Approval is at v1 Approved; late Conflict carrying v1 Pending must NOT regress it.
        let mut appr_approved = app.session.store.approvals[&appr_id].clone();
        appr_approved.draft_version = 1;
        appr_approved.status = ApprovalStatus::Approved;
        app.session
            .store
            .approvals
            .insert(appr_id.clone(), appr_approved.clone());
        let mut appr_pending = appr_approved.clone();
        appr_pending.status = ApprovalStatus::Pending;

        let op3 = ClientOpId::from("op-r4-7-appr-regress");
        app.pending_actions.insert(
            op3.clone(),
            PendingWriteAction::DecideApproval {
                approval_id: appr_id.clone(),
                is_send_approve: true,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op3,
            command: Command::ApprovalDecide {
                approval: appr_id.clone(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Approval(appr_pending)),
            }),
        });
        assert_eq!(
            app.session.store.approvals[&appr_id].status,
            ApprovalStatus::Approved
        );

        // Conversely, store Pending + Conflict v1 Approved DOES advance store to Approved!
        let mut appr_pending2 = appr_approved.clone();
        appr_pending2.status = ApprovalStatus::Pending;
        app.session
            .store
            .approvals
            .insert(appr_id.clone(), appr_pending2);
        let op4 = ClientOpId::from("op-r4-7-appr-advance");
        app.pending_actions.insert(
            op4.clone(),
            PendingWriteAction::DecideApproval {
                approval_id: appr_id.clone(),
                is_send_approve: true,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op4,
            command: Command::ApprovalDecide {
                approval: appr_id.clone(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "already approved".to_owned(),
                latest: Some(EntityView::Approval(appr_approved)),
            }),
        });
        assert_eq!(
            app.session.store.approvals[&appr_id].status,
            ApprovalStatus::Approved
        );
    }

    /// Regression #6: pairing with Hub B MUST connect to Hub B's own endpoint and rebuild
    /// ClientSession/WriteQueue/Store so offline writes and drafts queued for Hub A NEVER leak to Hub B.
    #[test]
    fn switching_hub_via_pairing_rebuilds_session_and_never_leaks_hub_a_writes_or_drafts_to_hub_b()
    {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        let hub_a_id = HubId::from(DEMO_HUB_ID);
        let hub_b_id = HubId::from(DEMO_SECOND_HUB_ID);

        // Disconnect Hub A, queue an offline write and type a composer draft for Hub A.
        app.session.on_disconnected("hub A offline");
        app.composer.set_draft("主 A 的未发送草稿");
        let _ = app.session.send_command(Command::ThreadSend {
            lane: LaneId::from("console:main"),
            text: "仅发给主 A 的离线私密消息".to_owned(),
            attachments: Vec::new(),
            mode: None,
        });
        assert_eq!(app.session.write_queue.active_count(), 1);

        // Pair with Hub B at DEMO_SECOND_HUB_URL.
        let pub_b64 = BASE64.encode(DEMO_HUB_STATIC_PUB);
        app.set_pairing_link_input(format!(
            "untread://pair?hub={DEMO_SECOND_HUB_ID}&relay={DEMO_SECOND_HUB_URL}&pub={pub_b64}#demo-invite-secret-02"
        ));
        assert!(app.submit_pairing_link());

        // Session must now be strictly bound to Hub B with a fresh WriteQueue and empty composer.
        assert_eq!(app.session.store.hub_id, hub_b_id);
        assert_eq!(app.session.write_queue.hub_id(), &hub_b_id);
        assert_eq!(app.session.write_queue.active_count(), 0);
        assert!(app.composer.draft.is_empty());
        assert!(app.session.connection.state().is_connected());

        // Hub B must NEVER have received Hub A's offline message!
        let hub_b_texts: Vec<&str> = app
            .session
            .transport
            .expect_fake()
            .hub
            .items_by_lane
            .values()
            .flatten()
            .filter_map(|i| i.text.as_deref())
            .collect();
        assert!(!hub_b_texts.contains(&"仅发给主 A 的离线私密消息"));

        // Hub A's offline write & draft remain safely isolated in Hub A's cache directory.
        let saved_a = cache.load(&hub_a_id).expect("load A").expect("saved A");
        assert_eq!(saved_a.write_queue.active_count(), 1);
        assert_eq!(
            saved_a
                .drafts
                .get(&LaneId::from("console:main"))
                .map(String::as_str),
            Some("主 A 的未发送草稿")
        );
    }

    /// Regression #9: unpairing wipes the G5 cache directory on disk, deletes the private key,
    /// and puts ConnectionMachine into a terminal Unpaired state that never auto-reconnects.
    #[test]
    fn unpair_wipes_disk_cache_deletes_key_and_enters_terminal_state_without_auto_reconnect() {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        let hub_id = HubId::from(DEMO_HUB_ID);

        app.composer.set_draft("待清理草稿");
        app.save_active_draft();
        app.session.persist_cache();
        assert!(cache.cache_path(&hub_id).expect("path").exists());

        app.unpair_current_hub();
        assert!(app.is_unpaired());
        assert!(!app.can_send_active_lane());
        assert!(!cache.hub_dir(&hub_id).expect("dir").exists());
        assert!(app.key_store.load(&hub_id).is_err());
        assert!(matches!(
            app.session.connection.state(),
            ConnectionState::Unpaired { .. }
        ));
        assert!(app.session.connection.on_disconnected("eof").is_none());
        assert!(
            app.session
                .connection
                .begin_connect()
                .expect("noop")
                .is_empty()
        );

        // N9: after unpair, terminal state MUST reject command enqueueing, composer submission,
        // and disk cache persistence (never recreate cache.json!).
        assert!(matches!(
            app.session.send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "解绑后禁止入队".to_owned(),
                attachments: Vec::new(),
                mode: None,
            }),
            Err(crate::session::SessionError::Unpaired)
        ));
        assert!(app.session.write_queue.entries().is_empty());

        app.composer.set_draft("解绑后试图发送");
        assert!(!app.submit_composer());
        assert!(app.session.write_queue.entries().is_empty());

        app.session.on_disconnected("eof after unpair");
        app.session.persist_cache();
        assert!(!cache.cache_path(&hub_id).expect("path").exists());
        assert!(!cache.hub_dir(&hub_id).expect("dir").exists());
    }

    /// Regression Round 3 #1 (N9): unpairing in the middle of a reconnect handshake (after Hello,
    /// before Challenge is processed) MUST NOT sign any subsequent Challenge, MUST keep terminal
    /// `Unpaired` (never returning to Connected), MUST close the transport, and MUST NOT write
    /// any cache back to disk.
    #[test]
    fn unpair_during_reconnect_handshake_drops_challenge_never_signs_reconnects_or_persists_n9() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use ut_protocol::api::HubFrame;
        use ut_protocol::api::types::AuthChallenge;

        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        let hub_id = HubId::from(DEMO_HUB_ID);

        let sign_calls = Arc::new(AtomicUsize::new(0));
        let sign_calls_clone = Arc::clone(&sign_calls);
        app.session.set_challenge_signer(Box::new(move |ch, h| {
            sign_calls_clone.fetch_add(1, Ordering::SeqCst);
            crate::fake_hub::sign_challenge_with_seed(
                DeviceId::from("dev-desktop-main"),
                &crate::fake_hub::DEMO_DEVICE_SEED,
                h,
                ch,
            )
        }));

        // Drop connection and begin a deferred reconnect handshake (Hello sent, Challenge waiting).
        app.session.on_disconnected("temporary drop");
        app.session.transport.expect_fake().set_deferred(true);
        app.session.begin_connect().expect("send hello");
        assert!(matches!(
            app.session.connection.state(),
            ConnectionState::Handshaking { .. }
        ));
        assert!(app.session.transport.expect_fake().deliver_next());

        // User unpairs mid-handshake BEFORE polling the incoming Challenge!
        app.unpair_current_hub();
        assert!(app.is_unpaired());
        assert!(app.session.transport.expect_fake().is_closed());
        assert!(app.key_store.load(&hub_id).is_err());
        assert!(!cache.hub_dir(&hub_id).expect("dir").exists());

        // Polling after unpair must NOT sign, must NOT transition to Connected, must NOT write cache.
        app.poll_events();
        assert_eq!(sign_calls.load(Ordering::SeqCst), 0);
        assert!(app.is_unpaired());
        assert!(!cache.cache_path(&hub_id).expect("path").exists());

        // Even feeding a raw Challenge directly into ConnectionMachine MUST drop it with should_close.
        let step = app
            .session
            .connection
            .on_hub_frame(
                HubFrame::Challenge(AuthChallenge {
                    hub_id: hub_id.clone(),
                    nonce: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
                }),
                |_| {
                    sign_calls.fetch_add(1, Ordering::SeqCst);
                    Err("must never be called".to_owned())
                },
            )
            .expect("terminal drops frame");
        assert!(step.should_close);
        assert!(step.outgoing.is_empty());
        assert_eq!(sign_calls.load(Ordering::SeqCst), 0);
        assert!(app.is_unpaired());
        assert!(!cache.cache_path(&hub_id).expect("path").exists());
    }

    // ---------------------------------------------------------------- Direction A v8 state machine tests

    #[test]
    fn blocked_keychain_load_falls_back_after_timeout() {
        let mut app = DesktopAppState::new_connected_demo();
        let (_tx, rx) = mpsc::channel();
        app.pending_key_load = Some(PendingKeyLoad {
            hub_id: HubId::from("hub-test"),
            device: DeviceId::from("device-test"),
            rx,
            started_at: Instant::now() - KEYCHAIN_LOAD_TIMEOUT,
        });

        assert!(app.poll_events());
        assert!(app.is_demo_mode);
        assert!(app.reconnector.is_none());
        assert_eq!(
            app.notice.as_deref(),
            Some("已保存的主无法使用：系统钥匙串读取超时，请检查钥匙串权限后重新配对")
        );
        assert!(app.has_pending_unpair_cleanup());
    }

    #[test]
    fn global_routes_close_thread_inspector_without_losing_draft() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_diff_inspector(None);
        app.composer.set_draft("留在当前线程的草稿".to_owned());

        app.open_board();
        assert_eq!(app.route, DesktopRoute::Board);
        assert!(app.inspector.is_none());
        assert_eq!(app.composer.draft, "留在当前线程的草稿");

        app.open_progress_inspector();
        app.open_knowledge();
        assert_eq!(app.route, DesktopRoute::Knowledge);
        assert!(app.inspector.is_none());

        app.open_files_inspector();
        app.open_five_rings();
        assert_eq!(app.route, DesktopRoute::FiveRings);
        assert!(app.inspector.is_none());

        app.open_files_inspector();
        app.open_chart();
        assert_eq!(app.route, DesktopRoute::Chart);
        assert!(app.inspector.is_none());

        app.open_files_inspector();
        app.open_settings(SettingsSection::General);
        assert!(matches!(app.route, DesktopRoute::Settings(SettingsSection::General)));
        assert!(app.inspector.is_none());
    }

    #[test]
    fn today_route_and_inspector_lifecycle_syncs_buffers_and_widths() {
        let mut app = DesktopAppState::new_connected_demo();
        assert_eq!(app.route, DesktopRoute::MainChat);
        assert!(app.inspector.is_none());
        assert_eq!(app.inspector_width, InspectorWidthPreset::Half);

        app.open_today();
        assert_eq!(app.route, DesktopRoute::Today);

        // Existing routes remain intact.
        app.open_waiting();
        assert_eq!(app.route, DesktopRoute::Waiting);
        app.open_seat();
        assert_eq!(app.route, DesktopRoute::Settings(SettingsSection::Seat));
        app.open_pairing();
        assert_eq!(app.route, DesktopRoute::Settings(SettingsSection::Pairing));
        app.open_today();
        assert_eq!(app.route, DesktopRoute::Today);

        // Clear cached buffers first to prove open_outbox_inspector & open_approval_inspector
        // synchronously initialize `outbox_drafts` and `viewed_approvals`.
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");
        app.outbox_drafts.clear();
        app.viewed_approvals.clear();

        app.open_outbox_inspector(ob_id.clone());
        assert_eq!(app.inspector, Some(InspectorState::Outbox(ob_id.clone())));
        assert_eq!(app.outbox_drafts[&ob_id].base_version, 1);
        assert_eq!(app.viewed_approvals[&appr_id].version, 1);

        let ask_id = ApprovalId::from("ap_ask_shift");
        app.open_approval_inspector(ask_id.clone());
        assert_eq!(
            app.inspector,
            Some(InspectorState::Approval(ask_id.clone()))
        );
        assert_eq!(app.viewed_approvals[&ask_id].version, 1);

        app.set_inspector_width(InspectorWidthPreset::TwoThirds);
        assert_eq!(app.inspector_width, InspectorWidthPreset::TwoThirds);

        app.select_thread(LaneId::from("th_harbor_sched"));
        app.open_diff_inspector(Some("src/scheduler/overnight.rs".to_owned()));
        assert_eq!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff))
        );
        assert!(app.show_diff);
        assert_eq!(
            app.selected_diff_file.as_deref(),
            Some("src/scheduler/overnight.rs")
        );

        app.open_progress_inspector();
        assert_eq!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress))
        );
        assert!(app.show_progress);

        app.close_inspector();
        assert!(app.inspector.is_none());
        assert!(!app.show_progress);
    }

    #[test]
    fn html_artifact_inspector_reads_safe_html_and_rejects_traversal_non_html_dirs_and_oversize() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let mut app = DesktopAppState::new_connected_demo();

        // 1. Valid .html regular file loads verbatim with zero JS bridge injection.
        let valid_html_path = dir.path().join("report.html");
        let body = "<!doctype html><html><body><h1>周报</h1></body></html>";
        std::fs::write(&valid_html_path, body).expect("write html");
        let valid_str = valid_html_path.to_string_lossy().into_owned();
        app.open_html_artifact_inspector(valid_str.clone());
        assert_eq!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    path: valid_str,
                    url_suffix: None,
                    html: Some(body.to_owned()),
                    error: None,
                }
            ))
        );

        // 2. Valid .HTM (uppercase extension) also works.
        let htm_path = dir.path().join("brief.HTM");
        std::fs::write(&htm_path, "<p>ok</p>").expect("write htm");
        let htm_str = htm_path.to_string_lossy().into_owned();
        app.open_html_artifact_inspector(htm_str);
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: Some(h),
                    error: None,
                    ..
                }
            )) if h == "<p>ok</p>"
        ));

        // 3. Reject relative path, parent traversal (`..`), URL schemes, UNC paths.
        for bad in [
            "relative/report.html".to_owned(),
            format!("{}/../report.html", dir.path().display()),
            "https://example.com/report.html".to_owned(),
            "javascript:alert(1)".to_owned(),
            "//server/share/report.html".to_owned(),
            "-flag.html".to_owned(),
        ] {
            app.open_html_artifact_inspector(bad);
            assert!(matches!(
                &app.inspector,
                Some(InspectorState::ThreadArtifact(
                    ThreadArtifactTab::HtmlPreview {
                        html: None,
                        error: Some(_),
                        ..
                    }
                ))
            ));
        }

        // 4. Reject non-HTML sensitive config file.
        let secret_path = dir.path().join("secrets.env");
        std::fs::write(&secret_path, "TOKEN=fake-secret").expect("write env");
        app.open_html_artifact_inspector(secret_path.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains(".html")
        ));

        // 5. Reject directory even if named `.html`.
        let html_dir = dir.path().join("folder.html");
        std::fs::create_dir(&html_dir).expect("mkdir");
        app.open_html_artifact_inspector(html_dir.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains("目录")
        ));

        // 6a. Legitimate >2 MiB HTML (e.g. 3 MiB single-file report with embedded images) MUST open!
        let large_ok = dir.path().join("report_3mb.html");
        let mut ok_bytes = b"<!doctype html><html><body>".to_vec();
        ok_bytes.resize(3 * 1024 * 1024, b'x');
        ok_bytes.extend_from_slice(b"</body></html>");
        std::fs::write(&large_ok, &ok_bytes).expect("write 3mb");
        app.open_html_artifact_inspector(large_ok.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: Some(_),
                    error: None,
                    ..
                }
            ))
        ));

        // 6b. Reject file exceeding 64 MiB hard ceiling (sparse file -> instant & zero bloat).
        let big_html = dir.path().join("huge.html");
        {
            let f = std::fs::File::create(&big_html).expect("create huge");
            f.set_len(MAX_HTML_PREVIEW_BYTES + 1).expect("set_len");
        }
        app.open_html_artifact_inspector(big_html.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains("64 MiB")
        ));

        // 6c. Chinese filename + `file://` URL + `#hash` anchor preserved in both inspector & file preview!
        let cn_html = dir.path().join("香港AA交付总览.html");
        std::fs::write(&cn_html, "<!doctype html><h2 id='sec2'>第二章</h2>").expect("write cn");
        let cn_url = format!("file://{}#sec2", cn_html.display());
        app.open_html_artifact_inspector(cn_url.clone());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    url_suffix: Some(s),
                    html: Some(_),
                    error: None,
                    ..
                }
            )) if s == "#sec2"
        ));
        app.open_file_preview(cn_url);
        assert_eq!(
            app.artifact_browser
                .preview
                .as_ref()
                .and_then(|p| p.url_suffix.as_deref()),
            Some("#sec2")
        );

        // 7. Reject invalid UTF-8 .html file.
        let bad_utf8 = dir.path().join("binary.html");
        std::fs::write(&bad_utf8, [0xFFu8, 0xFE, 0x00, 0x01]).expect("write bin");
        app.open_html_artifact_inspector(bad_utf8.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains("UTF-8")
        ));

        // 8. On Unix, reject a `.html` symlink pointing to a sensitive `.env` file!
        #[cfg(unix)]
        {
            let link_path = dir.path().join("sneaky.html");
            std::os::unix::fs::symlink(&secret_path, &link_path).expect("symlink");
            app.open_html_artifact_inspector(link_path.to_string_lossy().into_owned());
            assert!(matches!(
                &app.inspector,
                Some(InspectorState::ThreadArtifact(
                    ThreadArtifactTab::HtmlPreview {
                        html: None,
                        error: Some(e),
                        ..
                    }
                )) if e.contains("符号链接") || e.contains("敏感")
            ));
        }
    }

    #[test]
    fn today_status_prefers_latest_patrol_verdict_over_project_definition() {
        let app = DesktopAppState::new_connected_demo();
        let project = app
            .session
            .store
            .projects
            .get(&ProjectId::from("proj-harbor-roster"))
            .expect("demo project");

        assert_eq!(
            app.project_status_line(project),
            "2 个阻塞项待拍板；3 条催办草稿已入发件箱"
        );

        let mut project = project.clone();
        project.patrol.summary = None;
        assert_eq!(
            app.project_status_line(&project),
            "排班助手的工作背景与当前边界。"
        );
    }

    #[test]
    fn high_concurrency_sidebar_today_board_running_popover_palette_and_toast() {
        use ut_protocol::api::types::{Domain, RoleName, RunId};
        use ut_protocol::api::views::{PatrolView, ProjectConfigState, ThreadKind};

        let cache_dir = tempfile::TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(cache_dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());

        // Add 10 extra projects (12 total) across multiple groups + blank group.
        for i in 0..10 {
            let pid = ProjectId(format!("proj-extra-{i:02}"));
            let group = match i % 3 {
                0 => Some("客户交付".to_owned()),
                1 => Some("基础设施".to_owned()),
                _ => Some("   ".to_owned()), // blank -> must bucket into "未分组"
            };
            let patrol_status = if i == 1 {
                PatrolStatus::Failed
            } else {
                PatrolStatus::Ok
            };
            let summary = if i == 2 {
                Some("卡点：等待上游接口文档".to_owned())
            } else {
                Some("本周无卡点".to_owned())
            };
            app.session.store.projects.insert(
                pid.clone(),
                ProjectView {
                    id: pid.clone(),
                    name: format!("扩展项目 {i:02}"),
                    group,
                    dirs: Vec::new(),
                    config: ProjectConfigState {
                        path: None,
                        hash: None,
                        error: None,
                    },
                    patrol: PatrolView {
                        status: patrol_status,
                        last_at: None,
                        next_due_at: None,
                        summary,
                    },
                    actions: Vec::new(),
                    sources: Vec::new(),
                    automations: Vec::new(),
                    views: Vec::new(),
                    default_role: RoleName::Main,
                    outbox_pending: 0,
                    summary: None,
                    activity_7d: Vec::new(),
                    business_activity_7d: Vec::new(),
                    last_successful_status_at: None,
                    archived: false,
                    pinned: false,
                },
            );
            if i == 0 {
                // Active running thread under proj-extra-00 with searchable title.
                let lid = LaneId::from("th_extra_running");
                app.session.store.threads.insert(
                    lid.clone(),
                    ThreadView {
                        relation: None,
                        parent_lane: None,
                        parent_run: None,
                        children_summary: None,
                        last_run_status: None,
                        delegate_status: None,
                        delegate_agent: None,
                        id: lid,
                        kind: ThreadKind::General,
                        domain: Domain::Work,
                        title: Some("排查支付回调超时".to_owned()),
                        project_id: Some(pid),
                        role: RoleName::Main,
                        agent_override: None,
                        status: ThreadStatus::Running,
                        pinned: false,
                        created_at: 1_765_000_000_000,
                        last_item_at: Some(1_765_000_100_000),
                        task_id: None,
                        workdir: None,
                        current_run: Some(RunId::from("run_live_1")),
                        queued_inputs: 0,
                        context_used: None,
                        context_size: None,
                        available_commands: vec![],
                        queue_paused: false,
                        session_ref: None,
                        session_node: None,
                        session_agent: None,
                        resolved_cwd: None,
                    },
                );
            }
        }

        // Group `proj-harbor-roster` into "基础设施".
        assert!(app.set_project_group(
            ProjectId::from("proj-harbor-roster"),
            Some("基础设施".to_owned())
        ));

        // 1. Grouping order: named groups sorted alphabetically, "未分组" always last.
        let grouped = app.grouped_projects();
        let group_names: Vec<&str> = grouped.iter().map(|(g, _)| g.as_str()).collect();
        assert_eq!(
            group_names,
            vec!["基础设施", "客户交付", UNGROUPED_PROJECT_LABEL]
        );
        let total_grouped: usize = grouped.iter().map(|(_, ps)| ps.len()).sum();
        assert_eq!(total_grouped, 12);

        // 2. Sidebar keyword filter matches group name, project name, AND child thread title (case-insensitive).
        app.set_sidebar_filter("支付回调");
        let by_thread = app.grouped_projects();
        assert_eq!(by_thread.len(), 1);
        assert_eq!(by_thread[0].0, "客户交付");
        assert_eq!(by_thread[0].1.len(), 1);
        assert_eq!(by_thread[0].1[0].id, ProjectId::from("proj-extra-00"));

        app.set_sidebar_filter("客户交付");
        let by_group = app.grouped_projects();
        assert_eq!(by_group.len(), 1);
        assert_eq!(by_group[0].0, "客户交付");
        assert_eq!(by_group[0].1.len(), 4);

        // 3. `sidebar_active_only` retains only projects with running/review threads or pending outbox/waiting.
        app.set_sidebar_filter("");
        app.toggle_sidebar_active_only();
        assert!(app.sidebar_active_only);
        let active_ids: Vec<ProjectId> = app
            .grouped_projects()
            .into_iter()
            .flat_map(|(_, ps)| ps)
            .map(|p| p.id.clone())
            .collect();
        assert!(active_ids.contains(&ProjectId::from("proj-harbor-roster")));
        assert!(active_ids.contains(&ProjectId::from("proj-extra-00")));
        assert!(!active_ids.contains(&ProjectId::from("proj-ops-handbook")));

        // 3b. Pinning an inactive project hoists it into `已置顶` at the top and keeps it
        //     visible even while `sidebar_active_only` is enabled; unpinning restores its group.
        let calm_pid = ProjectId::from("proj-ops-handbook");
        assert!(app.set_project_group(calm_pid.clone(), Some("运维知识".to_owned())));
        assert!(app.set_project_pinned(calm_pid.clone(), true));
        let pinned_groups = app.grouped_projects();
        assert_eq!(pinned_groups[0].0, PINNED_PROJECT_LABEL);
        assert!(pinned_groups[0].1.iter().any(|p| p.id == calm_pid));
        assert_eq!(
            app.session.store.projects[&calm_pid].group.as_deref(),
            Some("运维知识"),
            "pinning must preserve the project's original group"
        );
        // Unpinning returns it to `运维知识` and hides it again under `sidebar_active_only`.
        assert!(app.set_project_pinned(calm_pid.clone(), false));
        let after_unpin_active: Vec<ProjectId> = app
            .grouped_projects()
            .into_iter()
            .flat_map(|(_, ps)| ps)
            .map(|p| p.id.clone())
            .collect();
        assert!(!after_unpin_active.contains(&calm_pid));
        assert!(app.set_project_group(calm_pid, None));
        app.toggle_sidebar_active_only();

        // 4. Independent UI toggles (theme, collapse, multi-project expand, >4 thread fold, popover).
        assert!(!app.theme_dark);
        app.toggle_theme();
        assert!(app.theme_dark);
        app.toggle_group_collapsed("客户交付");
        assert!(app.collapsed_groups.contains("客户交付"));
        app.toggle_group_collapsed("客户交付");
        assert!(!app.collapsed_groups.contains("客户交付"));

        app.toggle_project_expanded(ProjectId::from("proj-harbor-roster"));
        app.toggle_project_expanded(ProjectId::from("proj-ops-handbook"));
        assert_eq!(app.expanded_projects.len(), 2);

        app.toggle_show_all_threads(ProjectId::from("proj-harbor-roster"));
        assert!(
            app.show_all_threads
                .contains(&ProjectId::from("proj-harbor-roster"))
        );

        app.toggle_running_popover();
        assert!(app.running_popover_open);

        // System failures and unconfirmed patrol text do not signal business blockers.
        app.set_today_board_tab(TodayProjectTab::Attention);
        let attention_ids: Vec<ProjectId> = app
            .today_board_projects()
            .into_iter()
            .map(|p| p.id.clone())
            .collect();
        assert!(attention_ids.contains(&ProjectId::from("proj-harbor-roster")));
        assert!(attention_ids.contains(&ProjectId::from("proj-extra-00")));
        assert!(!attention_ids.contains(&ProjectId::from("proj-extra-01")));
        assert!(!attention_ids.contains(&ProjectId::from("proj-extra-02")));
        assert!(!attention_ids.contains(&ProjectId::from("proj-ops-handbook")));
        assert!(!attention_ids.contains(&ProjectId::from("proj-extra-03")));

        app.set_today_board_tab(TodayProjectTab::All);
        assert_eq!(app.today_board_projects().len(), 12);
        app.set_today_board_tab(TodayProjectTab::ByGroup);
        assert_eq!(app.today_board_projects().len(), 12);

        // 6. `running_and_review_threads`: running thread comes first, followed by pending-review thread.
        let active_threads = app.running_and_review_threads();
        let active_lanes: Vec<&str> = active_threads.iter().map(|t| t.id.0.as_str()).collect();
        assert_eq!(active_lanes, vec!["th_extra_running", "th_harbor_api"]);

        // 7. `command_palette_results`: includes fixed entries (`今日`, `主对话`, `席位与连接`),
        //    all projects, all threads, and all waiting items.
        app.open_command_palette();
        assert!(app.command_palette_open);
        let all_palette = app.command_palette_results();
        assert!(all_palette.iter().any(|p| p.title == "今日"));
        assert!(all_palette.iter().any(|p| p.title == "主对话"));
        assert!(all_palette.iter().any(|p| p.title == "席位与连接"));
        assert!(all_palette.iter().any(|p| p.category == "项目"));
        assert!(all_palette.iter().any(|p| p.category == "线程"));
        assert!(all_palette.iter().any(|p| p.category == "待定夺"));

        app.set_command_palette_query("支付回调");
        let filtered_palette = app.command_palette_results();
        assert_eq!(filtered_palette.len(), 1);
        assert_eq!(
            filtered_palette[0].target,
            PaletteTarget::Thread(LaneId::from("th_extra_running"))
        );
        let target = filtered_palette[0].target.clone();
        app.select_palette_item(target);
        assert!(!app.command_palette_open);
        assert!(app.command_palette_query.is_empty());
        assert_eq!(app.active_lane, LaneId::from("th_extra_running"));

        // 8. Single-slot in-place toast replacement & dismiss.
        let id1 = app.push_toast("第一条提示", ToastTone::Neutral);
        let id2 = app.push_toast("第二条替换提示", ToastTone::Positive);
        assert!(id2 > id1);
        assert_eq!(
            app.toast,
            Some(ToastNotice {
                id: id2,
                text: "第二条替换提示".to_owned(),
                tone: ToastTone::Positive,
                expires_at: app.toast.as_ref().and_then(|t| t.expires_at),
            })
        );
        // Toasts are transient: they never leak into the persistent notice bar, and expire.
        assert!(app.notice.as_deref() != Some("第二条替换提示"));
        let at = app.toast.as_ref().and_then(|t| t.expires_at).expect("ttl");
        assert!(!app.expire_toast_at(at - 1));
        assert!(app.toast.is_some());
        assert!(app.expire_toast_at(at));
        assert!(app.toast.is_none());
        app.push_toast("失败提示", ToastTone::Danger);
        let danger = app.toast.as_ref().and_then(|t| t.expires_at).expect("ttl");
        assert!(!app.expire_toast_at(danger - TOAST_DANGER_TTL_MS + TOAST_TTL_MS));
        assert!(app.toast.is_some());
        app.dismiss_toast();
        assert!(app.toast.is_none());

        // 9. Pure in-memory UI fields must NEVER pollute `cache.json` (`HubCacheSnapshot`).
        app.session.persist_cache();
        let hub_id = app.session.store.hub_id.clone();
        let raw_cache = std::fs::read_to_string(cache.cache_path(&hub_id).expect("path"))
            .expect("read cache.json");
        for forbidden in [
            "theme_dark",
            "sidebar_filter",
            "collapsed_groups",
            "expanded_projects",
            "command_palette",
            "today_board_tab",
            "inspector",
            "prompt_queues",
            "transcript_find",
            "shortcuts_sheet",
            "composer_history",
        ] {
            assert!(
                !raw_cache.contains(forbidden),
                "cache.json must stay clean of in-memory UI state `{forbidden}`"
            );
        }
    }

    #[test]
    fn outbox_ai_revise_updates_buffer_version_approval_and_protects_unsaved_manual_edits() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            // 1. Unsaved manual edits MUST block AI revise without discarding manual text.
            let manual_edit = "我手工改过的草稿内容，绝对不能丢失。".to_owned();
            app.set_outbox_draft(ob_id.clone(), manual_edit.clone());
            app.set_outbox_ai_instruction(ob_id.clone(), "语气更委婉一点".to_owned());
            assert!(!app.revise_outbox_with_ai(ob_id.clone(), "语气更委婉一点".to_owned()));
            assert_eq!(app.outbox_draft_text(&ob_id), manual_edit);
            assert_eq!(
                app.outbox_ai_instructions.get(&ob_id).map(String::as_str),
                Some("语气更委婉一点")
            );
            assert!(!app.outbox_ai_pending.contains(&ob_id));
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 1);
            assert_eq!(app.toast.as_ref().map(|t| t.tone), Some(ToastTone::Danger));

            // Save manual edit first -> moves to v2 cleanly.
            app.save_outbox_edit(ob_id.clone());
            flush_split_events(&mut app);
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
            assert!(!app.outbox_has_unsaved_edits(&ob_id));

            // 2. Empty instruction is rejected cleanly.
            assert!(!app.revise_outbox_with_ai(ob_id.clone(), "   ".to_owned()));
            assert!(!app.outbox_ai_pending.contains(&ob_id));

            // 3. Deferred AI revise marks `outbox_ai_pending`, then updates draft buffer & approval on reply.
            app.session.transport.expect_fake().set_deferred(true);
            assert!(app.revise_outbox_with_ai(ob_id.clone(), "语气更委婉一点".to_owned()));
            assert!(app.outbox_ai_pending.contains(&ob_id));
            // Duplicate click while pending is ignored.
            assert!(!app.revise_outbox_with_ai(ob_id.clone(), "再改一遍".to_owned()));

            app.session.transport.expect_fake().deliver_all();
            app.poll_events();
            flush_split_events(&mut app);
            assert!(!app.outbox_ai_pending.contains(&ob_id));
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
            assert_eq!(app.outbox_drafts[&ob_id].base_version, 3);
            assert_eq!(
                app.outbox_draft_text(&ob_id),
                app.session.store.outbox[&ob_id].text
            );
            assert!(
                app.outbox_draft_text(&ob_id)
                    .contains("我手工改过的草稿内容")
            );
            assert!(app.outbox_draft_text(&ob_id).contains("随时沟通"));
            assert_eq!(app.viewed_approvals[&appr_id].version, 3);
            assert!(!app.outbox_ai_instructions.contains_key(&ob_id));
            assert_eq!(
                app.toast.as_ref().map(|t| t.tone),
                Some(ToastTone::Positive)
            );
        }
    }

    #[test]
    fn project_group_set_updates_store_via_write_queue_and_clears_to_ungrouped() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-ops-handbook");
        assert_eq!(app.session.store.projects[&pid].group, None);

        // Deferred delivery verifies `ProjectGroupSet` flows through `WriteQueue`.
        app.session.transport.expect_fake().set_deferred(true);
        assert!(app.set_project_group(pid.clone(), Some("  知识运维  ".to_owned())));
        assert_eq!(app.session.write_queue.active_count(), 1);
        app.session.transport.expect_fake().deliver_all();
        app.poll_events();
        assert_eq!(app.session.write_queue.active_count(), 0);
        assert_eq!(
            app.session.store.projects[&pid].group.as_deref(),
            Some("知识运维")
        );
        assert_eq!(
            app.toast.as_ref().map(|t| t.tone),
            Some(ToastTone::Positive)
        );
        assert!(
            app.grouped_projects()
                .iter()
                .any(|(g, ps)| { g == "知识运维" && ps.iter().any(|p| p.id == pid) })
        );

        // Clearing group returns project to "未分组".
        app.session.transport.expect_fake().set_deferred(false);
        assert!(app.set_project_group(pid.clone(), None));
        assert_eq!(app.session.store.projects[&pid].group, None);
        assert!(
            app.grouped_projects()
                .iter()
                .any(|(g, ps)| { g == UNGROUPED_PROJECT_LABEL && ps.iter().any(|p| p.id == pid) })
        );
    }

    #[test]
    fn pending_one_click_intent_round_trips() {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        app.session.on_disconnected("offline");
        let outbox_id = OutboxId::from("ob_demo");
        let approval_id = ApprovalId::from("appr_demo");
        let version = app
            .session
            .store
            .outbox
            .get(&outbox_id)
            .map(|outbox| outbox.draft_version)
            .unwrap_or(1);
        let hash = app
            .session
            .store
            .outbox
            .get(&outbox_id)
            .map(|outbox| outbox.content_hash.clone())
            .unwrap_or_else(|| "a".repeat(64));
        app.session.set_pending_actions(vec![PendingActionSnapshot {
            op_id: "op_demo_pending".to_owned(),
            kind: PendingActionKind::OneClickSend {
                outbox_id,
                draft_version: version,
                content_hash: hash.clone(),
                approval_id,
            },
            created_at: 1_000,
        }]);
        app.session.persist_cache();
        let restored = cache.load(&app.session.store.hub_id).expect("cache").expect("snapshot");
        assert_eq!(restored.pending_actions.len(), 1);
        assert_eq!(restored.pending_actions[0].kind, PendingActionKind::OneClickSend {
            outbox_id: OutboxId::from("ob_demo"),
            draft_version: version,
            content_hash: hash,
            approval_id: ApprovalId::from("appr_demo"),
        });
    }

    #[test]
    fn restored_one_click_intent_with_changed_hash_becomes_visible_conflict() {
        let mut app = DesktopAppState::new_connected_demo();
        let outbox_id = OutboxId::from("ob_harbor_vendor_2");
        let approval_id = ApprovalId::from("ap_send_vendor");
        let draft_version = app.session.store.outbox[&outbox_id].draft_version;
        let original_hash = app.session.store.outbox[&outbox_id].content_hash.clone();
        app.session.transport.expect_fake().set_deferred(true);
        let op_id = app
            .session
            .send_command(Command::OutboxPreflight {
                outbox: outbox_id.clone(),
                draft_version,
            })
            .expect("queue preflight");
        app.session.set_pending_actions(vec![PendingActionSnapshot {
            op_id: op_id.0.clone(),
            kind: PendingActionKind::OneClickSend {
                outbox_id: outbox_id.clone(),
                draft_version,
                content_hash: original_hash,
                approval_id,
            },
            created_at: 1_000,
        }]);
        app.session.store.outbox.get_mut(&outbox_id).unwrap().content_hash =
            "f".repeat(64);

        app.restore_pending_action_intents();

        assert!(matches!(
            app.session.write_queue.entries()[0].status,
            QueuedWriteStatus::Failed { .. }
        ));
        assert_eq!(
            app.notice.as_deref(),
            Some("待续传操作已失效，请核对最新版后重新确认")
        );
        assert!(app.pending_actions.is_empty());
    }

    #[test]
    fn one_click_send_outbox_chains_preflight_and_approve_and_blocks_unsafe_or_failed_drafts() {
        use ut_protocol::api::views::FeishuCardSpec;

        // 1. Unpreflighted outbox -> one click chains OutboxPreflight -> ApprovalDecide(Approve)
        //    in immediate, deferred, AND split-batch modes!
        for (deferred, split) in [(false, false), (true, false), (true, true)] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            app.session.transport.expect_fake().set_deferred(deferred);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");
            assert!(app.session.store.outbox[&ob_id].preflight.is_none());

            assert!(app.one_click_send_outbox(ob_id.clone()));
            if deferred {
                // Step 1: deliver OutboxPreflight -> auto-chains ApprovalDecide.
                assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
                app.poll_events();
                flush_split_events(&mut app);
                // Step 2: deliver the chained ApprovalDecide.
                assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
                app.poll_events();
                flush_split_events(&mut app);
            }
            assert!(
                app.session.store.outbox[&ob_id]
                    .preflight
                    .as_ref()
                    .is_some_and(|p| p.ok)
            );
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Approved
            );
        }

        // 2. Already-preflighted outbox -> approves directly without re-running preflight.
        {
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_team_1");
            let appr_id = ApprovalId::from("ap_send_team");
            app.run_outbox_preflight(ob_id.clone());
            assert!(
                app.session.store.outbox[&ob_id]
                    .preflight
                    .as_ref()
                    .is_some_and(|p| p.ok)
            );
            app.session.transport.expect_fake().set_deferred(true);
            assert!(app.one_click_send_outbox(ob_id.clone()));
            // Exactly 1 outbound command (ApprovalDecide directly, no redundant OutboxPreflight).
            assert_eq!(
                app.session.transport.expect_fake().pending_outbound_count(),
                1
            );
            app.session.transport.expect_fake().deliver_all();
            app.poll_events();
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Approved
            );
        }

        // 3. Unsaved manual edits -> saves via OutboxEdit first and stops to prompt review.
        {
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            app.set_outbox_draft(ob_id.clone(), "手动修订后的邮件正文。".to_owned());
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
            assert!(!app.outbox_has_unsaved_edits(&ob_id));
            // Clicking a second time now sends v2 cleanly!
            assert!(app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
        }

        // 4. Local defensive blocks: hash mismatch, empty body, internal ID, non-Feishu feishu_card.
        {
            // 4a. Hash mismatch
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            app.session
                .store
                .outbox
                .get_mut(&ob_id)
                .unwrap()
                .content_hash = "0".repeat(64);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
            assert!(
                app.toast
                    .as_ref()
                    .is_some_and(|t| t.tone == ToastTone::Danger && t.text.contains("哈希锁"))
            );

            // 4b. Unresolved internal ID (`ou_` / `oc_` / `om_`)
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_team_1");
            {
                let ob = app.session.store.outbox.get_mut(&ob_id).unwrap();
                ob.text = "请找 ou_fake_alex 确认".to_owned();
                ob.content_hash = compute_outbox_hash(
                    ob.identity,
                    ob.channel,
                    &ob.target.display,
                    &ob.meta,
                    &ob.text,
                );
            }
            app.sync_outbox_to_latest(&ob_id);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert!(
                app.toast
                    .as_ref()
                    .is_some_and(|t| t.tone == ToastTone::Danger && t.text.contains("内部 ID"))
            );

            // 4c. Non-Feishu channel with `feishu_card`
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2"); // Email
            {
                let ob = app.session.store.outbox.get_mut(&ob_id).unwrap();
                ob.meta.feishu_card = Some(Box::new(FeishuCardSpec {
                    header: "不应发到邮件的卡片".to_owned(),
                    ..Default::default()
                }));
                ob.content_hash = compute_outbox_hash(
                    ob.identity,
                    ob.channel,
                    &ob.target.display,
                    &ob.meta,
                    &ob.text,
                );
            }
            app.sync_outbox_to_latest(&ob_id);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert!(
                app.toast
                    .as_ref()
                    .is_some_and(|t| t.tone == ToastTone::Danger && t.text.contains("feishu_card"))
            );

            // 4d. Server preflight returns `ok == false` -> blocks auto-approve and surfaces failed checks.
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");
            // Corrupt hub-side hash (client store still holds valid v2 hash) so hub preflight fails.
            app.session
                .transport
                .expect_fake()
                .hub
                .outbox
                .get_mut(&ob_id)
                .unwrap()
                .content_hash = "f".repeat(64);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Pending
            );
            assert!(app.toast.as_ref().is_some_and(|t| {
                t.tone == ToastTone::Danger && t.text.contains("预检未通过，已阻断发出")
            }));
        }
    }

    #[test]
    fn designme_queue_diff_sources_and_two_stage_escape_are_deterministic() {
        let mut app = DesktopAppState::new_connected_demo();
        let groups = app.approval_queue_groups();
        assert!(groups.iter().any(|g| g.id == "needs-you" && g.count > 0));
        assert!(!groups.iter().any(|g| g.id == "done"));
        assert!(!groups.iter().any(|g| g.count == 0));

        let id = OutboxId::from("ob_harbor_vendor_2");
        app.set_ai_hunks(id.clone(), "第一段\n\n旧第二段", "第一段\n\n新第二段");
        assert_eq!(app.remaining_ai_hunks(&id), 1);
        assert!(app.decide_ai_hunk(&id, 1, true));
        assert_eq!(app.remaining_ai_hunks(&id), 0);
        assert!(app.save_reviewed_ai_hunks(id.clone()));
        assert!(app.outbox_has_unsaved_edits(&id) || app.session.store.outbox[&id].draft_version > 1);

        let project = ProjectId::from("proj-harbor-roster");
        assert!(app.source_stack_for_project(&project).len() >= 3);
        app.set_source_filter(SourceFilter::Messages);
        assert!(app.filtered_source_stack_for_project(&project).iter().all(|s| s.kind.contains("feishu") || s.kind.contains("chat")));

        app.open_command_palette();
        app.set_command_palette_query("项目");
        assert!(app.escape_command_palette());
        assert!(app.command_palette_open && app.command_palette_query.is_empty());
        assert!(app.escape_command_palette());
        assert!(!app.command_palette_open);
    }

    #[test]
    fn approval_queue_groups_includes_not_installed_and_review_verdict() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session.store.waiting.clear();
        app.session.store.outbox.clear();
        app.session.store.waiting.insert(
            "delivery:1".into(),
            WaitingView {
                id: "delivery:1".into(),
                kind: WaitingKind::NotInstalled,
                title: "新版本待安装".into(),
                target: ut_protocol::api::views::EntityRef {
                    entity: ut_protocol::api::views::EntityKind::Waiting,
                    id: "1".into(),
                },
                lane: None,
                project_id: None,
                since: 100,
                rank: 35,
                due_at: None,
                silent_consent: false,
                suggested_project: None,
                detail: None,
                source_path: None,
                snoozed_until: None,
                snooze_options: Vec::new(),
            },
        );
        app.session.store.waiting.insert(
            "rev:1".into(),
            WaitingView {
                id: "rev:1".into(),
                kind: WaitingKind::ReviewVerdict,
                title: "待复核结论".into(),
                target: ut_protocol::api::views::EntityRef {
                    entity: ut_protocol::api::views::EntityKind::Approval,
                    id: "ap_rev".into(),
                },
                lane: None,
                project_id: None,
                since: 200,
                rank: 40,
                due_at: None,
                silent_consent: false,
                suggested_project: None,
                detail: None,
                source_path: None,
                snoozed_until: None,
                snooze_options: Vec::new(),
            },
        );
        assert_eq!(app.waiting_count(), 2);
        let groups = app.approval_queue_groups();
        let needs_you = groups
            .iter()
            .find(|g| g.id == "needs-you")
            .expect("needs-you group must be present when NotInstalled/ReviewVerdict exist");
        assert_eq!(needs_you.count, 2);
    }

    // ------------------------------------------------------------ Direction A v8 folio (PR #412 APIs)

    #[test]
    fn bootstrap_loads_briefing_unassigned_events_and_kb_overview() {
        let app = DesktopAppState::new_connected_demo();
        let briefing = app.today_briefing.as_ref().expect("demo briefing");
        assert_eq!(briefing.must_reply_count, 2);
        assert!(briefing.whisper.is_some());
        assert_eq!(app.unassigned_events.len(), 2);
        assert!(app.unassigned_events.iter().all(|e| e.project_id.is_none()));
        // Newest first, as the hub orders them.
        assert_eq!(app.unassigned_events[0].id, "ev_misc_supplier_call");
        let kb = app.kb_overview.as_ref().expect("kb overview");
        assert_eq!(kb.engine, "native_ut_kb");
        assert!(kb.documents > 0);
    }

    #[test]
    fn dossier_loads_timeline_groups_days_and_filters() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        app.open_project(pid.clone(), ProjectMode::Dossier);
        assert_eq!(
            app.route,
            DesktopRoute::Project {
                project_id: pid.clone(),
                mode: ProjectMode::Dossier
            }
        );
        assert_eq!(app.events_for_project(&pid).len(), 6);

        let groups = app.timeline_day_groups(&pid);
        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels[0], "今天");
        assert_eq!(labels[1], "昨天");
        assert!(labels[2].starts_with("20") && labels[2].len() == 10, "{labels:?}");
        assert_eq!(groups[0].events.len(), 3);

        app.set_timeline_filter(ProjectTimelineFilter::Blockers);
        let blockers: Vec<_> = app
            .timeline_day_groups(&pid)
            .into_iter()
            .flat_map(|g| g.events)
            .collect();
        assert_eq!(blockers.len(), 1);
        assert_eq!(blockers[0].category, ProjectEventCategory::Blocker);

        app.set_timeline_filter(ProjectTimelineFilter::DecisionsAndProgress);
        assert!(
            app.timeline_day_groups(&pid)
                .into_iter()
                .flat_map(|g| g.events)
                .all(|e| matches!(
                    e.category,
                    ProjectEventCategory::Decision | ProjectEventCategory::Progress
                ))
        );
    }

    #[test]
    fn day_labels_and_civil_dates_are_correct() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_428), (2025, 12, 6));
        assert_eq!(format_day_label(20_428, 20_428), "今天");
        assert_eq!(format_day_label(20_427, 20_428), "昨天");
        assert_eq!(format_day_label(20_426, 20_428), "2025-12-04");
        // 2025-12-06T05:46:40Z is 13:46 at UTC+8.
        assert_eq!(format_clock(1_765_000_000_000, 480), "13:46");
        assert_eq!(local_day(1_765_000_000_000, 480), 20_428);
    }

    #[test]
    fn project_definition_note_and_misc_assign_round_trip() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-ops-handbook");
        app.open_project(pid.clone(), ProjectMode::Dossier);

        assert!(app.save_project_definition(pid.clone(), "  新的项目定义：手册与发布。 ".to_owned()));
        assert_eq!(
            app.session.store.projects[&pid].summary.as_deref(),
            Some("新的项目定义：手册与发布。")
        );

        let before = app.events_for_project(&pid).len();
        let before_today = *app.session.store.projects[&pid].activity_7d.last().unwrap();
        assert!(app.add_project_note(
            pid.clone(),
            "决定：手册改为双周巡检".to_owned(),
            ProjectEventCategory::Decision
        ));
        let events = app.events_for_project(&pid);
        assert_eq!(events.len(), before + 1);
        assert_eq!(events[0].title, "决定：手册改为双周巡检");
        assert_eq!(events[0].category, ProjectEventCategory::Decision);
        assert_eq!(
            *app.session.store.projects[&pid].activity_7d.last().unwrap(),
            before_today + 1
        );
        assert!(!app.add_project_note(pid.clone(), "   ".to_owned(), ProjectEventCategory::Note));

        assert!(app.assign_misc_event("ev_misc_badge_renewal".to_owned(), pid.clone()));
        assert_eq!(app.unassigned_events.len(), 1);
        assert!(
            app.events_for_project(&pid)
                .iter()
                .any(|e| e.id == "ev_misc_badge_renewal")
        );

        // Unknown event surfaces a danger toast instead of failing silently.
        app.assign_misc_event("ev_missing".to_owned(), pid);
        poll_until_idle(&mut app);
        assert!(app.toast.as_ref().is_some_and(|t| t.tone == ToastTone::Danger));

        // Remaining unassigned event can be dismissed as belonging to no project; closes its
        // inspector card and removes it from `unassigned_events`.
        let remaining = app.unassigned_events[0].clone();
        app.open_event_inspector(remaining.clone());
        assert!(app.dismiss_misc_event(remaining.id.clone()));
        poll_until_idle(&mut app);
        assert!(app.unassigned_events.is_empty());
        assert!(app.inspector.is_none());
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|t| t.tone == ToastTone::Positive && t.text.contains("不归项"))
        );
    }

    fn poll_until_idle(app: &mut DesktopAppState) {
        for _ in 0..8 {
            if !app.poll_events() {
                break;
            }
        }
    }

    #[test]
    fn briefing_refresh_regenerates_and_clears_flag() {
        let mut app = DesktopAppState::new_connected_demo();
        let before = app.today_briefing.clone().expect("briefing");
        assert!(app.refresh_briefing());
        poll_until_idle(&mut app);
        assert!(!app.briefing_refreshing);
        let after = app.today_briefing.clone().expect("briefing");
        assert!(after.generated_at > before.generated_at);
        assert_ne!(after.verdict, before.verdict);
        assert!(app.toast.as_ref().is_some_and(|t| t.text == "早报已刷新"));
    }

    #[test]
    fn command_palette_searches_kb_and_opens_hit_in_inspector() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_command_palette();
        app.set_command_palette_query("排");
        assert!(app.kb_search_reply.is_none() && !app.kb_search_loading);

        app.set_command_palette_query("排班 规则");
        let reply = app.kb_search_reply.clone().expect("kb reply");
        assert_eq!(reply.hits.len(), 1);
        assert_eq!(reply.hits[0].artifact_id, "kb_doc_shift_rules");

        let hit = reply.hits[0].clone();
        app.select_palette_item(PaletteTarget::KbHit(hit.clone()));
        assert!(!app.command_palette_open);
        assert!(app.kb_search_reply.is_none());
        assert_eq!(app.inspector, Some(InspectorState::KbHit(hit)));
    }

    #[test]
    fn stale_kb_search_reply_is_dropped() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session.transport.expect_fake().set_deferred(true);
        app.set_command_palette_query("排班");
        app.set_command_palette_query("值班");
        assert!(app.kb_search_loading);
        app.session.transport.expect_fake().set_deferred(false);
        app.session.transport.expect_fake().deliver_all();
        poll_until_idle(&mut app);
        assert_eq!(app.kb_search_query, "值班");
        let reply = app.kb_search_reply.as_ref().expect("reply");
        assert!(reply.hits.iter().all(|h| h.artifact_id == "kb_doc_oncall_handover"));
    }

    #[test]
    fn today_tabs_count_and_open_event_in_inspector() {
        let mut app = DesktopAppState::new_connected_demo();
        assert_eq!(app.today_tab_count(TodayProjectTab::All), Some(2));
        assert_eq!(app.today_tab_count(TodayProjectTab::ByGroup), None);
        assert_eq!(app.today_tab_count(TodayProjectTab::ActiveToday), Some(2));
        let ev = app.unassigned_events[0].clone();
        app.open_event_inspector(ev.clone());
        assert_eq!(app.inspector, Some(InspectorState::Event(ev.clone())));
        assert!(event_follow_up_prompt(&ev).contains("月底对账"));
    }

    #[test]
    fn palette_keyboard_selection_wraps_and_enter_opens_highlighted_row() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_command_palette();
        app.set_command_palette_query("排班 规则");
        poll_until_idle(&mut app);
        let targets = app.palette_targets();
        assert!(
            targets.iter().any(|t| matches!(t, PaletteTarget::KbHit(_))),
            "KB hits join the keyboard order: {targets:?}"
        );
        let n = targets.len();
        assert_eq!(app.palette_selected_index(), Some(0));
        app.move_palette_selection(-1);
        assert_eq!(app.palette_selected_index(), Some(n - 1), "↑ wraps to last");
        app.move_palette_selection(1);
        assert_eq!(app.palette_selected_index(), Some(0), "↓ wraps to first");

        // A new query resets the highlight; Enter opens the highlighted row.
        app.set_command_palette_query("主对话");
        assert_eq!(app.command_palette_selected, 0);
        let first = app.palette_targets()[0].clone();
        assert_eq!(first, PaletteTarget::MainChat);
        assert!(app.activate_palette_selection());
        assert!(!app.command_palette_open);
        assert_eq!(app.route, DesktopRoute::MainChat);

        app.open_command_palette();
        app.set_command_palette_query("绝对不存在的条目zz");
        poll_until_idle(&mut app);
        assert!(app.palette_targets().is_empty());
        assert!(!app.activate_palette_selection());
    }

    #[test]
    fn active_lane_diffs_fall_back_to_tool_edit_diffs_on_the_timeline() {
        use ut_protocol::api::views::{
            DiffFileStat, DiffPayload, ItemKind, ItemStatus, TimelineItem, ToolCallView,
        };
        let mut app = DesktopAppState::new_connected_demo();
        let lane = LaneId::from("th_diff_fallback");
        app.active_lane = lane.clone();
        assert!(app.active_lane_diffs().is_empty());
        let edit = |id: &str, ts: i64, unified: &str| TimelineItem {
            id: ItemId(id.into()),
            lane: lane.clone(),
            run_id: None,
            kind: ItemKind::Tool,
            status: ItemStatus::Done,
            ts,
            ended_at: None,
            author: None,
            text: None,
            truncated: false,
            tool: Some(ToolCallView {
                title: "编辑".into(),
                kind: Some("edit".into()),
                input_summary: None,
                output_summary: None,
                locations: Vec::new(),
                diff: Some(DiffPayload {
                    files: vec![DiffFileStat {
                        path: "src/shift.rs".into(),
                        added: 1,
                        removed: 1,
                    }],
                    unified: Some(unified.into()),
                    blob: None,
                }),
            }),
            origin: None,
            input: None,
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        };
        app.session.store.items_by_lane.insert(
            lane.clone(),
            vec![
                edit("2", 2, "+++ b/src/shift.rs\n-b\n+c\n"),
                edit("1", 1, "+++ b/src/shift.rs\n-a\n+b\n"),
            ],
        );
        let diffs = app.active_lane_diffs();
        assert_eq!(diffs.len(), 1, "one entry per path: {diffs:?}");
        assert_eq!(diffs[0].path, "src/shift.rs");
        assert_eq!((diffs[0].added, diffs[0].removed), (2, 2));
        assert!(diffs[0].new_text.starts_with('b') && diffs[0].new_text.ends_with('c'));

        // A non-empty hub `Query::Diff` reply wins.
        app.session.store.diffs_by_lane.insert(
            lane,
            DiffPayload {
                files: vec![DiffFileStat {
                    path: "README.md".into(),
                    added: 3,
                    removed: 0,
                }],
                unified: None,
                blob: None,
            },
        );
        assert_eq!(app.active_lane_diffs()[0].path, "README.md");
    }

    #[test]
    fn event_labels_read_as_words_and_never_repeat() {
        let mut ev = ProjectEventView {
            can_reassign: false,
            id: "event:7".into(),
            project_id: None,
            category: ProjectEventCategory::Patrol,
            title: "项目巡检".into(),
            summary: "巡检状态：进行中".into(),
            source: "patrol".into(),
            occurred_at: 0,
            thread_id: None,
            outbox_id: None,
            quote: None,
            source_path: None,
            source_url: None,
        };
        assert_eq!(event_kind_label(&ev), "巡检", "no `巡检 · patrol`");
        ev.source = "feishu".into();
        assert_eq!(event_kind_label(&ev), "巡检 · 飞书");
        assert_eq!(format_event_source("outbox"), "外发");
        assert_eq!(format_event_source("owner"), "我记录");
        assert_eq!(format_event_source("email"), "邮件");

        // Ledger events: title is the summary's prefix → headline is its first clause, and the
        // summary is shown once.
        ev.title = "供应商来电确认对账口径，月底前需要回复".into();
        ev.summary = "供应商来电确认对账口径，月底前需要回复".into();
        assert_eq!(event_headline(&ev), "供应商来电确认对账口径");
        assert_eq!(event_distinct_summary(&ev), Some(ev.summary.as_str()));
        ev.title = "门禁卡续期".into();
        ev.summary = "门禁卡续期".into();
        assert_eq!(event_headline(&ev), "门禁卡续期");
        assert_eq!(event_distinct_summary(&ev), None, "identical text renders once");
        ev.title = "排班评审改期".into();
        ev.summary = "周四上午评审新版排班规则".into();
        assert_eq!(event_headline(&ev), "排班评审改期");
        assert_eq!(event_distinct_summary(&ev), Some("周四上午评审新版排班规则"));
    }

    #[test]
    fn kb_provenance_reads_as_words() {
        assert_eq!(format_kb_engine("ut_kb"), "本地知识库");
        assert_eq!(format_kb_engine("legacy_ts"), "历史知识库");
        assert_eq!(format_kb_freshness("live"), "实时");
        assert_eq!(format_kb_freshness("offline"), "离线");
        assert_eq!(format_kb_updated_at("2026-12-13T09:30:12.123Z"), "2026-12-13 09:30");
        // 2026-12-13 00:30 UTC+8, as epoch ms and as epoch seconds.
        assert_eq!(format_kb_updated_at("1797093000000"), "2026-12-13 00:30");
        assert_eq!(format_kb_updated_at("1797093000"), "2026-12-13 00:30");
        assert_eq!(format_kb_updated_at("昨天"), "昨天");
    }

    #[test]
    fn project_signal_keeps_idle_projects_dotless() {
        let app = DesktopAppState::new_connected_demo();
        let signals: Vec<ProjectSignal> = app
            .session
            .store
            .projects
            .values()
            .map(|p| app.project_signal(p))
            .collect();
        assert!(!signals.is_empty());
        let harbor = app
            .session
            .store
            .projects
            .values()
            .find(|p| p.id.0 == "proj-harbor-roster")
            .expect("demo project");
        // Pending outbox drafts wait on me: amber, not green.
        assert_eq!(app.project_signal(harbor), ProjectSignal::Attention);
        let mut idle = harbor.clone();
        idle.id = ProjectId::from("proj-idle-demo");
        idle.outbox_pending = 0;
        idle.patrol.summary = None;
        idle.patrol.status = PatrolStatus::Ok;
        idle.config.error = None;
        assert_eq!(app.project_signal(&idle), ProjectSignal::Idle);
        idle.patrol.status = PatrolStatus::Failed;
        idle.config.error = Some("格式错误".into());
        idle.patrol.summary = Some("可能存在阻塞".into());
        assert_eq!(app.project_health_label(&idle), ("暂无待办", ProjectSignal::Idle));
        assert!(!app.project_needs_attention(&idle));
    }

    #[test]
    fn seat_and_pairing_consolidate_into_canonical_settings_and_restore_route() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectMode::Dossier);
        let route = app.route.clone();
        app.open_seat_modal(SeatModalTab::Pairing);
        assert!(!app.seat_modal_open, "duplicate modal shell is retired");
        assert_eq!(app.route, DesktopRoute::Settings(SettingsSection::Pairing));
        app.set_seat_modal_tab(SeatModalTab::Rules);
        assert_eq!(app.route, DesktopRoute::Settings(SettingsSection::Rules));
        app.close_seat_modal();
        assert!(!app.seat_modal_open);
        assert_eq!(app.route, route);
    }

    #[test]
    fn agent_picker_values_round_trip_and_presets_are_unique() {
        let mut seen = BTreeSet::new();
        for preset in AGENT_PRESETS {
            assert!(seen.insert(preset.value), "duplicate {}", preset.value);
            let spec = agent_spec_from_value(preset.value);
            assert_eq!(spec.as_ref().map(|s| s.agent.0.as_str()), preset.agent);
            assert_eq!(spec.as_ref().and_then(|s| s.model.as_deref()), preset.model);
            assert_eq!(agent_spec_value(spec.as_ref()), preset.value);
        }
        assert_eq!(agent_spec_label(None), "默认");
        let opus = agent_spec_from_value("claude-agent-acp:opus");
        assert_eq!(agent_spec_label(opus.as_ref()), "claude-agent-acp · opus");
    }

    #[test]
    fn thread_agent_spec_switch_reaches_the_hub_with_its_model() {
        let mut app = DesktopAppState::new_connected_demo();
        app.select_thread(LaneId::from("th_harbor_sched"));
        app.set_active_thread_agent_spec(agent_spec_from_value("claude-agent-acp:opus"));
        let toast = app.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default();
        assert!(toast.contains("claude-agent-acp · opus"), "toast: {toast}");
    }

    #[test]
    fn dispatched_thread_titles_take_the_first_line_and_ellipsize() {
        assert_eq!(thread_title_from_prompt("  修复夜班\n第二行"), "修复夜班");
        let long = "一".repeat(40);
        let title = thread_title_from_prompt(&long);
        assert_eq!(title.chars().count(), 29);
        assert!(title.ends_with('…'));
        assert!(progress_sync_prompt("港口").contains("待批"));
    }

    #[test]
    fn project_directories_must_exist_locally_before_opening() {
        let mut app = DesktopAppState::new_connected_demo();
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().display().to_string();
        assert!(app.open_project_directory(&path, false));
        assert!(!app.open_project_directory("/definitely/not/here/ut-demo", false));
        let toast = app.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default();
        assert!(toast.contains("本机没有这个目录"), "toast: {toast}");
        assert!(!app.open_project_directory("relative/dir", false));
    }

    #[test]
    fn board_reads_latest_blocker_and_group_names() {
        let app = DesktopAppState::new_connected_demo();
        let groups = app.project_group_names();
        assert!(groups.iter().all(|g| !g.trim().is_empty()));
        let has_blocker = app
            .session
            .store
            .projects
            .keys()
            .any(|pid| app.latest_blocker_for_project(pid).is_some());
        assert!(has_blocker, "demo timelines carry at least one blocker");
    }

    #[test]
    fn resume_shows_only_for_a_cut_off_turn() {
        let mut app = DesktopAppState::new_connected_demo();
        app.select_thread(LaneId::from("th_harbor_sched"));
        assert!(!app.can_resume_active_thread(), "idle threads have nothing to resume");
        app.simulate_interrupted_turn_on_active_lane();
        assert!(app.can_resume_active_thread());
        app.resume_active_run();
        assert!(!app.can_resume_active_thread(), "running again");
        assert_eq!(
            app.active_thread().map(|t| t.status),
            Some(ThreadStatus::Running)
        );
    }

    fn user_msgs(app: &DesktopAppState, lane: &LaneId, text: &str) -> Vec<String> {
        app.session
            .store
            .items_for_lane(lane)
            .iter()
            .filter(|i| {
                i.kind == ut_protocol::api::views::ItemKind::User && i.text.as_deref() == Some(text)
            })
            .map(|i| i.id.0.clone())
            .collect()
    }

    #[test]
    fn submit_shows_the_owner_message_at_once_and_swaps_in_the_hub_entry() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = app.active_lane.clone();
        app.session.transport.expect_fake().set_deferred(true);
        app.composer.set_draft("看得到我刚说的话吗");
        app.submit_composer();
        // Before the hub has answered anything, the message is already in the timeline.
        let shown = user_msgs(&app, &lane, "看得到我刚说的话吗");
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert!(shown[0].starts_with(crate::store::OPTIMISTIC_ITEM_PREFIX));

        app.session.transport.expect_fake().deliver_all();
        app.poll_events();
        let shown = user_msgs(&app, &lane, "看得到我刚说的话吗");
        assert_eq!(shown.len(), 1, "exactly one bubble after the hub entry lands: {shown:?}");
        assert!(shown[0].starts_with("in:"), "{shown:?}");
    }

    #[test]
    fn failed_send_removes_the_bubble_and_restores_the_composer() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = app.active_lane.clone();
        app.composer.set_draft("发不出去的消息");
        // A message the composer can't send (attachment path missing) never leaves a stale bubble.
        app.composer.attachments.push(crate::workbench::AttachmentMeta {
            id: 99,
            name: "gone.bin".into(),
            mime: "application/octet-stream".into(),
            size_bytes: 3,
            bytes: Vec::new(),
            path: Some(std::path::PathBuf::from("/nonexistent/ut-test/gone.bin")),
        });
        assert!(!app.submit_composer());
        assert!(user_msgs(&app, &lane, "发不出去的消息").is_empty());
        assert!(
            !app.session
                .store
                .items_for_lane(&lane)
                .iter()
                .any(|i| i.id.0.starts_with(crate::store::OPTIMISTIC_ITEM_PREFIX))
        );
        assert_eq!(app.composer.draft, "发不出去的消息");
    }

    #[test]
    fn model_and_thinking_pickers_save_one_agent_spec() {
        let mut app = DesktopAppState::new_connected_demo();
        app.set_active_thread_model_value("claude-agent-acp:claude-opus-5-5");
        app.set_active_thread_thinking("max");
        let spec = app.active_thread_agent_override().expect("override");
        assert_eq!(spec.agent.0, "claude-agent-acp");
        assert_eq!(spec.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(spec.thinking.as_deref(), Some("max"));
        assert!(app.active_thread_thinking_levels().contains(&"max".to_owned()));

        // agy has no `max`: switching model drops a level the new model doesn't take …
        app.set_active_thread_model_value("agy:gemini-4-neon");
        let spec = app.active_thread_agent_override().expect("override");
        assert_eq!(spec.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(spec.thinking, None);
        assert!(!app.active_thread_thinking_levels().contains(&"max".to_owned()));
        // … and keeps one it does.
        app.set_active_thread_thinking("high");
        app.set_active_thread_model_value("agy:gemini-4-carbon");
        let spec = app.active_thread_agent_override().expect("override");
        assert_eq!(spec.thinking.as_deref(), Some("high"));

        // Back to the agent's default strength, then to the role default.
        app.set_active_thread_thinking(THINKING_DEFAULT);
        assert_eq!(app.active_thread_agent_override().unwrap().thinking, None);
        app.set_active_thread_model_value(AGENT_PRESET_DEFAULT);
        assert_eq!(app.active_thread_agent_override(), None);
    }

    #[test]
    fn sidebar_and_inspector_widths_clamp_and_presets_snap() {
        let mut app = DesktopAppState::new_connected_demo();
        assert_eq!(app.sidebar_width, SIDEBAR_DEFAULT_WIDTH);
        app.set_sidebar_width(120.0);
        assert_eq!(app.sidebar_width, SIDEBAR_MIN_WIDTH);
        app.set_sidebar_width(900.0);
        assert_eq!(app.sidebar_width, SIDEBAR_MAX_WIDTH);
        app.toggle_sidebar();
        assert!(app.sidebar_collapsed);
        app.toggle_sidebar();
        assert!(!app.sidebar_collapsed);
        assert_eq!(app.sidebar_width, SIDEBAR_MAX_WIDTH, "reopens at its last width");

        // Dragged `活页`: clamped to [320, 78% of the stage]; no preset shows selected.
        app.set_inspector_custom_width(100.0, 1000.0);
        assert_eq!(app.inspector_custom_width, Some(INSPECTOR_MIN_WIDTH));
        app.set_inspector_custom_width(990.0, 1000.0);
        assert_eq!(app.inspector_custom_width, Some(780.0));
        // The full-width preset is a request for the current maximum, not a sentinel that may
        // leak into layout as `f32::MAX`.
        app.set_inspector_custom_width(f32::MAX, 1000.0);
        assert_eq!(app.inspector_custom_width, Some(780.0));
        assert!(!app.inspector_preset_selected(InspectorWidthPreset::Half));
        // A preset snaps back.
        app.set_inspector_width(InspectorWidthPreset::TwoThirds);
        assert_eq!(app.inspector_custom_width, None);
        assert!(app.inspector_preset_selected(InspectorWidthPreset::TwoThirds));
    }

    // ---------------------------------------------------------------- Wave 5 composer assists

    fn last_user_text(app: &DesktopAppState, lane: &LaneId) -> Option<String> {
        app.session
            .store
            .items_for_lane(lane)
            .iter()
            .rev()
            .find(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .and_then(|i| i.text.clone())
    }

    #[test]
    fn slash_popover_inserts_skills_and_runs_session_controls_but_never_mid_ime() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectMode::Thread);
        app.select_thread(LaneId::from("th_harbor_sched"));
        assert!(app.active_skills().is_some(), "skills load on project switch");

        app.set_composer_draft("/".to_owned());
        assert!(app.slash_popover_open());
        let names: Vec<String> = app
            .slash_popover_candidates()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        // Built-ins, the agent's own commands (its `compact` folded into the built-in), skills.
        assert_eq!(
            names,
            [
                "compact",
                "handoff",
                "new",
                "stop",
                "review",
                "init",
                "roster-audit",
                "release-notes",
                "weekly-report"
            ]
        );

        // Mid-IME the keys stand down.
        app.composer.set_composition(true, "zhou");
        assert!(!app.move_slash_selection(1));
        assert!(!app.confirm_slash_selection());
        assert_eq!(app.slash_selected_index(), 0);
        app.composer.set_composition(false, "");

        app.set_composer_draft("/week".to_owned());
        assert!(app.confirm_slash_selection());
        assert_eq!(app.composer.draft, "/weekly-report ");
        assert!(!app.slash_popover_open());

        // `/compact` clears the draft and compacts (168k → a tenth).
        app.set_composer_draft("/compact".to_owned());
        assert!(app.confirm_slash_selection());
        assert_eq!(app.composer.draft, "");
        assert!(!app.assist.compacting);
        assert_eq!(app.active_thread().and_then(|t| t.context_used), Some(16_800));
        assert_eq!(app.toast.as_ref().map(|t| t.text.as_str()), Some("已压缩上下文"));

        // `/handoff` opens the sibling thread with its handoff note.
        let before = app.active_lane.clone();
        app.set_composer_draft("/handoff".to_owned());
        assert!(app.confirm_slash_selection());
        assert_ne!(app.active_lane, before);
        assert_eq!(
            app.active_thread().and_then(|t| t.title.as_deref()),
            Some("修复夜班跨日排班冲突 · 交接")
        );
        assert_eq!(
            app.toast.as_ref().map(|t| t.text.as_str()),
            Some("已交接到干净新线程")
        );

        // Esc closes it for this draft only; the button opens the full list over any text.
        app.set_composer_draft("/re".to_owned());
        assert!(app.dismiss_assist_popovers());
        assert!(!app.slash_popover_open());
        app.set_composer_draft("/rev".to_owned());
        assert!(app.slash_popover_open());
        app.set_composer_draft("请看看".to_owned());
        app.toggle_slash_popover();
        assert_eq!(app.slash_popover_query().as_deref(), Some(""));
        let weekly = app
            .slash_popover_candidates()
            .into_iter()
            .find(|c| c.name == "weekly-report")
            .unwrap();
        app.apply_slash_candidate(&weekly);
        assert_eq!(app.composer.draft, "/weekly-report 请看看");
    }

    #[test]
    fn mentions_scan_the_workspace_search_kb_and_go_out_as_reference_lines() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src/sched")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/x")).unwrap();
        std::fs::write(dir.path().join("src/sched/overnight.rs"), "fn x() {}").unwrap();
        std::fs::write(dir.path().join("node_modules/x/over.js"), "x").unwrap();
        let root = dir.path().to_string_lossy().into_owned();

        let mut app = DesktopAppState::new_connected_demo();
        let pid = app.add_project_directory(root.clone()).expect("project");
        app.open_project(pid, ProjectMode::Dossier);
        let lane = app
            .create_thread_in_active_project(Some("引用测试".to_owned()))
            .expect("thread");

        // An address is not a mention.
        app.set_composer_draft("mail ut@localhost".to_owned());
        assert!(!app.mention_popover_open());

        app.set_composer_draft("看看 @over".to_owned());
        assert!(app.mention_popover_open());
        let files = app.mention_popover_candidates();
        assert_eq!(files.len(), 1, "node_modules is skipped: {files:?}");
        assert_eq!(files[0].title, "overnight.rs");
        app.composer.set_composition(true, "x");
        assert!(!app.confirm_mention_selection());
        app.composer.set_composition(false, "");
        assert!(app.confirm_mention_selection());
        assert_eq!(app.composer.draft, "看看 ");
        assert_eq!(app.assist.mentions[0].chip_label(), "@src/sched/overnight.rs");

        // Two chars search the knowledge base too.
        app.set_composer_draft("看看 @排班".to_owned());
        let kb = app
            .mention_popover_candidates()
            .into_iter()
            .find(|c| c.section == composer_assist::MentionSection::Kb)
            .expect("a KB hit");
        app.apply_mention_candidate(kb.mention.clone());
        assert_eq!(app.assist.mentions.len(), 2);
        // Chips survive a lane switch.
        app.open_main_chat();
        assert!(app.assist.mentions.is_empty());
        app.select_thread(lane.clone());
        assert_eq!(app.assist.mentions.len(), 2);

        assert!(app.submit_composer());
        let sent = last_user_text(&app, &lane).expect("sent");
        assert!(sent.starts_with("@src/sched/overnight.rs\n[参考 KB: "), "{sent}");
        assert!(sent.ends_with("\n\n看看"), "{sent}");
        assert!(app.assist.mentions.is_empty());

        // Chips only (no text) still send.
        app.mention_file(&format!("{root}/src/sched/overnight.rs"));
        assert!(app.composer_can_submit());
        assert!(app.submit_composer());
        assert_eq!(
            last_user_text(&app, &lane).as_deref(),
            Some("@src/sched/overnight.rs")
        );
    }

    #[test]
    fn a_failed_send_puts_the_mention_chips_back() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        app.active_lane = LaneId::from("th_missing");
        app.set_composer_draft("看这份".to_owned());
        app.assist.mentions.push(composer_assist::ComposerMention::Kb {
            artifact_id: "kb_demo".to_owned(),
            title: "排班规则".to_owned(),
        });
        assert!(!app.submit_composer());
        assert_eq!(app.composer.draft, "看这份");
        assert_eq!(app.assist.mentions.len(), 1);
    }

    #[test]
    fn dossier_spawn_carries_branch_and_worktree_into_thread_create() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectMode::Dossier);
        // The demo directory is on another machine: no branches, only `当前分支`.
        assert_eq!(app.dossier_branches(), (None, Vec::new()));
        app.toggle_dossier_worktree();
        app.set_dossier_branch(Some("feat/isolated".to_owned()));
        let (branch, worktree) = app.take_dossier_thread_options();
        assert!(!app.assist.dossier_worktree, "reset once used");
        let lane = app
            .create_thread_in_active_project_with(Some("隔离".to_owned()), branch, worktree)
            .expect("created");
        let w = app.session.store.threads[&lane].workdir.clone().unwrap();
        assert_eq!((w.branch.as_deref(), w.worktree), (Some("feat/isolated"), true));
        assert_eq!(
            app.active_thread_workdir_pill().as_deref(),
            Some("⎇ feat/isolated · worktree")
        );
    }

    #[test]
    fn skills_cache_per_project_fall_back_locally_and_insert_from_settings() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        assert!(app.assist.skills.contains_key(&None));
        app.open_project(ProjectId::from("proj-ops-handbook"), ProjectMode::Dossier);
        assert!(
            app.assist
                .skills
                .contains_key(&Some(ProjectId::from("proj-ops-handbook")))
        );
        app.open_seat_modal(SeatModalTab::Skills);
        app.set_skills_filter("周报".to_owned());
        let found: Vec<String> = app.filtered_skills().into_iter().map(|s| s.name).collect();
        assert_eq!(found, ["weekly-report"]);
        app.use_skill("weekly-report");
        assert!(!app.seat_modal_open);
        assert_eq!(app.assist.dossier_draft, "/weekly-report ");
        assert!(!app.slash_popover_open(), "inserted, not reopened");

        // A hub that cannot answer: the list comes from this machine and says so.
        app.apply_skills_error(None, "unsupported");
        assert!(app.assist.skills_error.as_deref().unwrap().contains("本机"));
    }

    #[test]
    fn context_meter_and_openers_report_without_spawning() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_main_chat();
        assert_eq!(app.active_context_meter().button_label(), "上下文");
        app.select_thread(LaneId::from("th_harbor_sched"));
        let m = app.active_context_meter();
        assert_eq!((m.button_label(), m.detail()), ("ctx 84%".to_owned(), "168k / 200k".to_owned()));
        assert_eq!(m.tone, composer_assist::ContextTone::Warn);
        // The demo workdir lives elsewhere: no local directory menu.
        assert_eq!(app.active_thread_local_workdir(), None);

        let dir = TempDir::new().unwrap();
        let p = dir.path().to_string_lossy().into_owned();
        assert!(app.open_directory_in_terminal(&p, false));
        assert!(!app.open_directory_in_terminal(&format!("{p}/missing"), false));
        std::fs::write(dir.path().join("notes.md"), "# x").unwrap();
        assert!(app.open_file_in_inspector(&format!("{p}/notes.md")));
        assert!(matches!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Files))
        ));
        assert!(!app.open_file_in_inspector("no/such/file.md"));
        assert_eq!(
            app.local_file_mentions(&format!("见 {p}/notes.md 和 /nope/x.md"), 5),
            [(format!("{p}/notes.md"), format!("{p}/notes.md"))]
        );
    }

    #[test]
    fn archive_thread_hides_from_project_navigates_to_dossier_and_restores() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = LaneId::from("th_harbor_sched");
        let pid = ProjectId::from("proj-harbor-roster");
        app.select_thread(lane.clone());
        assert!(matches!(
            &app.route,
            DesktopRoute::Project { project_id, mode: ProjectMode::Thread } if project_id == &pid
        ));

        // Main thread is never archivable.
        let main = app.session.store.main_thread().unwrap().clone();
        assert!(!app.can_toggle_thread_archive(&main));
        assert!(!app.set_thread_archived(main.id, true));

        // Archive active project thread -> returns to project dossier, hides from active list,
        // still appears in archived list and ⌘K palette.
        assert!(app.set_thread_archived(lane.clone(), true));
        assert!(matches!(
            &app.route,
            DesktopRoute::Project { project_id, mode: ProjectMode::Dossier } if project_id == &pid
        ));
        assert!(
            app.session
                .store
                .threads_for_project(&pid)
                .iter()
                .all(|t| t.id != lane)
        );
        assert!(
            app.session
                .store
                .archived_threads_for_project(&pid)
                .iter()
                .any(|t| t.id == lane)
        );
        app.open_command_palette();
        assert!(app.command_palette_results().iter().any(|item| {
            item.target == PaletteTarget::Thread(lane.clone()) && item.subtitle.contains("已归档")
        }));

        // Restore thread -> returns to active list.
        assert!(app.set_thread_archived(lane.clone(), false));
        assert!(
            app.session
                .store
                .threads_for_project(&pid)
                .iter()
                .any(|t| t.id == lane && t.status == ThreadStatus::Idle)
        );
        assert!(
            app.session
                .store
                .archived_threads_for_project(&pid)
                .iter()
                .all(|t| t.id != lane)
        );
    }

    #[test]
    fn background_replies_and_completed_runs_mark_threads_unread_until_viewed() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        let sched = LaneId::from("th_harbor_sched");
        let main_lane = app
            .session
            .store
            .main_thread()
            .expect("main thread")
            .id
            .clone();

        // Initial historical threads must not start unread.
        assert_eq!(app.unread_thread_count(), 0);
        assert!(!app.is_thread_unread(&sched));
        assert!(!app.main_chat_unread());

        // User is on `今日` (not viewing any thread).
        app.open_today();

        // 1. Background project thread receives a streamed assistant reply -> becomes unread.
        let frames = app
            .session
            .transport
            .fake_mut()
            .unwrap()
            .hub
            .emit_simulated_stream(&sched, &["已完成夜班边界校验。"]);
        app.session
            .transport
            .fake_mut()
            .unwrap()
            .push_server_frames(frames);
        app.poll_events();

        assert!(app.is_thread_unread(&sched));
        assert_eq!(app.project_unread_count(&pid), 1);
        assert_eq!(app.unread_thread_count(), 1);
        assert_eq!(app.sidebar_attention_threads()[0].id, sched);
        assert!(app.project_is_active(app.session.store.projects.get(&pid).unwrap()));

        // 2. Main chat finishes a background run (Running -> Done) -> becomes unread too.
        let run_id = ut_protocol::api::types::RunId::from("run_bg_main_1");
        let now = app.session.store.main_thread().unwrap().last_item_at.unwrap_or(0) + 5_000;
        let run_running = ut_protocol::api::views::RunView {
            id: run_id.clone(),
            lane: main_lane.clone(),
            status: ut_protocol::api::views::RunStatus::Running,
            origin: ut_protocol::api::types::Origin {
                kind: ut_protocol::api::types::OriginKind::Owner,
                label: "owner@desktop".into(),
            },
            agent: app.session.store.seat.as_ref().unwrap().agent.clone(),
            requested_agent: None,
            effective_agent: None,
            effective_agent_status: None,
            effective_agent_source: None,
            node: None,
            epoch: Some(1),
            attempt: 1,
            started_at: now,
            ended_at: None,
            stop_reason: None,
            native_tools_unrestricted: false,
            snapshot_ref: None,
            snapshot_commit: None,
        };
        let mut run_done = run_running.clone();
        run_done.status = ut_protocol::api::views::RunStatus::Done;
        run_done.ended_at = Some(now + 1_000);
        let s1 = app.session.store.last_seq + 1;
        app.session
            .store
            .apply_durable(ut_protocol::api::stream::Durable {
                seq: s1,
                ts: now,
                change: ut_protocol::api::stream::Change::Upsert {
                    data: Box::new(ut_protocol::api::views::EntityView::Run(run_running)),
                },
            });
        app.sync_unread_state();
        // While running, shows running state instead of unread.
        assert!(!app.main_chat_unread());

        let s2 = app.session.store.last_seq + 1;
        app.session
            .store
            .apply_durable(ut_protocol::api::stream::Durable {
                seq: s2,
                ts: now + 1_000,
                change: ut_protocol::api::stream::Change::Upsert {
                    data: Box::new(ut_protocol::api::views::EntityView::Run(run_done)),
                },
            });
        app.sync_unread_state();
        assert!(app.main_chat_unread());
        assert_eq!(app.unread_thread_count(), 2);

        // 3. Opening `th_harbor_sched` clears its unread mark; `main_chat` stays unread.
        app.select_thread(sched.clone());
        assert!(!app.is_thread_unread(&sched));
        assert_eq!(app.project_unread_count(&pid), 0);
        assert!(app.main_chat_unread());
        assert_eq!(app.unread_thread_count(), 1);

        // 4. Replies arriving on the thread currently being viewed do NOT mark it unread.
        let frames = app
            .session
            .transport
            .fake_mut()
            .unwrap()
            .hub
            .emit_simulated_stream(&sched, &["这是当前正在看的线程里的回复。"]);
        app.session
            .transport
            .fake_mut()
            .unwrap()
            .push_server_frames(frames);
        app.poll_events();
        assert!(!app.is_thread_unread(&sched));

        // 5. Opening `主对话` clears its unread mark too.
        app.open_main_chat();
        assert!(!app.main_chat_unread());
        assert_eq!(app.unread_thread_count(), 0);
    }

    #[test]
    fn user_stopped_run_does_not_mark_thread_unread_and_cache_persists_unread_state() {
        let mut app = DesktopAppState::new_connected_demo();
        let sched = LaneId::from("th_harbor_sched");
        app.open_today();

        // Simulate Running -> Stopped (user cancelled) followed by Thread(Idle): must NOT be unread.
        let run_id = ut_protocol::api::types::RunId::from("run_stop_1");
        let run_running = ut_protocol::api::views::RunView {
            id: run_id.clone(),
            lane: sched.clone(),
            status: ut_protocol::api::views::RunStatus::Running,
            origin: ut_protocol::api::types::Origin {
                kind: ut_protocol::api::types::OriginKind::Owner,
                label: "owner@desktop".into(),
            },
            agent: app.session.store.seat.as_ref().unwrap().agent.clone(),
            requested_agent: None,
            effective_agent: None,
            effective_agent_status: None,
            effective_agent_source: None,
            node: None,
            epoch: Some(1),
            attempt: 1,
            started_at: 1_765_000_000_000,
            ended_at: None,
            stop_reason: None,
            native_tools_unrestricted: false,
            snapshot_ref: None,
            snapshot_commit: None,
        };
        let mut run_stopped = run_running.clone();
        run_stopped.status = ut_protocol::api::views::RunStatus::Stopped;
        let s1 = app.session.store.last_seq + 1;
        app.session
            .store
            .apply_durable(ut_protocol::api::stream::Durable {
                seq: s1,
                ts: 1_765_000_000_000,
                change: ut_protocol::api::stream::Change::Upsert {
                    data: Box::new(ut_protocol::api::views::EntityView::Run(run_running)),
                },
            });
        app.sync_unread_state();
        let s2 = app.session.store.last_seq + 1;
        app.session
            .store
            .apply_durable(ut_protocol::api::stream::Durable {
                seq: s2,
                ts: 1_765_000_001_000,
                change: ut_protocol::api::stream::Change::Upsert {
                    data: Box::new(ut_protocol::api::views::EntityView::Run(run_stopped)),
                },
            });
        app.sync_unread_state();
        assert!(!app.is_thread_unread(&sched));

        // Offline / cache restore: advance `last_item_at` past persisted `thread_read_at` -> unread.
        let prev_read = *app.session.store.thread_read_at.get(&sched).unwrap();
        let mut updated_thread = app.session.store.threads.get(&sched).unwrap().clone();
        updated_thread.last_item_at = Some(prev_read + 60_000);
        app.session
            .store
            .threads
            .insert(sched.clone(), updated_thread);
        app.sync_unread_state();
        assert!(app.is_thread_unread(&sched));

        let exported = app
            .session
            .store
            .export_cache(None, None, app.session.write_queue.clone());
        assert!(exported.unread_threads.contains(&sched));
        let mut restored = crate::store::ClientStore::new(app.session.store.hub_id.clone());
        restored.restore_cache(&exported).expect("restore cache");
        assert!(restored.unread_threads.contains(&sched));
        assert_eq!(restored.thread_read_at.get(&sched), Some(&prev_read));
    }

    #[test]
    fn project_automations_can_be_triggered_and_toggled() {
        use ut_protocol::api::views::ProjectAutomationStatus;

        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        let auto_id = "pr-autopilot".to_owned();

        let proj = app.session.store.projects.get(&pid).expect("harbor project");
        assert_eq!(proj.automations.len(), 1);
        assert_eq!(proj.automations[0].id, auto_id);
        assert_eq!(proj.automations[0].status, ProjectAutomationStatus::Active);

        // Trigger immediately -> updates last_summary + positive toast.
        assert!(app.run_project_automation(pid.clone(), auto_id.clone()));
        let proj = app.session.store.projects.get(&pid).unwrap();
        assert_eq!(
            proj.automations[0].last_summary.as_deref(),
            Some("手动触发完成")
        );

        // Pause -> status flips to Paused.
        assert!(app.toggle_project_automation(pid.clone(), auto_id.clone(), false));
        let proj = app.session.store.projects.get(&pid).unwrap();
        assert_eq!(proj.automations[0].status, ProjectAutomationStatus::Paused);

        // Resume -> status flips back to Active.
        assert!(app.toggle_project_automation(pid.clone(), auto_id.clone(), true));
        let proj = app.session.store.projects.get(&pid).unwrap();
        assert_eq!(proj.automations[0].status, ProjectAutomationStatus::Active);
    }

    #[test]
    fn decide_approval_error_surfaces_danger_toast_in_addition_to_notice() {
        let mut app = DesktopAppState::new_connected_demo();
        let aid = ApprovalId::from("ap_missing_for_toast_test");
        app.decide_approval(aid, Decision::Reject { reason: None }, Some(1));
        let toast = app
            .toast
            .as_ref()
            .expect("failed ApprovalDecide must surface a visible toast for outbox inspector");
        assert_eq!(toast.tone, ToastTone::Danger);
        assert!(toast.text.contains("审批操作失败"), "{:?}", toast.text);
    }

    #[test]
    fn discard_outbox_removes_pending_and_awaiting_auth_items_and_closes_inspector() {
        let mut app = DesktopAppState::new_connected_demo();

        // 1. QueuedUnsent outbox with pending approval -> discarded cleanly, inspector closes, waiting removed.
        let pending_ob = app
            .session
            .store
            .outbox
            .values()
            .find(|o| o.status == OutboxStatus::QueuedUnsent && o.approval_id.is_some())
            .cloned()
            .expect("demo must contain a queued_unsent outbox");
        let pending_ap = pending_ob.approval_id.clone().unwrap();
        app.open_outbox_inspector(pending_ob.id.clone());
        assert_eq!(
            app.inspector,
            Some(InspectorState::Outbox(pending_ob.id.clone()))
        );
        assert!(app.can_discard_outbox(&pending_ob.id));
        assert!(app.discard_outbox(pending_ob.id.clone()));
        assert_eq!(
            app.session.store.outbox[&pending_ob.id].status,
            OutboxStatus::Rejected
        );
        assert_eq!(
            app.session.store.approvals[&pending_ap].status,
            ApprovalStatus::Rejected
        );
        assert!(
            !app.session
                .store
                .waiting
                .contains_key(&format!("approval:{}", pending_ap.0))
        );
        assert!(app.inspector.is_none());
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|t| t.tone == ToastTone::Positive && t.text.contains("已删除待发消息"))
        );

        // 2. AwaitingAuth outbox (no pending approval) -> also discardable directly.
        let auth_ob = app
            .session
            .store
            .outbox
            .values()
            .find(|o| o.status == OutboxStatus::AwaitingAuth)
            .cloned()
            .expect("demo must contain an awaiting_auth outbox");
        assert!(app.can_discard_outbox(&auth_ob.id));
        assert!(app.discard_outbox(auth_ob.id.clone()));
        assert_eq!(
            app.session.store.outbox[&auth_ob.id].status,
            OutboxStatus::Rejected
        );
        assert!(
            !app.session
                .store
                .waiting
                .contains_key(&format!("outbox:{}", auth_ob.id.0))
        );
    }

    #[test]
    fn s3_board_projection_five_rings_owner_chart_and_browser_mcp_work_in_demo() {
        let cache_dir = tempfile::TempDir::new().unwrap();
        let cache_store = HubCacheStore::new(cache_dir.path().to_path_buf());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache_store.clone());

        // Cross-project board always emits all 5 canonical columns with zero duplicate entities.
        let cols = app.board_columns(None, "");
        assert_eq!(cols.len(), 5);
        assert_eq!(cols[0].kind, BoardColumnKind::Decide);
        assert!(!cols[0].cards.is_empty(), "demo should have pending decide cards");
        let decide_ids: Vec<&str> = cols[0].cards.iter().map(|c| c.id.as_str()).collect();
        for ob in app.session.store.outbox.values() {
            assert!(
                !decide_ids.contains(&format!("waiting:outbox:{}", ob.id.0).as_str()),
                "outbox item must not appear twice in Decide column: {decide_ids:?}"
            );
        }

        // Owner chart (fictitious demo profile) + self/ page read + profile save round-trip.
        app.refresh_owner_chart();
        let chart = app.owner_chart.as_ref().expect("owner chart loaded");
        assert!(chart.configured);
        assert!(chart.bazi.as_ref().is_some_and(|b| b.pillars.len() == 4));
        assert!(!chart.self_pages.is_empty());

        app.open_self_page("self/reviews/2026-12.md");
        assert!(app
            .owner_self_page
            .as_ref()
            .is_some_and(|p| p.path == "self/reviews/2026-12.md" && p.content.contains("复盘")));

        assert!(app.save_owner_self_profile(
            "1994-05-20".into(),
            "09:15".into(),
            "female".into(),
            Some("Asia/Shanghai".into()),
            Some("示例城".into()),
        ));
        assert_eq!(
            app.owner_chart.as_ref().and_then(|c| c.birth_date.as_deref()),
            Some("1994-05-20")
        );

        // Verify birth info NEVER persists into disk cache.json (even when queue is explicitly saved).
        app.session.write_queue.enqueue(
            Command::OwnerSelfProfileSave {
                birth_date: "1994-05-20".into(),
                birth_time: "09:15".into(),
                gender: "female".into(),
                timezone: Some("Asia/Shanghai".into()),
                place: Some("示例城".into()),
            },
            1_000,
        );
        app.session.persist_cache();
        let cache_path = cache_store
            .cache_path(&HubId::from(DEMO_HUB_ID))
            .expect("valid demo hub id");
        let cache_raw = std::fs::read_to_string(&cache_path).expect("cache.json written");
        assert!(
            !cache_raw.contains("1994-05-20") && !cache_raw.contains("示例城"),
            "birth info must never be persisted into cache.json"
        );

        // Five-ring summary loads all 5 rings (办/读/参/觉/改).
        app.refresh_five_rings();
        let rings = app.five_rings.as_ref().expect("five rings loaded");
        assert_eq!(rings.rings.len(), 5);
        let names: Vec<&str> = rings.rings.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["办", "读", "参", "觉", "改"]);

        // Browser MCP status loads cleanly.
        app.refresh_browser_mcp_status();
        let bmcp = app
            .browser_mcp_status
            .as_ref()
            .expect("browser mcp status loaded");
        assert!(!bmcp.entries.is_empty());

        // Switching hubs / unpairing (`reset_per_hub_ui_state`) must wipe ALL owner-only
        // personal data, five-ring snapshots, and MCP status so nothing leaks across hubs.
        app.open_chart_self_page("self/reviews/2026-12.md");
        assert_eq!(app.chart_tab_target, "self");
        assert!(app.owner_self_page.is_some());
        app.owner_chart_loading = true;
        app.owner_self_page_loading = true;
        app.five_rings_loading = true;
        app.browser_mcp_loading = true;
        app.session.on_disconnected("temporary drop");
        assert!(app.poll_events());
        assert!(!app.owner_chart_loading);
        assert!(!app.owner_self_page_loading);
        assert!(!app.five_rings_loading);
        assert!(!app.browser_mcp_loading);

        app.reset_per_hub_ui_state();
        assert!(app.owner_chart.is_none());
        assert!(app.owner_self_page.is_none());
        assert!(app.five_rings.is_none());
        assert!(app.browser_mcp_status.is_none());
        assert_eq!(app.owner_chart_save_seq, 0);
        assert_eq!(app.chart_tab_target, "bazi");
    }

    #[test]
    fn hub_settings_hot_reload_jobs_roles_and_node_settings_roundtrip() {
        use ut_protocol::api::roles::AgentChoice;
        use ut_protocol::api::types::RoleName;
        use ut_protocol::api::views::{GitSourcePatch, HubSettingsPatch, PluginSourcePatch};

        let mut app = DesktopAppState::new_connected_demo();
        app.open_settings(SettingsSection::General);
        let initial = app
            .hub_settings
            .as_ref()
            .expect("hub settings auto-hydrated on opening General");
        assert_eq!(initial.tz, "Asia/Shanghai");
        assert!(!initial.feishu.observe_dm);
        assert!(initial.triage.enabled);

        assert!(app.update_hub_settings(HubSettingsPatch {
            tz: Some("Asia/Tokyo".to_owned()),
            feishu_dm: Some(true),
            feishu_mute_chats: Some(vec!["港湾交付群".to_owned()]),
            triage_enabled: Some(false),
            git: Some(GitSourcePatch {
                enabled: Some(false),
                ..GitSourcePatch::default()
            }),
            plugins: vec![PluginSourcePatch {
                id: "daily-metrics".to_owned(),
                enabled: Some(false),
                interval_secs: Some(900),
            }],
            ..HubSettingsPatch::default()
        }));
        let updated = app.hub_settings.as_ref().unwrap();
        assert_eq!(updated.tz, "Asia/Tokyo");
        assert!(updated.feishu.observe_dm);
        assert!(updated
            .feishu
            .known_chats
            .iter()
            .find(|c| c.name == "港湾交付群")
            .unwrap()
            .muted);
        assert!(!updated.triage.enabled);
        assert!(!updated.sources.git.as_ref().unwrap().enabled);
        assert!(!updated.sources.plugins[0].enabled);
        assert!(!app.hub_settings_saving);

        assert!(app.toggle_scheduled_job("morning_brief", false));
        assert!(
            !app.hub_settings
                .as_ref()
                .unwrap()
                .jobs
                .iter()
                .find(|j| j.name == "morning_brief")
                .unwrap()
                .enabled
        );
        assert!(app.run_scheduled_job_now("weekly_review"));
        assert!(app.job_running.is_empty());

        assert!(app.update_role_binding(
            RoleName::Main,
            "claude-agent-acp",
            Some("claude-opus-4-6".to_owned()),
            Some("seat".to_owned()),
        ));
        assert!(app.role_saving.is_none());
        let main_role = app
            .session
            .store
            .roles
            .as_ref()
            .unwrap()
            .roles
            .get(&RoleName::Main)
            .unwrap();
        assert_eq!(main_role.agent, AgentChoice::Fixed("claude-agent-acp".into()));
        assert_eq!(main_role.model.as_deref(), Some("claude-opus-4-6"));

        // Hub-only guardrail rejects moving LensRead off hub.
        assert!(app.update_role_binding(
            RoleName::LensRead,
            "claude-agent-acp",
            None,
            Some("any".to_owned()),
        ));
        assert!(app.role_saving.is_none());
        assert!(app.hub_settings_error.is_some());

        // NodeSettings updates max_parallel & seat_rank live via Durable upsert.
        let mac_node = DeviceId::from("node-mac-main");
        assert!(app.update_node_settings(mac_node.clone(), Some(6), Some(0)));
        assert!(app.node_settings_saving.is_empty());
        let node = app.session.store.nodes.get(&mac_node).unwrap();
        assert_eq!(node.max_parallel, Some(6));
        assert_eq!(node.seat_rank, Some(0));

        // Disconnecting clears loading flags and reset_per_hub_ui_state wipes hub_settings cleanly.
        app.hub_settings_loading = true;
        app.session.on_disconnected("temporary drop");
        assert!(app.poll_events());
        assert!(!app.hub_settings_loading);

        app.reset_per_hub_ui_state();
        assert!(app.hub_settings.is_none());
        assert!(app.hub_settings_error.is_none());
        assert!(app.job_running.is_empty());
        assert!(app.role_saving.is_none());
        assert!(app.node_settings_saving.is_empty());
    }

    #[test]
    fn issue464_project_views_and_outbox_revision_restore_roundtrip() {
        let mut app = DesktopAppState::new_connected_demo();
        let harbor = app
            .session
            .store
            .projects
            .values()
            .find(|p| p.views.len() >= 2)
            .expect("demo project should expose declarative views")
            .id
            .clone();

        // 1. Open html_file view -> inspector opens & loads HTML content.
        assert!(app.open_project_view(harbor.clone(), "overview".to_owned()));
        assert_eq!(
            app.inspector,
            Some(InspectorState::ProjectView {
                project_id: harbor.clone(),
                view_id: "overview".to_owned(),
            })
        );
        assert!(!app.project_view_loading);
        let content = app
            .project_view_content
            .as_ref()
            .expect("html_file content loaded");
        assert!(content.html.contains("总览看板"));

        // 2. Open loopback_app view -> probes health cleanly.
        assert!(app.open_project_view(harbor.clone(), "ops_console".to_owned()));
        let health = app
            .project_view_health
            .get(&(harbor, "ops_console".to_owned()))
            .expect("loopback health probed");
        assert!(health.online);
        assert_eq!(health.status_code, Some(200));

        // 3. Outbox edit v1 -> v2, then restore v1 -> v3 with 3 revisions preserved.
        let ob_id = app
            .session
            .store
            .outbox
            .values()
            .find(|o| o.status == OutboxStatus::QueuedUnsent)
            .expect("queued outbox item")
            .id
            .clone();
        let v1_text = app.session.store.outbox[&ob_id].text.clone();
        app.set_outbox_draft(ob_id.clone(), "已修改的第二版".to_owned());
        app.save_outbox_edit(ob_id.clone());
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
        assert_eq!(app.session.store.outbox[&ob_id].revisions.len(), 2);

        assert!(app.restore_outbox_revision(ob_id.clone(), 1));
        let restored = &app.session.store.outbox[&ob_id];
        assert_eq!(restored.draft_version, 3);
        assert_eq!(restored.text, v1_text);
        assert_eq!(restored.revisions.len(), 3);
        assert_eq!(restored.revisions[0].draft_version, 3);

        // 4. Reset wipes per-hub project view caches.
        app.reset_per_hub_ui_state();
        assert!(app.project_view_content.is_none());
        assert!(app.project_view_health.is_empty());
    }

    #[test]
    fn rule_candidates_accept_rewrite_reject_and_undo_refresh_from_hub() {
        use ut_protocol::api::views::RuleDecision;
        for decision in [
            RuleDecision::Accept,
            RuleDecision::Reject,
            RuleDecision::Rewrite {
                text: "先列调整的班次和日期".into(),
            },
        ] {
            let mut app = DesktopAppState::new_connected_demo();
            assert!(app.rule_candidates.is_empty());
            assert!(app.refresh_rule_candidates());
            let candidate = app.rule_candidates[0].clone();
            assert_eq!(candidate.sources.len(), 2);
            assert!(!app.decide_rule_candidate(candidate.id.clone(), RuleDecision::Undo));
            assert!(!app.decide_rule_candidate(
                candidate.id.clone(),
                RuleDecision::Rewrite { text: "  ".into() }
            ));
            assert!(app.decide_rule_candidate(candidate.id.clone(), decision.clone()));
            if decision != RuleDecision::Reject {
                assert!(app.rule_candidates[0].accepted);
                assert_eq!(app.rule_candidates[0].sources, candidate.sources);
                if let RuleDecision::Rewrite { text } = decision {
                    assert_eq!(app.rule_candidates[0].text, text);
                }
                assert!(app.decide_rule_candidate(candidate.id, RuleDecision::Undo));
            }
            assert!(app.rule_candidates.is_empty());
            assert!(app.refresh_rule_candidates());
            assert!(app.rule_candidates.is_empty());
        }
    }

    #[test]
    fn rule_candidates_deferred_rewrite_is_memory_only_and_waits_for_ack() {
        use ut_protocol::api::views::RuleDecision;
        let dir = TempDir::new().unwrap();
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        assert!(app.refresh_rule_candidates());
        let before = app.rule_candidates[0].clone();
        let text = "仅作测试的规则改写正文".to_owned();
        app.session.transport.expect_fake().set_deferred(true);
        assert!(app.decide_rule_candidate(
            before.id.clone(),
            RuleDecision::Rewrite { text: text.clone() }
        ));
        assert!(!app.decide_rule_candidate(before.id.clone(), RuleDecision::Accept));
        assert!(app.rule_review_busy());
        assert_eq!(app.rule_candidates[0], before);
        let snapshot =
            std::fs::read_to_string(cache.cache_path(&app.session.store.hub_id).unwrap()).unwrap();
        for private in [&before.id, &before.text, &text] {
            assert!(!snapshot.contains(private));
        }
        assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
        assert!(app.poll_events());
        assert!(app.rule_candidates_loading);
        assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
        assert!(app.poll_events());
        assert!(!app.rule_review_busy());
        assert_eq!(app.rule_candidates[0].text, text);
        assert!(app.rule_candidates[0].accepted);
        app.unpair_current_hub();
        assert!(app.rule_candidates.is_empty());
        assert!(!app.refresh_rule_candidates());
    }

    #[test]
    fn wave2_soul_water_level_snooze_dream_rollback_and_learned_veto_roundtrip() {
        let mut app = DesktopAppState::new_connected_demo();

        // 1. Soul status, learned list, and dream history load cleanly.
        assert!(app.refresh_soul_status());
        assert!(app.refresh_learned_items(None, false));
        assert!(app.refresh_dream_history(Some(10)));
        assert_eq!(
            app.soul_status.as_ref().unwrap().water_level.mode,
            ut_protocol::api::views::WaterLevelMode::Normal
        );
        assert_eq!(app.learned_items.len(), 1);
        assert_eq!(app.dream_history.len(), 1);

        // 2. Toggle 省心水位 -> updates soul_status & briefing.
        assert!(app.set_water_level(true));
        assert_eq!(
            app.soul_status.as_ref().unwrap().water_level.mode,
            ut_protocol::api::views::WaterLevelMode::Rest
        );
        assert_eq!(
            app.soul_status.as_ref().unwrap().water_level.days_in_rest,
            1
        );

        // 3. Snooze a pending approval card -> updates WaitingView.snoozed_until.
        let ap_id = app
            .session
            .store
            .approvals
            .values()
            .find(|a| a.status == ApprovalStatus::Pending)
            .expect("pending approval")
            .id
            .clone();
        assert!(app.snooze_waiting_item(
            ap_id.clone(),
            ut_protocol::api::views::SnoozePresetKind::TomorrowMorning,
        ));
        let w = app
            .session
            .store
            .waiting
            .get(&format!("approval:{ap_id}"))
            .expect("waiting item");
        assert!(w.snoozed_until.is_some());

        // 4. Rollback latest dream run & veto learned item.
        assert!(app.rollback_dream_run("dream_demo_1".to_owned()));
        assert!(app.dream_history[0].rolled_back_at.is_some());

        assert!(app.veto_learned_item("ln_demo_style_1".to_owned(), Some("不需要".to_owned())));
        assert!(app.learned_items.is_empty());

        // 5. Presence heartbeat succeeds & per-hub reset wipes soul state.
        assert!(app.send_presence_heartbeat(Some("approval:ap_send_vendor".to_owned())));
        app.reset_per_hub_ui_state();
        assert!(app.soul_status.is_none());
        assert!(app.learned_items.is_empty());
        assert!(app.dream_history.is_empty());
    }
