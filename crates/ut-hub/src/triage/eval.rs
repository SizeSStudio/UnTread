//! Offline evaluation for the triage role (12 §2.3, README Q10). The gold set (50 hand-labelled cases)
//! lives only on the machine that runs init; this is the scaffold: file format, running a candidate
//! agent over it, and scoring against the Q10 thresholds.
//!
//! Gold file: JSON Lines, one case per line (fictional sample in `testdata/gold_sample.jsonl`):
//!
//! ```json
//! {"id": "g001",
//!  "messages": [{"ref": "m1", "chat": "A 项目群", "sender": "Alex", "ts": 1765000000000, "text": "…"},
//!               {"ref": "m2", "chat": "A 项目群", "sender": "本人", "ts": 1765000060000, "text": "…", "owner": true}],
//!  "expect": {"events": [{"msgs": ["m1"], "must": true}], "chitchat": ["m3"]}}
//! ```
//!
//! - `expect.events[].msgs`: the messages that make up one thing the owner would chase (granularity).
//! - `must`: needs a reply or a decision — missing one of these fails the run outright (Q10: 0 misses).
//! - `chitchat`: messages that must not become events.
//!
//! Candidate file (when scoring outputs produced elsewhere): JSON Lines `{"id": "g001", "events":
//! [{"msgs": ["m1"]}]}`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::roles::ResolvedRole;
use crate::triage::{BatchMessage, TriageAgent, TriageError, build_prompt, validate};

/// README Q10 thresholds.
pub const MAX_CHITCHAT_FALSE_RATE: f64 = 0.05;
pub const MIN_GRANULARITY_RATE: f64 = 0.85;
pub const MAX_MISS_RATE: f64 = 0.05;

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoldEvent {
    pub msgs: Vec<String>,
    #[serde(default)]
    pub must: bool,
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

/// A gold case as the model would see it (names only; the owner's lines marked).
pub fn batch_of(case: &GoldCase) -> Vec<BatchMessage> {
    case.messages
        .iter()
        .map(|m| BatchMessage {
            row: 0,
            msg_ref: m.msg_ref.clone(),
            chat_ref: m.chat.clone(),
            sender_ref: m.sender.clone(),
            chat: m.chat.clone(),
            sender: m.sender.clone(),
            ts: m.ts,
            text: m.text.clone(),
            from_owner: m.owner,
            owner_replied_after: !m.owner
                && case
                    .messages
                    .iter()
                    .any(|o| o.owner && o.chat == m.chat && o.ts > m.ts),
        })
        .collect()
}

/// Runs the candidate agent over one case with the production prompt and validator.
pub async fn run_case(
    agent: &dyn TriageAgent,
    role: &ResolvedRole,
    case: &GoldCase,
    tz_offset_min: i32,
) -> Result<CandidateCase, TriageError> {
    let batch = batch_of(case);
    let answer = agent
        .run(role, &build_prompt(&batch, tz_offset_min))
        .await?;
    let events = validate(&answer, &batch, |_| None)?
        .into_iter()
        .map(|e| CandidateEvent {
            msgs: e.msgs.iter().map(|i| batch[*i].msg_ref.clone()).collect(),
        })
        .collect();
    Ok(CandidateCase {
        id: case.id.clone(),
        events,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaseScore {
    pub id: String,
    pub chitchat: usize,
    pub chitchat_raised: usize,
    pub gold_events: usize,
    pub granularity_ok: usize,
    pub missed: usize,
    pub must_missed: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EvalReport {
    pub cases: usize,
    /// Raised chitchat / gold chitchat (Q10: denominator = chitchat in the gold set).
    pub chitchat_false_rate: f64,
    /// Gold events matched by exactly one candidate event that touches no other gold event.
    pub granularity_rate: f64,
    /// Gold events no candidate event touches.
    pub miss_rate: f64,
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
    let cand_sets: Vec<BTreeSet<&str>> = cand
        .events
        .iter()
        .map(|e| e.msgs.iter().map(String::as_str).collect())
        .collect();
    let gold_sets: Vec<BTreeSet<&str>> = gold
        .expect
        .events
        .iter()
        .map(|e| e.msgs.iter().map(String::as_str).collect())
        .collect();
    let raised: BTreeSet<&str> = cand_sets.iter().flatten().copied().collect();
    let chitchat_raised = gold
        .expect
        .chitchat
        .iter()
        .filter(|m| raised.contains(m.as_str()))
        .count();
    let (mut granularity_ok, mut missed, mut must_missed) = (0, 0, 0);
    for (gi, g) in gold_sets.iter().enumerate() {
        let touching: Vec<usize> = cand_sets
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_disjoint(g))
            .map(|(i, _)| i)
            .collect();
        if touching.is_empty() {
            missed += 1;
            if gold.expect.events[gi].must {
                must_missed += 1;
            }
            continue;
        }
        let merged_with_other = touching.iter().any(|ci| {
            gold_sets
                .iter()
                .enumerate()
                .any(|(oj, o)| oj != gi && !cand_sets[*ci].is_disjoint(o))
        });
        if touching.len() == 1 && !merged_with_other {
            granularity_ok += 1;
        }
    }
    CaseScore {
        id: gold.id.clone(),
        chitchat: gold.expect.chitchat.len(),
        chitchat_raised,
        gold_events: gold_sets.len(),
        granularity_ok,
        missed,
        must_missed,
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
    let must_missed = sum(|c| c.must_missed);
    EvalReport {
        cases: gold.len(),
        chitchat_false_rate,
        granularity_rate,
        miss_rate,
        must_missed,
        pass: chitchat_false_rate <= MAX_CHITCHAT_FALSE_RATE
            && granularity_rate >= MIN_GRANULARITY_RATE
            && miss_rate <= MAX_MISS_RATE
            && must_missed == 0,
        missing_candidates: missing,
        per_case,
    }
}
