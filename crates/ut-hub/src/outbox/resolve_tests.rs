//! `untread.send` targets on a fresh database (live test r1, F3): the owner by alias and by the
//! `people.yaml` name, ids the hub has seen, and refusals that say what works. Every resolved target is
//! still confirmed and the card still shows the outbox's own name for it.

use tempfile::TempDir;
use ut_protocol::api::types::{Domain, LaneId, RoleName, RunId};
use ut_protocol::api::views::ThreadKind;

use super::port::{EnqueueOutboxRequest, OWNER_ALIASES, OutboxPort, OutboxPortError, OutboxTarget};
use super::*;
use crate::feishu::ingest::tests::{OWNER, open_store};
use crate::lane::{LaneSpec, ensure_lane};

const LANE: &str = "th_fake_resolve";
const RUN: &str = "r_fake_resolve";
const STRANGER: &str = "ou_fake_stranger";
const NAMELESS: &str = "ou_fake_nameless";
const SEEN_CHAT: &str = "oc_fake_seen_chat";

/// A fresh database: one lane, one running run, no names at all.
async fn fresh() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    store
        .write(|tx| {
            ensure_lane(
                tx,
                &LaneSpec::new(LANE, ThreadKind::General, Domain::Work, RoleName::Main),
            )?;
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at, side_effects)
                 VALUES (?1, ?2, 1, 'owner', 'x', 'main', '{}', 'running', 0, 0)",
                [RUN, LANE],
            )?;
            Ok::<_, OutboxError>(())
        })
        .await
        .unwrap();
    (dir, store)
}

async fn seed_owner(store: &Store, name: Option<&'static str>) {
    store
        .write(move |tx| seed_owner_name(tx, OWNER, name).map_err(StoreError::from))
        .await
        .unwrap();
}

/// A message the hub stored: `sender` wrote in `chat`.
async fn seen(store: &Store, chat: &'static str, sender: &'static str, msg: &'static str) {
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, triage_status)
                 VALUES ('feishu', ?1, ?2, ?3, 'other', 0, 'hi', 'skipped')",
                [chat, msg, sender],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

async fn name(store: &Store, kind: &'static str, r: &'static str, display: &'static str) {
    store
        .write(move |tx| {
            let now = tx.now();
            crate::feishu::ingest::upsert_name(tx, kind, r, display, now)?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

fn req(channel: ChannelKind, target: &str, key: &str) -> EnqueueOutboxRequest {
    EnqueueOutboxRequest {
        project_id: None,
        origin_lane: LaneId(LANE.into()),
        origin_run: RunId(RUN.into()),
        origin_kind: OriginKind::Owner,
        origin_label: "owner@client".into(),
        outbound_id: None,
        channel,
        target: OutboxTarget::Name(target.into()),
        // Bot identity on purpose: confirmation must come from the target being agent-typed.
        identity: Identity::Bot,
        confirm_required: false,
        body: "下午三点开会".into(),
        meta: OutboxMeta::default(),
        send_by: None,
        idem_key: format!("mcp:{key}"),
    }
}

/// Enqueues and returns `(target_ref, card title, confirm_required)`.
async fn send(
    outbox: &Outbox,
    channel: ChannelKind,
    target: &str,
    key: &str,
) -> Result<(String, String, bool), OutboxPortError> {
    let q = req(channel, target, key);
    let ob = outbox.clone();
    let res = outbox.store().write(move |tx| ob.enqueue_tx(tx, q)).await?;
    let id = res.outbox_id.0.clone();
    let (target_ref, title) = outbox
        .store()
        .read_blocking(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT o.target_ref, a.title FROM outbox o JOIN approvals a ON a.id = o.approval_id
                 WHERE o.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    Ok((target_ref, title, res.confirm_required))
}

#[tokio::test]
async fn the_owner_resolves_by_alias_name_and_id_on_a_fresh_database() {
    let (_d, store) = fresh().await;
    seed_owner(&store, Some("Fake Owner")).await;
    let outbox = Outbox::new(store).with_owner(Some(OWNER.into()));
    let mut targets: Vec<String> = OWNER_ALIASES.iter().map(|a| (*a).to_owned()).collect();
    targets.extend([
        "OWNER".into(),
        " Fake Owner ".into(),
        OWNER.into(),
        format!("feishu:{OWNER}"),
    ]);
    for (i, t) in targets.iter().enumerate() {
        let (target_ref, title, confirm) = send(&outbox, ChannelKind::FeishuDm, t, &i.to_string())
            .await
            .unwrap_or_else(|e| panic!("{t}: {e}"));
        assert_eq!(target_ref, OWNER, "{t}");
        assert!(
            title.contains("Fake Owner") && !title.contains(OWNER),
            "{t}: the card names the owner, never the id: {title}"
        );
        assert!(confirm, "{t}: an agent-typed target is always confirmed");
    }
}

#[tokio::test]
async fn without_a_configured_name_the_owner_shows_as_the_fallback_and_learned_names_win() {
    let (_d, store) = fresh().await;
    seed_owner(&store, None).await;
    let outbox = Outbox::new(store.clone()).with_owner(Some(OWNER.into()));
    let (_, title, _) = send(&outbox, ChannelKind::FeishuDm, "owner", "a")
        .await
        .unwrap();
    assert!(title.contains(OWNER_FALLBACK_NAME), "{title}");

    // A name Feishu taught the cache is not overwritten by the fallback on the next boot…
    name(&store, "person", OWNER, "Learned Name").await;
    seed_owner(&store, None).await;
    let (_, title, _) = send(&outbox, ChannelKind::FeishuDm, "owner", "b")
        .await
        .unwrap();
    assert!(title.contains("Learned Name"), "{title}");
    // …but a configured name is the owner's own word and wins.
    seed_owner(&store, Some("Fake Owner")).await;
    let (_, title, _) = send(&outbox, ChannelKind::FeishuDm, "owner", "c")
        .await
        .unwrap();
    assert!(title.contains("Fake Owner"), "{title}");
}

#[tokio::test]
async fn owner_aliases_without_a_configured_owner_are_refused_with_the_reason() {
    let (_d, store) = fresh().await;
    let outbox = Outbox::new(store);
    let err = send(&outbox, ChannelKind::FeishuDm, "owner", "a")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, OutboxPortError::UnknownTarget(m) if m.contains("people.yaml")),
        "{err}"
    );
    // On a chat channel `owner` is just a name, and an unknown one.
    let err = send(&outbox, ChannelKind::FeishuChat, "owner", "b")
        .await
        .unwrap_err();
    assert!(matches!(err, OutboxPortError::UnknownTarget(_)), "{err}");
}

#[tokio::test]
async fn ids_the_hub_has_seen_resolve_and_the_card_shows_their_name() {
    let (_d, store) = fresh().await;
    seen(&store, SEEN_CHAT, STRANGER, "om_fake_seen_1").await;
    name(&store, "person", STRANGER, "Casey").await;
    name(&store, "chat", SEEN_CHAT, "周会群").await;
    let outbox = Outbox::new(store);

    let (target_ref, title, confirm) = send(
        &outbox,
        ChannelKind::FeishuDm,
        &format!("feishu:{STRANGER}"),
        "a",
    )
    .await
    .unwrap();
    assert_eq!(target_ref, STRANGER);
    assert!(
        title.contains("Casey") && !title.contains(STRANGER),
        "{title}"
    );
    assert!(confirm);

    let (target_ref, title, confirm) = send(&outbox, ChannelKind::FeishuChat, SEEN_CHAT, "b")
        .await
        .unwrap();
    assert_eq!(target_ref, SEEN_CHAT);
    assert!(
        title.contains("周会群") && !title.contains(SEEN_CHAT),
        "{title}"
    );
    assert!(confirm);

    // A person id is not a chat and the other way round.
    for (channel, t) in [
        (ChannelKind::FeishuChat, STRANGER),
        (ChannelKind::FeishuDm, SEEN_CHAT),
    ] {
        let err = send(&outbox, channel, t, "c").await.unwrap_err();
        assert!(
            matches!(err, OutboxPortError::UnknownTarget(_)),
            "{t}: {err}"
        );
    }
}

#[tokio::test]
async fn unknown_targets_still_fail_and_say_what_works() {
    let (_d, store) = fresh().await;
    // Seen as a sender, but nobody ever told the hub their name.
    seen(&store, SEEN_CHAT, NAMELESS, "om_fake_seen_2").await;
    let outbox = Outbox::new(store.clone()).with_owner(Some(OWNER.into()));

    for t in ["ou_fake_never_seen", "feishu:ou_fake_never_seen", "Nobody"] {
        let err = send(&outbox, ChannelKind::FeishuDm, t, t)
            .await
            .unwrap_err();
        let OutboxPortError::UnknownTarget(msg) = &err else {
            panic!("{t}: {err}");
        };
        assert!(msg.contains("`owner`"), "{msg}");
    }
    let err = send(&outbox, ChannelKind::FeishuChat, "oc_fake_never_seen", "x")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, OutboxPortError::UnknownTarget(m) if m.contains("group name")),
        "{err}"
    );

    // A seen id with no name cannot be shown on a card: refused, and the reason says so.
    let err = send(&outbox, ChannelKind::FeishuDm, NAMELESS, "n")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, OutboxPortError::Invalid(m) if m.contains("knows no name")),
        "{err}"
    );
    // Nothing was queued and no side effect counted by the refusals.
    let (rows, effects): (i64, i64) = store
        .read_blocking(|c| {
            Ok::<_, StoreError>((
                c.query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))?,
                c.query_row("SELECT side_effects FROM runs WHERE id = ?1", [RUN], |r| {
                    r.get(0)
                })?,
            ))
        })
        .unwrap();
    assert_eq!((rows, effects), (0, 0));
}

#[tokio::test]
async fn known_target_names_keep_the_name_cache_to_full_runs() {
    let (_d, store) = fresh().await;
    name(&store, "chat", SEEN_CHAT, "周会群").await;
    name(&store, "chat", "oc_fake_private", "家人群").await;
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO project_bindings(project_id, kind, ref, display, resolved_at)
                 VALUES ('p_fake', 'chat', 'oc_fake_proj', 'A 项目群', 0);",
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let names = |all: bool| {
        store
            .read_blocking(move |c| {
                Ok::<_, StoreError>(known_target_names(c, "chat", Some("p_fake"), all, 12)?)
            })
            .unwrap()
    };
    assert_eq!(names(false), vec!["A 项目群".to_owned()]);
    let all = names(true);
    assert_eq!(all.len(), 3, "{all:?}");
    assert!(all.contains(&"家人群".to_owned()));
}
