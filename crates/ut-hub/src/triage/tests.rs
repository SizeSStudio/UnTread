//! Triage: validator rules, prompt hygiene, and §6 acceptance 1–4 end to end over `ut.db` (messages come
//! in through the real ingest, including reconnect backfill from the fake history API; the model is a
//! scripted fake standing in for the `triage` role's agent, as S11 prescribes).
//! Acceptance 5 and 7 (send cards, auth renew, approve on Feishu) are covered in `outbox::tests` and
//! `feishu::tests`; 6 (daily jobs) belongs to the timer package.
//!
//! Reply data has Feishu's real shape: a topic id is `omt_…` and is not a message id; `parent_id` is the
//! message replied to, `root_id` the chain's first message (待真机: confirm both on live topic replies).

use std::sync::{Arc, Mutex};

use serde_json::json;
use tempfile::TempDir;
use ut_protocol::api::types::RoleName;

use super::eval::{CandidateCase, GoldCase, parse_jsonl, run_case, score};
use super::*;
use crate::config::roles::RoleTable;
use crate::feishu::IngestConfig;
use crate::feishu::ingest::tests::{FakeHistory, OWNER, history_item, open_store};
use crate::feishu::ingest::{Backfiller, Ingest, upsert_name};
use crate::feishu::internal_id::contains_internal_id;
use crate::feishu::message::Mention;
use crate::feishu::redact::Redactor;

const GROUP: &str = "oc_fake_group";
const DM: &str = "oc_fake_dm_bailey";
const ALEX: &str = "ou_fake_alex";
const BAILEY: &str = "ou_fake_bailey";

/// Stands in for the triage role's agent: answers with `answer(prompt)` and keeps every prompt it saw.
struct Scripted {
    answer: Box<dyn Fn(&str) -> String + Send + Sync>,
    prompts: Mutex<Vec<String>>,
    roles: Mutex<Vec<RoleName>>,
}

impl Scripted {
    fn new(f: impl Fn(&str) -> String + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(f),
            prompts: Mutex::new(vec![]),
            roles: Mutex::new(vec![]),
        })
    }
    fn fixed(json: serde_json::Value) -> Arc<Self> {
        let s = json.to_string();
        Self::new(move |_| s.clone())
    }
}

impl TriageAgent for Scripted {
    fn run<'a>(
        &'a self,
        role: &'a ResolvedRole,
        prompt: &'a str,
    ) -> BoxFut<'a, Result<String, TriageError>> {
        Box::pin(async move {
            self.prompts.lock().unwrap().push(prompt.to_owned());
            self.roles.lock().unwrap().push(role.role);
            Ok((self.answer)(prompt))
        })
    }
}

/// `events`, plus every「已有事项」shown marked settled: a model that accepts each owner reply it is shown.
fn settling(events: serde_json::Value) -> Arc<Scripted> {
    Scripted::new(move |p| {
        let n = p.lines().filter(|l| l.starts_with("[E")).count();
        let mut v = events.clone();
        v["settled"] = json!((0..n).map(|i| format!("E{i}")).collect::<Vec<_>>());
        v.to_string()
    })
}

/// Message lines of a prompt (not the「已有事项」ones).
fn msg_lines(p: &str) -> impl Iterator<Item = &str> {
    p.lines()
        .filter(|l| l.starts_with('[') && !l.starts_with("[E"))
}

struct Rig {
    _dir: TempDir,
    store: Store,
    ingest: Arc<Ingest>,
}

async fn rig() -> Rig {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);
    let ingest = Arc::new(Ingest::new(
        store.clone(),
        IngestConfig {
            owner_open_id: Some(OWNER.into()),
            ..IngestConfig::default()
        },
    ));
    store
        .write(|tx| {
            let now = tx.now();
            upsert_name(tx, "chat", GROUP, "A 项目群", now)?;
            upsert_name(tx, "person", ALEX, "Alex", now)?;
            upsert_name(tx, "person", BAILEY, "Bailey", now)?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    Rig {
        _dir: dir,
        store,
        ingest,
    }
}

/// How a message relates to earlier ones (Feishu's real fields).
#[derive(Default, Clone)]
struct Rel<'a> {
    /// `parent_id`: directly replies to this message.
    parent: Option<&'a str>,
    /// `root_id`: first message of the reply chain.
    root: Option<&'a str>,
    /// `thread_id`: the topic (`omt_…`), not a message id.
    topic: Option<&'a str>,
    /// @-mentions (open ids, with names).
    mentions: Vec<(&'a str, &'a str)>,
}

impl Rig {
    async fn say(&self, id: &str, chat: &str, sender: &str, ts: i64, text: &str) {
        self.send(id, chat, sender, ts, text, Rel::default()).await;
    }

    /// A direct reply to `to` (parent and root both point at it, as Feishu sends for a reply to a root).
    async fn reply(&self, id: &str, chat: &str, sender: &str, ts: i64, text: &str, to: &str) {
        let rel = Rel {
            parent: Some(to),
            root: Some(to),
            ..Rel::default()
        };
        self.send(id, chat, sender, ts, text, rel).await;
    }

    async fn send(&self, id: &str, chat: &str, sender: &str, ts: i64, text: &str, rel: Rel<'_>) {
        let mut m = crate::feishu::message::IncomingMessage::from_history(
            &history_item(id, chat, sender, ts, text),
            Some(if chat == DM { "p2p" } else { "group" }.into()),
        );
        m.parent_id = rel.parent.map(Into::into);
        m.root_id = rel.root.map(Into::into);
        m.thread_id = rel.topic.map(Into::into);
        m.mentions = rel
            .mentions
            .iter()
            .enumerate()
            .map(|(i, (id, name))| Mention {
                key: format!("@_user_{}", i + 1),
                open_id: Some((*id).into()),
                name: (*name).into(),
            })
            .collect();
        self.ingest.ingest(m).await.unwrap();
    }

    fn states(&self) -> Vec<String> {
        self.events().into_iter().map(|e| e.3).collect()
    }

    fn triage(&self, agent: Arc<Scripted>) -> Triage {
        Triage::new(
            self.store.clone(),
            agent,
            RolesHandle::fixed(RoleTable::defaults()),
            TriageConfig {
                backoff: std::time::Duration::ZERO,
                ..TriageConfig::default()
            },
        )
    }

    fn events(&self) -> Vec<(String, String, String, String)> {
        self.store
            .read_blocking(|c| {
                let v = c
                    .prepare("SELECT kind, level, summary, state FROM events ORDER BY id")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, StoreError>(v)
            })
            .unwrap()
    }

    fn digest(&self) -> Digest {
        self.store
            .read_blocking(|c| Ok::<_, StoreError>(digest(c, 0, i64::MAX, 480)?))
            .unwrap()
    }
}

const T0: i64 = 1_765_000_000_000;

#[test]
fn validator_keeps_only_real_citations_and_one_event_per_message() {
    let m = |text: &str, owner: bool| batch_msg("r", text, owner);
    let batch = vec![m("a", false), m("b", false), m("我回了", true)];
    let answer = r#"好的，结果如下：
```json
{"events":[
  {"msgs":[0,1,"1",7],"kind":"ask","level":"reply","summary":"ou_fake_alex 问 oc_fake_x 的进度"},
  {"msgs":[1],"kind":"weird","level":"urgent","summary":"重复引用"},
  {"msgs":[2],"kind":"info","level":"fyi","summary":"本人的话"},
  {"msgs":[99],"kind":"info","level":"fyi","summary":"编出来的"},
  {"msgs":[],"kind":"info","level":"fyi","summary":"没出处"}
]}
```"#;
    let out = validate(answer, &batch, |id| (id == ALEX).then(|| "Alex".into())).unwrap();
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].level, "reply");
    assert_eq!(out[0].msgs, [0, 1]);
    assert_eq!(out[0].summary, "Alex 问 （未解析的对象） 的进度");
    assert!(validate("not json", &batch, |_| None).is_err());
}

#[test]
fn prompt_carries_names_not_ids_and_marks_owner_and_answered() {
    let mut m = batch_msg("om_fake_secret_ref", "在吗", false);
    m.msg.chat_ref = GROUP.into();
    m.msg.sender_ref = ALEX.into();
    m.owner_replied_after = true;
    let batch = vec![m];
    let p = build_prompt(&batch, 480);
    assert!(!contains_internal_id(&p), "{p}");
    assert!(
        p.contains("[0] 12-06 13:46 A 项目群 / Alex（本人已在后面回过）：在吗"),
        "{p}"
    );
}

fn batch_msg(msg_ref: &str, text: &str, owner: bool) -> BatchMessage {
    BatchMessage {
        row: 1,
        msg: ChatMsg {
            surface: "feishu".into(),
            msg_ref: msg_ref.into(),
            chat_ref: "c".into(),
            sender_ref: "s".into(),
            ts: T0,
            from_owner: owner,
            p2p: false,
            parent_ref: None,
            root_ref: None,
            thread_ref: None,
            mentions: vec![],
            text: text.into(),
        },
        chat: "A 项目群".into(),
        sender: "Alex".into(),
        text: text.into(),
        mentions_owner: false,
        owner_replied_after: false,
        context_only: false,
    }
}

#[test]
fn levels_are_normalized_and_unknown_goes_up() {
    assert_eq!(normalize_level(" Reply "), "reply");
    assert_eq!(normalize_level("DECIDE"), "decide");
    assert_eq!(normalize_level("fyi\n"), "fyi");
    assert_eq!(normalize_level("urgent"), "decide");
    // Unreadable: not silenced as fyi.
    assert_eq!(normalize_level("要你看看"), "reply");
    assert_eq!(normalize_level(""), "reply");
}

#[test]
fn clock_formats_at_offset() {
    assert_eq!(clock(0, 0), "01-01 00:00");
    assert_eq!(clock(0, 480), "01-01 08:00");
    assert_eq!(clock(1_796_774_400_000, 480), "12-09 08:00");
}

/// S11: a batch with fragments, a joke, a mention, a report and something already answered.
#[tokio::test]
async fn s11_batch_triage_merges_fragments_and_drops_chitchat() {
    let r = rig().await;
    let texts = [
        (GROUP, ALEX, "那个"),
        (GROUP, ALEX, "环境表"),
        (GROUP, ALEX, "第三页"),
        (GROUP, ALEX, "周五前能补上另外 5 个环境的差异吗？"),
        (GROUP, BAILEY, "收到"),
        (DM, BAILEY, "除了我们俩还有谁哈哈"),
        (GROUP, BAILEY, "@机器人 帮我记一下"),
        (GROUP, ALEX, "@Bailey 你看下"),
        (
            GROUP,
            BAILEY,
            "今日：部署 3 次；下周二机房断电维护，需要确认迁移窗口",
        ),
        (GROUP, ALEX, "合同第 4 条要不要改？"),
    ];
    for (i, (chat, who, text)) in texts.iter().enumerate() {
        r.say(
            &format!("om_fake_{i}"),
            chat,
            who,
            T0 + i as i64 * 1000,
            text,
        )
        .await;
    }
    // The owner answers [9] (a reply to it) in the group right after; that says nothing about [0]–[3].
    r.reply(
        "om_fake_owner_reply",
        GROUP,
        OWNER,
        T0 + 20_000,
        "不改，按原文",
        "om_fake_9",
    )
    .await;

    // The fixed answer a model would give (S11 fake script): [9] was already answered by the owner,
    // so the model logs it as `fyi` rather than asking the owner to decide again (the code marks it `done`).
    let agent = Scripted::fixed(json!({ "events": [
        { "msgs": [0, 1, 2, 3], "kind": "ask", "level": "reply", "summary": "Alex 问周五前能否补上另外 5 个环境的差异" },
        { "msgs": [7], "kind": "info", "level": "fyi", "summary": "Alex 请 Bailey 查看" },
        { "msgs": [8], "kind": "deadline", "level": "watch", "summary": "下周二机房断电维护，需要确认迁移窗口" },
        { "msgs": [9], "kind": "decision", "level": "fyi", "summary": "Alex 问合同第 4 条要不要改" }
    ]}));
    let rep = r.triage(agent.clone()).run_once().await.unwrap();
    assert_eq!(rep.messages, 11);
    assert_eq!(agent.roles.lock().unwrap().as_slice(), [RoleName::Triage]);
    let prompt = agent.prompts.lock().unwrap()[0].clone();
    assert!(
        !contains_internal_id(&prompt),
        "the model never sees ids: {prompt}"
    );
    assert!(prompt.contains("/ 本人："), "owner lines are marked");

    let ev = r.events();
    assert_eq!(ev.len(), 4);
    // Fragments merged into one reply event; the already-answered decision is recorded as done.
    assert_eq!(ev[0].1, "reply");
    assert_eq!(ev[0].3, "open");
    assert_eq!(ev[3].3, "done", "answered by the owner: no reminder");
    // The joke [5] and the acknowledgement [4] are not events.
    let skipped: i64 = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT count(*) FROM messages WHERE triage_status = 'skipped' AND msg_ref IN ('om_fake_4', 'om_fake_5')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(skipped, 2);
    let d = r.digest();
    assert!(
        !d.text.contains("合同第 4 条"),
        "answered things are not in the digest: {}",
        d.text
    );
    assert!(d.text.contains("要你回复") && d.text.contains("[A 项目群 · Alex ·"));
    assert!(!contains_internal_id(&d.text), "{}", d.text);
    assert_eq!(d.open_events, 3);
    // §6-4: says what was read.
    assert!(d.text.contains("这次读了 2 个会话"), "{}", d.text);
    assert!(
        d.people_read.contains(&"Alex".to_owned()) && d.people_read.contains(&"Bailey".to_owned())
    );
    // Nothing pending left; a second pass does not call the model again.
    assert_eq!(
        r.triage(agent.clone()).run_once().await.unwrap().messages,
        0
    );
    assert_eq!(agent.prompts.lock().unwrap().len(), 1);
}

/// §6-1: answered after the event was raised — including an answer that only arrives by backfill after a
/// reconnect — closes the event. Unrelated owner chatter in the same group does not.
#[tokio::test]
async fn acceptance_1_owner_reply_seen_after_reconnect_closes_the_event() {
    let r = rig().await;
    r.say("om_fake_q", GROUP, ALEX, T0, "能今天给个结论吗？")
        .await;
    r.say("om_fake_q2", GROUP, BAILEY, T0 + 1000, "预算表谁来填？")
        .await;
    r.say("om_fake_dm_q", DM, BAILEY, T0 + 2000, "明天的会还开吗")
        .await;
    let agent = settling(json!({ "events": [
        { "msgs": [0], "kind": "ask", "level": "reply", "summary": "Alex 问今天能否给结论" },
        { "msgs": [1], "kind": "ask", "level": "reply", "summary": "Bailey 问预算表谁来填" },
        { "msgs": [2], "kind": "ask", "level": "reply", "summary": "Bailey 问明天的会还开不开" }
    ]}));
    r.triage(agent.clone()).run_once().await.unwrap();
    assert_eq!(r.digest().open_events, 3);

    // While the hub was disconnected the owner: replied to Alex's question in its thread, said something
    // unrelated in the group, and answered Bailey in the one-to-one chat. Feishu does not redeliver;
    // backfill finds all three.
    let history = Arc::new(FakeHistory::default());
    let mut threaded = history_item("om_fake_owner_a", GROUP, OWNER, T0 + 60_000, "可以，下午给");
    threaded.parent_id = Some("om_fake_q".into());
    threaded.root_id = Some("om_fake_q".into());
    history.push(threaded);
    history.push(history_item(
        "om_fake_owner_b",
        GROUP,
        OWNER,
        T0 + 61_000,
        "大家午饭吃了吗",
    ));
    history.push(history_item(
        "om_fake_owner_c",
        DM,
        OWNER,
        T0 + 62_000,
        "开",
    ));
    let backfill = Backfiller::new(r.ingest.clone(), history, Redactor::default());
    let rep = backfill
        .backfill_outage(T0 + 30_000, T0 + 120_000)
        .await
        .unwrap();
    assert_eq!(rep.inserted, 3);

    // Reply-level events: the model is shown the two owner replies and judges them settled.
    let rep = r.triage(agent.clone()).run_once().await.unwrap();
    assert_eq!((rep.reviewed, rep.events_done), (2, 2));
    let last = agent.prompts.lock().unwrap().last().cloned().unwrap();
    assert!(
        last.contains("本人回复：可以，下午给") && last.contains("本人回复：开"),
        "{last}"
    );
    let states: Vec<String> = r.events().into_iter().map(|e| e.3).collect();
    assert_eq!(states, ["done", "open", "done"]);
    let d = r.digest();
    assert_eq!(d.open_events, 1);
    assert!(
        d.text.contains("预算表") && !d.text.contains("给结论"),
        "{}",
        d.text
    );
    let done_by: Vec<Option<String>> = r
        .store
        .read_blocking(|c| {
            let v = c
                .prepare("SELECT done_by FROM events ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, StoreError>(v)
        })
        .unwrap();
    assert_eq!(done_by[0].as_deref(), Some("owner@feishu"));
}

/// §6-2: ids in what the model writes (or in message text) never reach the owner.
#[tokio::test]
async fn acceptance_2_no_internal_ids_in_summaries_or_digest() {
    let r = rig().await;
    r.say(
        "om_fake_1",
        GROUP,
        ALEX,
        T0,
        "请 ou_fake_bailey 在 oc_fake_other 群里确认",
    )
    .await;
    let agent = Scripted::fixed(json!({ "events": [
        { "msgs": [0], "kind": "ask", "level": "watch", "summary": "ou_fake_alex 请 ou_fake_bailey 去 oc_fake_other 确认" }
    ]}));
    r.triage(agent.clone()).run_once().await.unwrap();
    let prompt = agent.prompts.lock().unwrap()[0].clone();
    assert!(
        prompt.contains("请 Bailey 在 （某人） 群里确认"),
        "{prompt}"
    );
    let ev = r.events();
    assert_eq!(ev[0].2, "Alex 请 Bailey 去 （未解析的对象） 确认");
    let d = r.digest();
    assert!(!contains_internal_id(&d.text), "{}", d.text);
}

/// §6-3 and §6-4 on the validator side: chitchat-only batches create nothing; invented citations are dropped.
#[tokio::test]
async fn acceptance_3_4_chitchat_and_invented_events_are_not_recorded() {
    let r = rig().await;
    r.say("om_fake_1", DM, BAILEY, T0, "哈哈哈").await;
    r.say("om_fake_2", DM, BAILEY, T0 + 1000, "周末去哪玩")
        .await;
    let agent = Scripted::fixed(json!({ "events": [
        { "msgs": [5], "kind": "ask", "level": "reply", "summary": "Bailey 要你周五交报告" }
    ]}));
    let rep = r.triage(agent).run_once().await.unwrap();
    assert_eq!((rep.events_open, rep.skipped), (0, 2));
    assert!(r.events().is_empty());
    let d = r.digest();
    assert!(d.text.contains("没有要追的事"));
    assert!(d.text.contains("私聊"));
}

#[tokio::test]
async fn unreadable_model_output_leaves_messages_pending() {
    let r = rig().await;
    r.say("om_fake_1", GROUP, ALEX, T0, "进度？").await;
    let bad = Scripted::new(|_| "抱歉我不能".into());
    let t = Triage::new(
        r.store.clone(),
        bad,
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig::default(),
    );
    assert!(matches!(t.run_once().await, Err(TriageError::Output(_))));
    // Backing off: the next pass does not call the model straight away.
    assert!(t.run_once().await.unwrap().deferred);
    let pending: i64 = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT count(*) FROM messages WHERE triage_status = 'pending'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(pending, 1);
}

/// Review #367 high 1: an event closes only on an owner reply later than its last message. Answering the
/// first of two asks before the second arrived says nothing about the second.
#[tokio::test]
async fn a_reply_before_the_events_last_message_does_not_close_it() {
    let r = rig().await;
    r.say("om_fake_a1", GROUP, ALEX, T0, "预算表发了吗？").await;
    r.reply("om_fake_o1", GROUP, OWNER, T0 + 1_000, "发了", "om_fake_a1")
        .await;
    r.say("om_fake_a2", GROUP, ALEX, T0 + 2_000, "另外合同谁签？")
        .await;
    // The model merges both asks into one event (fine granularity-wise).
    let agent = settling(json!({ "events": [
        { "msgs": [0, 2], "kind": "ask", "level": "reply", "summary": "Alex 问预算表和合同" }
    ]}));
    r.triage(agent.clone()).run_once().await.unwrap();
    assert_eq!(r.states(), ["open"], "the second ask is still open");
    // A later direct reply to the second one closes it.
    r.reply("om_fake_o2", GROUP, OWNER, T0 + 3_000, "我签", "om_fake_a2")
        .await;
    r.triage(agent).run_once().await.unwrap();
    assert_eq!(r.states(), ["done"]);
}

/// Review #367 high 2 and medium 3, with Feishu's real topic shape (`thread_id` = `omt_…`).
#[tokio::test]
async fn topic_replies_count_only_while_the_asker_is_quiet() {
    let r = rig().await;
    let topic = Rel {
        topic: Some("omt_fake_topic_1"),
        ..Rel::default()
    };
    r.send(
        "om_fake_t1",
        GROUP,
        ALEX,
        T0,
        "测试环境今天能恢复吗？",
        topic.clone(),
    )
    .await;
    r.send(
        "om_fake_t2",
        GROUP,
        BAILEY,
        T0 + 500,
        "上线时间定了没？",
        Rel::default(),
    )
    .await;
    let agent = settling(json!({ "events": [
        { "msgs": [0], "kind": "ask", "level": "reply", "summary": "Alex 问测试环境" },
        { "msgs": [1], "kind": "ask", "level": "reply", "summary": "Bailey 问上线时间" }
    ]}));
    r.triage(agent.clone()).run_once().await.unwrap();
    assert_eq!(r.states(), ["open", "open"]);
    // The owner answers in the topic (not a direct reply), and names Bailey in plain text without a real
    // @ (a substring match on the display name would have counted it).
    r.send(
        "om_fake_o1",
        GROUP,
        OWNER,
        T0 + 1_000,
        "下午三点前",
        Rel {
            topic: Some("omt_fake_topic_1"),
            root: Some("om_fake_t1"),
            ..Rel::default()
        },
    )
    .await;
    r.say("om_fake_o2", GROUP, OWNER, T0 + 1_100, "@Bailey 周三上线")
        .await;
    r.triage(agent.clone()).run_once().await.unwrap();
    assert_eq!(
        r.states(),
        ["done", "open"],
        "topic reply counts; a fake @ does not"
    );
    // Alex asks again in the same topic: a new event, and the earlier topic reply does not close it (it
    // came before; and the asker speaking again means the topic is not settled).
    r.send(
        "om_fake_t3",
        GROUP,
        ALEX,
        T0 + 2_000,
        "三点前不行的话还有别的办法吗？",
        Rel {
            topic: Some("omt_fake_topic_1"),
            root: Some("om_fake_t1"),
            ..Rel::default()
        },
    )
    .await;
    let agent2 = Scripted::new(|p| {
        if p.contains("别的办法") {
            json!({ "events": [{ "msgs": [msg_lines(p).position(|l| l.contains("别的办法")).unwrap()], "kind": "ask", "level": "reply", "summary": "Alex 追问" }] }).to_string()
        } else {
            json!({ "events": [] }).to_string()
        }
    });
    r.triage(agent2).run_once().await.unwrap();
    assert_eq!(r.states(), ["done", "open", "open"]);
    // A real @ of Bailey (mention ref), and Bailey stays quiet: closes Bailey's ask.
    r.send(
        "om_fake_o3",
        GROUP,
        OWNER,
        T0 + 3_000,
        "@Bailey 周三上线",
        Rel {
            mentions: vec![(BAILEY, "Bailey")],
            ..Rel::default()
        },
    )
    .await;
    r.triage(agent).run_once().await.unwrap();
    assert_eq!(r.states(), ["done", "done", "open"]);
}

/// Review #367 medium 4: what the model leaves out is not lost when it @-mentions the owner or asks in a
/// one-to-one chat; chitchat still is.
#[tokio::test]
async fn floor_keeps_owner_mentions_and_dm_questions() {
    let r = rig().await;
    r.send(
        "om_fake_m1",
        GROUP,
        ALEX,
        T0,
        "@Owner 这个你拍一下",
        Rel {
            mentions: vec![(OWNER, "Owner")],
            ..Rel::default()
        },
    )
    .await;
    r.say("om_fake_m2", DM, BAILEY, T0 + 1_000, "明天能来开会吗")
        .await;
    r.say("om_fake_m3", DM, BAILEY, T0 + 2_000, "哈哈哈").await;
    r.say("om_fake_m4", GROUP, ALEX, T0 + 3_000, "午饭吃啥")
        .await;
    let agent = Scripted::fixed(json!({ "events": [] }));
    let t = Triage::new(
        r.store.clone(),
        agent,
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            owner_ref: Some(OWNER.into()),
            ..TriageConfig::default()
        },
    );
    let rep = t.run_once().await.unwrap();
    assert_eq!((rep.events_open, rep.events_floor, rep.skipped), (2, 2, 2));
    let ev = r.events();
    assert!(ev.iter().all(|e| e.0 == "ask" && e.1 == "watch"), "{ev:?}");
    assert!(ev[0].2.starts_with("Alex："), "{ev:?}");
    assert!(ev[1].2.contains("明天能来开会吗"), "{ev:?}");
}

/// Review #367 medium 3: the owner's DM replies are stored `skipped` but are context for the model.
#[tokio::test]
async fn owner_dm_replies_reach_the_prompt_as_context() {
    let r = rig().await;
    r.say("om_fake_d0", DM, OWNER, T0, "周五的材料我放共享盘了")
        .await;
    r.say("om_fake_d1", DM, BAILEY, T0 + 1_000, "收到，周一再对一下？")
        .await;
    let agent = Scripted::fixed(json!({ "events": [] }));
    r.triage(agent.clone()).run_once().await.unwrap();
    let prompt = agent.prompts.lock().unwrap()[0].clone();
    assert!(
        prompt.contains("/ 本人：周五的材料我放共享盘了"),
        "{prompt}"
    );
    // Context only: the owner's line is not re-marked or counted.
    let status: String = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT triage_status FROM messages WHERE msg_ref = 'om_fake_d0'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(status, "skipped");
}

/// Review #367 medium 6: a message the model keeps failing on is found (the batch is halved), logged and
/// skipped; the others are triaged.
#[tokio::test]
async fn a_message_that_breaks_the_model_is_isolated_and_raised_as_watch() {
    let r = rig().await;
    r.say("om_fake_g1", GROUP, ALEX, T0, "周五交报告").await;
    r.say("om_fake_bad", GROUP, ALEX, T0 + 1_000, "☠坏消息☠")
        .await;
    r.say("om_fake_g2", GROUP, BAILEY, T0 + 2_000, "下周一开会")
        .await;
    let agent = Scripted::new(|p| {
        if p.contains("坏消息") {
            "崩了".into()
        } else {
            let n = p.lines().filter(|l| l.starts_with('[')).count();
            json!({ "events": (0..n).map(|i| json!({ "msgs": [i], "kind": "info", "level": "fyi", "summary": "事" })).collect::<Vec<_>>() }).to_string()
        }
    });
    let t = r.triage(agent.clone());
    let mut gave_up = 0;
    for _ in 0..30 {
        match t.run_once().await {
            Ok(rep) => gave_up += rep.gave_up,
            Err(TriageError::Output(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(gave_up, 1);
    // Round 3 #10: giving up raises a watch event quoting the message, not a silent skip.
    let evs = r.events();
    assert!(
        evs.iter()
            .any(|e| e.1 == "watch" && e.2.contains("坏消息") && e.3 == "open"),
        "{evs:?}"
    );
    let statuses: Vec<(String, String)> = r
        .store
        .read_blocking(|c| {
            let v = c
                .prepare("SELECT msg_ref, triage_status FROM messages ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, StoreError>(v)
        })
        .unwrap();
    assert_eq!(
        statuses,
        [
            ("om_fake_g1".to_owned(), "done".to_owned()),
            ("om_fake_bad".to_owned(), "done".to_owned()),
            ("om_fake_g2".to_owned(), "done".to_owned()),
        ]
    );
    let calls = agent.prompts.lock().unwrap().len();
    assert!(calls <= 16, "bounded model calls: {calls}");
}

// ------------------------------------------------------------------ offline evaluation (Q10)

fn sample_gold() -> Vec<GoldCase> {
    parse_jsonl(include_str!("testdata/gold_sample.jsonl")).unwrap()
}

#[test]
fn gold_sample_parses_and_perfect_candidates_pass() {
    let gold = sample_gold();
    assert_eq!(gold.len(), 4);
    let perfect: Vec<CandidateCase> = gold
        .iter()
        .map(|g| CandidateCase {
            id: g.id.clone(),
            events: g
                .expect
                .events
                .iter()
                .map(|e| eval::CandidateEvent {
                    msgs: e.msgs.clone(),
                    level: e.level.clone(),
                    state: e.state.clone(),
                })
                .collect(),
        })
        .collect();
    let rep = score(&gold, &perfect);
    assert!(rep.pass, "{rep:?}");
    assert_eq!(rep.granularity_rate, 1.0);
}

#[test]
fn scoring_catches_split_merge_chitchat_level_closure_and_must_misses() {
    let gold = sample_gold();
    let cands: Vec<CandidateCase> = parse_jsonl(
        r#"{"id":"g001","events":[{"msgs":["m1","m2"],"level":"reply"},{"msgs":["m3","m4"],"level":"reply"},{"msgs":["m5"]}]}
{"id":"g002","events":[]}
{"id":"g003","events":[{"msgs":["q1"],"level":"decide"}]}
{"id":"g004","events":[{"msgs":["t1","t3"],"level":"reply","state":"done"}]}"#,
    )
    .unwrap();
    let rep = score(&gold, &cands);
    // g001 split in two (granularity miss), chitchat m5 raised; g002's event missed; g003 answered but left
    // open (「该关没关」, its own column, not chitchat); g004 still open but closed by the code (a must miss).
    assert!(rep.missing_candidates.is_empty());
    let g003 = rep.per_case.iter().find(|c| c.id == "g003").unwrap();
    assert_eq!(
        (
            g003.chitchat,
            g003.chitchat_raised,
            g003.should_close,
            g003.left_open
        ),
        (1, 0, 1, 1)
    );
    assert_eq!(rep.left_open_rate, 1.0);
    let g004 = rep.per_case.iter().find(|c| c.id == "g004").unwrap();
    assert_eq!(
        (g004.missed, g004.wrongly_closed, g004.must_missed),
        (1, 1, 1)
    );
    assert_eq!(rep.must_missed, 1);
    assert!(!rep.pass);
    // A must event raised at the wrong level counts as missed too.
    let wrong_level: Vec<CandidateCase> =
        parse_jsonl(r#"{"id":"g001","events":[{"msgs":["m1","m2","m3","m4"],"level":"fyi"}]}"#)
            .unwrap();
    let rep = score(&gold[..1], &wrong_level);
    assert_eq!(rep.must_missed, 1, "{rep:?}");
    // Round 3 #12: a must without a level needs at least `reply`; the floor's `watch` is not a hit.
    let mut no_level = gold[0].clone();
    no_level.expect.events[0].level = None;
    let floor_only: Vec<CandidateCase> =
        parse_jsonl(r#"{"id":"g001","events":[{"msgs":["m1","m2","m3","m4"],"level":"watch"}]}"#)
            .unwrap();
    let rep = score(std::slice::from_ref(&no_level), &floor_only);
    assert_eq!(rep.must_missed, 1, "{rep:?}");
    let decided: Vec<CandidateCase> =
        parse_jsonl(r#"{"id":"g001","events":[{"msgs":["m1","m2","m3","m4"],"level":"decide"}]}"#)
            .unwrap();
    assert_eq!(score(&[no_level], &decided).must_missed, 0);
    let none = score(&gold, &[]);
    assert_eq!(
        none.must_missed, 2,
        "g001 and g004 need a reply and nothing raised them"
    );
}

#[test]
fn gold_answered_uses_the_production_rule() {
    let gold = sample_gold();
    // g003: a direct reply closes it even though Dana spoke again afterwards.
    let b = eval::batch_of(&gold[2]);
    assert!(b[0].owner_replied_after);
    // g004: a reply in the topic, then Eli asks again: not answered.
    let b = eval::batch_of(&gold[3]);
    assert!(!b[0].owner_replied_after);
}

#[tokio::test]
async fn run_case_uses_the_production_prompt_validator_floor_and_closing() {
    let gold = sample_gold();
    let agent = Scripted::new(|prompt| {
        // A model that merges the fragments and leaves the joke alone.
        if prompt.contains("环境表") {
            json!({ "events": [{ "msgs": [0, 1, 2, 3], "kind": "ask", "level": "reply", "summary": "Alex 问环境差异" }] })
                .to_string()
        } else if prompt.contains("断电") {
            json!({ "events": [{ "msgs": [0], "kind": "deadline", "level": "watch", "summary": "确认迁移窗口" }] })
                .to_string()
        } else if prompt.contains("合同") {
            // Raises the answered question at fyi (not reply/decide); the code closes it as done.
            json!({ "events": [{ "msgs": [0], "kind": "decision", "level": "fyi", "summary": "Dana 问合同" }] })
                .to_string()
        } else {
            json!({ "events": [{ "msgs": [0, 2], "kind": "ask", "level": "reply", "summary": "Eli 问测试环境" }] })
                .to_string()
        }
    });
    let role = RoleTable::defaults().resolve(RoleName::Triage);
    let mut cands = vec![];
    for g in &gold {
        cands.push(run_case(agent.as_ref(), &role, g, 480).await.unwrap());
    }
    assert_eq!(cands[2].events[0].state, "done");
    assert_eq!(cands[3].events[0].state, "open");
    let rep = score(&gold, &cands);
    assert!(rep.pass, "{rep:?}");
    // g003: the owner's direct reply marks the question as answered in the prompt.
    let prompts = agent.prompts.lock().unwrap();
    assert!(
        prompts[2].contains("Dana（本人已在后面回过）"),
        "{}",
        prompts[2]
    );
}

// ------------------------------------------------------------------ round 3 (Q10: 0 misses)

/// Fails every call as "agent unavailable" while `down` is set.
struct Flaky {
    down: std::sync::atomic::AtomicBool,
    inner: Arc<Scripted>,
}

impl TriageAgent for Flaky {
    fn run<'a>(
        &'a self,
        role: &'a ResolvedRole,
        prompt: &'a str,
    ) -> BoxFut<'a, Result<String, TriageError>> {
        Box::pin(async move {
            if self.down.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(TriageError::Agent("no node".into()));
            }
            self.inner.run(role, prompt).await
        })
    }
}

/// Regression (round 3 #9, reproduced: 6 decide messages all lost): an unavailable agent only backs off.
#[tokio::test]
async fn an_unavailable_agent_never_costs_a_message() {
    let r = rig().await;
    for i in 0..6 {
        r.say(
            &format!("om_fake_d{i}"),
            GROUP,
            ALEX,
            T0 + i * 1_000,
            &format!("第 {i} 件要你拍板：选 A 还是 B？"),
        )
        .await;
    }
    let flaky = Arc::new(Flaky {
        down: true.into(),
        inner: Scripted::new(|p| {
            let n = msg_lines(p).count();
            json!({ "events": (0..n).map(|i| json!({ "msgs": [i], "kind": "decision", "level": "decide", "summary": format!("拍板 {i}") })).collect::<Vec<_>>() }).to_string()
        }),
    });
    let t = Triage::new(
        r.store.clone(),
        flaky.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );
    for _ in 0..40 {
        assert!(matches!(t.run_once().await, Err(TriageError::Agent(_))));
    }
    let pending: i64 = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT count(*) FROM messages WHERE triage_status = 'pending'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(pending, 6, "nothing skipped while the agent was away");
    flaky.down.store(false, std::sync::atomic::Ordering::SeqCst);
    let rep = t.run_once().await.unwrap();
    assert_eq!((rep.events_open, rep.gave_up), (6, 0));
    assert!(r.events().iter().all(|e| e.1 == "decide"));

    // A call that never returns counts as unavailable too.
    struct Hang;
    impl TriageAgent for Hang {
        fn run<'a>(
            &'a self,
            _role: &'a ResolvedRole,
            _prompt: &'a str,
        ) -> BoxFut<'a, Result<String, TriageError>> {
            Box::pin(std::future::pending())
        }
    }
    r.say(
        "om_fake_late",
        GROUP,
        ALEX,
        T0 + 9_000,
        "还有一件：签不签？",
    )
    .await;
    let t = Triage::new(
        r.store.clone(),
        Arc::new(Hang),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            backoff: std::time::Duration::ZERO,
            agent_timeout: std::time::Duration::from_millis(20),
            ..TriageConfig::default()
        },
    );
    for _ in 0..5 {
        assert!(matches!(t.run_once().await, Err(TriageError::Agent(_))));
    }
}

/// Round 3 #9: a message that breaks the model alone is not given up on without proof that the model works.
#[tokio::test]
async fn a_lone_bad_message_is_not_given_up_without_proof() {
    let r = rig().await;
    r.say("om_fake_bad", GROUP, ALEX, T0, "☠坏消息☠").await;
    let t = r.triage(Scripted::new(|_| "崩了".into()));
    for _ in 0..20 {
        assert!(matches!(t.run_once().await, Err(TriageError::Output(_))));
    }
    assert!(r.events().is_empty());
    let status: String = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT triage_status FROM messages WHERE msg_ref = 'om_fake_bad'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(status, "pending");
}

/// Round 3 #11: @ of the owner never ends as fyi; @所有人 and a reply to the owner's message count as an @.
#[tokio::test]
async fn mentions_of_the_owner_all_and_follow_ups_are_floored() {
    let r = rig().await;
    r.say("om_fake_owner_said", GROUP, OWNER, T0, "方案我发群里了")
        .await;
    r.send(
        "om_fake_at",
        GROUP,
        ALEX,
        T0 + 1_000,
        "@本人 看下这个",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;
    let mut all = crate::feishu::message::IncomingMessage::from_history(
        &history_item(
            "om_fake_all",
            GROUP,
            BAILEY,
            T0 + 2_000,
            "@_all 明天几点集合？",
        ),
        Some("group".into()),
    );
    all.mentions = vec![Mention {
        key: crate::feishu::message::MENTION_ALL.into(),
        open_id: None,
        name: "所有人".into(),
    }];
    r.ingest.ingest(all).await.unwrap();
    r.reply(
        "om_fake_follow",
        GROUP,
        BAILEY,
        T0 + 3_000,
        "那预算部分谁写",
        "om_fake_owner_said",
    )
    .await;
    let stored: Option<String> = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT mention_refs FROM messages WHERE msg_ref = 'om_fake_all'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(stored.as_deref(), Some("[\"@_all\"]"));
    // The model calls the @ fyi and skips the other two.
    let agent = Scripted::new(|p| {
        let i = msg_lines(p).position(|l| l.contains("看下这个")).unwrap();
        json!({ "events": [{ "msgs": [i], "kind": "info", "level": "fyi", "summary": "Alex 让看" }] })
            .to_string()
    });
    r.triage(agent).run_once().await.unwrap();
    let evs = r.events();
    assert_eq!(evs.len(), 3, "{evs:?}");
    assert!(
        evs.iter().all(|e| e.1 == "watch" && e.3 == "open"),
        "{evs:?}"
    );
}

/// Round 3 #11: a deferral does not close a reply / decide matter; other replies are judged by the model.
#[tokio::test]
async fn deferrals_keep_reply_events_open_and_the_model_judges_the_rest() {
    let r = rig().await;
    r.say("om_fake_q1", GROUP, ALEX, T0, "合同今天能签吗？")
        .await;
    r.say("om_fake_q2", GROUP, BAILEY, T0 + 500, "报价按哪版？")
        .await;
    let first = json!({ "events": [
        { "msgs": [0], "kind": "decision", "level": "decide", "summary": "Alex 问合同今天能不能签" },
        { "msgs": [1], "kind": "ask", "level": "reply", "summary": "Bailey 问报价版本" }
    ]});
    r.triage(Scripted::fixed(first.clone()))
        .run_once()
        .await
        .unwrap();
    r.reply(
        "om_fake_o1",
        GROUP,
        OWNER,
        T0 + 1_000,
        "收到，明天看",
        "om_fake_q1",
    )
    .await;
    r.reply(
        "om_fake_o2",
        GROUP,
        OWNER,
        T0 + 1_100,
        "按第二版",
        "om_fake_q2",
    )
    .await;
    // A model that says "not settled" for everything: both stay open, each remembers its reply.
    let stubborn = Scripted::fixed(json!({ "events": [], "settled": [] }));
    let rep = r.triage(stubborn.clone()).run_once().await.unwrap();
    assert_eq!(rep.reviewed, 2);
    assert_eq!(r.states(), ["open", "open"]);
    // Not asked again about the same replies.
    let rep = r.triage(stubborn).run_once().await.unwrap();
    assert_eq!(rep.reviewed, 0);
    // A new owner reply is shown; a model that settles everything closes the real answer, but the
    // deferral stays open whatever the model says (keyword fallback).
    r.reply(
        "om_fake_o3",
        GROUP,
        OWNER,
        T0 + 2_000,
        "好，按第二版走",
        "om_fake_q2",
    )
    .await;
    r.reply(
        "om_fake_o4",
        GROUP,
        OWNER,
        T0 + 2_100,
        "稍后回",
        "om_fake_q1",
    )
    .await;
    let rep = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep.reviewed, 2);
    assert_eq!(r.states(), ["open", "done"]);
    // In-batch: the model raising a decide matter whose only reply is a deferral leaves it open.
    r.say("om_fake_q3", GROUP, ALEX, T0 + 3_000, "下周的预算批不批？")
        .await;
    r.reply(
        "om_fake_o5",
        GROUP,
        OWNER,
        T0 + 3_100,
        "回头说",
        "om_fake_q3",
    )
    .await;
    let agent = Scripted::new(|p| {
        let i = msg_lines(p).position(|l| l.contains("预算批不批")).unwrap();
        json!({ "events": [{ "msgs": [i], "kind": "decision", "level": "decide", "summary": "Alex 问预算" }] })
            .to_string()
    });
    r.triage(agent).run_once().await.unwrap();
    assert_eq!(r.states(), ["open", "done", "open"]);
}

#[test]
fn deferral_fallback_and_settled_parsing() {
    assert!(looks_deferral(Some("收到，明天看")));
    assert!(looks_deferral(Some("稍后")));
    assert!(
        looks_deferral(None),
        "a reply the code cannot read keeps it open"
    );
    assert!(!looks_deferral(Some("按第二版")));
    assert!(!looks_deferral(Some(
        "收到，合同条款我都看过了没问题，今天下午就签，你把盖章版发我"
    )));
    assert_eq!(
        parse_settled(r#"{"events":[],"settled":["E1","e0",2,"E9"]}"#, 3),
        [0, 1, 2]
    );
    assert!(parse_settled("not json", 3).is_empty());
}

/// Round 3 #12: the eval runs raw answers through the production path; a failed call takes the give-up
/// path (watch), which a `must` gold event does not accept.
#[test]
fn eval_runs_answers_through_the_production_path() {
    let gold = sample_gold();
    let answers: Vec<eval::AnswerCase> = parse_jsonl(
        r#"{"id":"g001","error":"timed out"}
{"id":"g003","answer":"{\"events\":[{\"msgs\":[0],\"kind\":\"decision\",\"level\":\"fyi\",\"summary\":\"Dana 问合同\"}]}"}"#,
    )
    .unwrap();
    let cands = eval::candidates_from_answers(&gold, &answers).unwrap();
    assert_eq!(cands.len(), 2);
    assert!(
        cands[0]
            .events
            .iter()
            .all(|e| e.level.as_deref() == Some("watch") && e.state == "open")
    );
    assert_eq!(cands[1].events[0].state, "done", "closing rule applied");
    // N5: if the model raises `decide` after seeing the owner's reply, respect the model and leave it open.
    let decide_ans: Vec<eval::AnswerCase> = parse_jsonl(
        r#"{"id":"g003","answer":"{\"events\":[{\"msgs\":[0],\"kind\":\"decision\",\"level\":\"decide\",\"summary\":\"Dana 问合同\"}]}"}"#,
    )
    .unwrap();
    let decide_cands = eval::candidates_from_answers(&gold, &decide_ans).unwrap();
    assert_eq!(decide_cands[0].events[0].state, "open");
    let rep = score(&gold[..1], &cands[..1]);
    assert_eq!(rep.must_missed, 1, "give-up watch is not a hit for a must");
}

// ------------------------------------------------------------------ round 4 (Q10: N3–N6)

/// Regression (round 4 N3, reproduced): two bad messages before a normal decide message must not
/// ping-pong in a single suspect slot and starve the decide message; both bad messages become
/// `watch` events once the good batch succeeds.
#[tokio::test]
async fn two_bad_messages_do_not_starve_a_following_decide_message_n3() {
    let r = rig().await;
    r.say("om_fake_bad1", GROUP, ALEX, T0, "☠坏消息1☠").await;
    r.say("om_fake_bad2", GROUP, ALEX, T0 + 1_000, "☠坏消息2☠")
        .await;
    r.say(
        "om_fake_good_decide",
        GROUP,
        BAILEY,
        T0 + 2_000,
        "合同今天签不签，请拍板？",
    )
    .await;
    let agent = Scripted::new(|p| {
        if p.contains("坏消息") {
            "崩了".into()
        } else {
            let idx = msg_lines(p).position(|l| l.contains("请拍板")).unwrap();
            json!({ "events": [{ "msgs": [idx], "kind": "decision", "level": "decide", "summary": "Bailey 问合同今天签不签" }] })
                .to_string()
        }
    });
    let t = r.triage(agent.clone());
    let mut gave_up = 0;
    for _ in 0..40 {
        match t.run_once().await {
            Ok(rep) => {
                gave_up += rep.gave_up;
                if rep.messages == 0 && rep.reviewed == 0 {
                    break;
                }
            }
            Err(TriageError::Output(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(
        gave_up, 2,
        "both bad messages given up after good batch succeeds"
    );
    let evs = r.events();
    assert!(
        evs.iter()
            .any(|e| e.1 == "decide" && e.2.contains("合同今天签不签") && e.3 == "open"),
        "normal decide message must be processed, got: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| e.1 == "watch" && e.2.contains("坏消息1") && e.3 == "open"),
        "bad1 must become watch: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| e.1 == "watch" && e.2.contains("坏消息2") && e.3 == "open"),
        "bad2 must become watch: {evs:?}"
    );
}

/// Regression (round 4 N3, reproduced): when no provable batch remains after isolating suspects,
/// exponential backoff (`next_try`) must be preserved instead of spinning immediately.
#[tokio::test]
async fn no_provable_batch_preserves_exponential_backoff_n3() {
    let r = rig().await;
    r.say("om_fake_lone_bad", GROUP, ALEX, T0, "☠唯一坏消息☠")
        .await;
    let agent = Scripted::new(|_| "崩了".into());
    let t = Triage::new(
        r.store.clone(),
        agent.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            max_failures: 1,
            backoff: std::time::Duration::from_secs(60),
            ..TriageConfig::default()
        },
    );
    assert!(matches!(t.run_once().await, Err(TriageError::Output(_))));
    let rep = t.run_once().await.unwrap();
    assert!(
        rep.deferred,
        "must stay in exponential backoff when no provable batch exists"
    );
    assert_eq!(agent.prompts.lock().unwrap().len(), 1);
}

/// Regression (round 4 N4, reproduced): a pass that never called the model (e.g. only owner
/// messages pending alongside a suspect) must not prove the model healthy or give up the suspect.
#[tokio::test]
async fn owner_only_batch_without_model_call_does_not_give_up_suspect_n4() {
    let r = rig().await;
    r.say("om_fake_bad_n4", GROUP, ALEX, T0, "☠坏消息☠").await;
    // Owner message in a group is stored `pending`, so excluding the suspect yields a non-empty
    // batch with `needs_model == false`.
    r.say("om_fake_owner_n4", GROUP, OWNER, T0 + 1_000, "大家好")
        .await;
    let agent = Scripted::new(|_| "崩了".into());
    let t = Triage::new(
        r.store.clone(),
        agent.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            max_failures: 1,
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );
    // Pass 1 fails on [bad, owner] (only 1 non-owner message) and isolates `bad` as suspect.
    assert!(matches!(t.run_once().await, Err(TriageError::Output(_))));
    let calls_after_p1 = agent.prompts.lock().unwrap().len();
    // Pass 2 excludes `bad` and sees only the owner message: no model call happens.
    let rep = t.run_once().await.unwrap();
    assert_eq!(
        agent.prompts.lock().unwrap().len(),
        calls_after_p1,
        "owner-only batch must not call the model"
    );
    assert_eq!(
        rep.gave_up, 0,
        "must not give up suspect when the model was not called"
    );
    assert!(r.events().is_empty(), "no watch event without model proof");
    let status: String = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT triage_status FROM messages WHERE msg_ref = 'om_fake_bad_n4'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(status, "pending", "suspect must remain pending");
}

/// Regression (round 4 N5, reproduced): when the owner replies with a long deferral (>20 chars)
/// in the same batch and the model still raises `decide`, respect the model and keep it `open`.
#[tokio::test]
async fn long_deferral_keeps_model_raised_decide_open_n5() {
    let r = rig().await;
    r.say("om_fake_n5_q1", GROUP, ALEX, T0, "Q3 预算今天能拍板吗？")
        .await;
    r.reply(
        "om_fake_n5_o1",
        GROUP,
        OWNER,
        T0 + 1_000,
        "这个预算金额比较大，我今天下午开完两个会之后仔细核对一下数据，最晚周五前给你准信",
        "om_fake_n5_q1",
    )
    .await;
    let agent = Scripted::new(|p| {
        let idx = msg_lines(p).position(|l| l.contains("Q3 预算")).unwrap();
        json!({ "events": [{ "msgs": [idx], "kind": "decision", "level": "decide", "summary": "Alex 问 Q3 预算拍板（本人称核对后周五前答复）" }] })
            .to_string()
    });
    let rep = r.triage(agent).run_once().await.unwrap();
    assert_eq!(rep.events_open, 1);
    assert_eq!(
        r.states(),
        ["open"],
        "long deferral raised as decide must stay open"
    );
}

/// Regression (round 4 N5, reproduced): when the owner replies with an out-of-table deferral
/// phrase in the same batch and the model still raises `reply`, respect the model and keep it `open`.
#[tokio::test]
async fn out_of_table_deferral_keeps_model_raised_reply_open_n5() {
    let r = rig().await;
    r.say("om_fake_n5_q2", GROUP, BAILEY, T0, "新供应商报价能确认吗？")
        .await;
    r.reply(
        "om_fake_n5_o2",
        GROUP,
        OWNER,
        T0 + 1_000,
        "先挂着，容我想想",
        "om_fake_n5_q2",
    )
    .await;
    assert!(
        !looks_deferral(Some("先挂着，容我想想")),
        "test specifically exercises a deferral outside the keyword table"
    );
    let agent = Scripted::new(|p| {
        let idx = msg_lines(p)
            .position(|l| l.contains("新供应商报价"))
            .unwrap();
        json!({ "events": [{ "msgs": [idx], "kind": "ask", "level": "reply", "summary": "Bailey 问新供应商报价（本人称先挂着）" }] })
            .to_string()
    });
    let rep = r.triage(agent).run_once().await.unwrap();
    assert_eq!(rep.events_open, 1);
    assert_eq!(
        r.states(),
        ["open"],
        "out-of-table deferral raised as reply must stay open"
    );
}

/// Regression (round 4 N6, reproduced): a deferral owner reply must not set `owner_replied_after`,
/// must not mark the prompt with `（本人已在后面回过）`, and must not suppress `needs_floor` —
/// using the exact same function live and in offline eval.
#[tokio::test]
async fn deferral_reply_does_not_mark_answered_or_suppress_floor_live_and_eval_n6() {
    let r = rig().await;
    r.send(
        "om_fake_n6_q",
        GROUP,
        ALEX,
        T0,
        "@本人 合同今天能签吗？",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;
    r.reply(
        "om_fake_n6_o",
        GROUP,
        OWNER,
        T0 + 1_000,
        "收到，明天看",
        "om_fake_n6_q",
    )
    .await;
    // Model skips it: floor must still raise an open watch event, and prompt must not say replied.
    let agent = Scripted::fixed(json!({ "events": [] }));
    let t = Triage::new(
        r.store.clone(),
        agent.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            owner_ref: Some(OWNER.into()),
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );
    let rep = t.run_once().await.unwrap();
    let prompt = agent.prompts.lock().unwrap()[0].clone();
    assert!(
        !msg_lines(&prompt).any(|l| l.contains("本人已在后面回过")),
        "deferral must not annotate message line as already replied: {prompt}"
    );
    assert_eq!(
        rep.events_floor, 1,
        "deferral must not suppress needs_floor"
    );
    assert_eq!(
        r.states(),
        ["open"],
        "floored watch event must stay open despite deferral"
    );

    // Same case in offline eval (`eval::batch_of` + `eval::run_answer`).
    let gold: GoldCase = serde_json::from_value(json!({
        "id": "n6",
        "messages": [
            { "ref": "q1", "chat": "A 项目群", "sender": "Alex", "ts": T0, "text": "@本人 合同今天能签吗？", "mentions": ["本人"] },
            { "ref": "o1", "chat": "A 项目群", "sender": "本人", "ts": T0 + 1_000, "text": "收到，明天看", "owner": true, "reply_to": "q1", "root": "q1" }
        ],
        "expect": { "events": [{ "msgs": ["q1"], "must": true, "level": "reply" }], "chitchat": [] }
    }))
    .unwrap();
    let batch = eval::batch_of(&gold);
    assert!(
        !batch[0].owner_replied_after,
        "eval batch_of must not treat deferral as answered"
    );
    assert!(!msg_lines(&build_prompt(&batch, 480)).any(|l| l.contains("本人已在后面回过")));
    let cand = eval::run_answer(&gold, Ok(json!({ "events": [] }).to_string())).unwrap();
    assert_eq!(cand.events.len(), 1);
    assert_eq!(cand.events[0].level.as_deref(), Some("watch"));
    assert_eq!(cand.events[0].state, "open");
}

// ------------------------------------------------------------------ round 5 (Q10: F1–F4)

/// Regression (round 5 F1, reproduced): a bad review combined with a new `@owner` decide message
/// must split into pure-batch / pure-reviews so the new message becomes `decide` (not tainted into
/// `suspects` -> `watch`), while the bad review is isolated on its own (keeping its event `open`)
/// without spinning backoff via `has_provable_work`.
#[tokio::test]
async fn bad_review_splits_and_isolates_without_tainting_new_decide_message_f1() {
    let r = rig().await;
    // 1. Create an open `reply` event whose later owner reply triggers a broken review.
    r.say("om_fake_f1_old", GROUP, ALEX, T0, "请确认☠坏审复☠事项")
        .await;
    let seed_agent = Scripted::new(|p| {
        let idx = msg_lines(p).position(|l| l.contains("坏审复")).unwrap();
        json!({ "events": [{ "msgs": [idx], "kind": "ask", "level": "reply", "summary": "Alex 问☠坏审复☠事项" }] })
            .to_string()
    });
    r.triage(seed_agent).run_once().await.unwrap();
    r.reply(
        "om_fake_f1_owner_reply",
        GROUP,
        OWNER,
        T0 + 1_000,
        "已处理",
        "om_fake_f1_old",
    )
    .await;

    // 2. A brand-new `@owner` decide message arrives while that bad review is pending.
    r.send(
        "om_fake_f1_new_decide",
        GROUP,
        BAILEY,
        T0 + 2_000,
        "@本人 合同今天签不签，请拍板？",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;

    let agent = Scripted::new(|p| {
        if p.contains("坏审复") {
            "崩了".into()
        } else if let Some(idx) = msg_lines(p).position(|l| l.contains("请拍板")) {
            json!({ "events": [{ "msgs": [idx], "kind": "decision", "level": "decide", "summary": "Bailey 问合同今天签不签" }] })
                .to_string()
        } else if let Some(idx) = msg_lines(p).position(|l| l.contains("报价单")) {
            json!({ "events": [{ "msgs": [idx], "kind": "ask", "level": "reply", "summary": "Bailey 问报价单能不能批" }] })
                .to_string()
        } else {
            json!({ "events": [] }).to_string()
        }
    });
    let t = Triage::new(
        r.store.clone(),
        agent.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            owner_ref: Some(OWNER.into()),
            max_failures: 2,
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );

    for _ in 0..20 {
        match t.run_once().await {
            Ok(rep) if rep.messages == 0 && rep.reviewed == 0 => break,
            Ok(_) | Err(TriageError::Output(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }

    let evs = r.events();
    assert!(
        evs.iter()
            .any(|e| e.1 == "decide" && e.2.contains("合同今天签不签") && e.3 == "open"),
        "new @owner decide message must become open decide, not tainted watch: {evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| e.1 == "reply" && e.2.contains("坏审复") && e.3 == "open"),
        "bad review's event must stay open: {evs:?}"
    );

    // 3. Subsequent new messages are not blocked by the already-isolated bad review.
    r.say(
        "om_fake_f1_after",
        GROUP,
        BAILEY,
        T0 + 3_000,
        "报价单今天能批吗？",
    )
    .await;
    let rep = t.run_once().await.unwrap();
    assert_eq!(rep.events_open, 1);
    assert_eq!(rep.reviewed, 0, "isolated bad review must stay excluded");

    // 4. With backoff > 0 and only a broken review (no other messages), `has_provable_work`
    // must not keep clearing backoff once the review is isolated.
    let r2 = rig().await;
    r2.say("om_fake_f1_b", GROUP, ALEX, T0, "请确认☠坏审复2☠")
        .await;
    let seed2 = Scripted::new(|p| {
        let idx = msg_lines(p).position(|l| l.contains("坏审复2")).unwrap();
        json!({ "events": [{ "msgs": [idx], "kind": "ask", "level": "reply", "summary": "Alex 问☠坏审复2☠" }] })
            .to_string()
    });
    r2.triage(seed2).run_once().await.unwrap();
    r2.reply(
        "om_fake_f1_b_reply",
        GROUP,
        OWNER,
        T0 + 1_000,
        "已处理",
        "om_fake_f1_b",
    )
    .await;
    let bad_only = Scripted::new(|_| "崩了".into());
    let t2 = Triage::new(
        r2.store.clone(),
        bad_only.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            max_failures: 1,
            backoff: std::time::Duration::from_secs(60),
            ..TriageConfig::default()
        },
    );
    // First pass processes the owner reply as skipped (`batch = [owner]`, `reviews = [E0]`) ->
    // `needs_model = true` fails and isolates `E0`; next pass must stay deferred in backoff.
    assert!(matches!(t2.run_once().await, Err(TriageError::Output(_))));
    let rep2 = t2.run_once().await.unwrap();
    assert!(
        rep2.deferred,
        "lone broken review must preserve exponential backoff after isolation"
    );
}

/// Regression (round 5 F2, reproduced): an owner reply past `LIMIT` is not shown in the batch's
/// prompt, so it must neither annotate `（本人已在后面回过）` nor suppress `needs_floor` / in-batch
/// events; an out-of-table deferral past `LIMIT` leaves the `@owner` question raised (and open).
#[tokio::test]
async fn owner_out_of_table_deferral_past_limit_does_not_suppress_event_f2() {
    // Part A: model respects prompt rule 3 (skips lines marked `本人已在后面回过` unless it sees
    // the deferral text in the same prompt).
    let r = rig().await;
    r.send(
        "om_fake_f2_q",
        GROUP,
        ALEX,
        T0,
        "@本人 合同今天能签吗？",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;
    // Fill the rest of LIMIT = 3 with unrelated group messages so the owner's reply falls into the
    // next batch.
    r.say("om_fake_f2_fill1", GROUP, BAILEY, T0 + 1_000, "早安")
        .await;
    r.say(
        "om_fake_f2_fill2",
        GROUP,
        BAILEY,
        T0 + 2_000,
        "今天天气不错",
    )
    .await;
    // Out-of-table deferral from the owner, past LIMIT.
    r.reply(
        "om_fake_f2_defer",
        GROUP,
        OWNER,
        T0 + 3_000,
        "先挂着，容我想想",
        "om_fake_f2_q",
    )
    .await;
    assert!(!looks_deferral(Some("先挂着，容我想想")));

    let agent = Scripted::new(|p| {
        let mut events = Vec::new();
        for (idx, line) in msg_lines(p).enumerate() {
            if line.contains("合同今天能签吗") {
                // Realistic model obeys prompt rule 3: skips if told owner replied without seeing
                // the deferral text in this prompt.
                let marked_replied = line.contains("本人已在后面回过");
                let sees_deferral = p.contains("先挂着");
                if !marked_replied || sees_deferral {
                    events.push(json!({
                        "msgs": [idx],
                        "kind": "decision",
                        "level": "decide",
                        "summary": "Alex 问合同今天能不能签"
                    }));
                }
            }
        }
        // In reviews: `先挂着，容我想想` is not settled -> settled stays empty.
        json!({ "events": events, "settled": [] }).to_string()
    });
    let t = Triage::new(
        r.store.clone(),
        agent.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            batch: 3,
            owner_ref: Some(OWNER.into()),
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );

    // Pass 1: batch 1 has [q, fill1, fill2]; owner reply is NOT in prompt 1.
    let rep1 = t.run_once().await.unwrap();
    let prompt1 = agent.prompts.lock().unwrap()[0].clone();
    assert!(
        !prompt1.contains("先挂着"),
        "owner reply past LIMIT must not be in batch 1 prompt: {prompt1}"
    );
    assert!(
        !msg_lines(&prompt1).any(|l| l.contains("本人已在后面回过")),
        "prompt must not claim owner replied when that reply is not in the batch: {prompt1}"
    );
    assert_eq!(rep1.events_open, 1);

    // Pass 2: processes the owner reply + reviews the open decide event -> stays open.
    let rep2 = t.run_once().await.unwrap();
    assert_eq!(rep2.reviewed, 1);
    let evs = r.events();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].1, "decide");
    assert_eq!(evs[0].3, "open");

    // Part B: even if the model skips everything (`{"events": []}`), `needs_floor` still fires on
    // batch 1 because the unseen reply must not set `owner_replied_after`.
    let r_floor = rig().await;
    r_floor
        .send(
            "om_fake_f2b_q",
            GROUP,
            ALEX,
            T0,
            "@本人 方案确认一下？",
            Rel {
                mentions: vec![(OWNER, "本人")],
                ..Rel::default()
            },
        )
        .await;
    r_floor
        .say("om_fake_f2b_fill1", GROUP, BAILEY, T0 + 1_000, "收到")
        .await;
    r_floor
        .say("om_fake_f2b_fill2", GROUP, BAILEY, T0 + 2_000, "好的")
        .await;
    r_floor
        .reply(
            "om_fake_f2b_defer",
            GROUP,
            OWNER,
            T0 + 3_000,
            "先挂着，容我想想",
            "om_fake_f2b_q",
        )
        .await;
    let empty_agent = Scripted::fixed(json!({ "events": [] }));
    let t_floor = Triage::new(
        r_floor.store.clone(),
        empty_agent.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            batch: 3,
            owner_ref: Some(OWNER.into()),
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );
    let rep_floor = t_floor.run_once().await.unwrap();
    assert_eq!(
        rep_floor.events_floor, 1,
        "unseen owner reply past LIMIT must not suppress the floor"
    );
    let floor_evs = r_floor.events();
    assert_eq!(
        floor_evs.len(),
        1,
        "message must be raised as watch, not skipped"
    );
    assert_eq!(floor_evs[0].1, "watch");
    assert_eq!(
        floor_evs[0].3, "open",
        "close_answered must not prematurely close a floored watch event on an out-of-table deferral"
    );

    // Pass 2: the owner's out-of-table deferral is reviewed by the model (`settled: []`) and the
    // floored watch event stays open.
    let rep_floor2 = t_floor.run_once().await.unwrap();
    assert_eq!(rep_floor2.reviewed, 1);
    let floor_evs2 = r_floor.events();
    assert_eq!(floor_evs2[0].1, "watch");
    assert_eq!(floor_evs2[0].3, "open");

    // Once the owner actually settles it and the model lists E0 in `settled`, the watch event closes.
    r_floor
        .reply(
            "om_fake_f2b_settle",
            GROUP,
            OWNER,
            T0 + 4_000,
            "确认通过，按方案 A 推进",
            "om_fake_f2b_q",
        )
        .await;
    let settling_t = Triage::new(
        r_floor.store.clone(),
        settling(json!({ "events": [] })),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            batch: 3,
            owner_ref: Some(OWNER.into()),
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );
    let rep_floor3 = settling_t.run_once().await.unwrap();
    assert_eq!(rep_floor3.reviewed, 1);
    assert_eq!(rep_floor3.events_done, 1);
    assert_eq!(r_floor.events()[0].3, "done");
}

/// Regression (round 5 F3, reproduced): when no other provable work exists, single-suspect
/// retries rotate through `suspects` via a cursor so a bad message in front cannot starve a
/// recovered decide message behind it.
#[tokio::test]
async fn suspects_round_robin_retry_processes_recovered_decide_message_f3() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let r = rig().await;
    r.say("om_fake_f3_bad", GROUP, ALEX, T0, "☠永久坏消息☠")
        .await;
    r.say(
        "om_fake_f3_decide",
        GROUP,
        BAILEY,
        T0 + 1_000,
        "合同今天签不签，请拍板？",
    )
    .await;

    let outage = Arc::new(AtomicBool::new(true));
    let outage_c = outage.clone();
    let agent = Scripted::new(move |p| {
        if outage_c.load(Ordering::SeqCst) || p.contains("永久坏消息") {
            "崩了".into()
        } else {
            let idx = msg_lines(p).position(|l| l.contains("请拍板")).unwrap();
            json!({ "events": [{ "msgs": [idx], "kind": "decision", "level": "decide", "summary": "Bailey 问合同今天签不签" }] })
                .to_string()
        }
    });
    let t = Triage::new(
        r.store.clone(),
        agent.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        TriageConfig {
            max_failures: 1,
            backoff: std::time::Duration::ZERO,
            ..TriageConfig::default()
        },
    );

    // During temporary outage, both messages get isolated into `suspects`:
    // pass 1 halves [bad, decide] -> 1; pass 2 isolates bad; pass 3 isolates decide.
    for _ in 0..3 {
        assert!(matches!(t.run_once().await, Err(TriageError::Output(_))));
    }

    // Model recovers for normal messages; no new messages arrive.
    outage.store(false, Ordering::SeqCst);

    let mut processed = false;
    for _ in 0..10 {
        match t.run_once().await {
            Ok(rep) if rep.events_open > 0 => {
                processed = true;
                break;
            }
            Ok(_) | Err(TriageError::Output(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert!(
        processed,
        "recovered decide message behind a bad suspect must eventually be processed without new messages"
    );
    let evs = r.events();
    assert!(
        evs.iter()
            .any(|e| e.1 == "decide" && e.2.contains("合同今天签不签") && e.3 == "open"),
        "expected open decide event, got: {evs:?}"
    );
}

/// Regression (round 5 F4): `digest()` only lists chats and people from triaged messages
/// (`done` / `skipped`) and appends `另有 N 条消息待分拣` when pending messages remain in window.
#[tokio::test]
async fn digest_only_counts_triaged_messages_and_notes_pending_count_f4() {
    let r = rig().await;
    const GROUP2: &str = "oc_fake_group2";
    r.store
        .write(|tx| {
            upsert_name(tx, "chat", GROUP2, "B 需求群", tx.now())?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // Triage one message in GROUP from ALEX.
    r.say("om_fake_f4_done", GROUP, ALEX, T0, "午饭吃什么")
        .await;
    r.triage(Scripted::fixed(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();

    // Leave two messages pending in GROUP2 from BAILEY inside the window, plus one outside.
    r.say(
        "om_fake_f4_p1",
        GROUP2,
        BAILEY,
        T0 + 1_000,
        "需求评审改到三点",
    )
    .await;
    r.say("om_fake_f4_p2", GROUP2, BAILEY, T0 + 2_000, "大家看下文档")
        .await;
    r.say(
        "om_fake_f4_outside",
        GROUP2,
        BAILEY,
        T0 + 50_000,
        "窗口外消息",
    )
    .await;

    let d = r
        .store
        .read_blocking(|c| Ok::<_, StoreError>(digest(c, T0, T0 + 10_000, 480)?))
        .unwrap();
    assert_eq!(d.chats_read, vec!["A 项目群"]);
    assert_eq!(d.people_read, vec!["Alex"]);
    assert!(
        !d.text.contains("B 需求群") && !d.text.contains("Bailey"),
        "pending chats/people must not be claimed as read: {}",
        d.text
    );
    assert!(
        d.text.contains("另有 2 条消息待分拣"),
        "pending count in window must be noted at the end of digest: {}",
        d.text
    );

    // Once all messages are triaged, both chats/people appear and the pending note disappears.
    r.triage(Scripted::fixed(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    let d2 = r
        .store
        .read_blocking(|c| Ok::<_, StoreError>(digest(c, T0, T0 + 10_000, 480)?))
        .unwrap();
    assert_eq!(d2.chats_read, vec!["A 项目群", "B 需求群"]);
    assert_eq!(d2.people_read, vec!["Alex", "Bailey"]);
    assert!(
        !d2.text.contains("待分拣"),
        "no pending note when window has no pending messages: {}",
        d2.text
    );
}

/// Regression (round-2 M3):
/// 1. Non-question `watch` items settle when the owner acknowledges them (`"收到"` / `"收到，辛苦"`),
///    while explicit postponements (`"收到，明天看"`) and question `watch` items still stay `open`.
/// 2. `write_results` records `reviewed_ref` for an open `watch` item whose deferral reply was
///    already in the same batch, so the next pass does not invoke the model again for nothing.
/// 3. A substantive owner answer followed by a short `"收到"` before the next triage pass is not
///    masked by the trailing `"收到"`.
#[tokio::test]
async fn m3_watch_review_settles_ack_records_in_batch_ref_and_keeps_substantive_reply() {
    // Part 1: non-question watch settles on "收到，辛苦", stays open on "收到，明天看";
    // question watch stays open on plain "收到".
    let r = rig().await;
    r.send(
        "om_fake_m3_info",
        GROUP,
        ALEX,
        T0,
        "@本人 今天 18:00 已完成发版",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;
    r.send(
        "om_fake_m3_info2",
        GROUP,
        BAILEY,
        T0 + 500,
        "@本人 本周发布清单已同步",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;
    r.send(
        "om_fake_m3_q",
        GROUP,
        ALEX,
        T0 + 1_000,
        "@本人 方案确认一下？",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;
    // Model returns fyi for the two notifications (upgraded to watch by `propose`) and skips the
    // question (floored to watch by `needs_floor`).
    let pass1 = json!({ "events": [
        { "msgs": [0], "kind": "info", "level": "fyi", "summary": "Alex 同步已完成发版" },
        { "msgs": [1], "kind": "progress", "level": "fyi", "summary": "Bailey 同步发布清单" }
    ]});
    let triage_with_owner = |store: Store, agent: Arc<dyn TriageAgent>| {
        Triage::new(
            store,
            agent,
            RolesHandle::fixed(RoleTable::defaults()),
            TriageConfig {
                owner_ref: Some(OWNER.into()),
                ..TriageConfig::default()
            },
        )
    };
    let rep1 = triage_with_owner(r.store.clone(), Scripted::fixed(pass1))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep1.events_open, 3);
    assert!(r.events().iter().all(|e| e.1 == "watch" && e.3 == "open"));

    r.reply(
        "om_fake_m3_ack",
        GROUP,
        OWNER,
        T0 + 2_000,
        "收到，辛苦",
        "om_fake_m3_info",
    )
    .await;
    r.reply(
        "om_fake_m3_postpone",
        GROUP,
        OWNER,
        T0 + 2_500,
        "收到，明天看",
        "om_fake_m3_info2",
    )
    .await;
    r.reply(
        "om_fake_m3_q_ack",
        GROUP,
        OWNER,
        T0 + 3_000,
        "收到",
        "om_fake_m3_q",
    )
    .await;

    let rep2 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep2.reviewed, 3);
    assert_eq!(rep2.events_done, 1);
    assert_eq!(
        r.states(),
        ["done", "open", "open"],
        "only the acknowledged non-question watch should settle; postponement and question stay open"
    );

    // Part 2: same-batch deferral on an open `watch` writes `reviewed_ref` so next pass makes 0 calls.
    let r2 = rig().await;
    r2.send(
        "om_fake_m3_b1",
        GROUP,
        ALEX,
        T0,
        "@本人 方案确认一下？",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;
    r2.reply(
        "om_fake_m3_b1_def",
        GROUP,
        OWNER,
        T0 + 1_000,
        "稍后看",
        "om_fake_m3_b1",
    )
    .await;
    let agent2 = Scripted::fixed(json!({ "events": [] }));
    let rep_b1 = triage_with_owner(r2.store.clone(), agent2.clone())
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep_b1.events_open, 1);
    assert_eq!(agent2.prompts.lock().unwrap().len(), 1);
    let reviewed_ref: Option<String> = r2
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT reviewed_ref FROM events LIMIT 1",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(reviewed_ref.as_deref(), Some("om_fake_m3_b1_def"));

    let rep_b2 = r2.triage(agent2.clone()).run_once().await.unwrap();
    assert_eq!(rep_b2.reviewed, 0);
    assert_eq!(
        agent2.prompts.lock().unwrap().len(),
        1,
        "next pass must not re-call the model for an already-seen in-batch deferral"
    );

    // Part 3: substantive reply followed by a short "收到，我盯一下" before the next pass settles.
    let r3 = rig().await;
    r3.say("om_fake_m3_d", GROUP, ALEX, T0, "合同今天能签吗？")
        .await;
    r3.triage(Scripted::fixed(json!({ "events": [
        { "msgs": [0], "kind": "decision", "level": "decide", "summary": "Alex 问合同今天能不能签" }
    ]})))
    .run_once()
    .await
    .unwrap();
    r3.reply(
        "om_fake_m3_d_real",
        GROUP,
        OWNER,
        T0 + 1_000,
        "确认，今天签",
        "om_fake_m3_d",
    )
    .await;
    r3.reply(
        "om_fake_m3_d_tail",
        GROUP,
        OWNER,
        T0 + 2_000,
        "收到，我盯一下",
        "om_fake_m3_d",
    )
    .await;
    let agent3 = settling(json!({ "events": [] }));
    let rep3 = r3.triage(agent3.clone()).run_once().await.unwrap();
    assert_eq!(rep3.reviewed, 1);
    assert_eq!(rep3.events_done, 1);
    assert_eq!(r3.states(), ["done"]);
    let p3 = agent3.prompts.lock().unwrap().last().cloned().unwrap();
    assert!(
        p3.contains("确认，今天签"),
        "substantive reply must reach the prompt even when followed by a short deferral: {p3}"
    );
}

/// Regression (L3 + round-3 M1): `reviewed_ref` dedup prevents re-reviewing the same owner reply
/// when unrelated chatter arrives or subsequent passes run, and unrelated group chatter does not
/// trigger review, while a real reply still triggers review and settles the event.
#[tokio::test]
async fn l3_unrelated_p2p_chatter_does_not_retrigger_old_watch_review() {
    let r = rig().await;
    r.say("om_fake_l3_q", DM, BAILEY, T0, "明天的排期帮我确认一下？")
        .await;
    let rep1 = r
        .triage(Scripted::fixed(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep1.events_open, 1);
    assert_eq!(r.events()[0].1, "watch");

    // First owner deferral in DM is reviewed once and kept open (`reviewed_ref = om_fake_l3_def`).
    r.say("om_fake_l3_def", DM, OWNER, T0 + 60_000, "明天看")
        .await;
    let rep2 = r
        .triage(Scripted::fixed(json!({ "events": [], "settled": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep2.reviewed, 1);
    assert_eq!(r.states(), ["open"]);

    // Unrelated chatter in another chat or from Bailey alone must NOT re-review `om_fake_l3_def`.
    r.say("om_fake_l3_grp1", GROUP, ALEX, T0 + 3_600_000, "大家午好")
        .await;
    r.say(
        "om_fake_l3_chat1",
        DM,
        BAILEY,
        T0 + 2 * 3_600_000,
        "中午吃啥",
    )
    .await;
    let rep3 = r
        .triage(Scripted::fixed(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(
        rep3.reviewed, 0,
        "unrelated chatter without a new owner reply must not re-review the previous reply"
    );

    // Owner sends a new p2p message `"拉面"`: reviewed at most once, kept open, and advances
    // `reviewed_ref` so subsequent passes / unrelated chatter do NOT re-review `"拉面"`.
    r.say(
        "om_fake_l3_chat2",
        DM,
        OWNER,
        T0 + 2 * 3_600_000 + 60_000,
        "拉面",
    )
    .await;
    let rep4 = r
        .triage(Scripted::fixed(json!({ "events": [], "settled": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep4.reviewed, 1);
    assert_eq!(r.states(), ["open"]);

    r.say(
        "om_fake_l3_grp2",
        GROUP,
        ALEX,
        T0 + 3 * 3_600_000,
        "下午三点开会",
    )
    .await;
    r.say(
        "om_fake_l3_grp_owner",
        GROUP,
        OWNER,
        T0 + 3 * 3_600_000 + 60_000,
        "好的",
    )
    .await;
    let rep5 = r
        .triage(Scripted::fixed(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(
        rep5.reviewed, 0,
        "already-reviewed p2p reply must not be re-reviewed when unrelated chatter lands"
    );

    // Direct quote-reply (`parent_ref`) still triggers review even 48h later and settles it.
    r.reply(
        "om_fake_l3_direct",
        DM,
        OWNER,
        T0 + 48 * 3_600_000 + 60_000,
        "排期确认按原计划",
        "om_fake_l3_q",
    )
    .await;
    let rep6 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep6.reviewed, 1);
    assert_eq!(rep6.events_done, 1);
    assert_eq!(r.states(), ["done"]);
}

/// Regression (round-3 M1 case 1): a first owner reply arriving the next day or after a weekend
/// (e.g. 63h later) via p2p adjacency, topic `thread_ref`, or group `@asker` must never be dropped.
#[tokio::test]
async fn m1_first_reply_after_weekend_is_not_dropped() {
    let r = rig().await;
    let weekend = 63 * 3_600_000;
    // 1) p2p question -> floored watch
    r.say("om_fake_m1c1_dm", DM, BAILEY, T0, "下周发布窗口确认一下？")
        .await;
    // 2) group topic thread question -> decide
    r.send(
        "om_fake_m1c1_topic",
        GROUP,
        ALEX,
        T0 + 1_000,
        "这个需求要排进下个迭代吗？",
        Rel {
            topic: Some("omt_fake_m1c1"),
            ..Rel::default()
        },
    )
    .await;
    // 3) group @owner question -> reply
    r.send(
        "om_fake_m1c1_grp",
        GROUP,
        BAILEY,
        T0 + 2_000,
        "@本人 预算表麻烦批一下",
        Rel {
            mentions: vec![(OWNER, "本人")],
            ..Rel::default()
        },
    )
    .await;

    let rep1 = r
        .triage(Scripted::fixed(json!({ "events": [
            { "msgs": [1], "kind": "decision", "level": "decide", "summary": "Alex 问需求是否排进下个迭代" },
            { "msgs": [2], "kind": "ask", "level": "reply", "summary": "Bailey 请批预算表" }
        ]})))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep1.events_open, 3);
    assert_eq!(r.states(), ["open", "open", "open"]);

    // Monday morning (63h later): owner answers each via soft match (no parent_ref).
    r.say(
        "om_fake_m1c1_dm_ans",
        DM,
        OWNER,
        T0 + weekend,
        "确认，排在周二晚上发布",
    )
    .await;
    r.send(
        "om_fake_m1c1_topic_ans",
        GROUP,
        OWNER,
        T0 + weekend + 1_000,
        "排进下个迭代",
        Rel {
            topic: Some("omt_fake_m1c1"),
            ..Rel::default()
        },
    )
    .await;
    r.send(
        "om_fake_m1c1_grp_ans",
        GROUP,
        OWNER,
        T0 + weekend + 2_000,
        "@Bailey 预算表已批",
        Rel {
            mentions: vec![(BAILEY, "Bailey")],
            ..Rel::default()
        },
    )
    .await;

    let rep2 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep2.reviewed, 3);
    assert_eq!(rep2.events_done, 3);
    assert_eq!(r.states(), ["done", "done", "done"]);
}

/// Regression (round-3 M1 case 2): after a `"明天看"` or `"下周看"` deferral keeps an item open,
/// the real soft-matched answer arriving >24h or 5 days later must trigger review and settle it.
#[tokio::test]
async fn m1_real_answer_after_tomorrow_and_next_week_deferral_settles() {
    let r = rig().await;
    r.say("om_fake_m1c2_dm", DM, BAILEY, T0, "明天方案能定吗？")
        .await;
    r.send(
        "om_fake_m1c2_topic",
        GROUP,
        ALEX,
        T0 + 1_000,
        "下周评审时间定在周几？",
        Rel {
            topic: Some("omt_fake_m1c2"),
            ..Rel::default()
        },
    )
    .await;
    let rep1 = r
        .triage(Scripted::fixed(json!({ "events": [
            { "msgs": [0], "kind": "decision", "level": "decide", "summary": "Bailey 问明天方案能否定" },
            { "msgs": [1], "kind": "ask", "level": "reply", "summary": "Alex 问下周评审时间" }
        ]})))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep1.events_open, 2);

    // Owner defers both.
    r.say("om_fake_m1c2_def1", DM, OWNER, T0 + 60_000, "明天看")
        .await;
    r.send(
        "om_fake_m1c2_def2",
        GROUP,
        OWNER,
        T0 + 120_000,
        "下周看",
        Rel {
            topic: Some("omt_fake_m1c2"),
            ..Rel::default()
        },
    )
    .await;
    let rep2 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep2.reviewed, 2);
    assert_eq!(rep2.events_done, 0);
    assert_eq!(r.states(), ["open", "open"]);

    // 28h later: owner gives real answer in DM (no parent_ref).
    r.say(
        "om_fake_m1c2_ans1",
        DM,
        OWNER,
        T0 + 28 * 3_600_000,
        "定下来了，按方案 B 走",
    )
    .await;
    // 5 days later: owner gives real answer in topic (no parent_ref).
    r.send(
        "om_fake_m1c2_ans2",
        GROUP,
        OWNER,
        T0 + 5 * 24 * 3_600_000,
        "定在周三下午两点",
        Rel {
            topic: Some("omt_fake_m1c2"),
            ..Rel::default()
        },
    )
    .await;

    let rep3 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep3.reviewed, 2);
    assert_eq!(rep3.events_done, 2);
    assert_eq!(r.states(), ["done", "done"]);
}

/// Regression (round-3 M1 case 3): multi-hop `root_ref` (and `parent_ref`) reply chains always
/// trigger review at any depth, even past 24h and even if the asker spoke afterwards.
#[tokio::test]
async fn m1_multihop_root_ref_reply_chain_triggers_review_and_settles() {
    let r = rig().await;
    // Event 1: Feishu multi-hop chain with `root_ref = M1` (`M1 <- M2 <- M3`).
    r.say("om_fake_m1c3_m1", GROUP, ALEX, T0, "线上配置这周要切吗？")
        .await;
    // Event 2: 3-hop `parent_ref` chain even when `root_ref` is omitted (`P1 <- P2 <- P3`).
    r.say(
        "om_fake_m1c3_p1",
        GROUP,
        BAILEY,
        T0 + 1_000,
        "合同条款最终确认一下？",
    )
    .await;
    let rep1 = r
        .triage(Scripted::fixed(json!({ "events": [
            { "msgs": [0], "kind": "decision", "level": "decide", "summary": "Alex 问线上配置是否切换" },
            { "msgs": [1], "kind": "decision", "level": "decide", "summary": "Bailey 请确认合同条款" }
        ]})))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep1.events_open, 2);

    // Hop 1: owner defers on M1 (`parent=M1, root=M1`) and on P1 (`parent=P1, root=None`).
    r.reply(
        "om_fake_m1c3_m2",
        GROUP,
        OWNER,
        T0 + 60_000,
        "收到，下周看",
        "om_fake_m1c3_m1",
    )
    .await;
    r.send(
        "om_fake_m1c3_p2",
        GROUP,
        OWNER,
        T0 + 61_000,
        "稍后看",
        Rel {
            parent: Some("om_fake_m1c3_p1"),
            ..Rel::default()
        },
    )
    .await;
    let rep2 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep2.reviewed, 2);
    assert_eq!(rep2.events_done, 0);
    assert_eq!(r.states(), ["open", "open"]);

    // 4 days later: owner replies to M2 (`parent=M2, root=M1`) and P2 (`parent=P2, root=None`).
    // Even if Alex posts a quick "收到谢谢" right after M3 before triage runs, linked M3 still
    // triggers review.
    let later = T0 + 4 * 24 * 3_600_000;
    r.send(
        "om_fake_m1c3_m3",
        GROUP,
        OWNER,
        later,
        "确认本周三切换",
        Rel {
            parent: Some("om_fake_m1c3_m2"),
            root: Some("om_fake_m1c3_m1"),
            ..Rel::default()
        },
    )
    .await;
    r.say(
        "om_fake_m1c3_alex_ack",
        GROUP,
        ALEX,
        later + 1_000,
        "收到谢谢",
    )
    .await;
    r.send(
        "om_fake_m1c3_p3",
        GROUP,
        OWNER,
        later + 2_000,
        "条款确认无误，可以签",
        Rel {
            parent: Some("om_fake_m1c3_p2"),
            ..Rel::default()
        },
    )
    .await;

    let rep3 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep3.reviewed, 2);
    assert_eq!(rep3.events_done, 2);
    assert_eq!(r.states(), ["done", "done"]);
}

/// Regression (round-3 M1 case 4): in p2p, after an owner deferral is reviewed and the colleague
/// replies with a polite acknowledgement (`"好的，不急"`), the owner's subsequent real answer must
/// still trigger review and settle the event.
#[tokio::test]
async fn m1_p2p_answer_after_polite_ack_triggers_review_and_settles() {
    let r = rig().await;
    r.say("om_fake_m1c4_q", DM, BAILEY, T0, "明天排期帮我确认一下？")
        .await;
    let rep1 = r
        .triage(Scripted::fixed(json!({ "events": [
            { "msgs": [0], "kind": "ask", "level": "reply", "summary": "Bailey 请确认明天排期" }
        ]})))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep1.events_open, 1);

    // T+1m: owner defers -> reviewed once, kept open.
    r.say("om_fake_m1c4_def", DM, OWNER, T0 + 60_000, "等我十分钟查下")
        .await;
    let rep2 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep2.reviewed, 1);
    assert_eq!(rep2.events_done, 0);
    assert_eq!(r.states(), ["open"]);

    // T+2m: colleague politely acknowledges (no new event).
    r.say("om_fake_m1c4_ack", DM, BAILEY, T0 + 120_000, "好的，不急")
        .await;
    let rep3 = r
        .triage(Scripted::fixed(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep3.reviewed, 0);
    assert_eq!(r.states(), ["open"]);

    // T+10m: owner posts the real answer in DM (bare p2p message).
    r.say(
        "om_fake_m1c4_ans",
        DM,
        OWNER,
        T0 + 600_000,
        "查好了，按原计划定",
    )
    .await;
    let rep4 = r
        .triage(settling(json!({ "events": [] })))
        .run_once()
        .await
        .unwrap();
    assert_eq!(rep4.reviewed, 1);
    assert_eq!(rep4.events_done, 1);
    assert_eq!(r.states(), ["done"]);
}

/// An event from a chat the project file lists lands on that project: first sight binds the chat
/// (`project_bindings`, from the name the hub knows), later events read the binding; a chat no
/// project lists stays unassigned. A changed project file re-syncs its bindings.
#[tokio::test]
async fn events_from_a_projects_chat_get_its_project_id() {
    let r = rig().await;
    let other = "oc_fake_other_group";
    let config = serde_json::json!({
        "version": 1,
        "name": "Harbor",
        "sources": [{ "kind": "feishu_chat", "id": "team", "chat": "A 项目群" }]
    })
    .to_string();
    r.store
        .write(move |tx| {
            let now = tx.now();
            upsert_name(tx, "chat", other, "闲聊群", now)?;
            tx.execute(
                "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
                 VALUES ('pj_harbor', 'harbor', 'Harbor', '/work/harbor', ?1, 'main', 1, 1)",
                [&config],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    r.say("om_fake_p1", GROUP, ALEX, T0, "周五前能把排班表定下来吗？")
        .await;
    r.say("om_fake_p2", other, BAILEY, T0 + 1000, "明天几点开会？")
        .await;
    let agent = Scripted::fixed(json!({ "events": [
        { "msgs": [0], "kind": "ask", "level": "reply", "summary": "Alex 问周五前能否定排班表" },
        { "msgs": [1], "kind": "ask", "level": "reply", "summary": "Bailey 问明天开会时间" }
    ]}));
    r.triage(agent).run_once().await.unwrap();
    let rows: Vec<(String, Option<String>)> = r
        .store
        .read_blocking(|c| {
            let v = c
                .prepare("SELECT chat_ref, project_id FROM events ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, StoreError>(v)
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (GROUP.to_owned(), Some("pj_harbor".to_owned())),
            (other.to_owned(), None),
        ]
    );
    let bound: (String, String) = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT display, ref FROM project_bindings WHERE project_id = 'pj_harbor' AND kind = 'chat'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(bound, ("A 项目群".to_owned(), GROUP.to_owned()));

    // The project file now lists the other chat as well: syncing binds it too.
    let n = r
        .store
        .write(|tx| {
            tx.execute(
                "UPDATE projects SET config_json = ?1 WHERE id = 'pj_harbor'",
                [serde_json::json!({
                    "version": 1, "name": "Harbor",
                    "sources": [
                        { "kind": "feishu_chat", "id": "team", "chat": "A 项目群" },
                        { "kind": "feishu_chat", "id": "chat2", "chat": "闲聊群" },
                        { "kind": "feishu_chat", "id": "ghost", "chat": "没见过的群" }
                    ]
                })
                .to_string()],
            )?;
            Ok::<_, StoreError>(crate::config::bindings::sync_project(tx, "pj_harbor")?)
        })
        .await
        .unwrap();
    assert_eq!(n, 2, "a chat the hub never saw stays unbound");
}

// ---- Project attribution: chat binding → chat name → alias → the model's reading ----

const NEW_CHAT: &str = "oc_fake_new_vendor_chat";

impl Rig {
    async fn project(&self, id: &str, name: &str, config: serde_json::Value, archived: bool) {
        let (id, name, cfg) = (id.to_owned(), name.to_owned(), config.to_string());
        self.store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at,
                                          updated_at, archived_at, summary)
                     VALUES (?1, ?1, ?2, '/work/' || ?1, ?3, 'main', 1, 1, ?4,
                             '负责码头排班；对接群 oc_fake_secret_chat，联系人 ou_fake_contact')",
                    rusqlite::params![id, name, cfg, archived.then_some(5)],
                )?;
                upsert_name(tx, "chat", NEW_CHAT, "新供应商对接群", tx.now())?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    fn event_projects(&self) -> Vec<(String, Option<String>)> {
        self.store
            .read_blocking(|c| {
                let v = c
                    .prepare("SELECT summary, project_id FROM events ORDER BY id")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, StoreError>(v)
            })
            .unwrap()
    }

    fn project_changes(&self, id: &str) -> i64 {
        let id = id.to_owned();
        self.store
            .read_blocking(move |c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT COUNT(*) FROM change_log WHERE entity = 'project' AND ref = ?1",
                    [&id],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }
}

fn some(s: &str) -> Option<String> {
    Some(s.to_owned())
}

/// Tier 2 (the chat's display name in a project file) binds the chat, tier 1 reads the binding from
/// then on; either beats what the model says, and the project is announced to live clients.
#[tokio::test]
async fn chat_binding_and_chat_name_beat_the_models_project() {
    let r = rig().await;
    r.project(
        "pj_harbor",
        "Harbor Roster",
        json!({ "version": 1, "name": "Harbor Roster",
                "sources": [{ "kind": "feishu_chat", "id": "team", "chat": "A 项目群" }] }),
        false,
    )
    .await;
    r.project(
        "pj_dock",
        "Dock Board",
        json!({ "version": 1, "name": "Dock Board", "aliases": ["Dock-Alpha"] }),
        false,
    )
    .await;
    r.say(
        "om_fake_t1",
        GROUP,
        ALEX,
        T0,
        "Dock-Alpha 的排班表周五前能定吗？",
    )
    .await;
    let model = json!({ "events": [{ "msgs": [0], "kind": "ask", "level": "reply",
        "summary": "Alex 问 Dock-Alpha 排班表周五前能否定", "domain": "work", "project": "pj_dock" }] });
    r.triage(Scripted::fixed(model.clone()))
        .run_once()
        .await
        .unwrap();
    let bound: i64 = r
        .store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT COUNT(*) FROM project_bindings WHERE project_id = 'pj_harbor' AND ref = ?1",
                [GROUP],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(bound, 1, "tier 2 caches the chat as a binding");

    r.say(
        "om_fake_t2",
        GROUP,
        BAILEY,
        T0 + 1000,
        "Dock-Alpha 那边还缺两个人",
    )
    .await;
    r.triage(Scripted::fixed(model)).run_once().await.unwrap();
    let got: Vec<Option<String>> = r.event_projects().into_iter().map(|e| e.1).collect();
    assert_eq!(got, vec![some("pj_harbor"), some("pj_harbor")]);
    assert!(r.project_changes("pj_harbor") >= 2);
    assert_eq!(r.project_changes("pj_dock"), 0);
}

/// Tier 3: an alias exactly one active project claims decides; an alias two projects claim is no
/// answer and the model's reading (tier 4) decides; aliases never pull a personal event onto a project.
#[tokio::test]
async fn a_unique_alias_assigns_and_an_ambiguous_one_falls_through_to_the_model() {
    let r = rig().await;
    r.project(
        "pj_harbor",
        "Harbor Roster",
        json!({ "version": 1, "name": "Harbor Roster", "aliases": ["PRJ-9001"] }),
        false,
    )
    .await;
    r.project(
        "pj_dock",
        "Dock Board",
        json!({ "version": 1, "name": "Dock Board", "aliases": ["Dock-Alpha"] }),
        false,
    )
    .await;
    r.project(
        "pj_crane",
        "Crane Desk",
        json!({ "version": 1, "name": "Crane Desk", "aliases": ["dock-alpha", "吊机台"] }),
        false,
    )
    .await;
    r.say(
        "om_fake_a1",
        NEW_CHAT,
        ALEX,
        T0,
        "prj-9001 的验收单明天能签吗？",
    )
    .await;
    r.say(
        "om_fake_a2",
        NEW_CHAT,
        BAILEY,
        T0 + 1000,
        "Dock-Alpha 吊臂下周检修，要排人",
    )
    .await;
    r.say(
        "om_fake_a3",
        NEW_CHAT,
        ALEX,
        T0 + 2000,
        "PRJ-90011 是另一家的单子，你看下",
    )
    .await;
    r.say(
        "om_fake_a4",
        NEW_CHAT,
        BAILEY,
        T0 + 3000,
        "PRJ-9001 结束后我想请两天假",
    )
    .await;
    let model = json!({ "events": [
        { "msgs": [0], "kind": "ask", "level": "reply", "summary": "Alex 问验收单明天能否签", "domain": "work" },
        { "msgs": [1], "kind": "ask", "level": "watch", "summary": "Bailey 说吊臂下周检修要排人",
          "domain": "work", "project": "pj_crane" },
        { "msgs": [2], "kind": "ask", "level": "watch", "summary": "Alex 让看另一家的单子",
          "domain": "work", "project": null },
        { "msgs": [3], "kind": "info", "level": "fyi", "summary": "Bailey 想请假", "domain": "personal" }
    ]});
    r.triage(Scripted::fixed(model)).run_once().await.unwrap();
    let got: Vec<Option<String>> = r.event_projects().into_iter().map(|e| e.1).collect();
    assert_eq!(got, vec![some("pj_harbor"), some("pj_crane"), None, None]);
}

/// A short Chinese project alias inside a real @name is not project evidence. The model's same
/// project guess must not be allowed to reintroduce that rejected attribution in tier 4.
#[tokio::test]
async fn at_name_alias_does_not_assign_or_fall_back_to_model_project() {
    let r = rig().await;
    r.project(
        "pj_morning_star",
        "Morning Star",
        json!({ "version": 1, "name": "Morning Star", "aliases": ["晨星"] }),
        false,
    )
    .await;
    r.send(
        "om_fake_at_name",
        NEW_CHAT,
        ALEX,
        T0,
        "@_user_1，海湾测试项目日报已发，请看附件",
        Rel {
            mentions: vec![("ou_fake_lin", "林晨星")],
            ..Rel::default()
        },
    )
    .await;
    r.say(
        "om_fake_following",
        NEW_CHAT,
        BAILEY,
        T0 + 1000,
        "夜班计划已更新",
    )
    .await;
    let agent = Scripted::fixed(json!({ "events": [{
        "msgs": [0], "kind": "progress", "level": "watch",
        "summary": "海湾测试项目日报已发", "domain": "work", "project": "pj_morning_star"
    }, {
        "msgs": [1], "kind": "progress", "level": "watch",
        "summary": "夜班计划已更新", "domain": "work", "project": "pj_morning_star"
    }] }));
    r.triage(agent).run_once().await.unwrap();
    assert_eq!(
        r.event_projects(),
        vec![
            ("海湾测试项目日报已发".to_owned(), None),
            ("夜班计划已更新".to_owned(), some("pj_morning_star")),
        ]
    );
}

/// Tier 4: with no binding and no alias, the model's project counts for work events naming an active
/// project; invented ids, archived projects, non-string values and personal events get none. The
/// catalog it read lists active projects by name with their aliases and no internal ids, and an id the
/// model leaked into a summary becomes the name.
#[tokio::test]
async fn the_models_project_counts_only_for_work_and_live_projects() {
    let r = rig().await;
    r.project(
        "pj_harbor",
        "Harbor Roster",
        json!({ "version": 1, "name": "Harbor Roster",
                "aliases": ["PRJ-9001", "oc_0123456789abcdef"] }),
        false,
    )
    .await;
    r.project(
        "pj_old",
        "Old Quay",
        json!({ "version": 1, "name": "Old Quay" }),
        true,
    )
    .await;
    for (i, text) in [
        "夜班排班要按新规则重排",
        "夜班的规则谁来定？",
        "老码头那边的旧账",
        "周末一起吃饭吗",
        "排班系统又卡了",
    ]
    .iter()
    .enumerate()
    {
        r.say(
            &format!("om_fake_c{i}"),
            NEW_CHAT,
            ALEX,
            T0 + i as i64 * 1000,
            text,
        )
        .await;
    }
    let agent = Scripted::fixed(json!({ "events": [
        { "msgs": [0], "kind": "ask", "level": "watch", "summary": "pj_harbor 夜班要重排",
          "domain": "work", "project": "pj_harbor" },
        { "msgs": [1], "kind": "ask", "level": "reply", "summary": "Alex 问夜班规则谁定",
          "domain": "work", "project": "pj_invented" },
        { "msgs": [2], "kind": "info", "level": "fyi", "summary": "Alex 提到老码头旧账",
          "domain": "work", "project": "pj_old" },
        { "msgs": [3], "kind": "ask", "level": "reply", "summary": "Alex 约周末吃饭",
          "domain": "personal", "project": "pj_harbor" },
        { "msgs": [4], "kind": "risk", "level": "watch", "summary": "Alex 说排班系统卡了",
          "domain": "work", "project": 7 }
    ]}));
    r.triage(agent.clone()).run_once().await.unwrap();
    assert_eq!(
        r.event_projects(),
        vec![
            ("Harbor Roster 夜班要重排".to_owned(), some("pj_harbor")),
            ("Alex 问夜班规则谁定".to_owned(), None),
            ("Alex 提到老码头旧账".to_owned(), None),
            ("Alex 约周末吃饭".to_owned(), None),
            ("Alex 说排班系统卡了".to_owned(), None),
        ]
    );
    assert_eq!(r.project_changes("pj_old"), 0);

    let prompts = agent.prompts.lock().unwrap();
    let p = &prompts[0];
    assert!(p.contains("已知项目"), "{p}");
    assert!(
        p.contains("- pj_harbor：Harbor Roster（别名：PRJ-9001）"),
        "{p}"
    );
    assert!(!p.contains("pj_old") && !p.contains("Old Quay"), "{p}");
    assert!(!contains_internal_id(p), "{p}");
}

#[test]
fn the_project_catalog_is_optional_in_the_prompt() {
    let batch = vec![BatchMessage {
        row: 1,
        msg: ChatMsg {
            surface: "feishu".into(),
            msg_ref: "m1".into(),
            chat_ref: "c1".into(),
            sender_ref: "s1".into(),
            ts: T0,
            from_owner: false,
            p2p: false,
            parent_ref: None,
            root_ref: None,
            thread_ref: None,
            mentions: vec![],
            text: "排班表定了吗".into(),
        },
        chat: "A 项目群".into(),
        sender: "Alex".into(),
        text: "排班表定了吗".into(),
        mentions_owner: false,
        owner_replied_after: false,
        context_only: false,
    }];
    let plain = build_prompt_with(&batch, &[], 480);
    assert_eq!(build_prompt_full(&batch, &[], &[], 480), plain);
    assert!(!plain.contains("已知项目") && !plain.contains("\"project\""));
    let hint = TriageProjectHint {
        id: "pj_harbor".into(),
        name: "Harbor Roster".into(),
        summary: Some("码头排班".into()),
        aliases: vec!["PRJ-9001".into(), "Dock-Alpha".into()],
    };
    let full = build_prompt_full(&batch, &[], &[hint], 480);
    assert!(full.starts_with(plain.split("\n消息：").next().unwrap()));
    assert!(full.contains("- pj_harbor：Harbor Roster（别名：PRJ-9001、Dock-Alpha） — 码头排班"));
    assert!(full.contains("绝不要编造 id"));
    // Message lines are unchanged.
    assert_eq!(
        msg_lines(&full).collect::<Vec<_>>(),
        msg_lines(&plain).collect::<Vec<_>>()
    );
}
