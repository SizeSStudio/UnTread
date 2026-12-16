//! Events already written to a link, kept until the hub's cursor says it has them.
//!
//! Frames in flight when a relay socket or the hub's link drops are lost (relay contract, *Loss and
//! reconciliation*). The hub tells us what it holds: `NodeWelcome.runs` and `HeartbeatAck.runs` carry
//! each run's `last_event_seq` (what it has in its database). Everything we sent past that is re-sent
//! in `seq` order; the hub dedupes by `(run, attempt, seq)`, so a duplicate costs bandwidth only.
//!
//! - A cursor prunes what it covers; a run the hub no longer lists is forgotten (it ended, or the hub
//!   is no longer following it, and would drop its events).
//! - A new attempt of a run drops the old attempt's entries (the hub restarts the run's `seq` at 0).
//! - On an ack (not a new link) an entry sent less than [`RESEND_GRACE`] ago is taken to be still in
//!   flight and isn't re-sent, so a burst of gap acks doesn't re-send the same range again and again.
//! - Bounded per run. What we can no longer re-send (the oldest past [`MAX_PER_RUN`], or events the
//!   seat buffer dropped while offline) is kept as a lost range and goes to the hub as
//!   `NodeFrame::EventsLost` in its place: the hub records it and moves on instead of waiting.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ut_protocol::api::types::{Attempt, RunId};
use ut_protocol::node::{AgentEventFrame, EventsLost, EventsLostReason, Fence, RunCursor};

/// Unconfirmed events kept per run.
pub const MAX_PER_RUN: usize = 4096;
/// An entry sent (or re-sent) this recently is not re-sent on an ack.
pub const RESEND_GRACE: Duration = Duration::from_millis(500);

/// One thing to re-send, in seq order.
#[derive(Debug, Clone, PartialEq)]
pub enum Resend {
    Event(AgentEventFrame),
    Lost(EventsLost),
}

impl Resend {
    pub fn fence(&self) -> &Fence {
        match self {
            Self::Event(e) => &e.fence,
            Self::Lost(l) => &l.fence,
        }
    }

    fn start(&self) -> u64 {
        match self {
            Self::Event(e) => e.seq,
            Self::Lost(l) => l.from_seq,
        }
    }
}

#[derive(Debug)]
struct Entry {
    ev: AgentEventFrame,
    sent: Instant,
}

#[derive(Debug)]
struct LostRange {
    to: u64,
    reason: EventsLostReason,
    sent: Option<Instant>,
}

#[derive(Debug, Default)]
struct RunLog {
    attempt: Attempt,
    fence: Option<Fence>,
    events: BTreeMap<u64, Entry>,
    /// `from -> range`, non-overlapping.
    lost: BTreeMap<u64, LostRange>,
}

impl RunLog {
    /// `false` for an older attempt (ignore); a newer one resets the log.
    fn take_attempt(&mut self, fence: &Fence) -> bool {
        if fence.attempt != self.attempt || self.fence.is_none() {
            if fence.attempt < self.attempt {
                return false;
            }
            if fence.attempt > self.attempt {
                self.events.clear();
                self.lost.clear();
            }
            self.attempt = fence.attempt;
        }
        self.fence = Some(fence.clone());
        true
    }

    fn add_lost(&mut self, seq: u64, reason: EventsLostReason) {
        self.events.remove(&seq);
        if let Some((_, r)) = self.lost.range_mut(..=seq).next_back()
            && r.to + 1 >= seq
        {
            r.to = r.to.max(seq);
            r.sent = None;
        } else {
            self.lost.insert(
                seq,
                LostRange {
                    to: seq,
                    reason,
                    sent: None,
                },
            );
        }
        // Join with a range that now touches this one.
        let next = self.lost.range(seq + 1..).next().map(|(f, r)| (*f, r.to));
        if let Some((f, to)) = next
            && let Some((_, r)) = self.lost.range_mut(..=seq).next_back()
            && r.to + 1 >= f
        {
            r.to = r.to.max(to);
            self.lost.remove(&f);
        }
    }
}

/// Sent-but-unconfirmed events by run.
#[derive(Debug)]
pub struct EventJournal {
    runs: HashMap<RunId, RunLog>,
    grace: Duration,
}

impl Default for EventJournal {
    fn default() -> Self {
        Self::with_grace(RESEND_GRACE)
    }
}

impl EventJournal {
    /// A journal whose ack-time resends skip entries younger than `grace`.
    pub fn with_grace(grace: Duration) -> Self {
        Self {
            runs: HashMap::new(),
            grace,
        }
    }

    /// Remember one event written to the link.
    pub fn record(&mut self, ev: &AgentEventFrame) {
        let log = self.runs.entry(ev.fence.run.clone()).or_default();
        if !log.take_attempt(&ev.fence) {
            return;
        }
        log.events.insert(
            ev.seq,
            Entry {
                ev: ev.clone(),
                sent: Instant::now(),
            },
        );
        while log.events.len() > MAX_PER_RUN {
            if let Some((seq, _)) = log.events.pop_first() {
                log.add_lost(seq, EventsLostReason::JournalFull);
            }
        }
    }

    /// Remember that event `seq` of `fence`'s run can't be re-sent (dropped before it was written).
    pub fn note_lost(&mut self, fence: &Fence, seq: u64, reason: EventsLostReason) {
        let log = self.runs.entry(fence.run.clone()).or_default();
        if log.take_attempt(fence) {
            log.add_lost(seq, reason);
        }
    }

    /// Apply the hub's cursors: prune what it has, forget runs it doesn't list, and return what it is
    /// missing in seq order per run (lost ranges as [`Resend::Lost`]). `all` (a new link) re-sends
    /// everything past the cursor; otherwise entries younger than the grace wait for the next ack.
    pub fn resend_after(&mut self, cursors: &[RunCursor], all: bool) -> Vec<Resend> {
        let now = Instant::now();
        let wanted: HashMap<&RunId, u64> =
            cursors.iter().map(|c| (&c.run, c.last_event_seq)).collect();
        self.runs.retain(|run, _| wanted.contains_key(run));
        let grace = self.grace;
        let due =
            |sent: Option<Instant>| all || sent.is_none_or(|t| now.duration_since(t) >= grace);
        let mut out = Vec::new();
        for (run, log) in &mut self.runs {
            let after = wanted.get(run).copied().unwrap_or(0);
            log.events = log.events.split_off(&(after + 1));
            log.lost.retain(|_, r| r.to > after);
            for e in log.events.values_mut() {
                if due(Some(e.sent)) {
                    e.sent = now;
                    out.push(Resend::Event(e.ev.clone()));
                }
            }
            let Some(fence) = log.fence.clone() else {
                continue;
            };
            for (from, r) in &mut log.lost {
                if due(r.sent) {
                    r.sent = Some(now);
                    out.push(Resend::Lost(EventsLost {
                        fence: fence.clone(),
                        from_seq: (*from).max(after + 1),
                        to_seq: r.to,
                        reason: r.reason,
                    }));
                }
            }
        }
        out.sort_by(|a, b| (&a.fence().run.0, a.start()).cmp(&(&b.fence().run.0, b.start())));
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
    use ut_protocol::node::AgentEvent;

    fn fence(run: &str, attempt: Attempt) -> Fence {
        Fence {
            lane: LaneId("lane:t".into()),
            run: RunId(run.into()),
            attempt,
            epoch: None,
        }
    }

    fn ev(run: &str, attempt: Attempt, seq: u64) -> AgentEventFrame {
        AgentEventFrame {
            fence: fence(run, attempt),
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

    fn seqs(v: &[Resend]) -> Vec<String> {
        v.iter()
            .map(|r| match r {
                Resend::Event(e) => e.seq.to_string(),
                Resend::Lost(l) => format!("lost{}-{}", l.from_seq, l.to_seq),
            })
            .collect()
    }

    #[test]
    fn resends_only_past_the_cursor_once_pruned() {
        let mut j = EventJournal::with_grace(Duration::ZERO);
        for s in 1..=5 {
            j.record(&ev("r1", 1, s));
        }
        j.record(&ev("r1", 1, 3)); // duplicate send of the same seq
        assert_eq!(
            seqs(&j.resend_after(&[cur("r1", 2)], false)),
            ["3", "4", "5"]
        );
        assert_eq!(j.held(&RunId("r1".into())), 3);
        assert!(j.resend_after(&[cur("r1", 5)], false).is_empty());
        assert_eq!(j.held(&RunId("r1".into())), 0);
    }

    #[test]
    fn unlisted_runs_and_old_attempts_are_forgotten() {
        let mut j = EventJournal::with_grace(Duration::ZERO);
        j.record(&ev("r1", 1, 1));
        j.record(&ev("r2", 1, 1));
        j.record(&ev("r2", 1, 2));
        j.record(&ev("r2", 2, 1));
        j.record(&ev("r2", 1, 9)); // late frame of the old attempt
        let got = j.resend_after(&[cur("r2", 0)], false);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].fence().attempt, 2);
        assert_eq!(seqs(&got), ["1"]);
        assert_eq!(j.held(&RunId("r1".into())), 0);
    }

    /// F3: on an ack, what was just sent is in flight; a new link resends it all.
    #[test]
    fn just_sent_entries_wait_for_a_later_ack() {
        let mut j = EventJournal::with_grace(Duration::from_secs(60));
        j.record(&ev("r1", 1, 1));
        j.record(&ev("r1", 1, 2));
        assert!(j.resend_after(&[cur("r1", 0)], false).is_empty());
        assert_eq!(seqs(&j.resend_after(&[cur("r1", 0)], true)), ["1", "2"]);
    }

    /// M2: what the journal or the seat buffer dropped goes out as one lost range, in seq order, and
    /// stops once the hub's cursor passes it.
    #[test]
    fn dropped_events_become_lost_ranges() {
        let mut j = EventJournal::with_grace(Duration::ZERO);
        for s in 1..=(MAX_PER_RUN as u64 + 3) {
            j.record(&ev("r1", 1, s));
        }
        let got = j.resend_after(&[cur("r1", 0)], false);
        assert_eq!(seqs(&got[..1]), ["lost1-3"]);
        assert_eq!(got.len(), MAX_PER_RUN + 1);
        assert!(matches!(
            &got[0],
            Resend::Lost(l) if l.reason == EventsLostReason::JournalFull
        ));
        // Buffer drops (never sent) join into one range; the cursor clamps the start.
        let f = fence("r2", 1);
        j.record(&ev("r2", 1, 1));
        j.record(&ev("r2", 1, 2));
        for s in [3, 4, 6, 5] {
            j.note_lost(&f, s, EventsLostReason::BufferFull);
        }
        j.record(&ev("r2", 1, 7));
        let got = j.resend_after(&[cur("r1", MAX_PER_RUN as u64 + 3), cur("r2", 1)], false);
        assert_eq!(seqs(&got), ["2", "lost3-6", "7"]);
        let got = j.resend_after(&[cur("r1", MAX_PER_RUN as u64 + 3), cur("r2", 4)], false);
        assert_eq!(seqs(&got), ["lost5-6", "7"]);
        assert_eq!(
            seqs(&j.resend_after(&[cur("r2", 6)], false)),
            ["7"],
            "past the cursor: no more lost report"
        );
    }
}
