use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::feishu::message::{HistoryMessage, Mention};
use crate::feishu::openapi::{ChatInfo, Page};
use crate::store::StoreOptions;

// Fictional ids (leak-guard safe).
pub(crate) const OWNER: &str = "ou_fake_owner";
const ALEX: &str = "ou_fake_alex";
const DM: &str = "oc_fake_dm";
const GROUP: &str = "oc_fake_group";
const QUIET: &str = "oc_fake_quiet";

pub(crate) fn open_store(dir: &TempDir) -> Store {
    Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap()
}

pub(crate) fn ingest_with(store: Store) -> Arc<Ingest> {
    Arc::new(Ingest::new(
        store,
        IngestConfig {
            owner_open_id: Some(OWNER.into()),
            ..IngestConfig::default()
        },
    ))
}

fn msg(
    id: &str,
    chat: &str,
    chat_type: Option<&str>,
    sender: &str,
    ts: i64,
    text: &str,
) -> IncomingMessage {
    IncomingMessage {
        message_id: id.into(),
        chat_id: chat.into(),
        chat_type: chat_type.map(Into::into),
        thread_id: None,
        root_id: None,
        parent_id: None,
        sender_id: Some(sender.into()),
        sender_type: "user".into(),
        create_time_ms: ts,
        msg_type: "text".into(),
        content: json!({ "text": text }).to_string(),
        mentions: vec![],
    }
}

pub(crate) fn history_item(
    id: &str,
    chat: &str,
    sender: &str,
    ts_ms: i64,
    text: &str,
) -> HistoryMessage {
    serde_json::from_value(json!({
        "message_id": id,
        "msg_type": "text",
        "create_time": ts_ms.to_string(),
        "chat_id": chat,
        "sender": { "id": sender, "id_type": "open_id", "sender_type": "user" },
        "body": { "content": json!({ "text": text }).to_string() }
    }))
    .unwrap()
}

fn count(store: &Store, sql: &'static str) -> i64 {
    store
        .read_blocking(|c| Ok::<_, StoreError>(c.query_row(sql, [], |r| r.get(0))?))
        .unwrap()
}

#[tokio::test]
async fn owner_dm_goes_to_main_lane_once() {
    let dir = TempDir::new().unwrap();
    let ingest = ingest_with(open_store(&dir));

    let m = msg("om_fake_1", DM, Some("p2p"), OWNER, 1_000, "帮我看下");
    let first = ingest.ingest(m.clone()).await.unwrap();
    assert!(first.inserted);
    assert_eq!(first.lane.as_deref(), Some(MAIN_LANE));
    // Feishu re-sends on a late ack; backfill overlaps live delivery.
    let again = ingest.ingest(m).await.unwrap();
    assert!(!again.inserted);
    assert_eq!(again.row, first.row);
    assert_eq!(again.lane, None);

    let store = ingest.store();
    assert_eq!(count(store, "SELECT count(*) FROM messages"), 1);
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM inputs WHERE lane = 'console:main' AND origin_kind = 'owner' AND status = 'received'"
        ),
        1
    );
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM messages WHERE triage_status = 'skipped' AND sender_kind = 'owner'"
        ),
        1
    );
    // The owner's own words: kind = user from the owner (lane posting conventions); the dispatcher
    // picks it up from the commit.
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM inputs WHERE lane = 'console:main' AND kind = 'user' AND origin_kind = 'owner'"
        ),
        1
    );
    // The main lane was created on demand.
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM lanes WHERE id = 'console:main'"
        ),
        1
    );
    // No internal id outside `_ref` columns.
    let leaked = count(
        store,
        "SELECT count(*) FROM inputs WHERE source_msg_id LIKE '%om_%' OR payload_json LIKE '%om_%' OR payload_json LIKE '%oc_%'",
    );
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn group_message_is_triage_only_and_names_mentions() {
    let dir = TempDir::new().unwrap();
    let ingest = ingest_with(open_store(&dir));

    let mut m = msg(
        "om_fake_2",
        GROUP,
        Some("group"),
        ALEX,
        2_000,
        "@_user_1 请确认",
    );
    m.mentions = vec![Mention {
        key: "@_user_1".into(),
        open_id: Some(OWNER.into()),
        name: "Owner".into(),
    }];
    let out = ingest.ingest(m).await.unwrap();
    assert!(out.inserted && out.lane.is_none());
    // Owner's own group message is stored (later evidence for "already replied"), still not routed.
    let out = ingest
        .ingest(msg("om_fake_3", GROUP, Some("group"), OWNER, 3_000, "收到"))
        .await
        .unwrap();
    assert!(out.lane.is_none());

    let store = ingest.store();
    let text: String = store
        .read_blocking(|c| {
            Ok::<_, StoreError>(
                c.query_row("SELECT text FROM messages WHERE id = 1", [], |r| r.get(0))?,
            )
        })
        .unwrap();
    assert_eq!(text, "@Owner 请确认");
    assert_eq!(count(store, "SELECT count(*) FROM inputs"), 0);
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM messages WHERE triage_status = 'pending'"
        ),
        2
    );
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM names WHERE kind = 'person' AND display = 'Owner'"
        ),
        1
    );
    assert_eq!(
        count(
            store,
            "SELECT last_ts FROM source_cursors WHERE chat_ref = 'oc_fake_group'"
        ),
        3_000
    );
    // Search index sees the rendered text.
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH '请确认'"
        ),
        1
    );
}

#[tokio::test]
async fn older_message_does_not_rewind_cursor() {
    let dir = TempDir::new().unwrap();
    let ingest = ingest_with(open_store(&dir));
    ingest
        .ingest(msg("om_fake_new", GROUP, Some("group"), ALEX, 9_000, "b"))
        .await
        .unwrap();
    ingest
        .ingest(msg("om_fake_old", GROUP, Some("group"), ALEX, 5_000, "a"))
        .await
        .unwrap();
    let (ts, last): (i64, String) = ingest
        .store()
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT last_ts, last_msg_ref FROM source_cursors WHERE chat_ref = 'oc_fake_group'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!((ts, last.as_str()), (9_000, "om_fake_new"));
}

/// In-memory Feishu history: pages of 2, some chats failing, a group list.
#[derive(Default)]
pub(crate) struct FakeHistory {
    pub messages: Mutex<BTreeMap<String, Vec<HistoryMessage>>>,
    pub groups: Vec<ChatInfo>,
    pub failing: BTreeSet<String>,
    /// Chats that fail this many more times, then work (a transient error).
    pub fail_times: Mutex<BTreeMap<String, usize>>,
    pub calls: Mutex<Vec<(String, i64, i64)>>,
}

impl FakeHistory {
    pub(crate) fn push(&self, item: HistoryMessage) {
        self.messages
            .lock()
            .unwrap()
            .entry(item.chat_id.clone())
            .or_default()
            .push(item);
    }
}

impl MessageHistory for FakeHistory {
    fn list_messages<'a>(
        &'a self,
        chat_id: &'a str,
        start_s: i64,
        end_s: i64,
        page_token: Option<&'a str>,
    ) -> BoxFut<'a, Result<Page<HistoryMessage>, FeishuError>> {
        Box::pin(async move {
            if page_token.is_none() {
                self.calls
                    .lock()
                    .unwrap()
                    .push((chat_id.to_owned(), start_s, end_s));
            }
            if self.failing.contains(chat_id) {
                return Err(FeishuError::Endpoint("code=230002 bot not in chat".into()));
            }
            if let Some(n) = self.fail_times.lock().unwrap().get_mut(chat_id)
                && *n > 0
            {
                *n -= 1;
                return Err(FeishuError::Endpoint("code=99991400 rate limited".into()));
            }
            let all: Vec<HistoryMessage> = self
                .messages
                .lock()
                .unwrap()
                .get(chat_id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|m| {
                    let s = m.create_time.parse::<i64>().unwrap() / 1000;
                    s >= start_s && s <= end_s
                })
                .collect();
            let from: usize = page_token.map_or(0, |t| t.parse().unwrap());
            let items: Vec<_> = all.iter().skip(from).take(2).cloned().collect();
            let next = (from + 2 < all.len()).then(|| (from + 2).to_string());
            Ok(Page { items, next })
        })
    }

    fn list_chats<'a>(
        &'a self,
        _page_token: Option<&'a str>,
    ) -> BoxFut<'a, Result<Page<ChatInfo>, FeishuError>> {
        Box::pin(async move {
            Ok(Page {
                items: self.groups.clone(),
                next: None,
            })
        })
    }
}

#[tokio::test]
async fn backfill_outage_fills_gap_dedupes_and_routes_dm() {
    let dir = TempDir::new().unwrap();
    let ingest = ingest_with(open_store(&dir));

    // Before the drop: one DM (teaches us the chat is p2p) and one group message, both live.
    ingest
        .ingest(msg("om_fake_d1", DM, Some("p2p"), OWNER, 100_000, "早"))
        .await
        .unwrap();
    ingest
        .ingest(msg(
            "om_fake_g1",
            GROUP,
            Some("group"),
            ALEX,
            100_500,
            "开会",
        ))
        .await
        .unwrap();

    let history = Arc::new(FakeHistory {
        groups: vec![
            ChatInfo {
                chat_id: GROUP.into(),
                name: "项目A群".into(),
            },
            ChatInfo {
                chat_id: QUIET.into(),
                name: "安静群".into(),
            },
        ],
        failing: [QUIET.to_owned()].into(),
        ..FakeHistory::default()
    });
    // Overlap with what we already have, then what was missed while down (200 s – 240 s).
    history.push(history_item("om_fake_g1", GROUP, ALEX, 100_500, "开会"));
    for i in 0..3 {
        history.push(history_item(
            &format!("om_fake_g{}", i + 2),
            GROUP,
            ALEX,
            210_000 + i * 1_000,
            "断线期间",
        ));
    }
    history.push(history_item("om_fake_d2", DM, OWNER, 220_000, "断线时发的"));
    let mut deleted = history_item("om_fake_g9", GROUP, ALEX, 215_000, "撤回了");
    deleted.deleted = true;
    history.push(deleted);

    let mut bf = Backfiller::new(ingest.clone(), history.clone(), Redactor::default());
    bf.outage_retry = vec![Duration::from_millis(1)];
    // Disconnected at 200 s; slack reaches back to 170 s. Chats with an older cursor (the 100 s messages)
    // start from it instead (minus slack), so a failed earlier catch-up is redone; a chat with no cursor
    // starts at 170 s. The end has 60 s of room for clock skew.
    let report = bf.backfill_outage(200_000, 240_000).await.unwrap();
    assert_eq!(report.chats, 3);
    assert_eq!(
        report.failed_chats, 1,
        "one chat failing must not stop the others"
    );
    assert_eq!(report.inserted, 4);
    assert_eq!(
        report.fetched, 5,
        "the 100.5 s overlap is re-read and deduped"
    );

    let calls = history.calls.lock().unwrap().clone();
    let starts: BTreeMap<&str, i64> = calls.iter().map(|(c, s, _)| (c.as_str(), *s)).collect();
    assert_eq!(starts[GROUP], 70, "{calls:?}");
    assert_eq!(starts[DM], 70, "{calls:?}");
    assert_eq!(starts[QUIET], 170, "{calls:?}");
    assert!(calls.iter().all(|(_, _, e)| *e == 300), "{calls:?}");
    assert_eq!(
        calls.iter().filter(|(c, _, _)| c == QUIET).count(),
        2,
        "the failing chat is retried once more"
    );

    let store = ingest.store();
    assert_eq!(
        count(store, "SELECT count(*) FROM messages WHERE text = '撤回了'"),
        0
    );
    // The DM backfilled after reconnect still reaches the main lane, exactly once.
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM inputs WHERE lane = 'console:main'"
        ),
        2
    );
    assert_eq!(
        count(store, "SELECT count(*) FROM names WHERE kind = 'chat'"),
        2
    );

    // Running it again (another reconnect) adds nothing.
    let again = bf.backfill_outage(200_000, 240_000).await.unwrap();
    assert_eq!(again.inserted, 0);
    assert_eq!(count(store, "SELECT count(*) FROM messages"), 6);
}

#[tokio::test]
async fn startup_backfill_starts_at_each_cursor_capped_by_lookback() {
    let dir = TempDir::new().unwrap();
    let ingest = ingest_with(open_store(&dir));
    let now = 10_000_000_000_i64;
    ingest
        .ingest(msg(
            "om_fake_a",
            GROUP,
            Some("group"),
            ALEX,
            now - 60_000,
            "x",
        ))
        .await
        .unwrap();
    ingest
        .ingest(msg("om_fake_b", DM, Some("p2p"), OWNER, 1_000, "很久以前"))
        .await
        .unwrap();

    let history = Arc::new(FakeHistory::default());
    let bf = Backfiller::new(ingest, history.clone(), Redactor::default());
    bf.backfill_since_cursors(now).await.unwrap();
    let calls: BTreeMap<String, i64> = history
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(c, s, _)| (c.clone(), *s))
        .collect();
    assert_eq!(calls[GROUP], (now - 60_000 - 30_000) / 1000);
    assert_eq!(calls[DM], (now - 24 * 3600 * 1000) / 1000);
}

/// #379 MF-2: a chat that failed in the startup catch-up is retried with the same window (live
/// messages move cursors meanwhile), and on a fresh database the configured owner↔bot DM is scanned
/// and the owner's words there still reach the main lane.
#[tokio::test]
async fn startup_retries_failed_chats_and_finds_the_owner_dm_on_a_fresh_db() {
    let dir = TempDir::new().unwrap();
    let ingest = Arc::new(Ingest::new(
        open_store(&dir),
        IngestConfig {
            owner_open_id: Some(OWNER.into()),
            owner_dm_chat: Some(DM.into()),
            ..IngestConfig::default()
        },
    ));
    let now = 10_000_000_000_i64;
    let history = Arc::new(FakeHistory {
        groups: vec![ChatInfo {
            chat_id: GROUP.into(),
            name: "项目A群".into(),
        }],
        fail_times: Mutex::new([(GROUP.to_owned(), 2)].into()),
        ..FakeHistory::default()
    });
    history.push(history_item(
        "om_fake_d1",
        DM,
        OWNER,
        now - 5_000,
        "停机时说的",
    ));
    history.push(history_item("om_fake_g1", GROUP, ALEX, now - 4_000, "群里"));
    let mut bf = Backfiller::new(ingest.clone(), history.clone(), Redactor::default());
    bf.startup_retry = vec![Duration::from_millis(1); 3];
    let report = bf.backfill_since_cursors(now).await.unwrap();
    assert_eq!(report.failed_chats, 0, "{report:?}");
    assert_eq!(report.inserted, 2);
    let store = ingest.store();
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM inputs WHERE lane = 'console:main'"
        ),
        1,
        "the owner's DM reached the main lane"
    );
    assert_eq!(
        count(
            store,
            "SELECT count(*) FROM messages WHERE triage_status = 'pending'"
        ),
        1,
        "the group message waits for triage"
    );
    // Retries reuse the first window.
    let starts: Vec<i64> = history
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(c, _, _)| c == GROUP)
        .map(|(_, s, _)| *s)
        .collect();
    assert_eq!(starts.len(), 3);
    assert!(starts.iter().all(|s| *s == starts[0]), "{starts:?}");
}

/// Round 3 #7: `chat_type` + chat + sender decide routing in one place; only the owner↔bot DM reaches
/// the main lane as `kind = user`.
#[test]
fn route_sends_only_the_owner_bot_dm_to_the_main_lane() {
    let cfg = IngestConfig {
        owner_open_id: Some(OWNER.into()),
        ..IngestConfig::default()
    };
    let main = Some(MAIN_LANE.to_owned());
    assert_eq!(
        route(&cfg, Some("p2p"), DM, "owner"),
        Route {
            lane: main.clone(),
            source: SURFACE
        }
    );
    for (ct, sender) in [
        (Some("group"), "owner"),
        (Some("topic_group"), "owner"),
        (None, "owner"),
        (Some("p2p"), "known"),
        (Some("p2p"), "bot"),
    ] {
        assert_eq!(route(&cfg, ct, DM, sender).lane, None, "{ct:?} {sender}");
    }
    assert_eq!(
        route(&cfg, Some("group"), GROUP, "owner").source,
        GROUP_SOURCE
    );
    // A chat type nobody knows is treated as a group (the narrow side).
    assert_eq!(route(&cfg, None, GROUP, "other").source, GROUP_SOURCE);
    // With the DM pinned, the owner in some other p2p chat is not the main lane.
    let pinned = IngestConfig {
        owner_dm_chat: Some(DM.into()),
        ..cfg.clone()
    };
    assert_eq!(route(&pinned, Some("p2p"), DM, "owner").lane, main);
    assert_eq!(
        route(&pinned, Some("p2p"), "oc_fake_other_dm", "owner").lane,
        None
    );
}

#[tokio::test]
async fn owner_words_elsewhere_never_become_user_input_on_the_main_lane() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let ingest = Arc::new(Ingest::new(
        store,
        IngestConfig {
            owner_open_id: Some(OWNER.into()),
            owner_dm_chat: Some(DM.into()),
            ..IngestConfig::default()
        },
    ));
    for (id, chat, ct) in [
        ("om_fake_g", GROUP, Some("group")),
        ("om_fake_other_dm", "oc_fake_other_dm", Some("p2p")),
        ("om_fake_untyped", QUIET, None),
    ] {
        let got = ingest
            .ingest(msg(id, chat, ct, OWNER, 1_000, "我说的话"))
            .await
            .unwrap();
        assert!(got.inserted && got.lane.is_none(), "{id}");
    }
    assert_eq!(
        count(
            ingest.store(),
            "SELECT count(*) FROM inputs WHERE kind = 'user'"
        ),
        0
    );
    // They are triage material instead.
    assert_eq!(
        count(
            ingest.store(),
            "SELECT count(*) FROM messages WHERE triage_status = 'pending'"
        ),
        3
    );
    let got = ingest
        .ingest(msg("om_fake_dm", DM, Some("p2p"), OWNER, 2_000, "帮我看下"))
        .await
        .unwrap();
    assert_eq!(got.lane.as_deref(), Some(MAIN_LANE));
    assert_eq!(
        count(
            ingest.store(),
            "SELECT count(*) FROM inputs WHERE kind = 'user' AND source = 'feishu' AND lane = 'console:main'"
        ),
        1
    );
}

/// Carbon FU-5: Feishu's `null` for empty lists must not fail a whole page.
#[test]
fn null_lists_and_missing_chat_id_parse() {
    let item: HistoryMessage = serde_json::from_value(json!({
        "message_id": "om_fake_n1",
        "msg_type": "text",
        "create_time": "1000",
        "sender": { "id": ALEX, "id_type": "open_id", "sender_type": "user" },
        "body": { "content": json!({ "text": "x" }).to_string() },
        "mentions": null,
        "deleted": null
    }))
    .unwrap();
    assert!(item.mentions.is_empty() && item.chat_id.is_empty() && !item.deleted);
}
