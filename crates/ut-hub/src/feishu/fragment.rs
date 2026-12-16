//! Large-event fragment reassembly keyed by `message_id`, `sum`, and `seq`.
//!
//! Feishu splits large WS event payloads across multiple `pbbp2.Frame` packets that may arrive out
//! of order or drop mid-flight. Incomplete entries expire after `ttl` and are logged & discarded.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::feishu::redact::Redactor;

/// Default fragment reassembly timeout (matches `@larksuiteoapi/node-sdk`'s 10s cache TTL).
pub const DEFAULT_FRAGMENT_TTL: Duration = Duration::from_secs(10);

/// Defensive cap on `sum` to prevent unbounded allocation from malformed frames.
pub const DEFAULT_MAX_FRAGMENTS: usize = 256;

/// Defensive cap on concurrent incomplete fragmented messages held in memory.
pub const DEFAULT_MAX_INFLIGHT: usize = 1024;

/// Metadata extracted from a data frame's headers for fragment reassembly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentMeta {
    pub message_id: String,
    pub trace_id: Option<String>,
    pub sum: usize,
    pub seq: usize,
}

/// Summary of an incomplete fragmented message dropped on expiration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiredFragment {
    pub message_id: String,
    pub trace_id: Option<String>,
    pub received: usize,
    pub expected_sum: usize,
    pub age: Duration,
}

/// Errors raised when fragment headers are invalid or inconsistent.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FragmentError {
    #[error("missing message_id header on fragmented frame")]
    MissingMessageId,
    #[error("invalid fragment metadata: sum={sum}, seq={seq}")]
    InvalidBounds { sum: usize, seq: usize },
    #[error("fragment sum={sum} exceeds max_fragments={max}")]
    SumTooLarge { sum: usize, max: usize },
    #[error("inconsistent fragment sum: got {got}, expected {expected}")]
    SumMismatch { got: usize, expected: usize },
    #[error("too many in-flight fragmented messages (limit={limit})")]
    InflightLimitReached { limit: usize },
}

struct PendingEntry {
    trace_id: Option<String>,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    created_at: Instant,
}

/// Stateful reassembler for fragmented Feishu WebSocket data frames.
pub struct FragmentAssembler {
    ttl: Duration,
    max_fragments: usize,
    max_inflight: usize,
    entries: HashMap<String, PendingEntry>,
}

impl Default for FragmentAssembler {
    fn default() -> Self {
        Self::new(DEFAULT_FRAGMENT_TTL)
    }
}

impl FragmentAssembler {
    /// Creates a reassembler with a custom expiration TTL and safe default limits.
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            max_fragments: DEFAULT_MAX_FRAGMENTS,
            max_inflight: DEFAULT_MAX_INFLIGHT,
            entries: HashMap::new(),
        }
    }

    /// Configures defensive limits on fragments per message and concurrent incomplete messages.
    pub fn with_limits(mut self, max_fragments: usize, max_inflight: usize) -> Self {
        self.max_fragments = max_fragments;
        self.max_inflight = max_inflight;
        self
    }

    /// Returns the number of currently buffered incomplete messages.
    pub fn pending_count(&self) -> usize {
        self.entries.len()
    }

    /// Inserts one fragment and returns the reassembled payload once all `sum` parts arrive.
    pub fn push(
        &mut self,
        meta: FragmentMeta,
        payload: Vec<u8>,
        now: Instant,
        redactor: &Redactor,
    ) -> Result<Option<Vec<u8>>, FragmentError> {
        if meta.sum == 0 || meta.seq >= meta.sum {
            return Err(FragmentError::InvalidBounds {
                sum: meta.sum,
                seq: meta.seq,
            });
        }
        if meta.sum > self.max_fragments {
            return Err(FragmentError::SumTooLarge {
                sum: meta.sum,
                max: self.max_fragments,
            });
        }
        // Single-packet fast path: skip allocation and map bookkeeping completely.
        if meta.sum == 1 {
            return Ok(Some(payload));
        }
        if meta.message_id.is_empty() {
            return Err(FragmentError::MissingMessageId);
        }

        // Sweep expired entries first so stale packets don't consume in-flight quota.
        self.purge_expired(now, redactor);

        if !self.entries.contains_key(&meta.message_id) && self.entries.len() >= self.max_inflight {
            return Err(FragmentError::InflightLimitReached {
                limit: self.max_inflight,
            });
        }

        let entry = self
            .entries
            .entry(meta.message_id.clone())
            .or_insert_with(|| PendingEntry {
                trace_id: meta.trace_id.clone(),
                parts: vec![None; meta.sum],
                received: 0,
                created_at: now,
            });

        if entry.parts.len() != meta.sum {
            return Err(FragmentError::SumMismatch {
                got: meta.sum,
                expected: entry.parts.len(),
            });
        }

        if entry.parts[meta.seq].is_none() {
            entry.received += 1;
        }
        entry.parts[meta.seq] = Some(payload);

        if entry.received < entry.parts.len() {
            return Ok(None);
        }

        let completed = self
            .entries
            .remove(&meta.message_id)
            .expect("entry was just inserted or mutated");
        let total_len: usize = completed
            .parts
            .iter()
            .map(|p| p.as_ref().map_or(0, Vec::len))
            .sum();
        let mut merged = Vec::with_capacity(total_len);
        for chunk in completed.parts.into_iter().flatten() {
            merged.extend_from_slice(&chunk);
        }
        Ok(Some(merged))
    }

    /// Drops any incomplete messages older than `ttl` and logs each expiration with redacted IDs.
    pub fn purge_expired(&mut self, now: Instant, redactor: &Redactor) -> Vec<ExpiredFragment> {
        let mut expired = Vec::new();
        let ttl = self.ttl;
        self.entries.retain(|message_id, entry| {
            let age = now.saturating_duration_since(entry.created_at);
            if age > ttl {
                let record = ExpiredFragment {
                    message_id: message_id.clone(),
                    trace_id: entry.trace_id.clone(),
                    received: entry.received,
                    expected_sum: entry.parts.len(),
                    age,
                };
                warn!(
                    message_id = %redactor.redact(&record.message_id),
                    trace_id = %redactor.redact(record.trace_id.as_deref().unwrap_or("")),
                    received = record.received,
                    expected_sum = record.expected_sum,
                    age_ms = record.age.as_millis() as u64,
                    "feishu ws fragment reassembly timed out; dropping incomplete event"
                );
                expired.push(record);
                false
            } else {
                true
            }
        });
        expired
    }

    /// Clears all buffered incomplete fragments (e.g. on disconnect or shutdown).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
