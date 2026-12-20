//! Integration tests for Wave 3 Five-Rings Rear-Three-Rings & Life Depth:
//! - Schema v13 (`readings`, `crosschecks`, `outlooks`, `life_revisits`, `personal_reviews`,
//!   `self_items`, `noticings`, `life_notes`, `body_entries`) + DB freeze triggers
//! - Offline deterministic `liuyao` casting + frozen-hash verification + append-only revisit list
//! - Multi-perspective `crosschecks` (6 optional slots) + raw-column hash + append-only revisits
//! - `outlooks` per-period item cap (§寸1) + frozen_hash verification + append-only revisits
//! - `personal_reviews` + code-driven `not_discussed` auto-sweep (Rest quiet without delete,
//!   accurate `delivery`, `matter` no deadline, re-open resets deadline)
//! - `self_items` (耗/养) 2-run inference threshold + bidirectional `see_off` (3 owner-first) &
//!   `restore_after` (2 agent-first) + `faded -> candidate` + Rest nourish one-shot flip
//! - `life_notes` & `body_entries` (date validation, 3 strictly consecutive days, ask-once latch,
//!   Rest suppression) + real `weekly_work_checkup.tasks_done`
//! - Zero plaintext personal data duplicated into Hub `client_ops.result_json` + idempotent replay

use jiff::tz::{Offset, TimeZone};
use tempfile::TempDir;
use ut_hub::life;
use ut_hub::soul;
use ut_hub::store::{SCHEMA_VERSION, Store, StoreOptions};
use ut_protocol::api::views::{
    BodyEntryKindView, CrosscheckSourcesView, OutlookHorizonView, OutlookItemView,
    PersonalReviewKindView, PersonalReviewStatusView, RevisitFeelingView, SelfItemKindView,
    SelfItemPolarityView, SelfItemStatusView,
};

fn tz_cn() -> TimeZone {
    TimeZone::fixed(Offset::constant(8))
}

#[tokio::test]
async fn wave3_life_rings_end_to_end_invariants() {
    const { assert!(SCHEMA_VERSION >= 13) };
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let tz = tz_cn();

    // 1. Offline deterministic Liuyao casting -> frozen reading -> DB freeze trigger ->
    //    multiple append-only revisits preserving full history.
    let (reading, cast) = store
        .write({
            let tz = tz.clone();
            move |tx| {
                life::cast_liuyao_and_record_in_tx(
                    tx,
                    "本月跨部门评审推进节奏",
                    "coins",
                    None,
                    Some(&[9, 7, 7, 7, 7, 7]),
                    None,
                    &tz,
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(cast.primary_name, "乾为天");
    assert_eq!(cast.transformed_name.as_deref(), Some("天风姤"));
    assert_eq!(reading.status, "frozen");
    let orig_claim = reading.claim.clone();
    let orig_hash = reading.frozen_hash.clone();

    // DB-level freeze trigger must reject mutating frozen core columns directly.
    store
        .write({
            let rid = reading.id.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                let err = tx.execute(
                    "UPDATE readings SET claim = 'tampered' WHERE id = ?1",
                    [&rid],
                );
                assert!(
                    err.is_err(),
                    "DB trigger must reject mutating frozen reading claim"
                );
                Ok(())
            }
        })
        .await
        .unwrap();

    let rev1 = store
        .write({
            let rid = reading.id.clone();
            move |tx| {
                life::revisit_reading_in_tx(
                    tx,
                    &rid,
                    RevisitFeelingView::NotYet,
                    "第一周还没看出变化",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(rev1.revisits.len(), 1);

    let rev2 = store
        .write({
            let rid = reading.id.clone();
            move |tx| {
                life::revisit_reading_in_tx(
                    tx,
                    &rid,
                    RevisitFeelingView::Resonant,
                    "第二周推进顺利但前期沟通的确要更细",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(rev2.status, "revisited");
    assert_eq!(rev2.claim, orig_claim, "frozen claim must never mutate");
    assert_eq!(rev2.frozen_hash, orig_hash);
    assert_eq!(rev2.feeling, Some(RevisitFeelingView::Resonant));
    assert_eq!(
        rev2.revisits.len(),
        2,
        "second revisit must append, not overwrite"
    );
    assert_eq!(rev2.revisits[0].owner_words, "第一周还没看出变化");
    assert_eq!(
        rev2.revisits[1].owner_words,
        "第二周推进顺利但前期沟通的确要更细"
    );

    // 2. Multi-perspective crosscheck + two append-only revisits.
    let xc = store
        .write({
            let rid = reading.id.clone();
            move |tx| {
                life::create_crosscheck_in_tx(
                    tx,
                    "matter",
                    "要不要本周先上灰度",
                    &CrosscheckSourcesView {
                        facts: Some("主流程测试已绿，边缘缓存待观测".into()),
                        reading_ids: vec![rid],
                        body: Some("连续两天睡满 7.5 小时，精力稳".into()),
                        owner_words: Some("倾向先灰度 10%".into()),
                        ..CrosscheckSourcesView::default()
                    },
                    "事实与体感都支持先小步验证",
                    "排期偏紧与灰度观测窗口存在张力",
                    "未核对旧版本回滚脚本耗时",
                    "先压测回滚脚本，再按 10% 灰度放量",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(xc.status, "frozen");
    let xc_rev = store
        .write({
            let xid = xc.id.clone();
            move |tx| {
                life::revisit_crosscheck_in_tx(tx, &xid, RevisitFeelingView::Neutral, "首次观察")
                    .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))?;
                life::revisit_crosscheck_in_tx(
                    tx,
                    &xid,
                    RevisitFeelingView::Resonant,
                    "先测回滚脚本果然揪出一处配置项",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(xc_rev.status, "revisited");
    assert_eq!(xc_rev.revisits.len(), 2);

    // 3. Outlook caps enforced PER PERIOD (§寸1) + frozen_hash verification + append-only revisits
    //    without mutating `outlooks.items_json`.
    fn mk_item(text: &str) -> OutlookItemView {
        OutlookItemView {
            text: text.into(),
            why_refs: vec![],
            look_for: "观察落点".into(),
            revisit_at: None,
            owner_words: None,
            feeling: None,
            revisits: vec![],
        }
    }
    let day_ok = store
        .write(|tx| {
            life::create_outlook_in_tx(
                tx,
                OutlookHorizonView::Day,
                "2026-12-15",
                "收心推进一件大事",
                &[mk_item("上午专注完成设计收口")],
                &[],
            )
            .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
        })
        .await
        .unwrap();
    // A second Day outlook for the SAME date must be rejected by per-period cap!
    let day_second_err = store
        .write(|tx| {
            Ok::<_, ut_hub::store::StoreError>(life::create_outlook_in_tx(
                tx,
                OutlookHorizonView::Day,
                "2026-12-15",
                "同日第二条",
                &[mk_item("试图绕过日上限")],
                &[],
            ))
        })
        .await
        .unwrap();
    assert!(
        day_second_err.is_err(),
        "second Day outlook for same period must be blocked by per-period cap"
    );

    // DB trigger must prevent mutating `outlooks.items_json`, and multiple revisits must append.
    store
        .write({
            let oid = day_ok.id.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                let err = tx.execute(
                    "UPDATE outlooks SET items_json = '[]' WHERE id = ?1",
                    [&oid],
                );
                assert!(
                    err.is_err(),
                    "DB trigger must reject mutating outlooks.items_json"
                );
                Ok(())
            }
        })
        .await
        .unwrap();

    let ol_rev = store
        .write({
            let oid = day_ok.id.clone();
            move |tx| {
                life::revisit_outlook_in_tx(
                    tx,
                    &oid,
                    Some(0),
                    RevisitFeelingView::Neutral,
                    "午间回顾：刚推进到一半",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))?;
                life::revisit_outlook_in_tx(
                    tx,
                    &oid,
                    Some(0),
                    RevisitFeelingView::Resonant,
                    "晚间回顾：挡掉插单，设计顺利收口",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(ol_rev.status, "revisited");
    assert_eq!(ol_rev.items[0].revisits.len(), 2);
    assert_eq!(
        ol_rev.items[0].revisits[0].owner_words,
        "午间回顾：刚推进到一半"
    );
    assert_eq!(
        ol_rev.items[0].revisits[1].owner_words,
        "晚间回顾：挡掉插单，设计顺利收口"
    );

    // 4. Personal reviews:
    //    - `matter` gets NO deadline and is never swept (§觉4).
    //    - `weekly` in `drafted` (sent) sweeps to `not_discussed` preserving `delivery='sent'`.
    //    - `weekly` in `in_dialogue` sweeps to `not_discussed` with `delivery='replied'`.
    //    - Re-opening a swept review resets `deadline_at` so a follow-up sweep does NOT re-close it.
    //    - In Rest mode, overdue `daily` review is NOT hard-deleted and NOT marked `not_discussed`,
    //      so the owner can still submit reflection later by id.
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                let matter_rev = life::submit_personal_review_in_tx(
                    tx,
                    None,
                    PersonalReviewKindView::Matter,
                    "matter-1",
                    Some("项目收尾事实"),
                    None,
                    Some(PersonalReviewStatusView::Drafted),
                )
                .unwrap();
                assert!(
                    matter_rev.deadline_at.is_none(),
                    "matter review must have no deadline"
                );

                let sent_rev = life::submit_personal_review_in_tx(
                    tx,
                    None,
                    PersonalReviewKindView::Weekly,
                    "2026-W50",
                    Some("本周完成了 3 个核心 PR"),
                    None,
                    Some(PersonalReviewStatusView::Drafted),
                )
                .unwrap();
                let dlg_rev = life::submit_personal_review_in_tx(
                    tx,
                    None,
                    PersonalReviewKindView::Weekly,
                    "2026-W51",
                    Some("开启了半场对话"),
                    None,
                    Some(PersonalReviewStatusView::InDialogue),
                )
                .unwrap();
                tx.execute(
                    "UPDATE personal_reviews SET deadline_at = 1 WHERE id IN (?1, ?2)",
                    rusqlite::params![&sent_rev.id, &dlg_rev.id],
                )?;
                let swept = life::sweep_overdue_reviews_in_tx(tx)?;
                assert_eq!(swept, 2);

                let after_sent = life::get_personal_review(tx, &sent_rev.id)?.unwrap();
                assert_eq!(after_sent.status, PersonalReviewStatusView::NotDiscussed);
                assert_eq!(after_sent.delivery.as_deref(), Some("sent"));
                assert!(after_sent.owner_reflection.is_none());

                let after_dlg = life::get_personal_review(tx, &dlg_rev.id)?.unwrap();
                assert_eq!(after_dlg.status, PersonalReviewStatusView::NotDiscussed);
                assert_eq!(after_dlg.delivery.as_deref(), Some("replied"));

                // Re-open `sent_rev` into `in_dialogue`: must reset deadline so immediate sweep skips it.
                let reopened = life::submit_personal_review_in_tx(
                    tx,
                    Some(&sent_rev.id),
                    PersonalReviewKindView::Weekly,
                    "2026-W50",
                    None,
                    None,
                    Some(PersonalReviewStatusView::InDialogue),
                )
                .unwrap();
                assert!(reopened.deadline_at.is_some_and(|d| d > tx.now()));
                assert_eq!(life::sweep_overdue_reviews_in_tx(tx)?, 0);

                // In Rest mode, overdue `daily` review stays intact (not deleted, not `not_discussed`).
                let daily_rev = life::submit_personal_review_in_tx(
                    tx,
                    None,
                    PersonalReviewKindView::Daily,
                    "2026-12-15",
                    Some("今日草稿事实"),
                    None,
                    Some(PersonalReviewStatusView::InDialogue),
                )
                .unwrap();
                tx.execute(
                    "UPDATE personal_reviews SET deadline_at = 1 WHERE id = ?1",
                    [&daily_rev.id],
                )?;
                soul::set_water_level_in_tx(tx, true, &tz)?;
                let quiet_swept = life::sweep_overdue_reviews_in_tx(tx)?;
                assert_eq!(quiet_swept, 1);
                let intact = life::get_personal_review(tx, &daily_rev.id)?
                    .expect("Rest sweep must NEVER hard-delete daily review");
                assert_eq!(intact.status, PersonalReviewStatusView::InDialogue);
                assert!(intact.deadline_at.is_none());
                // Owner can still submit reflection later by id!
                let done = life::submit_personal_review_in_tx(
                    tx,
                    Some(&daily_rev.id),
                    PersonalReviewKindView::Daily,
                    "2026-12-15",
                    None,
                    Some("补记一句今天的感受"),
                    None,
                )
                .unwrap();
                assert_eq!(done.status, PersonalReviewStatusView::Done);

                // Switch back to Normal for subsequent tests.
                soul::set_water_level_in_tx(tx, false, &tz)?;
                Ok(())
            }
        })
        .await
        .unwrap();

    // 5. Self items (耗/养): 2-run inference threshold + dedupe + 3 owner-first -> `see_off` ->
    //    2 agent-first (`restore_after`) -> `confirmed` + clean window + `faded -> candidate` +
    //    Rest nourish one-shot flip.
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                let thresholds = life::MeasureThresholds::default();
                let one_run = life::propose_inferred_self_item_in_tx(
                    tx,
                    SelfItemKindView::Habit,
                    SelfItemPolarityView::Drain,
                    "熬夜前刷工单容易睡不着",
                    "仅一次出现",
                    &["run_1".into()],
                )
                .unwrap();
                assert!(one_run.is_none());

                let two_runs = life::propose_inferred_self_item_in_tx(
                    tx,
                    SelfItemKindView::Habit,
                    SelfItemPolarityView::Drain,
                    "临睡前看未读消息会拉长入睡时间",
                    "两场复盘都提到",
                    &["run_1".into(), "run_2".into()],
                )
                .unwrap()
                .expect("2 distinct runs create candidate");
                assert_eq!(two_runs.status, SelfItemStatusView::Candidate);
                // Dedupe same title
                let dup = life::propose_inferred_self_item_in_tx(
                    tx,
                    SelfItemKindView::Habit,
                    SelfItemPolarityView::Drain,
                    "临睡前看未读消息会拉长入睡时间",
                    "重复推断",
                    &["run_3".into(), "run_4".into()],
                )
                .unwrap()
                .unwrap();
                assert_eq!(dup.id, two_runs.id, "duplicate inferred item must dedupe");

                let habit = life::save_self_item_in_tx(
                    tx,
                    None,
                    SelfItemKindView::Habit,
                    SelfItemPolarityView::Drain,
                    "连轴开会超过 3 小时后容易急躁",
                    "下午 3 点后常见",
                    Some(SelfItemStatusView::Confirmed),
                    None,
                )
                .unwrap();
                for i in 1..=3 {
                    let (_nt, st) = life::record_noticing_in_tx(
                        tx,
                        &habit.id,
                        true,
                        false,
                        false,
                        Some(&format!("第 {i} 次我自己先觉察到并暂停了 10 分钟")),
                        None,
                        thresholds,
                    )
                    .unwrap();
                    if i < 3 {
                        assert_eq!(st, SelfItemStatusView::Confirmed);
                    } else {
                        assert_eq!(st, SelfItemStatusView::SeeOff);
                    }
                }

                // 2 consecutive agent-first noticings restore `see_off` -> `confirmed` (§寸3 restore_after).
                let (_nt, st1) = life::record_noticing_in_tx(
                    tx,
                    &habit.id,
                    false,
                    false,
                    false,
                    None,
                    Some("复盘记录看出又连轴了"),
                    thresholds,
                )
                .unwrap();
                assert_eq!(st1, SelfItemStatusView::SeeOff);
                let (_nt, st2) = life::record_noticing_in_tx(
                    tx,
                    &habit.id,
                    false,
                    false,
                    false,
                    None,
                    Some("连续第二次未察觉"),
                    thresholds,
                )
                .unwrap();
                assert_eq!(st2, SelfItemStatusView::Confirmed);

                // After restoring, a single owner-first noticing must NOT immediately re-promote!
                // Advance timestamp slightly in SQL to simulate later noticing past `restored_at`.
                tx.execute(
                    "UPDATE self_items SET restored_at = restored_at - 10 WHERE id = ?1",
                    [&habit.id],
                )?;
                let (_nt, st_after_one) = life::record_noticing_in_tx(
                    tx,
                    &habit.id,
                    true,
                    false,
                    false,
                    Some("这次先看到了"),
                    None,
                    thresholds,
                )
                .unwrap();
                assert_eq!(
                    st_after_one,
                    SelfItemStatusView::Confirmed,
                    "restored habit must require a fresh 3-streak, not reuse pre-restore noticings"
                );

                // Fading & revival to `candidate` (§寸4):
                tx.execute(
                    "UPDATE self_items SET last_evidence_at = 1 WHERE id = ?1",
                    [&habit.id],
                )?;
                assert_eq!(life::fade_stale_self_items_in_tx(tx, Some(180))?, 1);
                assert_eq!(
                    life::get_self_item(tx, &habit.id)?.unwrap().status,
                    SelfItemStatusView::Faded
                );
                // Passive agent-first echo does NOT revive a faded item; owner-first revives to `candidate`.
                let (_nt, still_faded) = life::record_noticing_in_tx(
                    tx,
                    &habit.id,
                    false,
                    false,
                    false,
                    Some("嗯对"),
                    None,
                    thresholds,
                )
                .unwrap();
                assert_eq!(still_faded, SelfItemStatusView::Faded);
                let (_nt, revived) = life::record_noticing_in_tx(
                    tx,
                    &habit.id,
                    true,
                    false,
                    false,
                    Some("今天又觉察到这条老习气了"),
                    None,
                    thresholds,
                )
                .unwrap();
                assert_eq!(revived, SelfItemStatusView::Candidate);

                // Rest nourish one-shot flip: empty in Normal, staged on entering Rest, gone after consume.
                let _nourish = life::save_self_item_in_tx(
                    tx,
                    None,
                    SelfItemKindView::Rhythm,
                    SelfItemPolarityView::Nourish,
                    "午后散步 20 分钟不带手机",
                    "散完步下午专注度明显回升",
                    Some(SelfItemStatusView::Confirmed),
                    None,
                )
                .unwrap();
                let normal_wb = life::life_workbench_view(tx, tx.now(), &tz, 20)?;
                assert!(
                    normal_wb.rest_nourish_cards.is_empty(),
                    "Normal mode must not return Rest nourish flip cards"
                );
                soul::set_water_level_in_tx(tx, true, &tz)?;
                let status = soul::soul_status_view(tx, tx.now(), &tz);
                assert!(
                    status
                        .rest_nourish_titles
                        .iter()
                        .any(|t| t.contains("午后散步"))
                );
                life::consume_rest_nourish_flip_in_tx(tx)?;
                assert!(
                    soul::soul_status_view(tx, tx.now(), &tz)
                        .rest_nourish_titles
                        .is_empty(),
                    "Rest nourish flip must fire only once (只翻这一次)"
                );
                soul::set_water_level_in_tx(tx, false, &tz)?;
                Ok(())
            }
        })
        .await
        .unwrap();

    // 6. `body_entries` validation, strictly consecutive 3-day check, ask-once latch, Rest
    //    suppression, AND real `weekly_work_checkup.tasks_done`.
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                // Invalid date string rejected cleanly.
                let bad_date = life::add_body_entry_in_tx(
                    tx,
                    Some("yesterday"),
                    BodyEntryKindView::DailySummary,
                    "无效日期测试",
                    Some(360),
                    Some(2),
                    None,
                    None,
                    &tz,
                );
                assert!(bad_date.is_err());

                // Non-consecutive dates (10, 12, 14) must NOT trigger the 3-consecutive-day hint!
                for (date, energy) in [("2026-12-10", 4), ("2026-12-12", 3), ("2026-12-14", 2)] {
                    life::add_body_entry_in_tx(
                        tx,
                        Some(date),
                        BodyEntryKindView::DailySummary,
                        "间隔日期记录",
                        Some(390),
                        Some(energy),
                        None,
                        None,
                        &tz,
                    )
                    .unwrap();
                }
                let wb_gap = life::life_workbench_view(tx, tx.now(), &tz, 30)?;
                assert!(
                    wb_gap.body_decline_hint.is_none(),
                    "non-consecutive dates must not trigger Rest hint"
                );

                // Strictly consecutive 3 days (13, 14, 15) declining energy -> hint appears ONCE.
                life::add_body_entry_in_tx(
                    tx,
                    Some("2026-12-13"),
                    BodyEntryKindView::DailySummary,
                    "精力尚可",
                    Some(420),
                    Some(4),
                    None,
                    None,
                    &tz,
                )
                .unwrap();
                life::add_body_entry_in_tx(
                    tx,
                    Some("2026-12-15"),
                    BodyEntryKindView::DailySummary,
                    "精力偏低",
                    Some(330),
                    Some(1),
                    None,
                    None,
                    &tz,
                )
                .unwrap();
                let wb_hit = life::life_workbench_view(tx, tx.now(), &tz, 30)?;
                assert!(wb_hit.body_decline_hint.as_deref().is_some_and(|h| h.contains("省心")));
                // Consume ask-once latch -> next read has no hint, and a 4th bad day (16) in the
                // same streak does NOT re-nag!
                life::consume_body_decline_hint_in_tx(tx)?;
                assert!(life::life_workbench_view(tx, tx.now(), &tz, 30)?.body_decline_hint.is_none());
                life::add_body_entry_in_tx(
                    tx,
                    Some("2026-12-16"),
                    BodyEntryKindView::DailySummary,
                    "第四天仍低",
                    Some(320),
                    Some(1),
                    None,
                    None,
                    &tz,
                )
                .unwrap();
                assert!(
                    life::life_workbench_view(tx, tx.now(), &tz, 30)?
                        .body_decline_hint
                        .is_none(),
                    "continuing same decline streak must not re-nag"
                );

                // Seed a real completed `tasks` row and assert `weekly_work_checkup.tasks_done == 1`.
                let now = tx.now();
                tx.execute(
                    "INSERT INTO lanes(id, kind, domain, role, created_at) VALUES ('task:t1', 'task', 'work', 'main', ?1)",
                    [now],
                )?;
                tx.execute(
                    "INSERT INTO tasks(id, lane, goal, status, created_at, ended_at)
                     VALUES ('t1', 'task:t1', '完成巡检脚本', 'done', ?1, ?1)",
                    [now],
                )?;
                let checkup = life::weekly_work_checkup(tx, now, &tz);
                assert_eq!(checkup.tasks_done, 1, "tasks_done must read `ended_at` cleanly");
                assert!(checkup.summary_line.contains("近 7 天完成任务 1 项"));
                Ok(())
            }
        })
        .await
        .unwrap();
}
