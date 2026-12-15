use jiff::civil::datetime;
use jiff::tz::{Offset, TimeZone};

use super::*;

/// A fictional owner at UTC+8 (no DST), so wall-clock expectations are exact.
fn tz() -> TimeZone {
    TimeZone::fixed(Offset::constant(8))
}

fn at(tz: &TimeZone, y: i16, mo: i8, d: i8, h: i8, mi: i8) -> i64 {
    tz.to_timestamp(datetime(y, mo, d, h, mi, 0, 0))
        .unwrap()
        .as_millisecond()
}

/// 2026-12-15 (a Tuesday) at `h:mi` local.
fn day(h: i8, mi: i8) -> i64 {
    at(&tz(), 2026, 12, 15, h, mi)
}

fn ctx(now_ms: i64) -> PushContext {
    PushContext::new(now_ms, tz())
}

const MIN: i64 = 60_000;

const ALL: [PushCategory; 14] = [
    PushCategory::WaitReplyDue,
    PushCategory::DraftApprovalDue,
    PushCategory::Approval,
    PushCategory::OwnerFollowup,
    PushCategory::AgentFollowup,
    PushCategory::AlertSecurity,
    PushCategory::AlertOps,
    PushCategory::Notice,
    PushCategory::OwnerTaskTerminal,
    PushCategory::MorningBriefing,
    PushCategory::TidyCard,
    PushCategory::Suggestion,
    PushCategory::ReviewOpening,
    PushCategory::PersonalProactive,
];

fn delivered(d: PushDecision) -> PushChannels {
    match d {
        PushDecision::Deliver { channels, .. } => channels,
        other => panic!("expected Deliver, got {other:?}"),
    }
}

#[test]
fn urgency_night_and_cap_are_fixed_per_category() {
    let urgent: Vec<_> = ALL.iter().filter(|c| c.is_urgent()).copied().collect();
    assert_eq!(
        urgent,
        [
            PushCategory::WaitReplyDue,
            PushCategory::DraftApprovalDue,
            PushCategory::Approval,
            PushCategory::OwnerFollowup,
            PushCategory::AlertSecurity
        ]
    );
    let night: Vec<_> = ALL
        .iter()
        .filter(|c| c.allowed_during_night())
        .copied()
        .collect();
    assert_eq!(
        night,
        [
            PushCategory::WaitReplyDue,
            PushCategory::DraftApprovalDue,
            PushCategory::OwnerFollowup,
            PushCategory::AlertSecurity,
            PushCategory::OwnerTaskTerminal,
        ]
    );
    for c in ALL {
        // Urgent messages never take a cap slot; the briefing and review openings neither.
        if c.is_urgent()
            || matches!(
                c,
                PushCategory::MorningBriefing
                    | PushCategory::ReviewOpening
                    | PushCategory::AlertOps
            )
        {
            assert!(!c.consumes_daily_cap(), "{c:?}");
        } else {
            assert!(c.consumes_daily_cap(), "{c:?}");
        }
    }
}

#[test]
fn category_serde_is_snake_case() {
    assert_eq!(
        serde_json::to_string(&PushCategory::WaitReplyDue).unwrap(),
        "\"wait_reply_due\""
    );
    let w: WaterLevel = serde_json::from_str(r#"{"level":"rest","since_ms":5}"#).unwrap();
    assert_eq!(w, WaterLevel::Rest { since_ms: 5 });
}

#[test]
fn default_config_matches_design() {
    let c = PushConfig::default();
    assert_eq!((c.quiet_minutes, c.max_delay_minutes), (5, 30));
    assert_eq!((c.night_from, c.night_to), ((22, 30), (8, 0)));
    assert_eq!((c.awake_minutes, c.presence_away_secs), (30, 180));
    assert_eq!(c.daily_cap, 6, "§寸2 默认 6 条");
    assert_eq!(
        (c.snooze_tonight_hour, c.morning_hour, c.morning_minute),
        (20, 8, 30)
    );
}

#[test]
fn rest_days_count_civil_days_in_owner_zone() {
    let tz = tz();
    assert_eq!(WaterLevel::Normal.days_in_rest(day(12, 0), &tz), 0);
    let w = WaterLevel::Rest {
        since_ms: day(23, 50),
    };
    assert!(w.is_rest());
    assert_eq!(w.days_in_rest(day(23, 59), &tz), 1);
    // 20 minutes later, but past local midnight: day 2.
    assert_eq!(w.days_in_rest(at(&tz, 2026, 12, 16, 0, 10), &tz), 2);
    assert_eq!(w.days_in_rest(at(&tz, 2026, 12, 17, 9, 0), &tz), 3);
    // Same instant seen from UTC is still the 15th there: 23:50+08 = 15:50Z.
    assert_eq!(
        w.days_in_rest(at(&tz, 2026, 12, 16, 0, 10), &TimeZone::UTC),
        1
    );
    // A clock before the switch never yields 0 or a panic.
    assert_eq!(w.days_in_rest(day(1, 0), &tz), 1);
}

#[test]
fn expired_past_send_by() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(12, 0));
    c.send_by_ms = Some(day(12, 0));
    assert_eq!(
        evaluate_push(PushCategory::WaitReplyDue, &c, &cfg),
        PushDecision::Expired
    );
    c.send_by_ms = Some(day(12, 1));
    assert!(matches!(
        evaluate_push(PushCategory::WaitReplyDue, &c, &cfg),
        PushDecision::Deliver { .. }
    ));
}

#[test]
fn presence_suppresses_or_counts_only() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(12, 0));
    c.foreground_last_active_ms = Some(day(12, 0) - 60_000);
    c.viewing_same_item = true;
    assert_eq!(
        evaluate_push(PushCategory::Approval, &c, &cfg),
        PushDecision::Suppress
    );
    c.viewing_same_item = false;
    for cat in ALL {
        let d = evaluate_push(cat, &c, &cfg);
        if cat.is_admin_alert() {
            let ch = delivered(d);
            assert!(ch.admin_channel && ch.app_count, "{cat:?}");
            assert!(
                !ch.feishu_dm && !ch.fcm,
                "{cat:?}: no owner push while present"
            );
        } else {
            assert_eq!(d, PushDecision::AppCountOnly, "{cat:?}");
        }
    }
    // 3 minutes without input = away: pushes resume.
    c.foreground_last_active_ms = Some(day(12, 0) - 180_000);
    c.viewing_same_item = true;
    assert!(matches!(
        evaluate_push(PushCategory::Approval, &c, &cfg),
        PushDecision::Deliver { .. }
    ));
}

#[test]
fn rest_level_keeps_soft_pushes_in_the_client() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(12, 0));
    c.water_level = WaterLevel::Rest {
        since_ms: day(9, 0),
    };
    for cat in [
        PushCategory::TidyCard,
        PushCategory::Suggestion,
        PushCategory::Notice,
        PushCategory::AgentFollowup,
    ] {
        assert_eq!(
            evaluate_push(cat, &c, &cfg),
            PushDecision::AppCountOnly,
            "{cat:?}"
        );
    }
    for cat in [
        PushCategory::Approval,
        PushCategory::WaitReplyDue,
        PushCategory::OwnerFollowup,
        PushCategory::OwnerTaskTerminal,
        PushCategory::AlertSecurity,
        PushCategory::AlertOps,
        PushCategory::MorningBriefing,
    ] {
        assert!(
            matches!(evaluate_push(cat, &c, &cfg), PushDecision::Deliver { .. }),
            "{cat:?} still goes out in 省心"
        );
    }
}

#[test]
fn night_window_boundaries() {
    let cfg = PushConfig::default();
    let tz = tz();
    assert!(!is_night(day(22, 29), &tz, &cfg));
    assert!(is_night(day(22, 30), &tz, &cfg));
    assert!(is_night(day(0, 0), &tz, &cfg));
    assert!(is_night(day(7, 59), &tz, &cfg));
    assert!(!is_night(day(8, 0), &tz, &cfg));
    // The same instant is daytime for a UTC owner.
    assert!(!is_night(day(23, 0), &TimeZone::UTC, &cfg));
}

#[test]
fn night_buffers_to_night_end_except_allowed() {
    let cfg = PushConfig::default();
    let c = ctx(day(23, 0));
    let next_8 = at(&tz(), 2026, 12, 16, 8, 0);
    for cat in ALL {
        let d = evaluate_push(cat, &c, &cfg);
        if cat.allowed_during_night() {
            assert!(matches!(d, PushDecision::Deliver { .. }), "{cat:?}: {d:?}");
        } else {
            assert_eq!(
                d,
                PushDecision::BufferForMorning { at_ms: next_8 },
                "{cat:?}"
            );
        }
    }
    // Before dawn: the same morning, not the next day.
    assert_eq!(
        evaluate_push(PushCategory::Approval, &ctx(day(7, 59)), &cfg),
        PushDecision::BufferForMorning { at_ms: day(8, 0) }
    );
}

#[test]
fn owner_awake_at_night_counts_as_day() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(23, 0));
    c.last_owner_message_ms = Some(day(22, 40));
    assert!(matches!(
        evaluate_push(PushCategory::Notice, &c, &cfg),
        PushDecision::Deliver { .. }
    ));
    c.last_owner_message_ms = Some(day(22, 30));
    assert!(matches!(
        evaluate_push(PushCategory::Notice, &c, &cfg),
        PushDecision::BufferForMorning { .. }
    ));
}

#[test]
fn owner_awake_at_night_delays_instead_of_buffering_when_still_awake_at_until() {
    let cfg = PushConfig::default();
    // Owner just typed at 23:00; non-urgent push arrives at 23:01.
    // Quiet window ends at 23:05, still well inside the 30-minute awake window (until 23:30).
    let mut c = ctx(day(23, 1));
    c.last_owner_message_ms = Some(day(23, 0));
    c.last_chat_activity_ms = Some(day(23, 0));
    assert_eq!(
        evaluate_push(PushCategory::Notice, &c, &cfg),
        PushDecision::Delay {
            until_ms: day(23, 5)
        }
    );

    // If the quiet delay extends past the 30-minute awake window (22:32 + 30m = 23:02 < 23:04),
    // it buffers until morning.
    let mut expiring = ctx(day(22, 59));
    expiring.last_owner_message_ms = Some(day(22, 32));
    expiring.last_chat_activity_ms = Some(day(22, 59));
    assert_eq!(
        evaluate_push(PushCategory::Notice, &expiring, &cfg),
        PushDecision::BufferForMorning {
            at_ms: at(&tz(), 2026, 12, 16, 8, 0)
        }
    );
}

#[test]
fn post_chat_quiet_window_delays_non_urgent() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(15, 0));
    c.last_chat_activity_ms = Some(day(15, 0) - 2 * MIN);
    assert_eq!(
        evaluate_push(PushCategory::OwnerTaskTerminal, &c, &cfg),
        PushDecision::Delay {
            until_ms: day(15, 3)
        }
    );
    // Urgent ones never wait.
    assert!(matches!(
        evaluate_push(PushCategory::WaitReplyDue, &c, &cfg),
        PushDecision::Deliver { .. }
    ));
    // Quiet already over.
    c.last_chat_activity_ms = Some(day(15, 0) - 5 * MIN);
    assert!(matches!(
        evaluate_push(PushCategory::OwnerTaskTerminal, &c, &cfg),
        PushDecision::Deliver { .. }
    ));
    // A run in progress: ask again a quiet window later.
    c.run_active = true;
    assert_eq!(
        evaluate_push(PushCategory::Notice, &c, &cfg),
        PushDecision::Delay {
            until_ms: day(15, 5)
        }
    );
}

#[test]
fn quiet_delay_is_capped_from_enqueue_time() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(15, 0));
    c.run_active = true;
    c.enqueued_at_ms = day(14, 32);
    // Cap = 15:02, earlier than now + 5.
    assert_eq!(
        evaluate_push(PushCategory::Notice, &c, &cfg),
        PushDecision::Delay {
            until_ms: day(15, 2)
        }
    );
    c.enqueued_at_ms = day(14, 30);
    assert!(matches!(
        evaluate_push(PushCategory::Notice, &c, &cfg),
        PushDecision::Deliver { .. }
    ));
}

#[test]
fn quiet_delay_crossing_into_night_goes_to_morning_batch() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(22, 27));
    c.last_chat_activity_ms = Some(day(22, 26));
    assert_eq!(
        evaluate_push(PushCategory::TidyCard, &c, &cfg),
        PushDecision::BufferForMorning {
            at_ms: at(&tz(), 2026, 12, 16, 8, 0)
        }
    );
    // Night-allowed categories keep their delay.
    assert_eq!(
        evaluate_push(PushCategory::OwnerTaskTerminal, &c, &cfg),
        PushDecision::Delay {
            until_ms: day(22, 31)
        }
    );
}

#[test]
fn daily_cap_buffers_into_next_briefing() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(15, 0));
    c.proactive_sent_today = 6;
    let tomorrow_830 = at(&tz(), 2026, 12, 16, 8, 30);
    assert_eq!(
        evaluate_push(PushCategory::Suggestion, &c, &cfg),
        PushDecision::BufferForMorning {
            at_ms: tomorrow_830
        }
    );
    assert!(matches!(
        evaluate_push(PushCategory::Approval, &c, &cfg),
        PushDecision::Deliver {
            consumes_cap: false,
            ..
        }
    ));
    assert!(matches!(
        evaluate_push(PushCategory::MorningBriefing, &c, &cfg),
        PushDecision::Deliver { .. }
    ));
    c.proactive_sent_today = 5;
    assert!(matches!(
        evaluate_push(PushCategory::Suggestion, &c, &cfg),
        PushDecision::Deliver {
            consumes_cap: true,
            ..
        }
    ));
}

#[test]
fn snoozed_tonight_takes_a_slot_morning_snoozes_do_not() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(20, 0));
    c.snoozed = Some(SnoozePreset::Tonight);
    assert!(matches!(
        evaluate_push(PushCategory::Approval, &c, &cfg),
        PushDecision::Deliver {
            consumes_cap: true,
            ..
        }
    ));
    c.proactive_sent_today = 6;
    assert!(matches!(
        evaluate_push(PushCategory::Approval, &c, &cfg),
        PushDecision::BufferForMorning { .. }
    ));
    let mut m = ctx(day(8, 30));
    m.snoozed = Some(SnoozePreset::TomorrowMorning);
    m.proactive_sent_today = 6;
    assert!(matches!(
        evaluate_push(PushCategory::Suggestion, &m, &cfg),
        PushDecision::Deliver {
            consumes_cap: false,
            ..
        }
    ));
}

#[test]
fn channels_follow_d1_and_d15() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(15, 0));
    c.has_fcm_token = true;
    let urgent = delivered(evaluate_push(PushCategory::Approval, &c, &cfg));
    assert!(urgent.fcm && urgent.feishu_dm && !urgent.feishu_only_if_fcm_fails);
    let soft = delivered(evaluate_push(PushCategory::Notice, &c, &cfg));
    assert!(soft.fcm && soft.feishu_dm && soft.feishu_only_if_fcm_fails);
    let sec = delivered(evaluate_push(PushCategory::AlertSecurity, &c, &cfg));
    assert!(sec.admin_channel && sec.fcm && !sec.feishu_dm);
    c.has_fcm_token = false;
    let soft = delivered(evaluate_push(PushCategory::Notice, &c, &cfg));
    assert!(!soft.fcm && soft.feishu_dm && !soft.feishu_only_if_fcm_fails);
}

#[test]
fn personal_proactive_never_previews_content_externally() {
    let cfg = PushConfig::default();
    let mut c = ctx(day(15, 0));
    c.has_fcm_token = true;
    let ch = delivered(evaluate_push(PushCategory::PersonalProactive, &c, &cfg));
    assert!(ch.redact_external_preview);
    for cat in ALL {
        if cat == PushCategory::PersonalProactive {
            continue;
        }
        if let PushDecision::Deliver { channels, .. } = evaluate_push(cat, &c, &cfg) {
            assert!(!channels.redact_external_preview, "{cat:?}");
        }
    }
}

#[test]
fn snooze_presets() {
    let cfg = PushConfig::default();
    let tz = tz();
    let now = day(10, 0);
    assert_eq!(
        compute_snooze_until(SnoozePreset::Tonight, now, &tz, &cfg),
        Some(day(20, 0))
    );
    assert_eq!(
        compute_snooze_until(SnoozePreset::Tonight, day(20, 0), &tz, &cfg),
        None
    );
    assert_eq!(
        compute_snooze_until(SnoozePreset::Tonight, day(19, 59), &tz, &cfg),
        Some(day(20, 0))
    );
    assert_eq!(
        compute_snooze_until(SnoozePreset::TomorrowMorning, day(23, 30), &tz, &cfg),
        Some(at(&tz, 2026, 12, 16, 8, 30))
    );
    // Tuesday the 15th → Monday the 21st.
    assert_eq!(
        compute_snooze_until(SnoozePreset::NextMonday, now, &tz, &cfg),
        Some(at(&tz, 2026, 12, 21, 8, 30))
    );
    // On a Monday: the Monday after, not today.
    assert_eq!(
        compute_snooze_until(
            SnoozePreset::NextMonday,
            at(&tz, 2026, 12, 21, 7, 0),
            &tz,
            &cfg
        ),
        Some(at(&tz, 2026, 12, 28, 8, 30))
    );
    // Sunday → tomorrow.
    assert_eq!(
        compute_snooze_until(
            SnoozePreset::NextMonday,
            at(&tz, 2026, 12, 20, 22, 0),
            &tz,
            &cfg
        ),
        Some(at(&tz, 2026, 12, 21, 8, 30))
    );
}

#[test]
fn snooze_presets_hidden_past_send_by() {
    let cfg = PushConfig::default();
    let tz = tz();
    let all = available_snooze_presets(day(10, 0), &tz, None, &cfg);
    assert_eq!(
        all.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        [
            SnoozePreset::Tonight,
            SnoozePreset::TomorrowMorning,
            SnoozePreset::NextMonday
        ]
    );
    let only_tonight = available_snooze_presets(day(10, 0), &tz, Some(day(21, 0)), &cfg);
    assert_eq!(only_tonight, vec![(SnoozePreset::Tonight, day(20, 0))]);
    // A preset landing exactly on send_by would already be void.
    assert!(available_snooze_presets(day(10, 0), &tz, Some(day(20, 0)), &cfg).is_empty());
    let evening = available_snooze_presets(day(20, 30), &tz, None, &cfg);
    assert!(evening.iter().all(|(p, _)| *p != SnoozePreset::Tonight));
    assert_eq!(evening.len(), 2);
}

#[test]
fn snooze_across_dst_uses_local_wall_clock() {
    let cfg = PushConfig::default();
    let ny = TimeZone::get("America/New_York").unwrap();
    // 2026-03-08 is the US spring-forward day; 08:30 that morning is EDT (UTC-4).
    let now = at(&ny, 2026, 3, 7, 10, 0);
    let got = compute_snooze_until(SnoozePreset::TomorrowMorning, now, &ny, &cfg).unwrap();
    let want = TimeZone::UTC
        .to_timestamp(datetime(2026, 3, 8, 12, 30, 0, 0))
        .unwrap()
        .as_millisecond();
    assert_eq!(got, want);
    // And night still ends at 08:00 local on that day.
    let night = evaluate_push(
        PushCategory::Notice,
        &PushContext::new(at(&ny, 2026, 3, 8, 1, 0), ny.clone()),
        &cfg,
    );
    assert_eq!(
        night,
        PushDecision::BufferForMorning {
            at_ms: at(&ny, 2026, 3, 8, 8, 0)
        }
    );
}

#[test]
fn fingerprint_normalization() {
    assert_eq!(normalize_fingerprint("  Hello,   World!! "), "hello world");
    assert_eq!(normalize_fingerprint("要不要 早点睡？"), "要不要 早点睡");
    assert_eq!(normalize_fingerprint("「早点睡」——好吗"), "早点睡 好吗");
    assert_eq!(
        normalize_fingerprint("ÄBC"),
        "Äbc",
        "only ASCII is case-folded"
    );
    assert_eq!(normalize_fingerprint("!!!"), "");
}

#[test]
fn bigram_similarity_cjk_and_english() {
    assert!((bigram_jaccard("早点睡", "早点睡！") - 1.0).abs() < f32::EPSILON);
    let s = bigram_jaccard("建议你每天早上跑步半小时", "建议你每天早上去跑步半小时");
    assert!(s >= DEFAULT_DISMISS_THRESHOLD, "{s}");
    assert!(bigram_jaccard("建议你每天早上跑步半小时", "周五把报销单交给财务") < 0.2);
    let e = bigram_jaccard(
        "Remember to drink more water",
        "remember to drink more water daily",
    );
    assert!(e >= DEFAULT_DISMISS_THRESHOLD, "{e}");
    assert!(bigram_jaccard("Remember to drink more water", "Book the dentist") < 0.2);
    assert_eq!(bigram_jaccard("", "abc"), 0.0);
    assert_eq!(bigram_jaccard("。。", "。。"), 0.0);
    assert!((bigram_jaccard("睡", "睡") - 1.0).abs() < f32::EPSILON);
}

fn rec(id: &str, kind: DismissalKind, text: &str, at_ms: i64) -> DismissalRecord {
    DismissalRecord {
        id: id.to_owned(),
        kind,
        fingerprint: normalize_fingerprint(text),
        reason: Some("不需要".to_owned()),
        dismissed_at_ms: at_ms,
        retried_once: false,
        permanent: false,
    }
}

#[test]
fn dismissal_blocks_then_allows_one_retry_then_permanent() {
    let k = DismissalKind::Suggestion;
    let mut records = Vec::new();
    let idx = record_dismissal(
        &mut records,
        k,
        "建议你每天早上跑步半小时",
        Some("膝盖不好".to_owned()),
        1,
        "d1",
    );
    assert_eq!(idx, 0);
    let paraphrase = "建议你每天早上去跑步半小时";
    assert_eq!(
        check_dismissal(k, paraphrase, false, &records, DEFAULT_DISMISS_THRESHOLD),
        DismissalVerdict::Suppress {
            matched_id: "d1".to_owned(),
            permanent: false
        }
    );
    assert_eq!(
        check_dismissal(k, paraphrase, true, &records, DEFAULT_DISMISS_THRESHOLD),
        DismissalVerdict::AllowRetryWithEvidence {
            prior_id: "d1".to_owned(),
            prior_reason: Some("膝盖不好".to_owned())
        }
    );
    // Raised once with evidence.
    records[0].retried_once = true;
    assert!(matches!(
        check_dismissal(k, paraphrase, true, &records, DEFAULT_DISMISS_THRESHOLD),
        DismissalVerdict::Suppress {
            permanent: false,
            ..
        }
    ));
    // Dismissed again → permanent, even with more evidence.
    let idx = record_dismissal(&mut records, k, paraphrase, None, 2, "d2");
    assert_eq!((idx, records.len()), (0, 1));
    assert!(records[0].permanent);
    assert_eq!(records[0].reason.as_deref(), Some("膝盖不好"));
    assert_eq!(
        check_dismissal(k, paraphrase, true, &records, DEFAULT_DISMISS_THRESHOLD),
        DismissalVerdict::Suppress {
            matched_id: "d1".to_owned(),
            permanent: true
        }
    );
    // Other kinds and unrelated texts pass.
    assert_eq!(
        check_dismissal(
            DismissalKind::Reminder,
            paraphrase,
            false,
            &records,
            DEFAULT_DISMISS_THRESHOLD
        ),
        DismissalVerdict::Allow
    );
    assert_eq!(
        check_dismissal(
            k,
            "周五把报销单交给财务",
            false,
            &records,
            DEFAULT_DISMISS_THRESHOLD
        ),
        DismissalVerdict::Allow
    );
    assert_eq!(
        check_dismissal(k, "？？", false, &records, DEFAULT_DISMISS_THRESHOLD),
        DismissalVerdict::Allow
    );
}

#[test]
fn exact_fingerprint_never_expires_fuzzy_uses_window() {
    let k = DismissalKind::HabitCandidate;
    let mut records = vec![rec("old", k, "Read the Docs Daily", 0)];
    for i in 1..=60 {
        records.push(rec(
            &format!("n{i}"),
            k,
            &format!("filler item number {i}"),
            i,
        ));
    }
    let m = DismissalMatcher {
        threshold: DEFAULT_DISMISS_THRESHOLD,
        window: 50,
    };
    // Exact match on the oldest record, beyond the window.
    assert!(matches!(
        m.check(k, "read the docs, daily!", false, &records),
        DismissalVerdict::Suppress { .. }
    ));
    // A paraphrase of it is outside the fuzzy window.
    assert_eq!(
        m.check(k, "read the docs daily please", false, &records),
        DismissalVerdict::Allow
    );
    // With an unbounded window it matches.
    assert!(matches!(
        check_dismissal(
            k,
            "read the docs daily please",
            false,
            &records,
            DEFAULT_DISMISS_THRESHOLD
        ),
        DismissalVerdict::Suppress { .. }
    ));
}

#[test]
fn truncate_chars_is_utf8_safe() {
    assert_eq!(truncate_chars("早点睡觉", 10), "早点睡觉");
    assert_eq!(truncate_chars("早点睡觉吧", 3), "早点…");
    assert_eq!(truncate_chars("abc", 0), "");
    assert_eq!(truncate_chars("👋🏽👋🏽👋🏽", 2).chars().count(), 2);
}
