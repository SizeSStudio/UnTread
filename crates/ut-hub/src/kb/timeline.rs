//! Historical project events from the native KB (`ut-kb.sqlite`) for a project's timeline.
//!
//! Read-only (OS-level read-only open) and work-only: an event is considered only when its domain is
//! `work:*` and its sensitivity is not `private_self`, the same rule as `KbScope::WorkOnly`. Personal,
//! study, self and birth/chart material can never reach a project timeline through here. Events the
//! hub itself synced into the KB (`hub:project_events:*`) are skipped: the hub already has them.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params_from_iter};

/// Rows scanned per call, before parsing and dedup (a project with years of history stays cheap).
const SCAN_FACTOR: u32 = 4;
/// Prefix of events `sync_project_events_into_kb` copied from `ut.db`.
const HUB_SYNCED_PREFIX: &str = "hub:project_events:";

/// One KB event, already filtered to the work scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbEvent {
    /// `event_key`, or `id:<rowid>` when the row has none.
    pub key: String,
    pub kind: String,
    /// Unix ms.
    pub occurred_at: i64,
    pub summary: String,
}

/// What a project is called, lowercased: its id, name, slug and folder name. A KB entity or domain
/// matching any of them belongs to the project.
#[derive(Debug, Clone, Default)]
pub struct ProjectKeys {
    names: Vec<String>,
}

impl ProjectKeys {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut out: Vec<String> = Vec::new();
        for n in names {
            let n = n.trim().to_lowercase();
            // Too short to identify anything (a one-letter folder would match half the KB).
            if n.chars().count() >= 2 && !out.contains(&n) {
                out.push(n);
            }
        }
        Self { names: out }
    }

    /// `work:project:<key>` and `work:<key>` for each key.
    fn domains(&self) -> Vec<String> {
        self.names
            .iter()
            .flat_map(|k| [format!("work:project:{k}"), format!("work:{k}")])
            .collect()
    }

    fn matches_entity(&self, id: &str, name: &str, aliases_json: &str) -> bool {
        let id = id.to_lowercase();
        let tail = id.rsplit(':').next().unwrap_or(&id).to_owned();
        let name = name.trim().to_lowercase();
        let aliases: Vec<String> = serde_json::from_str::<Vec<String>>(aliases_json)
            .unwrap_or_default()
            .into_iter()
            .map(|a| a.trim().to_lowercase())
            .collect();
        self.names
            .iter()
            .any(|k| *k == id || *k == tail || *k == name || aliases.contains(k))
    }
}

/// Unix ms from a KB `ts`: integer seconds or ms, RFC 3339, or a civil date / date-time (UTC).
pub fn parse_ts(ts: &str) -> Option<i64> {
    let ts = ts.trim();
    if ts.is_empty() {
        return None;
    }
    if let Ok(n) = ts.parse::<i64>() {
        return Some(if n.abs() < 100_000_000_000 {
            n * 1000
        } else {
            n
        });
    }
    if let Ok(t) = ts.parse::<jiff::Timestamp>() {
        return Some(t.as_millisecond());
    }
    let civil = ts.replace(' ', "T");
    if let Ok(dt) = civil.parse::<jiff::civil::DateTime>() {
        return jiff::tz::TimeZone::UTC
            .to_timestamp(dt)
            .ok()
            .map(|t| t.as_millisecond());
    }
    if let Ok(d) = ts.parse::<jiff::civil::Date>() {
        return jiff::tz::TimeZone::UTC
            .to_timestamp(d.to_datetime(jiff::civil::Time::midnight()))
            .ok()
            .map(|t| t.as_millisecond());
    }
    None
}

/// Newest work-scope KB events for the project, at most `limit`. A missing or unreadable KB is an
/// empty list: the timeline still has everything `ut.db` knows.
pub fn project_events(kb_db: &Path, keys: &ProjectKeys, limit: u32) -> Vec<KbEvent> {
    if keys.names.is_empty() || !kb_db.is_file() {
        return Vec::new();
    }
    match read(kb_db, keys, limit) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "reading project history from the KB failed");
            Vec::new()
        }
    }
}

fn read(kb_db: &Path, keys: &ProjectKeys, limit: u32) -> rusqlite::Result<Vec<KbEvent>> {
    let c = Connection::open_with_flags(
        kb_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.busy_timeout(std::time::Duration::from_millis(500))?;
    let mut entities: Vec<String> = Vec::new();
    let mut stmt =
        c.prepare("SELECT id, name, aliases_json FROM entities WHERE domain LIKE 'work:%'")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, name, aliases) = row?;
        if keys.matches_entity(&id, &name, &aliases) {
            entities.push(id);
        }
    }
    let domains = keys.domains();
    if entities.is_empty() && domains.is_empty() {
        return Ok(Vec::new());
    }
    let ent_marks = vec!["?"; entities.len().max(1)].join(",");
    let dom_marks = vec!["?"; domains.len().max(1)].join(",");
    let sql = format!(
        "SELECT id, event_key, kind, ts, summary FROM events
         WHERE domain LIKE 'work:%' AND sensitivity <> 'private_self'
           AND COALESCE(event_key, '') NOT LIKE '{HUB_SYNCED_PREFIX}%'
           AND (entity_id IN ({ent_marks}) OR lower(domain) IN ({dom_marks}))
         ORDER BY ts DESC, id DESC LIMIT {}",
        i64::from(limit.max(1)) * i64::from(SCAN_FACTOR)
    );
    let mut args: Vec<String> = entities;
    if args.is_empty() {
        args.push(String::new());
    }
    let mut doms = domains;
    if doms.is_empty() {
        doms.push(String::new());
    }
    args.extend(doms);
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let (id, key, kind, ts, summary) = row?;
        let Some(occurred_at) = parse_ts(&ts) else {
            continue;
        };
        if summary.trim().is_empty() {
            continue;
        }
        let key = key
            .filter(|k| !k.trim().is_empty())
            .unwrap_or_else(|| format!("id:{id}"));
        if seen.insert(key.clone()) {
            out.push(KbEvent {
                key,
                kind,
                occurred_at,
                summary,
            });
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.occurred_at));
    out.truncate(limit as usize);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_in_every_shape_the_kb_holds() {
        assert_eq!(parse_ts("1765000000000"), Some(1_765_000_000_000));
        assert_eq!(parse_ts("1765000000"), Some(1_765_000_000_000));
        assert_eq!(parse_ts("2025-12-06T05:46:40Z"), Some(1_765_000_000_000));
        assert_eq!(
            parse_ts("2025-12-06T13:46:40+08:00"),
            Some(1_765_000_000_000)
        );
        assert_eq!(parse_ts("2025-12-06 05:46:40"), Some(1_765_000_000_000));
        assert!(parse_ts("2025-12-06").is_some());
        assert_eq!(parse_ts("not a date"), None);
        assert_eq!(parse_ts(""), None);
    }

    #[test]
    fn short_keys_are_ignored_and_entities_match_by_id_tail_name_or_alias() {
        let k = ProjectKeys::new(["pj_1", "Harbor Roster", "x", "harbor-roster"]);
        assert_eq!(k.names, vec!["pj_1", "harbor roster", "harbor-roster"]);
        assert!(k.matches_entity("project:harbor-roster", "whatever", "[]"));
        assert!(k.matches_entity("e1", "Harbor Roster", "[]"));
        assert!(k.matches_entity("e2", "HR", "[\"harbor-roster\"]"));
        assert!(!k.matches_entity("e3", "Other", "[\"x\"]"));
    }
}
