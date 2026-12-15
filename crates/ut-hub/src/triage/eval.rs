//! Offline evaluation for the triage role (12 §2.3, README Q10). The gold set (50 hand-labelled cases)
//! lives only on the machine that runs init; this is the scaffold: file format, running a candidate
//! agent over it, and scoring against the Q10 thresholds.
//!
//! Gold file: JSON Lines, one case per line (fictional sample in `testdata/gold_sample.jsonl`):
//!
//! ```json
//! {"id": "g001",
//!  "messages": [{"ref": "m1", "chat": "A 项目群", "sender": "Alex", "ts": 1765000000000, "text": "…"},
//!               {"ref": "m2", "chat": "A 项目群", "sender": "本人", "ts": 1765000060000, "text": "…", "owner": true,
//!                "reply_to": "m1", "root": "m1", "thread": "omt_x", "mentions": ["Alex"]}],
//!  "expect": {"events": [{"msgs": ["m1"], "must": true, "level": "reply", "state": "done"}], "chitchat": ["m3"]}}
//! ```
//!
//! - Messages carry what the live "answered" rule needs: `reply_to` (Feishu `parent_id`), `root`
//!   (`root_id`), `thread` (topic id), `mentions` (names; `本人` is the owner), `p2p` for one-to-one chats.
//!   The rule is the production one ([`crate::triage::answered_by`]), called directly.
//! - `expect.events[].msgs`: the messages that make up one thing the owner would chase (granularity).
//! - `must`: needs a reply or a decision — missing one fails the run outright (Q10: 0 misses). So does
//!   raising it at another `level` when the gold gives one, or below `reply` when it does not (the floor's
//!   `watch` is a safety net, not a hit).
//! - `state`: `open` (default) — the owner should be reminded; `done` — the owner already answered, so the
//!   code must close it. An open gold event the code closed counts as missed; a done one left open counts
//!   as「该关没关」, reported on its own (`left_open_rate`), not mixed into the chitchat rate.
//! - `chitchat`: messages that must not become events.
//!
//! Model answers file (outputs produced elsewhere, e.g. on the init machine): JSON Lines `{"id": "g001",
//! "answer": "<the agent's raw text>"}`, or `{"id": "g002", "error": "…"}` for a call that failed. Every
//! answer goes through [`run_answer`] — the production validator, floor and closing rule — so raw model
//! output is never scored directly; a failed call takes the give-up path (each message a `watch` event).
//!
//! Known deviation from live: one case = one batch, and no open events carried over from earlier batches
//! (live, an owner reply to an earlier `reply` / `decide` event is judged in the next batch's「已有事项」;
//! here such a reply is only judged in the same batch it arrives with).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::roles::ResolvedRole;
use crate::triage::{
    BatchMessage, ChatMsg, LEVELS, TriageAgent, TriageError, build_prompt, give_up_event,
    owner_replied, propose,
};

/// How the owner appears in gold `sender` / `mentions`.
pub const OWNER_NAME: &str = "本人";

/// README Q10 thresholds.
pub const MAX_CHITCHAT_FALSE_RATE: f64 = 0.05;
pub const MIN_GRANULARITY_RATE: f64 = 0.85;
pub const MAX_MISS_RATE: f64 = 0.05;
/// Gold `done` events left open (「该关没关」) ※: not in Q10, same bar as chitchat.
pub const MAX_LEFT_OPEN_RATE: f64 = 0.05;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoldMessage {
    #[serde(rename = "ref")]
    pub msg_ref: String,
    pub chat: String,
    pub sender: String,
    pub ts: i64,
    pub text: String,
    #[serde(default)]
    pub owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub p2p: bool,
}

fn open_state() -> String {
    "open".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoldEvent {
    pub msgs: Vec<String>,
    #[serde(default)]
    pub must: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default = "open_state")]
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GoldExpect {
    #[serde(default)]
    pub events: Vec<GoldEvent>,
    #[serde(default)]
    pub chitchat: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoldCase {
    pub id: String,
    pub messages: Vec<GoldMessage>,
    #[serde(default)]
    pub expect: GoldExpect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateEvent {
    pub msgs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default = "open_state")]
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateCase {
    pub id: String,
    #[serde(default)]
    pub events: Vec<CandidateEvent>,
}

/// Parses JSON Lines (blank lines and `//` comment lines skipped); errors name the line.
pub fn parse_jsonl<T: serde::de::DeserializeOwned>(text: &str) -> Result<Vec<T>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with("//"))
        .map(|(i, l)| serde_json::from_str(l).map_err(|e| format!("line {}: {e}", i + 1)))
        .collect()
}

/// The gold messages as the "answered" rule sees them.
pub fn chat_of(case: &GoldCase) -> Vec<ChatMsg> {
    case.messages
        .iter()
        .map(|m| ChatMsg {
            surface: "feishu".into(),
            msg_ref: m.msg_ref.clone(),
            chat_ref: m.chat.clone(),
            sender_ref: m.sender.clone(),
            ts: m.ts,
            from_owner: m.owner,
            p2p: m.p2p,
            parent_ref: m.reply_to.clone(),
            root_ref: m.root.clone(),
            thread_ref: m.thread.clone(),
            mentions: m.mentions.clone(),
            text: m.text.clone(),
        })
        .collect()
}

/// A gold case as the model would see it (names only; the owner's lines marked), with "answered" decided
/// by the production rule.
pub fn batch_of(case: &GoldCase) -> Vec<BatchMessage> {
    let chat = chat_of(case);
    case.messages
        .iter()
        .zip(chat.iter())
        .map(|(m, c)| BatchMessage {
            row: 0,
            msg: c.clone(),
            chat: m.chat.clone(),
            sender: m.sender.clone(),
            text: m.text.clone(),
            // Same widening as live: @所有人 and a reply to one of the owner's messages count as an @.
            mentions_owner: m.mentions.iter().any(|n| n == OWNER_NAME || n == "所有人")
                || m.reply_to
                    .as_deref()
                    .is_some_and(|p| case.messages.iter().any(|o| o.owner && o.msg_ref == p)),
            owner_replied_after: owner_replied(c, &chat),
            context_only: false,
        })
        .collect()
}

/// Runs the candidate agent over one case with the production prompt, then [`run_answer`].
pub async fn run_case(
    agent: &dyn TriageAgent,
    role: &ResolvedRole,
    case: &GoldCase,
    tz_offset_min: i32,
) -> Result<CandidateCase, TriageError> {
    let batch = batch_of(case);
    let answer = agent.run(role, &build_prompt(&batch, tz_offset_min)).await;
    run_answer(case, answer)
}

/// One model answer through the production validator, floor and closing rule. A failed call (or an answer
/// the validator cannot read) takes the give-up path: every message the owner did not write becomes a
/// `watch` event quoting it, as live raises them once it gives up — never a silent skip.
pub fn run_answer(
    case: &GoldCase,
    answer: Result<String, TriageError>,
) -> Result<CandidateCase, TriageError> {
    let batch = batch_of(case);
    let chat = chat_of(case);
    let proposed = match answer.and_then(|a| propose(Some(&a), &batch, &chat, |_| None)) {
        Ok(p) => p,
        Err(TriageError::Store(e)) => return Err(TriageError::Store(e)),
        Err(_) => batch
            .iter()
            .enumerate()
            .filter(|(_, m)| !m.msg.from_owner)
            .map(|(i, m)| (give_up_event(i, m), false))
            .collect(),
    };
    let events = proposed
        .into_iter()
        .map(|(e, answered)| CandidateEvent {
            msgs: e
                .msgs
                .iter()
                .map(|i| batch[*i].msg.msg_ref.clone())
                .collect(),
            level: Some(e.level),
            state: if answered { "done" } else { "open" }.to_owned(),
        })
        .collect();
    Ok(CandidateCase {
        id: case.id.clone(),
        events,
    })
}

/// A line of the model answers file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerCase {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Runs every answer through [`run_answer`] (matched to gold by `id`; unknown ids ignored).
pub fn candidates_from_answers(
    gold: &[GoldCase],
    answers: &[AnswerCase],
) -> Result<Vec<CandidateCase>, TriageError> {
    let by_id: BTreeMap<&str, &GoldCase> = gold.iter().map(|g| (g.id.as_str(), g)).collect();
    answers
        .iter()
        .filter_map(|a| by_id.get(a.id.as_str()).map(|g| (*g, a)))
        .map(|(g, a)| {
            let answer = match &a.answer {
                Some(t) => Ok(t.clone()),
                None => Err(TriageError::Agent(
                    a.error.clone().unwrap_or_else(|| "no answer".into()),
                )),
            };
            run_answer(g, answer)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaseScore {
    pub id: String,
    /// Things that must not reach the owner: gold chitchat plus gold events already answered (`done`).
    pub chitchat: usize,
    /// Of those, raised as an open event.
    pub chitchat_raised: usize,
    /// Gold events the owner should be reminded of (`open`).
    pub gold_events: usize,
    pub granularity_ok: usize,
    pub missed: usize,
    /// Of `missed`: the code closed it as answered although the gold says it is still open.
    pub wrongly_closed: usize,
    pub must_missed: usize,
    /// Gold events the owner already answered (`done`): the code should close them.
    pub should_close: usize,
    /// Of those, left open (「该关没关」).
    pub left_open: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EvalReport {
    pub cases: usize,
    /// Raised chitchat / gold chitchat (Q10: denominator = chitchat in the gold set).
    pub chitchat_false_rate: f64,
    /// Gold events matched by exactly one candidate event that touches no other gold event.
    pub granularity_rate: f64,
    /// Gold events no candidate event touches (or `must` ones raised too low).
    pub miss_rate: f64,
    /// Gold `done` events left open / gold `done` events.
    pub left_open_rate: f64,
    pub must_missed: usize,
    pub pass: bool,
    /// Cases with no candidate output at all (counted as all-missed).
    pub missing_candidates: Vec<String>,
    pub per_case: Vec<CaseScore>,
}

fn rate(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        num as f64 / den as f64
    }
}

pub fn score_case(gold: &GoldCase, cand: &CandidateCase) -> CaseScore {
    let set = |msgs: &[String]| -> BTreeSet<String> { msgs.iter().cloned().collect() };
    // Only open candidate events reach the owner; closed ones are the code saying "already answered".
    let open: Vec<(BTreeSet<String>, Option<&str>)> = cand
        .events
        .iter()
        .filter(|e| e.state != "done")
        .map(|e| (set(&e.msgs), e.level.as_deref()))
        .collect();
    let closed: Vec<BTreeSet<String>> = cand
        .events
        .iter()
        .filter(|e| e.state == "done")
        .map(|e| set(&e.msgs))
        .collect();
    let raised: BTreeSet<&String> = open.iter().flat_map(|(s, _)| s.iter()).collect();
    let chitchat = gold.expect.chitchat.len();
    let chitchat_raised = gold
        .expect
        .chitchat
        .iter()
        .filter(|m| raised.contains(m))
        .count();
    let gold_open: Vec<(usize, BTreeSet<String>)> = gold
        .expect
        .events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.state != "done")
        .map(|(i, e)| (i, set(&e.msgs)))
        .collect();
    let (mut should_close, mut left_open) = (0, 0);
    for g in gold.expect.events.iter().filter(|e| e.state == "done") {
        should_close += 1;
        let g = set(&g.msgs);
        if open.iter().any(|(c, _)| !c.is_disjoint(&g)) {
            left_open += 1;
        }
    }
    let (mut granularity_ok, mut missed, mut wrongly_closed, mut must_missed) = (0, 0, 0, 0);
    for (gi, g) in &gold_open {
        let ge = &gold.expect.events[*gi];
        let touching: Vec<usize> = open
            .iter()
            .enumerate()
            .filter(|(_, (c, _))| !c.is_disjoint(g))
            .map(|(i, _)| i)
            .collect();
        let rank = |l: &str| LEVELS.iter().position(|x| *x == l);
        let level_ok = match ge.level.as_deref() {
            Some(want) => touching
                .iter()
                .any(|ci| open[*ci].1.is_some_and(|l| l == want)),
            // A must without a level needs at least `reply`: the floor's `watch` is not a hit.
            None if ge.must => touching
                .iter()
                .any(|ci| open[*ci].1.and_then(rank) >= rank("reply")),
            None => true,
        };
        if touching.is_empty() || (ge.must && !level_ok) {
            missed += 1;
            if touching.is_empty() && closed.iter().any(|c| !c.is_disjoint(g)) {
                wrongly_closed += 1;
            }
            if ge.must {
                must_missed += 1;
            }
            continue;
        }
        let merged_with_other = touching.iter().any(|ci| {
            gold_open
                .iter()
                .any(|(oj, o)| oj != gi && !open[*ci].0.is_disjoint(o))
        });
        if touching.len() == 1 && !merged_with_other {
            granularity_ok += 1;
        }
    }
    CaseScore {
        id: gold.id.clone(),
        chitchat,
        chitchat_raised,
        gold_events: gold_open.len(),
        granularity_ok,
        missed,
        wrongly_closed,
        must_missed,
        should_close,
        left_open,
    }
}

/// Scores candidates against gold (matched by `id`); a gold case without a candidate counts as nothing raised.
pub fn score(gold: &[GoldCase], cands: &[CandidateCase]) -> EvalReport {
    let by_id: BTreeMap<&str, &CandidateCase> = cands.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut missing = Vec::new();
    let per_case: Vec<CaseScore> = gold
        .iter()
        .map(|g| {
            let empty = CandidateCase {
                id: g.id.clone(),
                events: vec![],
            };
            let c = by_id.get(g.id.as_str()).copied().unwrap_or_else(|| {
                missing.push(g.id.clone());
                &empty
            });
            score_case(g, c)
        })
        .collect();
    let sum = |f: fn(&CaseScore) -> usize| per_case.iter().map(f).sum::<usize>();
    let chitchat_false_rate = rate(sum(|c| c.chitchat_raised), sum(|c| c.chitchat));
    let granularity_rate = rate(sum(|c| c.granularity_ok), sum(|c| c.gold_events));
    let miss_rate = rate(sum(|c| c.missed), sum(|c| c.gold_events));
    let left_open_rate = rate(sum(|c| c.left_open), sum(|c| c.should_close));
    let must_missed = sum(|c| c.must_missed);
    EvalReport {
        cases: gold.len(),
        chitchat_false_rate,
        granularity_rate,
        miss_rate,
        left_open_rate,
        must_missed,
        pass: chitchat_false_rate <= MAX_CHITCHAT_FALSE_RATE
            && left_open_rate <= MAX_LEFT_OPEN_RATE
            && granularity_rate >= MIN_GRANULARITY_RATE
            && miss_rate <= MAX_MISS_RATE
            && must_missed == 0,
        missing_candidates: missing,
        per_case,
    }
}
