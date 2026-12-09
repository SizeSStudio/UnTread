//! Events already written to a link, kept until the hub's cursor says it has them.
//!
//! Frames in flight when a relay socket or the hub's link drops are lost (relay contract, *Loss and
//! reconciliation*). The hub tells us what it holds: `NodeWelcome.runs` and `HeartbeatAck.runs` carry
//! each run's `last_event_seq`. Everything we sent past that is re-sent, in `seq` order, once; the hub
//! dedupes by `(run, attempt, seq)` anyway, so a duplicate costs bandwidth, not correctness.
//!
//! - A cursor prunes what it covers; a run the hub no longer lists is forgotten (it ended, or the hub
//!   is no longer following it, and would drop its events).
//! - A new attempt of a run drops the old attempt's entries (the hub restarts the run's `seq` at 0).
//! - Bounded per run; the oldest go first (the hub then sees a gap it can't fill, as before).

use std::collections::{BTreeMap, HashMap};

use ut_protocol::api::types::{Attempt, RunId};
use ut_protocol::node::{AgentEventFrame, RunCursor};

/// Unconfirmed events kept per run.
pub const MAX_PER_RUN: usize = 4096;

#[derive(Debug, Default)]
struct RunLog {
    attempt: Attempt,
    events: BTreeMap<u64, AgentEventFrame>,
}

/// Sent-but-unconfirmed events by run.
#[derive(Debug, Default)]
pub struct EventJournal {
    runs: HashMap<RunId, RunLog>,
}

impl EventJournal {
    /// Remember one event written to the link.
    pub fn record(&mut self, ev: &AgentEventFrame) {
        let log = self.runs.entry(ev.fence.run.clone()).or_default();
        if ev.fence.attempt != log.attempt {
            if ev.fence.attempt < log.attempt {
                return;
            }
            log.attempt = ev.fence.attempt;
            log.events.clear();
        }
        log.events.insert(ev.seq, ev.clone());
        while log.events.len() > MAX_PER_RUN {
            log.events.pop_first();
        }
    }

    /// Apply the hub's cursors: prune what it has, forget runs it doesn't list, and return what it is
    /// missing, oldest first per run.
    pub fn resend_after(&mut self, cursors: &[RunCursor]) -> Vec<AgentEventFrame> {
        let wanted: HashMap<&RunId, u64> =
            cursors.iter().map(|c| (&c.run, c.last_event_seq)).collect();
        self.runs.retain(|run, _| wanted.contains_key(run));
        let mut out = Vec::new();
        for (run, log) in &mut self.runs {
            let after = wanted.get(run).copied().unwrap_or(0);
            log.events = log.events.split_off(&(after + 1));
            out.extend(log.events.values().cloned());
        }
        out.sort_by(|a, b| (&a.fence.run.0, a.seq).cmp(&(&b.fence.run.0, b.seq)));
        out
    }

    /// Events held for `run` (tests, diagnostics).
    pub fn held(&self, run: &RunId) -> usize {
        self.runs.get(run).map_or(0, |l| l.events.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::types::LaneId;
    use ut_protocol::node::{AgentEvent, Fence};

    fn ev(run: &str, attempt: Attempt, seq: u64) -> AgentEventFrame {
        AgentEventFrame {
            fence: Fence {
                lane: LaneId("lane:t".into()),
                run: RunId(run.into()),
                attempt,
                epoch: None,
            },
            seq,
            ts: 0,
            event: AgentEvent::MessageChunk {
                item: "m".into(),
                text: format!("{seq}"),
            },
        }
    }

    fn cur(run: &str, seq: u64) -> RunCursor {
        RunCursor {
            run: RunId(run.into()),
            last_event_seq: seq,
        }
    }

    #[test]
    fn resends_only_past_the_cursor_once_pruned() {
        let mut j = EventJournal::default();
        for s in 1..=5 {
            j.record(&ev("r1", 1, s));
        }
        j.record(&ev("r1", 1, 3)); // duplicate send of the same seq
        let again: Vec<u64> = j
            .resend_after(&[cur("r1", 2)])
            .iter()
            .map(|e| e.seq)
            .collect();
        assert_eq!(again, vec![3, 4, 5]);
        assert_eq!(j.held(&RunId("r1".into())), 3);
        assert!(j.resend_after(&[cur("r1", 5)]).is_empty());
        assert_eq!(j.held(&RunId("r1".into())), 0);
    }

    #[test]
    fn unlisted_runs_and_old_attempts_are_forgotten() {
        let mut j = EventJournal::default();
        j.record(&ev("r1", 1, 1));
        j.record(&ev("r2", 1, 1));
        j.record(&ev("r2", 1, 2));
        j.record(&ev("r2", 2, 1));
        j.record(&ev("r2", 1, 9)); // late frame of the old attempt
        let got = j.resend_after(&[cur("r2", 0)]);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].fence.attempt, got[0].seq), (2, 1));
        assert_eq!(j.held(&RunId("r1".into())), 0);
    }
}
