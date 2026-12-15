//! 说过不要的不再提 (§寸1, `dismissals` Y5): fingerprint + fuzzy match, retry once with new
//! evidence, then never again.
//!
//! Character bigrams work the same for Chinese (no word boundaries) and English, so one matcher
//! covers both without a tokenizer.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// Bigram Jaccard at or above this counts as "the same thing said differently".
pub const DEFAULT_DISMISS_THRESHOLD: f32 = 0.62;
/// `measure.dismiss_window`: how many recent records the fuzzy pass compares against.
pub const DEFAULT_DISMISS_WINDOW: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DismissalKind {
    Suggestion,
    Proposal,
    LearnedItem,
    Reminder,
    OutlookAdvice,
    HabitCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DismissalRecord {
    pub id: String,
    pub kind: DismissalKind,
    /// [`normalize_fingerprint`] of the dismissed text.
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub dismissed_at_ms: i64,
    /// Already brought back once with new evidence.
    #[serde(default)]
    pub retried_once: bool,
    /// Dismissed again after the retry: blocked forever.
    #[serde(default)]
    pub permanent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum DismissalVerdict {
    Allow,
    /// May be raised once more; open with 「之前你说过不用，这次新的是……」.
    AllowRetryWithEvidence {
        prior_id: String,
        prior_reason: Option<String>,
    },
    Suppress {
        matched_id: String,
        permanent: bool,
    },
}

/// Lowercases ASCII, turns punctuation and whitespace runs into single spaces, trims. CJK and
/// other letters/digits are kept as-is.
pub fn normalize_fingerprint(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_space = true;
        }
    }
    out
}

fn bigrams(s: &str) -> HashSet<(char, char)> {
    let chars: Vec<char> = normalize_fingerprint(s)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    match chars.len() {
        0 => HashSet::new(),
        // A single char still has an identity; pair it with itself.
        1 => HashSet::from([(chars[0], chars[0])]),
        _ => chars.windows(2).map(|w| (w[0], w[1])).collect(),
    }
}

/// Jaccard similarity of character-bigram sets after normalization, in `[0, 1]`. Empty input
/// never matches anything (`0.0`).
pub fn bigram_jaccard(a: &str, b: &str) -> f32 {
    let (x, y) = (bigrams(a), bigrams(b));
    if x.is_empty() || y.is_empty() {
        return 0.0;
    }
    let inter = x.intersection(&y).count();
    let union = x.len() + y.len() - inter;
    #[allow(clippy::cast_precision_loss)]
    let score = inter as f32 / union as f32;
    score
}

/// Exact fingerprints over all records (no expiry), fuzzy pass over the most recent `window`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DismissalMatcher {
    pub threshold: f32,
    pub window: usize,
}

impl Default for DismissalMatcher {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_DISMISS_THRESHOLD,
            window: DEFAULT_DISMISS_WINDOW,
        }
    }
}

impl DismissalMatcher {
    /// The record `candidate` matches, if any: exact fingerprint first (any age), then the most
    /// similar of the recent window. A permanent match wins over a non-permanent one.
    pub fn find<'r>(
        &self,
        kind: DismissalKind,
        candidate_text: &str,
        records: &'r [DismissalRecord],
    ) -> Option<&'r DismissalRecord> {
        let fp = normalize_fingerprint(candidate_text);
        if fp.is_empty() {
            return None;
        }
        let same_kind = || records.iter().filter(|r| r.kind == kind);
        let exact: Vec<&DismissalRecord> = same_kind().filter(|r| r.fingerprint == fp).collect();
        if !exact.is_empty() {
            return exact
                .iter()
                .find(|r| r.permanent)
                .or(exact.first())
                .copied();
        }
        let mut recent: Vec<&DismissalRecord> = same_kind().collect();
        recent.sort_by_key(|r| std::cmp::Reverse(r.dismissed_at_ms));
        recent.truncate(self.window);
        recent
            .into_iter()
            .map(|r| (r, bigram_jaccard(&fp, &r.fingerprint)))
            .filter(|(_, s)| *s >= self.threshold)
            .max_by(|(ra, sa), (rb, sb)| {
                ra.permanent
                    .cmp(&rb.permanent)
                    .then(sa.partial_cmp(sb).unwrap_or(std::cmp::Ordering::Equal))
            })
            .map(|(r, _)| r)
    }

    pub fn check(
        &self,
        kind: DismissalKind,
        candidate_text: &str,
        has_new_evidence: bool,
        records: &[DismissalRecord],
    ) -> DismissalVerdict {
        let Some(r) = self.find(kind, candidate_text, records) else {
            return DismissalVerdict::Allow;
        };
        if has_new_evidence && !r.retried_once && !r.permanent {
            return DismissalVerdict::AllowRetryWithEvidence {
                prior_id: r.id.clone(),
                prior_reason: r.reason.clone(),
            };
        }
        DismissalVerdict::Suppress {
            matched_id: r.id.clone(),
            permanent: r.permanent,
        }
    }
}

/// [`DismissalMatcher::check`] against every record (no window) at `threshold`.
pub fn check_dismissal(
    kind: DismissalKind,
    candidate_text: &str,
    has_new_evidence: bool,
    records: &[DismissalRecord],
    threshold: f32,
) -> DismissalVerdict {
    DismissalMatcher {
        threshold,
        window: usize::MAX,
    }
    .check(kind, candidate_text, has_new_evidence, records)
}

/// The owner said "不要" to `text`. If it matches a record already retried once, that record
/// turns permanent; if it matches one not yet retried, it is refreshed; otherwise a new record
/// with `new_id` is appended. Returns the index of the record that now holds the dismissal.
///
/// The caller marks `retried_once` when it raises an `AllowRetryWithEvidence` item.
pub fn record_dismissal(
    records: &mut Vec<DismissalRecord>,
    kind: DismissalKind,
    text: &str,
    reason: Option<String>,
    now_ms: i64,
    new_id: &str,
) -> usize {
    let matcher = DismissalMatcher {
        window: usize::MAX,
        ..DismissalMatcher::default()
    };
    if let Some(id) = matcher.find(kind, text, records).map(|r| r.id.clone())
        && let Some(i) = records.iter().position(|r| r.id == id)
    {
        let r = &mut records[i];
        if r.retried_once {
            r.permanent = true;
        }
        r.dismissed_at_ms = now_ms;
        if reason.is_some() {
            r.reason = reason;
        }
        return i;
    }
    records.push(DismissalRecord {
        id: new_id.to_owned(),
        kind,
        fingerprint: normalize_fingerprint(text),
        reason,
        dismissed_at_ms: now_ms,
        retried_once: false,
        permanent: false,
    });
    records.len() - 1
}
