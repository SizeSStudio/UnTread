use super::super::*;
use ut_protocol::api::views::Preflight;

#[test]
fn outbox_send_rejects_plan_approval_even_when_ids_match() {
    let mut app = DesktopAppState::new_connected_demo();
    let outbox_id = OutboxId::from("ob_harbor_vendor_2");
    let approval_id = ApprovalId::from("ap_send_vendor");
    app.session
        .store
        .approvals
        .get_mut(&approval_id)
        .unwrap()
        .kind = ApprovalKind::Plan;

    assert!(!app.one_click_send_outbox(outbox_id.clone()));
    assert_eq!(
        app.session.store.outbox[&outbox_id].status,
        OutboxStatus::QueuedUnsent
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|t| t.text.contains("不是外发确认"))
    );
}

#[test]
fn outbox_send_rejects_mismatched_approval_version_and_link() {
    let mut app = DesktopAppState::new_connected_demo();
    let outbox_id = OutboxId::from("ob_harbor_vendor_2");
    let approval_id = ApprovalId::from("ap_send_vendor");
    app.session
        .store
        .approvals
        .get_mut(&approval_id)
        .unwrap()
        .draft_version = 2;

    assert!(!app.one_click_send_outbox(outbox_id.clone()));
    assert_eq!(
        app.session.store.outbox[&outbox_id].status,
        OutboxStatus::QueuedUnsent
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|t| t.text.contains("不是同一草稿版本"))
    );
    let card = app.session.store.approvals.get_mut(&approval_id).unwrap();
    card.draft_version = 1;
    card.outbox_id = Some(OutboxId::from("ob_harbor_team_1"));
    app.decide_approval(
        approval_id.clone(),
        Decision::Approve { text: None },
        Some(1),
    );
    assert!(!app.one_click_send_outbox(outbox_id));
    assert_eq!(
        app.session.store.approvals[&approval_id].status,
        ApprovalStatus::Pending
    );
    assert!(
        app.session
            .store
            .outbox
            .values()
            .all(|o| o.preflight.is_none())
    );
}

#[test]
fn send_card_blocks_dirty_inline_and_old_version_then_preflights_once() {
    let mut app = DesktopAppState::new_connected_demo();
    let id = OutboxId::from("ob_harbor_vendor_2");
    let aid = ApprovalId::from("ap_send_vendor");
    app.session.transport.expect_fake().set_deferred(true);
    app.set_outbox_draft(id.clone(), "manual".into());
    app.decide_approval(aid.clone(), Decision::Approve { text: None }, Some(1));
    assert_eq!(app.outbox_draft_text(&id), "manual");
    app.sync_outbox_to_latest(&id);
    app.decide_approval(
        aid.clone(),
        Decision::Approve {
            text: Some("inline".into()),
        },
        Some(1),
    );
    app.decide_approval(aid.clone(), Decision::Approve { text: None }, Some(0));
    assert_eq!(
        app.session.transport.expect_fake().pending_outbound_count(),
        0
    );
    app.decide_approval(aid.clone(), Decision::Approve { text: None }, Some(1));
    assert!(!app.approve_outbox(&id));
    assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
    app.poll_events();
    assert!(
        app.session.store.outbox[&id]
            .preflight
            .as_ref()
            .is_some_and(|p| p.ok)
    );
    assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
    app.poll_events();
    assert_eq!(
        app.session.store.approvals[&aid].status,
        ApprovalStatus::Approved
    );
}

#[test]
fn plan_approval_does_not_preflight_or_send() {
    let mut app = DesktopAppState::new_connected_demo();
    let id = ApprovalId::from("ap_ask_shift");
    app.session.store.approvals.get_mut(&id).unwrap().kind = ApprovalKind::Plan;
    app.session
        .transport
        .expect_fake()
        .hub
        .approvals
        .get_mut(&id)
        .unwrap()
        .kind = ApprovalKind::Plan;
    app.decide_approval(id.clone(), Decision::Approve { text: None }, Some(1));
    assert_eq!(
        app.session.store.approvals[&id].status,
        ApprovalStatus::Approved
    );
    assert_eq!(
        app.session.store.outbox[&OutboxId::from("ob_harbor_team_1")].status,
        OutboxStatus::QueuedUnsent
    );
}

#[test]
fn ai_rewrite_preserves_concurrent_editor_and_original_base_before_or_after_ack() {
    for split in [false, true] {
        let mut app = DesktopAppState::new_connected_demo();
        let id = OutboxId::from("ob_harbor_team_1");
        app.session
            .transport
            .expect_fake()
            .set_split_reply_and_events(split);
        app.session.transport.expect_fake().set_deferred(true);
        assert!(app.revise_outbox_with_ai(id.clone(), "更委婉".into()));
        if split {
            app.session.transport.expect_fake().deliver_all();
            app.poll_events();
            assert!(app.outbox_rewrite_busy(&id));
        }
        app.set_outbox_draft(id.clone(), "manual".into());
        app.set_outbox_draft_card(
            id.clone(),
            FeishuCardSpec {
                header: "edited".into(),
                ..Default::default()
            },
        );
        app.set_outbox_draft_mentions(id.clone(), vec!["team".into()]);
        app.set_outbox_ai_instruction(id.clone(), "next".into());
        if split {
            app.session.transport.expect_fake().deliver_held_events();
        } else {
            app.session.transport.expect_fake().deliver_all();
        }
        app.poll_events();
        assert_eq!(app.session.store.outbox[&id].draft_version, 2);
        assert_eq!(app.outbox_rendered_version(&id), Some(1));
        assert_eq!(app.outbox_draft_text(&id), "manual");
        assert_eq!(app.outbox_draft_card(&id).unwrap().header, "edited");
        assert_eq!(app.outbox_draft_mentions(&id), ["team"]);
        assert_eq!(app.outbox_ai_instructions[&id], "next");
        assert!(!app.can_approve_outbox(&id));
    }
}

#[test]
fn outbox_send_preflight_completion_rechecks_same_draft() {
    let mut app = DesktopAppState::new_connected_demo();
    let outbox_id = OutboxId::from("ob_harbor_vendor_2");
    let approval_id = ApprovalId::from("ap_send_vendor");
    let ob = app.session.store.outbox[&outbox_id].clone();
    let preflight = Preflight {
        ok: true,
        at: 1,
        content_hash: ob.content_hash.clone(),
        checks: Vec::new(),
    };
    app.session
        .store
        .outbox
        .get_mut(&outbox_id)
        .unwrap()
        .draft_version = 2;

    assert!(!app.finish_outbox_preflight(outbox_id.clone(), approval_id, 1, &preflight, false));
    assert_eq!(
        app.session.store.outbox[&outbox_id].status,
        OutboxStatus::QueuedUnsent
    );
}
