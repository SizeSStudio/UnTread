//! Answers to hub commands, kept so a resend gets the same answer instead of running twice
//! (`/node/v1` relay contract: the hub re-sends every unanswered command with its original id).
//!
//! Bounded by age and by count. The hub resends a command only while it still waits for the answer:
//! `ack_ms` (60 s by default) for run commands, the caller's timeout for one-shots (triage: 180 s).
//! [`DEFAULT_TTL`] covers that with a wide margin; older answers are never asked for again. The count
//! cap only matters if a hub floods the node; it drops the oldest answers first, never the newest
//! (the cache used to clear itself whole past 1024 entries, losing the answer it had just stored).

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::time::{Duration, Instant};

/// How long an answer stays: well past any hub resend window (see the module docs).
pub(crate) const DEFAULT_TTL: Duration = Duration::from_secs(15 * 60);
/// At most this many answers; a personal node answers far fewer commands within [`DEFAULT_TTL`].
pub(crate) const DEFAULT_CAP: usize = 1024;

pub(crate) struct CommandCache<K, V> {
    ttl: Duration,
    cap: usize,
    entries: HashMap<K, (Instant, V)>,
    /// Insertion order; an entry whose stamp no longer matches the map was re-inserted and is skipped.
    order: VecDeque<(Instant, K)>,
}

impl<K: Eq + Hash + Clone, V: Clone> CommandCache<K, V> {
    pub(crate) fn new(ttl: Duration, cap: usize) -> Self {
        Self {
            ttl,
            cap: cap.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// The stored answer for `key`, unless it is older than the TTL.
    pub(crate) fn get(&self, key: &K, now: Instant) -> Option<V> {
        self.entries
            .get(key)
            .filter(|(at, _)| now.saturating_duration_since(*at) < self.ttl)
            .map(|(_, v)| v.clone())
    }

    pub(crate) fn insert(&mut self, key: K, value: V, now: Instant) {
        self.entries.insert(key.clone(), (now, value));
        self.order.push_back((now, key));
        self.prune(now);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Drops expired answers, then the oldest ones past the cap.
    fn prune(&mut self, now: Instant) {
        while let Some((at, key)) = self.order.front() {
            let current = self.entries.get(key).is_some_and(|(t, _)| t == at);
            let expired = now.saturating_duration_since(*at) >= self.ttl;
            if current && !expired && self.entries.len() <= self.cap {
                break;
            }
            let (_, key) = self.order.pop_front().expect("front exists");
            if current {
                self.entries.remove(&key);
            }
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone> Default for CommandCache<K, V> {
    fn default() -> Self {
        Self::new(DEFAULT_TTL, DEFAULT_CAP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(60);

    #[test]
    fn a_resend_inside_the_window_gets_the_answer_and_a_later_one_does_not() {
        let t0 = Instant::now();
        let mut c = CommandCache::new(TTL, 8);
        c.insert("c1", "ok", t0);
        assert_eq!(c.get(&"c1", t0 + Duration::from_secs(59)), Some("ok"));
        assert_eq!(c.get(&"c1", t0 + TTL), None);
        // The next insert prunes it for good.
        c.insert("c2", "ok", t0 + TTL);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn past_the_cap_the_oldest_answers_go_and_the_newest_stay() {
        let t0 = Instant::now();
        let mut c = CommandCache::new(TTL, 4);
        for i in 0..10u32 {
            c.insert(i, i * 10, t0 + Duration::from_millis(u64::from(i)));
        }
        assert_eq!(c.len(), 4);
        let now = t0 + Duration::from_secs(1);
        for i in 0..6 {
            assert_eq!(c.get(&i, now), None, "{i} should be evicted");
        }
        for i in 6..10 {
            assert_eq!(c.get(&i, now), Some(i * 10), "{i} should stay");
        }
    }

    /// The old cache cleared itself whole past its limit: a command answered just before the
    /// overflow was then run again on its resend.
    #[test]
    fn the_answer_stored_just_before_an_overflow_survives_it() {
        let t0 = Instant::now();
        let mut c = CommandCache::new(TTL, DEFAULT_CAP);
        for i in 0..DEFAULT_CAP as u32 {
            c.insert(i, "ok", t0);
        }
        c.insert(u32::MAX, "answered", t0);
        c.insert(u32::MAX - 1, "next", t0);
        assert_eq!(c.len(), DEFAULT_CAP);
        assert_eq!(c.get(&u32::MAX, t0), Some("answered"));
        assert_eq!(c.get(&(u32::MAX - 1), t0), Some("next"));
    }

    #[test]
    fn a_reinserted_key_keeps_its_newest_stamp() {
        let t0 = Instant::now();
        let mut c = CommandCache::new(TTL, 8);
        c.insert("c1", "old", t0);
        c.insert("c1", "new", t0 + Duration::from_secs(30));
        // The first stamp has expired; the entry is still there under its second one.
        c.insert("c2", "x", t0 + Duration::from_secs(61));
        assert_eq!(c.get(&"c1", t0 + Duration::from_secs(61)), Some("new"));
        assert_eq!(c.len(), 2);
        c.insert("c3", "x", t0 + Duration::from_secs(91));
        assert_eq!(c.get(&"c1", t0 + Duration::from_secs(91)), None);
        assert_eq!(c.len(), 2);
    }
}
