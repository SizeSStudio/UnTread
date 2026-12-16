//! Outbound-style self-learning and the 「学到的」 list (DESIGN §进2.2 signals, §进2.3 A 级,
//! §进3.2).
//!
//! Every outbox outcome (approved as is, edited then approved, rejected, or the owner replying
//! themselves) is a signal. It turns into small, visible [`LearnedItem`]s: style notes and
//! few-shot examples per recipient. The owner can veto any of them; a veto becomes a
//! [`DismissalRecord`] so the same preference is never learned again (§寸1).
//!
//! Work drafts never see personal items: the domain wall is enforced here, not in the prompt.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::push::{
    DismissalKind, DismissalMatcher, DismissalRecord, DismissalVerdict, normalize_fingerprint,
    truncate_chars,
};

/// Edits at or above this ratio are worth a style note.
pub const STYLE_EDIT_THRESHOLD: f32 = 0.08;
/// Few-shot bodies are kept short.
pub const FEW_SHOT_MAX_CHARS: usize = 600;
/// Beyond this many chars per side (after common prefix/suffix), the edit ratio is approximated.
const EXACT_EDIT_MAX_CELLS: usize = 4_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearningDomain {
    Work,
    Personal,
}

/// What happened to one outbox draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum OutboxLearningSignal {
    OriginalApproved {
        body: String,
    },
    EditedThenApproved {
        original_body: String,
        final_body: String,
        owner_note: Option<String>,
    },
    /// Actual owner revisions, kept separate from the approved final text because an agent may
    /// edit the draft again after the owner has done so.
    OwnerEditsThenApproved {
        /// Each tuple identifies the edited draft version, its predecessor and its new body.
        owner_edits: Vec<(u32, String, String)>,
        final_body: String,
    },
    Rejected {
        draft_body: String,
        reason: Option<String>,
    },
    OwnerRepliedDirectly {
        draft_body: String,
        owner_actual_body: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnedKind {
    Memory,
    StyleNote,
    FewShotExample,
    Insight,
    ReminderPref,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnedStatus {
    Active,
    Vetoed,
}

/// One entry of 「学到的」.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedItem {
    /// Stable for the same kind/domain/recipient/content, so re-learning is idempotent.
    pub id: String,
    pub kind: LearnedKind,
    pub domain: LearningDomain,
    /// `None` = applies to every recipient.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_key: Option<String>,
    /// One line for the list.
    pub summary: String,
    pub content: String,
    /// Where it came from (outbox id, run id), shown next to the item.
    pub provenance: String,
    pub created_at_ms: i64,
    pub status: LearnedStatus,
}

/// Adds one distinct outbox/version token while retaining prior evidence.
pub(crate) fn append_provenance(existing: &str, evidence: &str) -> String {
    let evidence = evidence.trim();
    if evidence.is_empty() || existing.split('·').any(|token| token.trim() == evidence) {
        return existing.to_owned();
    }
    if existing.trim().is_empty() {
        evidence.to_owned()
    } else {
        format!("{existing} · {evidence}")
    }
}

/// Char-level Levenshtein distance over `max(len)`, in `[0, 1]`. Common prefix and suffix are
/// stripped first; if the remaining middles are still huge, the distance is approximated from
/// bigram overlap so a pair of long letters never costs quadratic time.
pub fn compute_edit_ratio(before: &str, after: &str) -> f32 {
    let a: Vec<char> = before.chars().collect();
    let b: Vec<char> = after.chars().collect();
    let max_len = a.len().max(b.len());
    if max_len == 0 {
        return 0.0;
    }
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[prefix..], &b[prefix..]);
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[..a.len() - suffix], &b[..b.len() - suffix]);
    let dist = if a.is_empty() || b.is_empty() {
        a.len().max(b.len())
    } else if a.len().saturating_mul(b.len()) <= EXACT_EDIT_MAX_CELLS {
        levenshtein(a, b)
    } else {
        let sa: String = a.iter().collect();
        let sb: String = b.iter().collect();
        let sim = crate::push::bigram_jaccard(&sa, &sb);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let approx = (a.len().max(b.len()) as f32 * (1.0 - sim)).round() as usize;
        approx.max(a.len().abs_diff(b.len()))
    };
    #[allow(clippy::cast_precision_loss)]
    let ratio = dist as f32 / max_len as f32;
    ratio.clamp(0.0, 1.0)
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn item_id(
    kind: LearnedKind,
    domain: LearningDomain,
    recipient: Option<&str>,
    content: &str,
) -> String {
    let mut h = Sha256::new();
    h.update(format!("{kind:?}|{domain:?}|{}|", recipient.unwrap_or("*")).as_bytes());
    h.update(normalize_fingerprint(content).as_bytes());
    let digest = h.finalize();
    format!("ln_{}", hex::encode(&digest[..8]))
}

struct Ctx<'a> {
    recipient: Option<&'a str>,
    domain: LearningDomain,
    provenance: &'a str,
    now_ms: i64,
}

impl Ctx<'_> {
    fn item(&self, kind: LearnedKind, summary: String, content: String) -> LearnedItem {
        LearnedItem {
            id: item_id(kind, self.domain, self.recipient, &content),
            kind,
            domain: self.domain,
            recipient_key: self.recipient.map(str::to_owned),
            summary: truncate_chars(&summary, 80),
            content,
            provenance: self.provenance.to_owned(),
            created_at_ms: self.now_ms,
            status: LearnedStatus::Active,
        }
    }

    fn few_shot(&self, body: &str, label: &str) -> Option<LearnedItem> {
        let body = body.trim();
        if body.is_empty() {
            return None;
        }
        let content = truncate_chars(body, FEW_SHOT_MAX_CHARS);
        let first = content.lines().next().unwrap_or_default();
        Some(self.item(
            LearnedKind::FewShotExample,
            format!("{label}：{}", truncate_chars(first, 40)),
            content,
        ))
    }
}

/// The changed middle of an edit: 「把「…」改成「…」」, both sides short.
fn edit_delta_summary(before: &str, after: &str) -> String {
    let a: Vec<char> = before.trim().chars().collect();
    let b: Vec<char> = after.trim().chars().collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let old: String = a[prefix..a.len() - suffix].iter().collect();
    let new: String = b[prefix..b.len() - suffix].iter().collect();
    let (old, new) = (old.trim(), new.trim());
    match (old.is_empty(), new.is_empty()) {
        (true, true) => "改稿只动了格式".to_owned(),
        (true, false) => format!("改稿加上了「{}」", truncate_chars(new, 60)),
        (false, true) => format!("改稿删掉了「{}」", truncate_chars(old, 60)),
        (false, false) => format!(
            "改稿把「{}」改成「{}」",
            truncate_chars(old, 60),
            truncate_chars(new, 60)
        ),
    }
}

/// Candidates from one outbox outcome. Callers then drop any that [`DismissalMatcher`] suppresses
/// before showing or storing them.
pub fn extract_learning_candidates(
    signal: &OutboxLearningSignal,
    recipient_key: Option<&str>,
    domain: LearningDomain,
    provenance: &str,
    now_ms: i64,
) -> Vec<LearnedItem> {
    let cx = Ctx {
        recipient: recipient_key.map(str::trim).filter(|r| !r.is_empty()),
        domain,
        provenance,
        now_ms,
    };
    let mut out = Vec::new();
    match signal {
        OutboxLearningSignal::OriginalApproved { body } => {
            out.extend(cx.few_shot(body, "原稿直接通过"));
        }
        OutboxLearningSignal::EditedThenApproved {
            original_body,
            final_body,
            owner_note,
        } => {
            let note = owner_note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty());
            let ratio = compute_edit_ratio(original_body, final_body);
            if note.is_some() || ratio >= STYLE_EDIT_THRESHOLD {
                let content = note.map_or_else(
                    || edit_delta_summary(original_body, final_body),
                    str::to_owned,
                );
                out.push(cx.item(LearnedKind::StyleNote, content.clone(), content));
            }
            out.extend(cx.few_shot(final_body, "改后定稿"));
        }
        OutboxLearningSignal::OwnerEditsThenApproved {
            owner_edits,
            final_body,
        } => {
            // Only owner-authored transitions reach this variant. Do not infer a style note from
            // an agent-to-agent or agent-after-owner transition.
            for (version, before, after) in owner_edits {
                if before.trim() != after.trim()
                    && compute_edit_ratio(before, after) >= STYLE_EDIT_THRESHOLD
                {
                    let content = edit_delta_summary(before, after);
                    let mut note = cx.item(LearnedKind::StyleNote, content.clone(), content);
                    note.provenance.push_str(&format!(":edit:v{version}"));
                    out.push(note);
                }
            }
            out.extend(cx.few_shot(final_body, "改后定稿"));
        }
        OutboxLearningSignal::Rejected { reason, .. } => {
            if let Some(reason) = reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                let content = format!("{REJECTION_NOTE_PREFIX}{reason}");
                out.push(cx.item(LearnedKind::StyleNote, content.clone(), content));
            }
        }
        OutboxLearningSignal::OwnerRepliedDirectly {
            owner_actual_body, ..
        } => {
            out.extend(cx.few_shot(owner_actual_body, "亲手回复"));
        }
    }
    out
}

const REJECTION_NOTE_PREFIX: &str = "给该对象起草时避免：";

/// Strips fixed boilerplate prefixes so fuzzy dismissal matching compares the actual substance
/// rather than letting a shared template prefix suppress unrelated rejection notes.
pub fn dismissal_probe_text(content: &str) -> &str {
    let trimmed = content.trim();
    trimmed
        .strip_prefix(REJECTION_NOTE_PREFIX)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
}

/// The owner vetoes an item: it stops being used, and its fingerprint goes to `dismissals` so it
/// is not learned again. Vetoing is a narrowing (A 级), so it takes effect immediately.
pub fn veto_learned_item(
    item: &mut LearnedItem,
    reason: Option<String>,
    now_ms: i64,
) -> DismissalRecord {
    item.status = LearnedStatus::Vetoed;
    DismissalRecord {
        id: format!("dis_{}", item.id),
        kind: DismissalKind::LearnedItem,
        fingerprint: normalize_fingerprint(dismissal_probe_text(&item.content)),
        reason: reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty()),
        dismissed_at_ms: now_ms,
        retried_once: false,
        permanent: true,
    }
}

/// `true` if `item` may be used for a draft in `target_domain` to `recipient_key`.
fn usable(item: &LearnedItem, recipient_key: &str, target_domain: LearningDomain) -> bool {
    if item.status != LearnedStatus::Active {
        return false;
    }
    // Hard wall: work drafts never carry anything learned from personal messages.
    if target_domain == LearningDomain::Work && item.domain != LearningDomain::Work {
        return false;
    }
    item.recipient_key
        .as_deref()
        .is_none_or(|r| r == recipient_key)
}

/// Feed notes first, then examples. Dropped rows never consume a prompt slot.
pub(crate) fn draft_style_filter(dismissals: &[DismissalRecord]) -> impl FnMut(&str) -> bool {
    let matcher = DismissalMatcher {
        window: usize::MAX,
        ..DismissalMatcher::default()
    };
    let mut seen = std::collections::HashSet::new();
    move |content| {
        matches!(
            matcher.check(
                DismissalKind::LearnedItem,
                dismissal_probe_text(content),
                false,
                dismissals,
            ),
            DismissalVerdict::Allow
        ) && seen.insert(normalize_fingerprint(content))
    }
}

/// Reference block for a `draft` prompt: recipient-specific items first, then global ones, newest
/// first within each. `None` if nothing applies.
pub fn format_draft_style_context(
    items: &[LearnedItem],
    dismissals: &[DismissalRecord],
    recipient_key: &str,
    target_domain: LearningDomain,
    max_notes: usize,
    max_examples: usize,
) -> Option<String> {
    let mut usable_items: Vec<&LearnedItem> = items
        .iter()
        .filter(|i| usable(i, recipient_key, target_domain))
        .collect();
    usable_items.sort_by_key(|i| {
        (
            i.recipient_key.is_none(),
            std::cmp::Reverse(i.created_at_ms),
            std::cmp::Reverse(&i.id),
        )
    });
    let mut accept = draft_style_filter(dismissals);
    let mut pick = |kind: LearnedKind, max: usize| -> Vec<&str> {
        usable_items
            .iter()
            .filter(|i| i.kind == kind)
            .filter(|i| accept(&i.content))
            .take(max)
            .map(|i| i.content.as_str())
            .collect()
    };
    let notes = pick(LearnedKind::StyleNote, max_notes);
    let examples = pick(LearnedKind::FewShotExample, max_examples);
    render_draft_style_context(&notes, &examples)
}

pub(crate) fn render_draft_style_context(
    notes: &[impl AsRef<str>],
    examples: &[impl AsRef<str>],
) -> Option<String> {
    if notes.is_empty() && examples.is_empty() {
        return None;
    }
    let mut out = String::from("起草参考（来自过往改稿和回复，仅供参考，以这次的要求为准）：");
    if !notes.is_empty() {
        out.push_str("\n口吻要点：");
        for n in notes {
            out.push_str(&format!("\n- {}", n.as_ref().trim()));
        }
    }
    if !examples.is_empty() {
        out.push_str("\n过往定稿示例：");
        for (i, e) in examples.iter().enumerate() {
            out.push_str(&format!("\n示例 {}：\n{}", i + 1, e.as_ref().trim()));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests;
