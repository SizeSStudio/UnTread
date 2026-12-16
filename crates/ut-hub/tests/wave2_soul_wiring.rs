//! Integration tests for Wave 2 Soul Layer live wiring:
//! - Schema v12 tables (`dismissals`, `push_queue`, `dream_runs`, `learned_items`, `approvals.snoozed_until`)
//! - Water level (`Normal`/`Rest`) toggle + owner DM command parser + Rest-mode briefing slimming
//! - Client presence suppression + daily cap enforcement in `push_queue`
//! - 3-tier waiting card snooze (`send_by` clipping)
//! - Outbox style learning -> work/personal domain isolation -> permanent veto dismissal
//! - Nightly `dream` persistence -> `TodayBriefing` surfacing -> rollback & conflict guard -> owner forget

use std::sync::Arc;

use jiff::civil::datetime;
use jiff::tz::{Offset, TimeZone};
use rusqlite::params;
use tempfile::TempDir;
use ut_hub::api::views::{today_briefing, waiting};
use ut_hub::learn::{LearningDomain, OutboxLearningSignal};
use ut_hub::mcp::redact::SecretRegistry;
use ut_hub::memory::MemoryRepo;
use ut_hub::memory::dream::{DreamLimits, DreamOp, DreamSource};
use ut_hub::outbox::{Click, DecideOutcome, EditBy, Outbox, SendRequest, Surface};
use ut_hub::push::{PushCategory, PushDecision};
use ut_hub::soul;
use ut_hub::store::{SCHEMA_VERSION, Store, StoreOptions};
use ut_protocol::api::Decision;
use ut_protocol::api::types::{Origin, OriginKind};
use ut_protocol::api::views::{ChannelKind, Identity, LearnedKindView, OutboxMeta};
use ut_protocol::api::views::{SnoozePresetKind, WaterLevelMode};

fn learning_request(body: &str) -> SendRequest {
    SendRequest {
        origin_lane: "th_learning".into(),
        origin_run: None,
        origin: Origin {
            kind: OriginKind::Owner,
            label: "desktop".into(),
        },
        project_id: None,
        outbound_id: None,
        channel: ChannelKind::FeishuChat,
        target_ref: "oc_fake_learning".into(),
        identity: Identity::Owner,
        confirm: true,
        body: body.into(),
        meta: OutboxMeta::default(),
        send_by: None,
    }
}

fn learning_click(approval_id: String, version: u32, event: &str, decision: Decision) -> Click {
    Click {
        approval_id,
        surface: Surface::Desktop,
        actor_ref: "dev_fake".into(),
        is_owner: true,
        event_key: event.into(),
        draft_version: version,
        decision,
    }
}

#[tokio::test]
async fn approval_learning_uses_owner_transitions_and_preserves_distinct_evidence() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO lanes(id, kind, domain, title, role, created_at)
             VALUES ('th_learning', 'general', 'work', '例会', 'main', 1);
             INSERT INTO names(kind, ref, display, updated_at)
             VALUES ('chat', 'oc_fake_learning', '例会群', 1);",
            )?;
            Ok::<_, ut_hub::store::StoreError>(())
        })
        .await
        .unwrap();
    let outbox = Outbox::new(store.clone());
    let items = || {
        store
            .read_blocking(|c| {
                soul::list_learned_items(c, None, true, 100)
                    .map_err(ut_hub::store::StoreError::from)
            })
            .unwrap()
    };

    // Owner-origin v1 is not itself an edit. An AI revision from the same device is no owner delta.
    let rec = outbox.enqueue(learning_request("首稿")).await.unwrap();
    let ai = outbox
        .edit(
            &rec.outbox_id,
            "模型改稿".into(),
            EditBy::Agent,
            Some("dev_fake".into()),
        )
        .await
        .unwrap();
    let click = learning_click(
        ai.approval_id.unwrap(),
        2,
        "only-ai",
        Decision::Approve { text: None },
    );
    assert!(matches!(
        outbox.decide(click.clone()).await.unwrap(),
        DecideOutcome::Applied { .. }
    ));
    assert_eq!(
        outbox.decide(click).await.unwrap(),
        DecideOutcome::Duplicate
    );
    let initial = items();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].kind, LearnedKindView::FewShotExample);
    assert_eq!(initial[0].content, "模型改稿");
    assert_eq!(initial[0].provenance, format!("{}:v2", rec.outbox_id));

    // A later agent text is a final example, never the owner's correction.
    let draft = outbox
        .enqueue(learning_request("麻烦抽空看一下"))
        .await
        .unwrap();
    outbox
        .edit(&draft.outbox_id, "请今天确认".into(), EditBy::Owner, None)
        .await
        .unwrap();
    let last = outbox
        .edit(&draft.outbox_id, "模型改稿".into(), EditBy::Agent, None)
        .await
        .unwrap();
    let approve = learning_click(
        last.approval_id.unwrap(),
        3,
        "mixed",
        Decision::Approve { text: None },
    );
    assert!(matches!(
        outbox.decide(approve.clone()).await.unwrap(),
        DecideOutcome::Applied { .. }
    ));
    assert_eq!(
        outbox.decide(approve).await.unwrap(),
        DecideOutcome::Duplicate
    );
    let learned = items();
    assert_eq!(learned.len(), 2);
    let note = learned
        .iter()
        .find(|i| i.kind == LearnedKindView::StyleNote)
        .unwrap();
    assert_eq!(note.content, "改稿把「麻烦抽空看一下」改成「请今天确认」");
    assert_eq!(note.recipient_key.as_deref(), Some("oc_fake_learning"));
    assert_eq!(note.provenance, format!("{}:v3:edit:v2", draft.outbox_id));
    let example = learned
        .iter()
        .find(|i| i.kind == LearnedKindView::FewShotExample)
        .unwrap();
    assert_eq!(example.id, initial[0].id);
    assert_eq!(example.created_at, initial[0].created_at);
    assert_eq!(
        example.provenance,
        format!("{}:v2 · {}:v3", rec.outbox_id, draft.outbox_id)
    );

    // A second approval on the same row adds only new edits, including inline approve-with-edit.
    let next = outbox
        .edit(&draft.outbox_id, "补写说明".into(), EditBy::Agent, None)
        .await
        .unwrap();
    let click = learning_click(
        next.approval_id.unwrap(),
        4,
        "inline",
        Decision::Approve {
            text: Some("请今天确认".into()),
        },
    );
    assert!(matches!(
        outbox.decide(click).await.unwrap(),
        DecideOutcome::Applied { .. }
    ));
    let latest = items();
    assert_eq!(latest.len(), 4);
    assert!(latest.iter().any(
        |i| i.content == "改稿把「补写说明」改成「请今天确认」" && i.provenance.contains(":v5")
    ));
    assert_eq!(
        latest.iter().find(|i| i.id == note.id).unwrap().provenance,
        note.provenance
    );

    // Veto survives another real approval with exactly the same edit.
    let id = note.id.clone();
    store
        .write(move |tx| soul::veto_learned_item_in_tx(tx, &id, None))
        .await
        .unwrap();
    let again = outbox
        .enqueue(learning_request("麻烦抽空看一下"))
        .await
        .unwrap();
    let click = learning_click(
        again.approval_id.unwrap(),
        1,
        "again",
        Decision::Approve {
            text: Some("请今天确认".into()),
        },
    );
    assert!(matches!(
        outbox.decide(click).await.unwrap(),
        DecideOutcome::Applied { .. }
    ));
    let after = items();
    let vetoed = after.iter().find(|i| i.id == note.id).unwrap();
    assert_eq!(
        vetoed.status,
        ut_protocol::api::views::LearnedStatusView::Vetoed
    );
    assert_eq!(vetoed.provenance, note.provenance);

    // Picking an old draft is approval evidence, not a new owner-authored delta.
    let restored = outbox
        .restore_revision(&rec.outbox_id, 2, 1, None)
        .await
        .unwrap();
    let click = learning_click(
        restored.approval_id.unwrap(),
        3,
        "restore",
        Decision::Approve { text: None },
    );
    assert!(matches!(
        outbox.decide(click).await.unwrap(),
        DecideOutcome::Applied { .. }
    ));
    let after_restore = items();
    assert!(
        after_restore
            .iter()
            .any(|i| i.content == "首稿" && i.kind == LearnedKindView::FewShotExample)
    );
    assert!(
        !after_restore
            .iter()
            .any(|i| i.kind == LearnedKindView::StyleNote && i.content.contains("首稿"))
    );
}

#[tokio::test]
async fn draft_context_applies_eligibility_before_limits() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    store.write(|tx| {
        tx.execute_batch(
            "INSERT INTO learned_items(id, kind, domain, recipient_key, summary, content, provenance, created_at)
             VALUES ('old', 'style_note', 'work', 'target', '', '先说结论', 'ob_old', 0),
                    ('global', 'style_note', 'work', NULL, '', '全局参考', 'ob_generic', 1);
             WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 250)
             INSERT INTO learned_items(id, kind, domain, recipient_key, summary, content, provenance, created_at)
             SELECT 'other' || n, 'style_note', 'work', 'other', '', '无关' || n, '', 1000+n FROM seq
             UNION ALL SELECT 'personal' || n, 'style_note', 'personal', 'target', '', '私下' || n, '', 2000+n FROM seq
             UNION ALL SELECT 'mem' || n, 'memory', 'work', 'target', '', '记忆' || n, '', 3000+n FROM seq
             UNION ALL SELECT 'dup' || n, 'style_note', 'work', 'target', '', '重复候选', '', 100+n FROM seq
             UNION ALL SELECT 'ex' || n, 'few_shot_example', 'work', 'target', '', '范例' || n, '', n FROM seq;",
        )?;
        let ctx = soul::draft_style_context_for(tx, "target", LearningDomain::Work)?.unwrap();
        assert_eq!(ctx.matches("重复候选").count(), 1);
        assert_eq!(ctx.matches("范例").count(), 3);
        assert!(ctx.contains("范例250") && ctx.contains("范例248"));
        assert!(ctx.find("先说结论").unwrap() < ctx.find("全局参考").unwrap());
        assert!(!ctx.contains("无关") && !ctx.contains("私下") && !ctx.contains("记忆"));
        Ok::<_, ut_hub::store::StoreError>(())
    }).await.unwrap();
}

fn tz_cn() -> TimeZone {
    TimeZone::fixed(Offset::constant(8))
}

#[tokio::test]
async fn wave2_soul_end_to_end_wiring_invariants() {
    const { assert!(SCHEMA_VERSION >= 12) };
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let repo = MemoryRepo::open_or_init(
        dir.path().join("agent-home"),
        store.clone(),
        Arc::new(SecretRegistry::new()),
    )
    .unwrap();
    let tz = tz_cn();

    // 1. Owner DM water level parser only matches explicit short commands.
    assert_eq!(
        soul::detect_owner_dm_water_level_command("/rest"),
        Some(true)
    );
    assert_eq!(
        soul::detect_owner_dm_water_level_command("这几天省心点"),
        Some(true)
    );
    assert_eq!(
        soul::detect_owner_dm_water_level_command("/normal"),
        Some(false)
    );
    assert_eq!(
        soul::detect_owner_dm_water_level_command("回常态"),
        Some(false)
    );
    assert_eq!(
        soul::detect_owner_dm_water_level_command("今天想讨论一下省心模式的文案设计"),
        None
    );

    // 2. WaterLevelSet -> Rest mode slims TodayBriefing.
    let wl = store
        .write({
            let tz = tz.clone();
            move |tx| soul::set_water_level_in_tx(tx, true, &tz)
        })
        .await
        .unwrap();
    assert_eq!(wl.mode, WaterLevelMode::Rest);
    assert_eq!(wl.days_in_rest, 1);

    let rest_briefing = store
        .read(|c| today_briefing(c).map_err(ut_hub::store::StoreError::from))
        .await
        .unwrap()
        .unwrap();
    assert!(rest_briefing.verdict.contains("省心中 · 第 1 天"));
    assert_eq!(
        rest_briefing.water_level.as_ref().unwrap().mode,
        WaterLevelMode::Rest
    );

    // Switch back to Normal.
    let wl_norm = store
        .write({
            let tz = tz.clone();
            move |tx| soul::set_water_level_in_tx(tx, false, &tz)
        })
        .await
        .unwrap();
    assert_eq!(wl_norm.mode, WaterLevelMode::Normal);

    // 3. Presence suppression + push_queue persistence.
    let decision = store
        .write({
            let tz = tz.clone();
            move |tx| {
                soul::record_presence_in_tx(tx, Some("approval:ap_1"))?;
                let (_id, dec) = soul::evaluate_and_record_push_in_tx(
                    tx,
                    PushCategory::Approval,
                    Some("approval:ap_1"),
                    "待批",
                    "请确认",
                    Some("console:main"),
                    None,
                    None,
                    false,
                    &tz,
                )?;
                Ok::<_, ut_hub::store::StoreError>(dec)
            }
        })
        .await
        .unwrap();
    assert_eq!(decision, PushDecision::Suppress);

    // 4. Waiting card 3-tier snooze + send_by enforcement.
    let now_day = tz
        .to_timestamp(datetime(2026, 12, 15, 10, 0, 0, 0))
        .unwrap()
        .as_millisecond();
    let _ = now_day;
    store
        .write(|tx| -> Result<(), ut_hub::store::StoreError> {
            tx.execute(
                "INSERT INTO lanes(id, kind, domain, title, role, created_at)
                 VALUES ('console:main', 'main', 'personal', '主对话', 'main', ?1)",
                params![tx.now()],
            )?;
            tx.execute(
                "INSERT INTO approvals(id, kind, status, origin_lane, title, detail, options_json, created_at)
                 VALUES ('ap_snooze_1', 'send', 'pending', 'console:main', '确认排班', '详情', '[]', ?1)",
                params![tx.now()],
            )?;
            tx.execute(
                "INSERT INTO approvals(id, kind, status, origin_lane, title, detail, options_json, created_at)
                 VALUES ('ap_ask_live', 'ask', 'pending', 'console:main', '实时提问', '详情', '[]', ?1)",
                params![tx.now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Live `ask`/`glance` cards must refuse snoozing and expose no snooze options.
    let ask_err = store
        .write({
            let tz = tz.clone();
            move |tx| {
                Ok::<_, ut_hub::store::StoreError>(soul::snooze_approval_in_tx(
                    tx,
                    "ap_ask_live",
                    SnoozePresetKind::TomorrowMorning,
                    &tz,
                ))
            }
        })
        .await
        .unwrap();
    assert!(ask_err.is_err(), "in-run ask card must not be snoozeable");

    let snooze_until = store
        .write({
            let tz = tz.clone();
            move |tx| {
                soul::snooze_approval_in_tx(
                    tx,
                    "ap_snooze_1",
                    SnoozePresetKind::TomorrowMorning,
                    &tz,
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert!(snooze_until > 0);
    // Re-snoozing settles prior push_queue row rather than leaking duplicates.
    let snooze_until_2 = store
        .write({
            let tz = tz.clone();
            move |tx| {
                soul::snooze_approval_in_tx(tx, "ap_snooze_1", SnoozePresetKind::NextMonday, &tz)
                    .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert!(snooze_until_2 >= snooze_until);
    let open_buffered = store
        .read(|c| Ok::<_, ut_hub::store::StoreError>(soul::buffered_morning_count(c)))
        .await
        .unwrap();
    assert_eq!(
        open_buffered, 1,
        "re-snooze must settle previous buffered row"
    );

    let waiting_rows = store
        .read(|c| waiting(c).map_err(ut_hub::store::StoreError::from))
        .await
        .unwrap();
    let ap_wait = waiting_rows
        .iter()
        .find(|w| w.id == "approval:ap_snooze_1")
        .expect("approval waiting item");
    assert_eq!(ap_wait.snoozed_until, Some(snooze_until_2));
    let ask_wait = waiting_rows
        .iter()
        .find(|w| w.id == "approval:ap_ask_live")
        .expect("ask waiting item");
    assert!(ask_wait.snooze_options.is_empty());

    // Simulate snooze deadline arriving -> drain wakes approval and clears snoozed_until.
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                tx.execute(
                    "UPDATE approvals SET snoozed_until = 1 WHERE id = 'ap_snooze_1'",
                    [],
                )?;
                let woke = soul::drain_due_soul_events_in_tx(tx, &tz)?;
                assert!(woke >= 1);
                assert_eq!(soul::buffered_morning_count(tx), 0);
                Ok(())
            }
        })
        .await
        .unwrap();
    let waiting_after_wake = store
        .read(|c| waiting(c).map_err(ut_hub::store::StoreError::from))
        .await
        .unwrap();
    assert_eq!(
        waiting_after_wake
            .iter()
            .find(|w| w.id == "approval:ap_snooze_1")
            .unwrap()
            .snoozed_until,
        None
    );

    // 5. Outbox style learning -> work vs personal isolation -> permanent veto dismissal.
    let work_id = store
        .write(|tx| -> Result<String, ut_hub::store::StoreError> {
            soul::record_outbox_learning_in_tx(
                tx,
                &OutboxLearningSignal::EditedThenApproved {
                    original_body: "您好，麻烦您抽空帮忙确认一下排班字段是否调整，非常感谢！"
                        .into(),
                    final_body: "请确认排班字段变更，今天 17:00 前回信即可。".into(),
                    owner_note: Some("对外催办直接给结论和截止时间".into()),
                },
                Some("供应商接口人"),
                LearningDomain::Work,
                "ob_work_1",
            )?;
            soul::record_outbox_learning_in_tx(
                tx,
                &OutboxLearningSignal::EditedThenApproved {
                    original_body: "晚安".into(),
                    final_body: "早点休息，明天见".into(),
                    owner_note: Some("私聊家人保持轻松口吻".into()),
                },
                Some("家人"),
                LearningDomain::Personal,
                "ob_personal_1",
            )?;
            let items = soul::list_learned_items(tx, None, false, 20)?;
            let style = items
                .iter()
                .find(|i| i.content.contains("对外催办直接给结论"))
                .expect("work style note");
            Ok(style.id.clone())
        })
        .await
        .unwrap();

    // Work draft context MUST include work lesson and NEVER leak personal lesson.
    let work_ctx = store
        .read(|c| {
            soul::draft_style_context_for(c, "供应商接口人", LearningDomain::Work)
                .map_err(ut_hub::store::StoreError::from)
        })
        .await
        .unwrap()
        .expect("work style context");
    assert!(work_ctx.contains("对外催办直接给结论"));
    assert!(!work_ctx.contains("私聊家人"));

    // Vetoing immediately disables the item AND prevents re-learning the same preference.
    store
        .write({
            let wid = work_id.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                assert!(soul::veto_learned_item_in_tx(
                    tx,
                    &wid,
                    Some("以后按情境决定".into())
                )?);
                // Re-emitting the exact same note must NOT resurrect the vetoed StyleNote
                // (only the brand-new FewShotExample `"b"` may be inserted).
                let inserted = soul::record_outbox_learning_in_tx(
                    tx,
                    &OutboxLearningSignal::EditedThenApproved {
                        original_body: "a".into(),
                        final_body: "b".into(),
                        owner_note: Some("对外催办直接给结论和截止时间".into()),
                    },
                    Some("供应商接口人"),
                    LearningDomain::Work,
                    "ob_work_2",
                )?;
                assert_eq!(inserted, 1);
                let active = soul::list_learned_items(tx, None, false, 20)?;
                assert!(
                    !active
                        .iter()
                        .any(|i| i.content.contains("对外催办直接给结论")),
                    "vetoed style note must remain permanently blocked: {active:?}"
                );
                Ok(())
            }
        })
        .await
        .unwrap();

    // 6. Nightly dream persistence -> TodayBriefing dream_diff -> rollback + owner forget.
    repo.write_page("USER.md", "# 关于我\n- 2026-10-01 喜欢喝茶\n", "seed")
        .await
        .unwrap();
    let diff = soul::run_and_persist_dream_batch(
        &store,
        &repo,
        &[DreamOp::AddLine {
            path: "USER.md".into(),
            line: "- 2026-12-15 晚间少喝浓茶".into(),
            source: DreamSource::OwnerMain,
        }],
        &DreamLimits::default(),
        &tz,
    )
    .await
    .unwrap();
    assert!(
        repo.read_page("USER.md")
            .await
            .unwrap()
            .unwrap()
            .content
            .contains("晚间少喝浓茶")
    );

    let briefing_with_dream = store
        .read(|c| today_briefing(c).map_err(ut_hub::store::StoreError::from))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        briefing_with_dream.dream_diff.as_ref().unwrap().run_id,
        diff.run_id
    );

    let commits = soul::rollback_dream_run(&store, &repo, &diff.run_id)
        .await
        .unwrap();
    assert_eq!(commits.len(), 1);
    assert!(
        !repo
            .read_page("USER.md")
            .await
            .unwrap()
            .unwrap()
            .content
            .contains("晚间少喝浓茶")
    );

    let (_path, archive_path) =
        soul::owner_forget_line(&repo, "USER.md", "- 2026-10-01 喜欢喝茶", "不再需要", &tz)
            .await
            .unwrap();
    assert!(archive_path.starts_with(".archive/"));
    assert!(repo.read_page(&archive_path).await.unwrap().is_some());

    // 7. Dotted filenames produce the exact same archive_path returned by owner_forget_line.
    repo.write_page("topics/v0.30.md", "# v0.30\n- 待忘条目\n", "seed")
        .await
        .unwrap();
    let (_p2, archive_dotted) =
        soul::owner_forget_line(&repo, "topics/v0.30.md", "- 待忘条目", "清理", &tz)
            .await
            .unwrap();
    assert!(
        repo.read_page(&archive_dotted).await.unwrap().is_some(),
        "archive path {archive_dotted} must exist"
    );

    // 8. Vetoing one short rejection note does NOT over-suppress unrelated rejection notes.
    store
        .write(|tx| -> Result<(), ut_hub::store::StoreError> {
            soul::record_outbox_learning_in_tx(
                tx,
                &OutboxLearningSignal::Rejected {
                    draft_body: "d1".into(),
                    reason: Some("太正式".into()),
                },
                Some("email:vendor@localhost"),
                LearningDomain::Work,
                "ob_rej_1",
            )?;
            let rej_item = soul::list_learned_items(tx, None, false, 50)?
                .into_iter()
                .find(|i| i.content.contains("太正式"))
                .expect("rejection note stored");
            assert!(soul::veto_learned_item_in_tx(tx, &rej_item.id, None)?);
            let inserted = soul::record_outbox_learning_in_tx(
                tx,
                &OutboxLearningSignal::Rejected {
                    draft_body: "d2".into(),
                    reason: Some("别提报价".into()),
                },
                Some("email:vendor@localhost"),
                LearningDomain::Work,
                "ob_rej_2",
            )?;
            assert_eq!(
                inserted, 1,
                "unrelated rejection note must not be suppressed"
            );
            Ok(())
        })
        .await
        .unwrap();

    // 9. Fail-closed learning domain: personal `th_*` lane -> Personal, project lane -> Work.
    store
        .write(|tx| -> Result<(), ut_hub::store::StoreError> {
            tx.execute(
                "INSERT INTO lanes(id, kind, domain, title, role, created_at)
                 VALUES ('th_personal_chat', 'general', 'personal', '私聊线程', 'main', ?1)",
                params![tx.now()],
            )?;
            assert_eq!(
                soul::learning_domain_for_outbox(tx, "ob_nonexistent", "th_personal_chat"),
                LearningDomain::Personal
            );
            assert_eq!(
                soul::learning_domain_for_outbox(tx, "ob_nonexistent", "unknown_lane"),
                LearningDomain::Personal
            );
            Ok(())
        })
        .await
        .unwrap();

    // 10. Briefing dream_diff clears after latest run is rolled back (does not fall back to older runs).
    let briefing_after_rb = store
        .read(|c| today_briefing(c).map_err(ut_hub::store::StoreError::from))
        .await
        .unwrap()
        .unwrap();
    assert!(briefing_after_rb.dream_diff.is_none());
    assert!(
        briefing_after_rb
            .learned_recent
            .iter()
            .all(|l| l.domain == ut_protocol::api::views::LearningDomainView::Work),
        "Today briefing must never surface personal-domain learned items"
    );
}
