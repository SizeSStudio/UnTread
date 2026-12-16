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
    let winner = candidates
        .iter()
        .filter(|c| c.pinned || c.lifecycle == Lifecycle::Canonical)
        .max_by_key(|c| (c.pinned, !c.is_copy, rank(c)));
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
                winner_id
                    .clone()
                    .filter(|_| status == Lifecycle::Superseded),
            )
        })
        .collect();
    Election {
        winner_id,
        outcomes,
    }
}

/// Both key spellings occur in legacy data. Noise wins over contradictory pins.
pub fn noise_sql(alias: &str) -> String {
    format!(
        "EXISTS(SELECT 1 FROM human_overrides h WHERE h.target_key IN ('doc:'||{alias}.id,'artifact:'||{alias}.id,{alias}.id) AND h.verdict='noise')"
    )
}

fn decision_sql(alias: &str, column: &str) -> String {
    format!(
        "(SELECT {column} FROM human_overrides h WHERE h.target_key IN ('doc:'||{alias}.id,'artifact:'||{alias}.id,{alias}.id) AND (h.pin_canonical=1 OR h.override_lifecycle IN ('canonical','draft','legacy','superseded')) ORDER BY h.updated_at DESC,h.pin_canonical DESC,h.target_key LIMIT 1)"
    )
}

pub fn lifecycle_sql(alias: &str, legacy: bool) -> String {
    let field = if legacy {
        "lifecycle_status"
    } else {
        "lifecycle"
    };
    let present = if legacy {
        "1"
    } else {
        "s.lifecycle_source!='ingest_missing'"
    };
    let sibling = decision_sql(
        "s",
        "CASE WHEN h.pin_canonical=1 THEN 'canonical' ELSE h.override_lifecycle END",
    );
    let priority = decision_sql("s", "h.pin_canonical");
    let time = decision_sql("s", "h.updated_at");
    let noise = noise_sql("s");
    let decision = decision_sql(
        alias,
        "CASE WHEN h.pin_canonical=1 THEN 'canonical' ELSE h.override_lifecycle END",
    );
    let missing = if legacy {
        String::new()
    } else {
        format!("WHEN {alias}.lifecycle_source='ingest_missing' THEN 'legacy'")
    };
    // A freshly edited pin must take effect even before another ingest materializes it.
    format!("CASE {missing}
        WHEN {decision} IN ('draft','legacy','superseded') THEN {decision}
        ELSE COALESCE((SELECT CASE WHEN s.id={alias}.id THEN 'canonical' WHEN {alias}.{field} IN ('draft','legacy') THEN {alias}.{field} ELSE 'superseded' END
          FROM artifacts s WHERE s.doc_family_id={alias}.doc_family_id AND s.doc_family_id<>'' AND {present} AND NOT {noise} AND {sibling}='canonical'
          ORDER BY {priority} DESC,{time} DESC,s.id DESC LIMIT 1),{decision},{alias}.{field}) END")
}

/// Record sources are independent and have no sibling election.
pub fn apply_record_override(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<()> {
    let decision = decision_sql(
        "a",
        "CASE WHEN h.pin_canonical=1 THEN 'canonical' ELSE h.override_lifecycle END",
    );
    let noise = noise_sql("a");
    c.execute(&format!("UPDATE artifacts AS a SET lifecycle=CASE WHEN {noise} THEN 'legacy' ELSE COALESCE({decision},'canonical') END,
        lifecycle_source=CASE WHEN {noise} OR {decision} IS NOT NULL THEN 'human' ELSE 'ingest' END,superseded_by=NULL WHERE id=?"),[id])?;
    Ok(())
}

/// Re-elect observed files on a mount, or only families with an L1 decision during import.
pub(crate) fn apply_overrides(
    c: &rusqlite::Connection,
    mount: Option<&str>,
) -> rusqlite::Result<()> {
    use std::collections::BTreeMap;
    let noise = noise_sql("a");
    let key = decision_sql("a", "h.target_key");
    let mut stmt=c.prepare(&format!("SELECT a.id,a.doc_family_id,a.mtime,a.version_rank,a.lifecycle,{noise},o.override_lifecycle,o.pin_canonical,o.updated_at
        FROM artifacts a LEFT JOIN human_overrides o ON o.target_key={key}
        WHERE (?1 IS NULL OR a.mount_id=?1) AND a.lifecycle_source!='ingest_missing' ORDER BY a.id"))?;
    let mut families = BTreeMap::new();
    let mut rows = stmt.query([mount])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let family: String = row.get(1)?;
        let noise: bool = row.get(5)?;
        let choice: Option<String> = row.get(6)?;
        let pin = row.get::<_, Option<bool>>(7)?.unwrap_or_default();
        let time = row.get::<_, Option<String>>(8)?.unwrap_or_default();
        let base: String = row.get(4)?;
        let lifecycle = if noise {
            Lifecycle::Legacy
        } else if pin {
            Lifecycle::Canonical
        } else {
            Lifecycle::parse(choice.as_deref().unwrap_or(&base))
        };
        let human = noise || pin || choice.is_some();
        let candidate = VersionCandidate {
            id: id.clone(),
            mtime: row.get(2)?,
            version_rank: row.get(3)?,
            is_copy: false,
            lifecycle,
            pinned: false,
        };
        families
            .entry((family.clone(), family.is_empty().then_some(id)))
            .or_insert_with(Vec::new)
            .push((candidate, human, pin, time));
    }
    for mut group in families.into_values() {
        if mount.is_none() && !group.iter().any(|(_, human, _, _)| *human) {
            continue;
        }
        let preferred = group
            .iter()
            .filter(|(c, human, _, _)| *human && c.lifecycle == Lifecycle::Canonical)
            .max_by_key(|(c, _, pin, time)| (*pin, time, &c.id))
            .map(|(c, ..)| c.id.clone());
        let mut human_ids = std::collections::HashSet::new();
        let candidates = group
            .drain(..)
            .map(|(mut c, human, _, _)| {
                if human {
                    human_ids.insert(c.id.clone());
                }
                c.pinned = preferred.as_ref() == Some(&c.id);
                c
            })
            .collect::<Vec<_>>();
        for (id, state, next) in elect_family(&candidates).outcomes {
            let source = if human_ids.contains(&id) {
                "human"
            } else {
                "family_election"
            };
            c.execute(
                "UPDATE artifacts SET lifecycle=?, lifecycle_source=?,superseded_by=? WHERE id=?",
                rusqlite::params![state.as_str(), source, next, id],
            )?;
        }
    }
    Ok(())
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
