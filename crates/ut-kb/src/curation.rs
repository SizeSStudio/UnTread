//! Deterministic family curation: L1 overrides always outrank automatic rules.

use crate::model::Lifecycle;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionCandidate {
    pub id: String,
    pub mtime: i64,
    pub version_rank: String,
    pub is_copy: bool,
    pub lifecycle: Lifecycle,
    pub pinned: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Election {
    pub winner_id: Option<String>,
    pub outcomes: Vec<(String, Lifecycle, Option<String>)>,
}

fn rank(candidate: &VersionCandidate) -> (i64, i64, i64, i64, String) {
    let parsed =
        serde_json::from_str::<serde_json::Value>(&candidate.version_rank).unwrap_or_default();
    (
        parsed
            .get("major")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(-1),
        parsed
            .get("minor")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(-1),
        parsed
            .get("patch")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(-1),
        candidate.mtime,
        candidate.id.clone(),
    )
}

pub fn elect_family(candidates: &[VersionCandidate]) -> Election {
    let mut eligible: Vec<&VersionCandidate> = candidates
        .iter()
        .filter(|c| matches!(c.lifecycle, Lifecycle::Canonical) || c.pinned)
        .collect();
    if eligible.is_empty() {
        eligible = candidates
            .iter()
            .filter(|c| matches!(c.lifecycle, Lifecycle::Canonical))
            .collect();
    }
    let winner = eligible
        .iter()
        .copied()
        .find(|c| c.pinned)
        .or_else(|| eligible.into_iter().max_by(|a, b| rank(a).cmp(&rank(b))));
    let winner_id = winner.map(|c| c.id.clone());
    let outcomes = candidates
        .iter()
        .map(|c| {
            let status = if Some(&c.id) == winner_id.as_ref() {
                Lifecycle::Canonical
            } else if c.pinned {
                Lifecycle::Superseded
            } else if matches!(c.lifecycle, Lifecycle::Draft | Lifecycle::Legacy) {
                c.lifecycle
            } else {
                Lifecycle::Superseded
            };
            (
                c.id.clone(),
                status,
                winner_id.clone().filter(|id| id != &c.id),
            )
        })
        .collect();
    Election {
        winner_id,
        outcomes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_wins_and_old_is_superseded() {
        let e = elect_family(&[
            VersionCandidate {
                id: "old".into(),
                mtime: 2,
                version_rank: "{\"major\":1}".into(),
                is_copy: false,
                lifecycle: Lifecycle::Canonical,
                pinned: false,
            },
            VersionCandidate {
                id: "pin".into(),
                mtime: 1,
                version_rank: "{}".into(),
                is_copy: false,
                lifecycle: Lifecycle::Draft,
                pinned: true,
            },
        ]);
        assert_eq!(e.winner_id.as_deref(), Some("pin"));
        assert_eq!(e.outcomes[0].1, Lifecycle::Superseded);
    }
}
