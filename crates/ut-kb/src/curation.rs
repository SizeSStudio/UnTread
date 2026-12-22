//! Deterministic family curation: L1 overrides always outrank automatic rules.

use crate::model::Lifecycle;
use crate::store::{ReadPool, Store, StoreError};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

const VALID_OVERRIDE_KINDS: &[&str] = &[
    "artifact", "doc", "entity", "relation", "event", "claim", "view",
];
const VALID_OVERRIDE_VERDICTS: &[&str] = &["keep", "confirm", "noise", "override"];
const VALID_OVERRIDE_LIFECYCLES: &[&str] = &["canonical", "draft", "legacy", "superseded"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HumanOverride {
    pub target_key: String,
    pub target_kind: String,
    pub verdict: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_lifecycle: Option<String>,
    pub pin_canonical: bool,
    pub note: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct OverrideInput {
    pub target_key: String,
    pub target_kind: String,
    pub verdict: String,
    pub override_lifecycle: Option<String>,
    pub pin_canonical: bool,
    pub note: String,
    /// Optional artifact attribution correction (`artifacts`/`chunks`/`events.entity_id`).
    pub entity_id: Option<String>,
}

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

/// SQL expression resolving an entity's effective summary: a non-noise `human_overrides`
/// entry (`entity:<id>` or `<id>`) with a non-empty `note` overrides `entities.summary`.
pub fn entity_summary_sql(alias: &str) -> String {
    format!(
        "COALESCE(
          (SELECT NULLIF(TRIM(h.note), '')
           FROM human_overrides h
           WHERE h.target_key IN ('entity:'||{alias}.id, {alias}.id)
             AND h.target_kind = 'entity'
             AND h.verdict != 'noise'
           ORDER BY h.updated_at DESC, h.target_key LIMIT 1),
          {alias}.summary
        )"
    )
}

/// SQL predicate true when an entity has been explicitly marked `verdict='noise'`.
pub fn entity_noise_sql(alias: &str) -> String {
    format!(
        "EXISTS(
          SELECT 1 FROM human_overrides h
          WHERE h.target_key IN ('entity:'||{alias}.id, {alias}.id)
            AND h.target_kind = 'entity'
            AND h.verdict = 'noise'
        )"
    )
}

pub(crate) fn current_utc_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_epoch_secs_rfc3339(secs)
}

fn format_epoch_secs_rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Inserts or updates a row in `human_overrides`, immediately materializing artifact lifecycle
/// or attribution corrections when `target_kind` is `artifact`/`doc`.
pub fn set_override(store: &Store, input: &OverrideInput) -> Result<HumanOverride, StoreError> {
    let kind = input.target_kind.trim().to_ascii_lowercase();
    if !VALID_OVERRIDE_KINDS.contains(&kind.as_str()) {
        return Err(StoreError::Invalid(format!(
            "invalid target_kind `{}` (expected one of: {})",
            input.target_kind,
            VALID_OVERRIDE_KINDS.join(", ")
        )));
    }
    let verdict = input.verdict.trim().to_ascii_lowercase();
    if !VALID_OVERRIDE_VERDICTS.contains(&verdict.as_str()) {
        return Err(StoreError::Invalid(format!(
            "invalid verdict `{}` (expected one of: {})",
            input.verdict,
            VALID_OVERRIDE_VERDICTS.join(", ")
        )));
    }
    let raw_key = input.target_key.trim();
    if raw_key.is_empty() {
        return Err(StoreError::Invalid("target_key cannot be empty".into()));
    }
    let target_key = if kind == "entity" && !raw_key.starts_with("entity:") {
        format!("entity:{raw_key}")
    } else {
        raw_key.to_owned()
    };
    let override_lifecycle = match input
        .override_lifecycle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(lc) => {
            let norm = lc.to_ascii_lowercase();
            if !VALID_OVERRIDE_LIFECYCLES.contains(&norm.as_str()) {
                return Err(StoreError::Invalid(format!(
                    "invalid override_lifecycle `{lc}` (expected one of: {})",
                    VALID_OVERRIDE_LIFECYCLES.join(", ")
                )));
            }
            Some(norm)
        }
        None => None,
    };
    let note = input.note.trim().to_owned();
    let entity_id = input
        .entity_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if entity_id.is_some() && !matches!(kind.as_str(), "artifact" | "doc") {
        return Err(StoreError::Invalid(
            "--entity attribution override is only valid for target_kind artifact/doc".into(),
        ));
    }
    let updated_at = current_utc_rfc3339();
    let pin_int = i64::from(input.pin_canonical);

    store.transaction(|tx| {
        tx.execute(
            "INSERT INTO human_overrides(target_key, target_kind, verdict, override_lifecycle, pin_canonical, note, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(target_key) DO UPDATE SET
               target_kind = excluded.target_kind,
               verdict = excluded.verdict,
               override_lifecycle = excluded.override_lifecycle,
               pin_canonical = excluded.pin_canonical,
               note = excluded.note,
               updated_at = excluded.updated_at",
            params![
                target_key,
                kind,
                verdict,
                override_lifecycle,
                pin_int,
                note,
                updated_at
            ],
        )?;

        if matches!(kind.as_str(), "artifact" | "doc") {
            let art_id = target_key
                .strip_prefix("doc:")
                .or_else(|| target_key.strip_prefix("artifact:"))
                .unwrap_or(&target_key);
            if let Some((doc_family_id, domain, art_kind)) = tx
                .query_row(
                    "SELECT doc_family_id, domain, kind FROM artifacts WHERE id=?1",
                    [art_id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()?
            {
                if doc_family_id.is_empty() {
                    apply_record_override(tx, art_id)?;
                } else {
                    apply_overrides(tx, None)?;
                }
                if let Some(ref new_eid) = entity_id {
                    let dl = domain.to_ascii_lowercase();
                    if dl == "self"
                        || dl == "study:personal"
                        || dl.starts_with("personal:")
                        || dl.starts_with("study:")
                        || art_kind.eq_ignore_ascii_case("feishu_dm")
                        || art_kind.eq_ignore_ascii_case("wechat_dm")
                    {
                        return Err(StoreError::Invalid(format!(
                            "cannot attribute private/DM artifact `{art_id}` (domain={domain}, kind={art_kind}) to a work entity"
                        )));
                    }
                    let new_domain = if let Some(slug) = new_eid.strip_prefix("ent:proj:")
                        && !slug.is_empty()
                        && matches!(
                            dl.as_str(),
                            "work"
                                | "work:main"
                                | "work:inbox"
                                | "work:session_turn"
                                | "work:local"
                                | "work:intel:wechat"
                        )
                    {
                        format!("work:project:{slug}")
                    } else {
                        domain
                    };
                    tx.execute(
                        "UPDATE artifacts SET entity_id=?1, domain=?2 WHERE id=?3",
                        params![new_eid, new_domain, art_id],
                    )?;
                    tx.execute(
                        "UPDATE chunks SET entity_id=?1, domain=?2 WHERE artifact_id=?3",
                        params![new_eid, new_domain, art_id],
                    )?;
                    tx.execute(
                        "UPDATE events SET entity_id=?1, domain=?2 WHERE artifact_id=?3",
                        params![new_eid, new_domain, art_id],
                    )?;
                }
            }
        }
        Ok(HumanOverride {
            target_key,
            target_kind: kind,
            verdict,
            override_lifecycle,
            pin_canonical: input.pin_canonical,
            note,
            updated_at,
        })
    })
}

/// Lists stored `human_overrides` rows, optionally filtered by `target_kind` and/or `key_prefix`.
pub fn list_overrides(
    pool: &ReadPool,
    target_kind: Option<&str>,
    key_prefix: Option<&str>,
    limit: u32,
) -> Result<Vec<HumanOverride>, StoreError> {
    let conn = pool.connection()?;
    let cap = limit.clamp(1, 500) as i64;
    let kind_filter = target_kind
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let prefix_filter = key_prefix.map(str::trim).filter(|s| !s.is_empty());
    let mut stmt = conn.prepare(
        "SELECT target_key, target_kind, verdict, override_lifecycle, pin_canonical, note, updated_at
         FROM human_overrides
         WHERE (?1 IS NULL OR lower(target_kind) = ?1)
           AND (?2 IS NULL OR target_key LIKE ?2 || '%')
         ORDER BY updated_at DESC, target_key ASC
         LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![kind_filter, prefix_filter, cap], |r| {
            Ok(HumanOverride {
                target_key: r.get(0)?,
                target_kind: r.get(1)?,
                verdict: r.get(2)?,
                override_lifecycle: r.get(3)?,
                pin_canonical: r.get::<_, i64>(4)? != 0,
                note: r.get(5)?,
                updated_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Deletes a `human_overrides` row by `target_key` (also matching `entity:<key>` for `ent:*` IDs).
pub fn delete_override(store: &Store, target_key: &str) -> Result<bool, StoreError> {
    let key = target_key.trim();
    if key.is_empty() {
        return Ok(false);
    }
    store.transaction(|tx| {
        let matched: Option<(String, String)> = tx
            .query_row(
                "SELECT target_key, target_kind FROM human_overrides
                 WHERE target_key = ?1 OR (?1 LIKE 'ent:%' AND target_key = 'entity:' || ?1)
                 LIMIT 1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((actual_key, kind)) = matched else {
            return Ok(false);
        };
        let deleted = tx.execute(
            "DELETE FROM human_overrides WHERE target_key = ?1",
            [&actual_key],
        )?;
        if deleted > 0 && matches!(kind.as_str(), "artifact" | "doc") {
            let art_id = actual_key
                .strip_prefix("doc:")
                .or_else(|| actual_key.strip_prefix("artifact:"))
                .unwrap_or(&actual_key);
            if let Some(doc_family_id) = tx
                .query_row(
                    "SELECT doc_family_id FROM artifacts WHERE id=?1",
                    [art_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                if doc_family_id.is_empty() {
                    apply_record_override(tx, art_id)?;
                } else {
                    apply_overrides(tx, None)?;
                }
            }
        }
        Ok(deleted > 0)
    })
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

    #[test]
    fn override_crud_persists_and_applies_to_artifacts_and_entities() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::create(dir.path().join("kb.sqlite")).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:person:alice','person','work:demo','Alice','Auto summary','[]','2026-12-01'),
                       ('ent:proj:demo','project','work:demo','Demo','Proj summary','[]','2026-12-01');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle) VALUES
                       ('art:1','feishu_mail','external_source','work:main',NULL,'source:feishu_mail','mail://1','Mail 1','s',1765000000,'standard','canonical');
                     INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       ('art:1','work:main',NULL,0,'Mail 1','body',5);
                     INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES
                       ('src:art:1','feishu_mail','work:main',NULL,'2026-12-01','m','s','art:1','standard');",
                )?;
                Ok(())
            })
            .unwrap();

        // 1. Entity role/summary override.
        let saved = set_override(
            &store,
            &OverrideInput {
                target_key: "ent:person:alice".into(),
                target_kind: "entity".into(),
                verdict: "override".into(),
                note: "Principal Delivery Lead (Europe)".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(saved.target_key, "entity:ent:person:alice");
        assert!(!saved.updated_at.is_empty());

        let pool = store.read_pool().unwrap();
        let card = crate::ontology::entity_card(
            &pool,
            crate::model::AccessScope::WorkOnly,
            "ent:person:alice",
            10,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(card.entity.summary, "Principal Delivery Lead (Europe)");

        let people = crate::ontology::people_directory(
            &pool,
            crate::model::AccessScope::WorkOnly,
            Some("Alice"),
            10,
        )
        .unwrap();
        assert_eq!(people[0].summary, "Principal Delivery Lead (Europe)");

        // 2. Artifact attribution correction updates artifacts, chunks, events.
        set_override(
            &store,
            &OverrideInput {
                target_key: "doc:art:1".into(),
                target_kind: "artifact".into(),
                verdict: "confirm".into(),
                entity_id: Some("ent:proj:demo".into()),
                note: "Reassigned to Demo".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let conn = pool.connection().unwrap();
        let (ent, dom): (String, String) = conn
            .query_row(
                "SELECT entity_id, domain FROM artifacts WHERE id='art:1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((ent.as_str(), dom.as_str()), ("ent:proj:demo", "work:project:demo"));
        let chunk_ent: String = conn
            .query_row("SELECT entity_id FROM chunks WHERE artifact_id='art:1'", [], |r| r.get(0))
            .unwrap();
        let ev_ent: String = conn
            .query_row("SELECT entity_id FROM events WHERE artifact_id='art:1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!((chunk_ent.as_str(), ev_ent.as_str()), ("ent:proj:demo", "ent:proj:demo"));

        // 3. List & delete override.
        let list = list_overrides(&pool, Some("entity"), None, 50).unwrap();
        assert_eq!(list.len(), 1);
        assert!(delete_override(&store, "ent:person:alice").unwrap());
        assert!(!delete_override(&store, "ent:person:alice").unwrap());

        let restored = crate::ontology::entity_card(
            &pool,
            crate::model::AccessScope::WorkOnly,
            "ent:person:alice",
            10,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored.entity.summary, "Auto summary");
    }
}
