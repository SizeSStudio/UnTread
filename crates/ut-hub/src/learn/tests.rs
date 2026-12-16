use super::*;
use crate::push::{DEFAULT_DISMISS_THRESHOLD, check_dismissal};

const ALICE: &str = "person:alice";
const BOB: &str = "mail:bob@localhost";

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

#[test]
fn edit_ratio_basics_and_cjk() {
    assert!(approx(compute_edit_ratio("", ""), 0.0));
    assert!(approx(compute_edit_ratio("同一句话", "同一句话"), 0.0));
    assert!(approx(compute_edit_ratio("abc", ""), 1.0));
    assert!(approx(compute_edit_ratio("", "你好"), 1.0));
    assert!(approx(compute_edit_ratio("你好世界", "你好世间"), 0.25));
    assert!(approx(compute_edit_ratio("kitten", "sitting"), 3.0 / 7.0));
    // Emoji and CJK count as one char each, never split bytes.
    assert!(approx(compute_edit_ratio("好👍", "好👎"), 0.5));
}

#[test]
fn edit_ratio_stays_bounded_on_long_inputs() {
    let a: String = (0..6_000)
        .map(|i| if i % 3 == 0 { '甲' } else { '乙' })
        .collect();
    let b: String = (0..5_000)
        .map(|i| if i % 2 == 0 { '丙' } else { '乙' })
        .collect();
    let start = std::time::Instant::now();
    let r = compute_edit_ratio(&a, &b);
    assert!((0.0..=1.0).contains(&r), "{r}");
    assert!(r > 0.1);
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    // A long shared prefix/suffix with a short change is still exact.
    let base = "前".repeat(10_000);
    let r = compute_edit_ratio(&format!("{base}甲{base}"), &format!("{base}乙{base}"));
    assert!(approx(r, 1.0 / 20_001.0));
}

fn extract(signal: &OutboxLearningSignal, domain: LearningDomain) -> Vec<LearnedItem> {
    extract_learning_candidates(signal, Some(ALICE), domain, "outbox:ob_test1", 1_000)
}

#[test]
fn small_edit_without_note_only_reinforces_example() {
    let items = extract(
        &OutboxLearningSignal::EditedThenApproved {
            original_body: "周五下午三点的会照常开，材料我今晚发你，有问题随时说。".to_owned(),
            final_body: "周五下午三点的会照常开，材料我今晚发你，有问题随时说～".to_owned(),
            owner_note: None,
        },
        LearningDomain::Work,
    );
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, LearnedKind::FewShotExample);
    assert!(items[0].content.ends_with('～'));
}

#[test]
fn big_edit_emits_style_note_and_example() {
    let items = extract(
        &OutboxLearningSignal::EditedThenApproved {
            original_body: "您好，关于周五的会议，烦请您确认是否方便参加。".to_owned(),
            final_body: "周五的会你能来吗？".to_owned(),
            owner_note: None,
        },
        LearningDomain::Work,
    );
    let kinds: Vec<_> = items.iter().map(|i| i.kind).collect();
    assert_eq!(kinds, [LearnedKind::StyleNote, LearnedKind::FewShotExample]);
    assert!(items[0].content.starts_with("改稿"), "{}", items[0].content);
    assert_eq!(items[1].content, "周五的会你能来吗？");
    for i in &items {
        assert_eq!(i.recipient_key.as_deref(), Some(ALICE));
        assert_eq!(i.domain, LearningDomain::Work);
        assert_eq!(i.provenance, "outbox:ob_test1");
        assert_eq!(i.status, LearnedStatus::Active);
        assert!(i.id.starts_with("ln_"));
    }
}

#[test]
fn owner_note_is_kept_verbatim() {
    let items = extract(
        &OutboxLearningSignal::EditedThenApproved {
            original_body: "好的".to_owned(),
            final_body: "好的".to_owned(),
            owner_note: Some("  对她别用敬语  ".to_owned()),
        },
        LearningDomain::Personal,
    );
    assert_eq!(items[0].kind, LearnedKind::StyleNote);
    assert_eq!(items[0].content, "对她别用敬语");
}

#[test]
fn rejected_and_direct_reply_and_original() {
    let r = extract(
        &OutboxLearningSignal::Rejected {
            draft_body: "x".to_owned(),
            reason: Some("太长了".to_owned()),
        },
        LearningDomain::Work,
    );
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].content, "给该对象起草时避免：太长了");
    assert!(
        extract(
            &OutboxLearningSignal::Rejected {
                draft_body: "x".to_owned(),
                reason: Some("   ".to_owned()),
            },
            LearningDomain::Work,
        )
        .is_empty()
    );
    let d = extract(
        &OutboxLearningSignal::OwnerRepliedDirectly {
            draft_body: "草稿".to_owned(),
            owner_actual_body: "  收到，明天给你答复。  ".to_owned(),
        },
        LearningDomain::Work,
    );
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].kind, LearnedKind::FewShotExample);
    assert_eq!(d[0].content, "收到，明天给你答复。");
    let o = extract(
        &OutboxLearningSignal::OriginalApproved {
            body: "好，就这么定。".to_owned(),
        },
        LearningDomain::Work,
    );
    assert_eq!(o[0].kind, LearnedKind::FewShotExample);
    // Long bodies are bounded, char-safely.
    let long = extract(
        &OutboxLearningSignal::OriginalApproved {
            body: "长".repeat(2_000),
        },
        LearningDomain::Work,
    );
    assert_eq!(long[0].content.chars().count(), FEW_SHOT_MAX_CHARS);
}

#[test]
fn ids_are_stable_and_scoped() {
    let sig = OutboxLearningSignal::OriginalApproved {
        body: "好，就这么定。".to_owned(),
    };
    let a = extract(&sig, LearningDomain::Work);
    let b = extract(&sig, LearningDomain::Work);
    assert_eq!(a[0].id, b[0].id);
    let p = extract(&sig, LearningDomain::Personal);
    assert_ne!(a[0].id, p[0].id);
    let other = extract_learning_candidates(&sig, Some(BOB), LearningDomain::Work, "outbox:x", 1);
    assert_ne!(a[0].id, other[0].id);
}

#[test]
fn veto_records_a_permanent_dismissal() {
    let mut item = extract(
        &OutboxLearningSignal::Rejected {
            draft_body: "x".to_owned(),
            reason: Some("别提加班".to_owned()),
        },
        LearningDomain::Work,
    )
    .remove(0);
    let rec = veto_learned_item(&mut item, Some(" 学偏了 ".to_owned()), 2_000);
    assert_eq!(item.status, LearnedStatus::Vetoed);
    assert_eq!(rec.kind, DismissalKind::LearnedItem);
    assert!(rec.permanent);
    assert_eq!(rec.reason.as_deref(), Some("学偏了"));
    assert_eq!(
        rec.fingerprint,
        normalize_fingerprint(dismissal_probe_text(&item.content))
    );
    // The same lesson learned again from a later rejection is suppressed, evidence or not.
    let again = extract(
        &OutboxLearningSignal::Rejected {
            draft_body: "y".to_owned(),
            reason: Some("别提加班！".to_owned()),
        },
        LearningDomain::Work,
    )
    .remove(0);
    assert!(matches!(
        check_dismissal(
            DismissalKind::LearnedItem,
            dismissal_probe_text(&again.content),
            true,
            std::slice::from_ref(&rec),
            DEFAULT_DISMISS_THRESHOLD
        ),
        DismissalVerdict::Suppress {
            permanent: true,
            ..
        }
    ));
    // An unrelated rejection note sharing the template prefix must NOT be over-suppressed.
    let unrelated = extract(
        &OutboxLearningSignal::Rejected {
            draft_body: "z".to_owned(),
            reason: Some("别提报价".to_owned()),
        },
        LearningDomain::Work,
    )
    .remove(0);
    assert!(matches!(
        check_dismissal(
            DismissalKind::LearnedItem,
            dismissal_probe_text(&unrelated.content),
            false,
            &[rec],
            DEFAULT_DISMISS_THRESHOLD
        ),
        DismissalVerdict::Allow
    ));
}

fn item(
    kind: LearnedKind,
    domain: LearningDomain,
    recipient: Option<&str>,
    content: &str,
    at: i64,
) -> LearnedItem {
    LearnedItem {
        id: format!("ln_{at}"),
        kind,
        domain,
        recipient_key: recipient.map(str::to_owned),
        summary: content.to_owned(),
        content: content.to_owned(),
        provenance: "outbox:test".to_owned(),
        created_at_ms: at,
        status: LearnedStatus::Active,
    }
}

#[test]
fn work_drafts_never_see_personal_items() {
    let items = vec![
        item(
            LearnedKind::StyleNote,
            LearningDomain::Personal,
            Some(ALICE),
            "私下叫她小名",
            5,
        ),
        item(
            LearnedKind::StyleNote,
            LearningDomain::Work,
            Some(ALICE),
            "先说结论",
            4,
        ),
        item(
            LearnedKind::FewShotExample,
            LearningDomain::Personal,
            None,
            "晚安，早点休息",
            3,
        ),
    ];
    let work = format_draft_style_context(&items, &[], ALICE, LearningDomain::Work, 5, 5).unwrap();
    assert!(work.contains("先说结论"));
    assert!(!work.contains("小名") && !work.contains("晚安"), "{work}");
    let personal =
        format_draft_style_context(&items, &[], ALICE, LearningDomain::Personal, 5, 5).unwrap();
    assert!(personal.contains("小名") && personal.contains("先说结论"));
    assert!(personal.contains("晚安"));
    // Only personal items exist → nothing for a work draft.
    assert_eq!(
        format_draft_style_context(&items[..1], &[], ALICE, LearningDomain::Work, 5, 5),
        None
    );
}

#[test]
fn recipient_first_then_global_and_limits() {
    let items = vec![
        item(
            LearnedKind::StyleNote,
            LearningDomain::Work,
            None,
            "全局：少用感叹号",
            9,
        ),
        item(
            LearnedKind::StyleNote,
            LearningDomain::Work,
            Some(ALICE),
            "对 Alice：先说结论",
            1,
        ),
        item(
            LearnedKind::StyleNote,
            LearningDomain::Work,
            Some(BOB),
            "对 Bob：用英文",
            10,
        ),
        item(
            LearnedKind::FewShotExample,
            LearningDomain::Work,
            Some(ALICE),
            "示例A旧",
            2,
        ),
        item(
            LearnedKind::FewShotExample,
            LearningDomain::Work,
            Some(ALICE),
            "示例A新",
            3,
        ),
        item(
            LearnedKind::FewShotExample,
            LearningDomain::Work,
            None,
            "示例全局",
            20,
        ),
    ];
    let out = format_draft_style_context(&items, &[], ALICE, LearningDomain::Work, 5, 2).unwrap();
    assert!(!out.contains("Bob"), "other recipients' items stay out");
    let alice = out.find("先说结论").unwrap();
    let global = out.find("少用感叹号").unwrap();
    assert!(alice < global, "{out}");
    assert!(out.contains("示例A新") && out.contains("示例A旧"));
    assert!(
        !out.contains("示例全局"),
        "max_examples=2 keeps recipient ones first"
    );
    assert!(out.find("示例A新").unwrap() < out.find("示例A旧").unwrap());
    let one = format_draft_style_context(&items, &[], ALICE, LearningDomain::Work, 1, 0).unwrap();
    assert!(one.contains("先说结论") && !one.contains("少用感叹号") && !one.contains("示例"));
    assert_eq!(
        format_draft_style_context(&items, &[], ALICE, LearningDomain::Work, 0, 0),
        None
    );
}

#[test]
fn vetoed_and_dismissed_items_are_left_out() {
    let mut items = vec![
        item(
            LearnedKind::StyleNote,
            LearningDomain::Work,
            Some(ALICE),
            "先说结论",
            1,
        ),
        item(
            LearnedKind::StyleNote,
            LearningDomain::Work,
            Some(ALICE),
            "结尾加一句谢谢",
            2,
        ),
        item(
            LearnedKind::StyleNote,
            LearningDomain::Work,
            None,
            "别用表情",
            3,
        ),
    ];
    let rec = veto_learned_item(&mut items[0], None, 5);
    // A duplicate of the vetoed lesson that slipped in under another id.
    items.push(item(
        LearnedKind::StyleNote,
        LearningDomain::Work,
        None,
        "先说结论。",
        4,
    ));
    let out =
        format_draft_style_context(&items, &[rec], ALICE, LearningDomain::Work, 5, 5).unwrap();
    assert!(!out.contains("先说结论"), "{out}");
    assert!(out.contains("结尾加一句谢谢") && out.contains("别用表情"));
}
