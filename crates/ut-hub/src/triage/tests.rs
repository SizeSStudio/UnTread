//! Triage: validator rules, prompt hygiene, and §6 acceptance 1–4 end to end over `ut.db` (messages come
//! in through the real ingest, including reconnect backfill from the fake history API; the model is a
//! scripted fake standing in for the `triage` role's agent, as S11 prescribes).
//! Acceptance 5 and 7 (send cards, auth renew, approve on Feishu) are covered in `outbox::tests` and
//! `feishu::tests`; 6 (daily jobs) belongs to the timer package.

use std::sync::{Arc, Mutex};

use serde_json::json;
use tempfile::TempDir;
use ut_protocol::api::types::RoleName;

use super::eval::{CandidateCase, GoldCase, parse_jsonl, run_case, score};
use super::*;
use crate::config::roles::RoleTable;
use crate::feishu::IngestConfig;
use crate::feishu::ingest::tests::{FakeHistory, OWNER, RecordingWake, history_item, open_store};
use crate::feishu::ingest::{Backfiller, Ingest, upsert_name};
use crate::feishu::internal_id::contains_internal_id;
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
        Arc::new(RecordingWake::default()),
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

impl Rig {
    async fn say(&self, id: &str, chat: &str, sender: &str, ts: i64, text: &str) {
        self.reply(id, chat, sender, ts, text, None).await;
    }

    /// `reply_to`: the message this one answers (Feishu's thread / root id).
    async fn reply(
        &self,
        id: &str,
        chat: &str,
        sender: &str,
        ts: i64,
        text: &str,
        reply_to: Option<&str>,
    ) {
        let mut m = crate::feishu::message::IncomingMessage::from_history(
            &history_item(id, chat, sender, ts, text),
            Some(if chat == DM { "p2p" } else { "group" }.into()),
        );
        m.thread_id = reply_to.map(Into::into);
        self.ingest.ingest(m).await.unwrap();
    }

    fn triage(&self, agent: Arc<Scripted>) -> Triage {
        Triage::new(
            self.store.clone(),
            agent,
            RolesHandle::fixed(RoleTable::defaults()),
            TriageConfig::default(),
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
    let m = |text: &str, owner: bool| BatchMessage {
        row: 1,
        msg_ref: "r".into(),
        chat_ref: "c".into(),
        sender_ref: "s".into(),
        chat: "A 项目群".into(),
        sender: "Alex".into(),
        ts: T0,
        text: text.into(),
        from_owner: owner,
        owner_replied_after: false,
    };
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
    assert_eq!(out[0].msgs, [0, 1]);
    assert_eq!(out[0].summary, "Alex 问 （未解析的对象） 的进度");
    assert!(validate("not json", &batch, |_| None).is_err());
}

#[test]
fn prompt_carries_names_not_ids_and_marks_owner_and_answered() {
    let batch = vec![BatchMessage {
        row: 1,
        msg_ref: "om_fake_secret_ref".into(),
        chat_ref: GROUP.into(),
        sender_ref: ALEX.into(),
        chat: "A 项目群".into(),
        sender: "Alex".into(),
        ts: T0,
        text: "在吗".into(),
        from_owner: false,
        owner_replied_after: true,
    }];
    let p = build_prompt(&batch, 480);
    assert!(!contains_internal_id(&p), "{p}");
    assert!(
        p.contains("[0] 12-06 13:46 A 项目群 / Alex（本人已在后面回过）：在吗"),
        "{p}"
    );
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
        Some("om_fake_9"),
    )
    .await;

    // The fixed answer a model would give (S11 fake script): it also wrongly re-raises [9].
    let agent = Scripted::fixed(json!({ "events": [
        { "msgs": [0, 1, 2, 3], "kind": "ask", "level": "reply", "summary": "Alex 问周五前能否补上另外 5 个环境的差异" },
        { "msgs": [7], "kind": "info", "level": "fyi", "summary": "Alex 请 Bailey 查看" },
        { "msgs": [8], "kind": "deadline", "level": "watch", "summary": "下周二机房断电维护，需要确认迁移窗口" },
        { "msgs": [9], "kind": "decision", "level": "decide", "summary": "Alex 问合同第 4 条要不要改" }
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
    let agent = Scripted::fixed(json!({ "events": [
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

    let rep = r.triage(agent).run_once().await.unwrap();
    assert_eq!(rep.events_done, 2);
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
    assert!(matches!(
        r.triage(bad).run_once().await,
        Err(TriageError::Output(_))
    ));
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

// ------------------------------------------------------------------ offline evaluation (Q10)

fn sample_gold() -> Vec<GoldCase> {
    parse_jsonl(include_str!("testdata/gold_sample.jsonl")).unwrap()
}

#[test]
fn gold_sample_parses_and_perfect_candidates_pass() {
    let gold = sample_gold();
    assert_eq!(gold.len(), 3);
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
                })
                .collect(),
        })
        .collect();
    let rep = score(&gold, &perfect);
    assert!(rep.pass, "{rep:?}");
    assert_eq!(rep.granularity_rate, 1.0);
}

#[test]
fn scoring_catches_split_merge_chitchat_and_must_misses() {
    let gold = sample_gold();
    let cands: Vec<CandidateCase> = parse_jsonl(
        r#"{"id":"g001","events":[{"msgs":["m1","m2"]},{"msgs":["m3","m4"]},{"msgs":["m5"]}]}
{"id":"g002","events":[]}"#,
    )
    .unwrap();
    let rep = score(&gold, &cands);
    // g001 split in two (granularity miss), chitchat m5 raised; g002's event missed; g003 has no candidate.
    assert_eq!(rep.missing_candidates, ["g003"]);
    assert!(
        (rep.chitchat_false_rate - 1.0 / 3.0).abs() < 1e-9,
        "{rep:?}"
    );
    assert_eq!(rep.granularity_rate, 0.0);
    assert!((rep.miss_rate - 0.5).abs() < 1e-9);
    assert_eq!(rep.must_missed, 0);
    assert!(!rep.pass);
    let none = score(&gold, &[]);
    assert_eq!(
        none.must_missed, 1,
        "g001 needs a reply and nothing raised it"
    );
}

#[tokio::test]
async fn run_case_uses_the_production_prompt_and_validator() {
    let gold = sample_gold();
    let agent = Scripted::new(|prompt| {
        // A model that merges the fragments and leaves the joke alone.
        if prompt.contains("环境表") {
            json!({ "events": [{ "msgs": [0, 1, 2, 3], "kind": "ask", "level": "reply", "summary": "Alex 问环境差异" }] })
                .to_string()
        } else if prompt.contains("断电") {
            json!({ "events": [{ "msgs": [0], "kind": "deadline", "level": "watch", "summary": "确认迁移窗口" }] })
                .to_string()
        } else {
            json!({ "events": [] }).to_string()
        }
    });
    let role = RoleTable::defaults().resolve(RoleName::Triage);
    let mut cands = vec![];
    for g in &gold {
        cands.push(run_case(agent.as_ref(), &role, g, 480).await.unwrap());
    }
    let rep = score(&gold, &cands);
    assert!(rep.pass, "{rep:?}");
    // g003: the owner's own line is marked as answered context in the prompt.
    let prompts = agent.prompts.lock().unwrap();
    assert!(
        prompts[2].contains("Dana（本人已在后面回过）"),
        "{}",
        prompts[2]
    );
}
