//! Integration tests for Wave 3 Five-Rings Rear-Three-Rings & Life Depth:
//! - Schema v13 (`readings`, `crosschecks`, `outlooks`, `personal_reviews`, `self_items`,
//!   `noticings`, `life_notes`, `body_entries`)
//! - Offline deterministic `liuyao` casting + frozen-hash verification + append-only revisit
//! - Multi-perspective `crosschecks` (6 optional slots) + append-only revisit
//! - `outlooks` item cap (§寸1: day <= 1, week/month <= 3) + append-only revisit
//! - `personal_reviews` + code-driven `not_discussed` auto-sweep (respecting Rest quiet days!)
//! - `self_items` (耗/养) 2-run inference threshold + `noticings` auto-`see_off` after 3 owner-first
//!   + `fade_stale_self_items_in_tx` + Rest nourish flip into `SoulStatusView`
//! - `life_notes` & `body_entries` (strict isolation, 3-day decline hint) + `weekly_work_checkup`

use jiff::tz::{Offset, TimeZone};
use tempfile::TempDir;
use ut_hub::life;
use ut_hub::soul;
use ut_hub::store::{SCHEMA_VERSION, Store, StoreOptions};
use ut_protocol::api::views::{
    BodyEntryKindView, CrosscheckSourcesView, LearningDomainView, OutlookHorizonView,
    OutlookItemView, PersonalReviewKindView, PersonalReviewStatusView, RevisitFeelingView,
    SelfItemKindView, SelfItemPolarityView, SelfItemStatusView,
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

    // 1. Offline deterministic Liuyao casting -> frozen reading -> append-only revisit.
    let (reading, cast) = store
        .write({
            let tz = tz.clone();
            move |tx| {
                life::cast_liuyao_and_record_in_tx(
                    tx,
                    "本月跨部门评审推进节奏",
                    "coins",
                    None,
                    Some([9, 7, 7, 7, 7, 7]),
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

    let revisited = store
        .write({
            let rid = reading.id.clone();
            move |tx| {
                life::revisit_reading_in_tx(
                    tx,
                    &rid,
                    RevisitFeelingView::Resonant,
                    "推进顺利但前期沟通的确要更细",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(revisited.status, "revisited");
    assert_eq!(revisited.claim, orig_claim, "frozen claim must never mutate");
    assert_eq!(revisited.frozen_hash, orig_hash);
    assert_eq!(revisited.feeling, Some(RevisitFeelingView::Resonant));

    // 2. Multi-perspective crosscheck (optional slots, highlights divergences) + revisit.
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

    // 3. Outlook caps (§寸1: day <= 1, week <= 3) + append-only revisit.
    let day_cap_err = store
        .write(|tx| {
            Ok::<_, ut_hub::store::StoreError>(life::create_outlook_in_tx(
                tx,
                OutlookHorizonView::Day,
                "2026-12-15",
                "收心推进一件大事",
                &[
                    OutlookItemView {
                        text: "上午专注完成设计收口".into(),
                        why_refs: vec![],
                        look_for: "是否被打断".into(),
                        revisit_at: None,
                        owner_words: None,
                        feeling: None,
                    },
                    OutlookItemView {
                        text: "第二条超限建议".into(),
                        why_refs: vec![],
                        look_for: String::new(),
                        revisit_at: None,
                        owner_words: None,
                        feeling: None,
                    },
                ],
                &[],
            ))
        })
        .await
        .unwrap();
    assert!(day_cap_err.is_err(), "day outlook must cap at 1 item");

    let ol = store
        .write(|tx| {
            life::create_outlook_in_tx(
                tx,
                OutlookHorizonView::Week,
                "2026-W51",
                "先稳节奏再提速",
                &[OutlookItemView {
                    text: "周三前完成接口冻结，不做临时加项".into(),
                    why_refs: vec!["rd_1".into()],
                    look_for: "周三下班前状态".into(),
                    revisit_at: None,
                    owner_words: None,
                    feeling: None,
                }],
                &[],
            )
            .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
        })
        .await
        .unwrap();
    let ol_rev = store
        .write({
            let oid = ol.id.clone();
            move |tx| {
                life::revisit_outlook_in_tx(
                    tx,
                    &oid,
                    Some(0),
                    RevisitFeelingView::Resonant,
                    "挡掉了两个临时加项，节奏稳住了",
                )
                .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
            }
        })
        .await
        .unwrap();
    assert_eq!(ol_rev.status, "revisited");
    assert_eq!(ol_rev.items[0].feeling, Some(RevisitFeelingView::Resonant));

    // 4. Personal reviews auto-sweep `not_discussed` in Normal mode (AI never ghostwrites!).
    let open_rev = store
        .write(|tx| {
            life::submit_personal_review_in_tx(
                tx,
                None,
                PersonalReviewKindView::Weekly,
                "2026-W50",
                Some("本周完成了 3 个核心 PR"),
                None,
                Some(PersonalReviewStatusView::Drafted),
            )
            .map_err(|e| ut_hub::store::StoreError::Io(std::io::Error::other(e)))
        })
        .await
        .unwrap();
    store
        .write({
            let pid = open_rev.id.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                tx.execute(
                    "UPDATE personal_reviews SET deadline_at = 1 WHERE id = ?1",
                    [&pid],
                )?;
                let swept = life::sweep_overdue_reviews_in_tx(tx)?;
                assert_eq!(swept, 1);
                let after = life::get_personal_review(tx, &pid)?.unwrap();
                assert_eq!(after.status, PersonalReviewStatusView::NotDiscussed);
                assert!(after.owner_reflection.is_none());
                Ok(())
            }
        })
        .await
        .unwrap();

    // 5. Self items (耗/养): 2-run inference threshold + 3 owner-first noticings -> `see_off` + Rest nourish flip.
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                // Inferred candidate with only 1 run_id MUST be ignored (§改1).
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

                // 2 distinct run_ids creates a `candidate`.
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

                // Owner-confirmed habit -> 3 owner-first noticings automatically promote to `see_off` (§寸3).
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
                        Some(&format!("第 {i} 次我自己先觉察到并暂停了 10 分钟")),
                        None,
                    )
                    .unwrap();
                    if i < 3 {
                        assert_eq!(st, SelfItemStatusView::Confirmed);
                    } else {
                        assert_eq!(st, SelfItemStatusView::SeeOff);
                    }
                }

                // Confirmed `nourish` (养) item flips into SoulStatusView when entering Rest (§寸6).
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
                soul::set_water_level_in_tx(tx, true, &tz)?;
                let status = soul::soul_status_view(tx, tx.now(), &tz);
                assert!(
                    status
                        .rest_nourish_titles
                        .iter()
                        .any(|t| t.contains("午后散步"))
                );
                Ok(())
            }
        })
        .await
        .unwrap();

    // 6. 3-second `life_notes` & `body_entries` (3-day decline hint + full `life_workbench_view`).
    store
        .write({
            let tz = tz.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                life::add_life_note_in_tx(
                    tx,
                    "今天先把边界划清，不急着一次答完所有问题",
                    LearningDomainView::Personal,
                    Some("desktop"),
                    None,
                )
                .unwrap();
                for (date, energy, sleep) in [
                    ("2026-12-13", 4, 420),
                    ("2026-12-14", 3, 390),
                    ("2026-12-15", 2, 330),
                ] {
                    life::add_body_entry_in_tx(
                        tx,
                        Some(date),
                        BodyEntryKindView::DailySummary,
                        "精力略下滑",
                        Some(sleep),
                        Some(energy),
                        Some(6500),
                        None,
                        &tz,
                    )
                    .unwrap();
                }
                let wb = life::life_workbench_view(tx, tx.now(), &tz, 30)?;
                assert_eq!(wb.readings.len(), 1);
                assert_eq!(wb.crosschecks.len(), 1);
                assert_eq!(wb.outlooks.len(), 1);
                assert_eq!(wb.life_notes.len(), 1);
                assert_eq!(wb.body_entries.len(), 3);
                assert!(
                    wb.body_decline_hint
                        .as_deref()
                        .is_some_and(|h| h.contains("省心")),
                    "3-day declining energy must produce gentle rest hint"
                );
                assert_eq!(wb.noticings_month_owner_first, 3);
                assert!(!wb.timeline.is_empty());
                assert!(wb.weekly_checkup.summary_line.contains("近 7 天"));
                Ok(())
            }
        })
        .await
        .unwrap();
}
