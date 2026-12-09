//! Connection settings and migrations. `docs/tech/v030/schema.sql` is the single source of the DDL;
//! it is compiled in rather than copied so the doc and the binary cannot drift.

use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior};

use super::StoreError;

const SCHEMA_SQL: &str = include_str!("../../../../docs/tech/v030/schema.sql");

/// Starts each appended migration in `schema.sql`. Everything before the first marker is version 1;
/// section `i` brings `user_version` from `i` to `i + 1`. Only append (schema.md「版本」: add-only, no down).
const MARKER: &str = "\n-- @migration ";

/// `PRAGMA user_version` this build creates and understands.
pub const SCHEMA_VERSION: u32 = 1 + count(SCHEMA_SQL.as_bytes(), MARKER.as_bytes());

const fn count(hay: &[u8], needle: &[u8]) -> u32 {
    let (mut i, mut n) = (0, 0);
    while i + needle.len() <= hay.len() {
        let mut j = 0;
        while j < needle.len() && hay[i + j] == needle[j] {
            j += 1;
        }
        if j == needle.len() {
            n += 1;
        }
        i += 1;
    }
    n
}

/// One section of `schema.sql`: the DDL that brings `user_version` from `version - 1` to `version`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Migration {
    pub version: u32,
    pub sql: &'static str,
}

/// The file split at each marker; a section keeps its marker line, so it still starts with a comment.
#[cfg(test)]
pub(super) fn migrations() -> Vec<&'static str> {
    split(SCHEMA_SQL)
}

fn split(sql: &str) -> Vec<&str> {
    let mut cuts: Vec<usize> = sql.match_indices(MARKER).map(|(i, _)| i).collect();
    cuts.push(sql.len());
    let mut from = 0;
    cuts.into_iter()
        .map(|to| {
            let part = &sql[from..to];
            from = to;
            part
        })
        .collect()
}

/// Splits and checks `sql`. Sections are applied by position, so the number written in each marker must
/// agree with it, and with the section's own `PRAGMA user_version`; otherwise a marker typo, a duplicate
/// number or a section pasted in the middle would silently apply under the wrong version.
///
/// - Every comment line starting with `@migration` must be a marker: `-- @migration <n>`, then end of line, a space,
///   `:` or `：`.
/// - Marker `n` sits at position `n - 1` (the part before the first marker is version 1).
/// - Each section sets `PRAGMA user_version = <its version>` exactly once.
pub(super) fn parse(sql: &'static str) -> Result<Vec<Migration>, String> {
    for (no, line) in sql.lines().enumerate() {
        let looks_like_marker = line
            .trim_start_matches(|c: char| c == '-' || c.is_whitespace())
            .to_ascii_lowercase()
            .starts_with("@migration");
        if looks_like_marker && marker_number(line).is_none() {
            return Err(format!(
                "schema.sql line {}: malformed migration marker {line:?}",
                no + 1
            ));
        }
    }
    let mut out = Vec::new();
    for (i, part) in split(sql).into_iter().enumerate() {
        let version = u32::try_from(i + 1).map_err(|e| e.to_string())?;
        if i > 0 {
            let line = part.trim_start_matches('\n').lines().next().unwrap_or("");
            let n = marker_number(line)
                .ok_or_else(|| format!("migration section {version}: bad marker {line:?}"))?;
            if n != version {
                return Err(format!(
                    "migration marker says {n} but it is section {version}: numbers follow position, \
                     append new sections at the end and do not reuse a number"
                ));
            }
        }
        let pragmas: Vec<u32> = part
            .lines()
            .filter_map(|l| {
                let l = l.trim().strip_prefix("PRAGMA user_version")?;
                let l = l.trim_start().strip_prefix('=')?;
                l.trim().trim_end_matches(';').trim().parse().ok()
            })
            .collect();
        if pragmas != [version] {
            return Err(format!(
                "migration section {version} sets user_version {pragmas:?}; it must set exactly {version}"
            ));
        }
        out.push(Migration { version, sql: part });
    }
    Ok(out)
}

/// `Some(n)` when `line` is exactly a marker line for migration `n`.
fn marker_number(line: &str) -> Option<u32> {
    let rest = line.strip_prefix(MARKER.trim_start_matches('\n'))?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (num, tail) = rest.split_at(digits);
    let tail_ok = tail.is_empty() || tail.starts_with([' ', ':', '：']);
    if num.is_empty() || num.starts_with('0') || !tail_ok {
        return None;
    }
    num.parse().ok()
}

const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);

pub(super) fn configure_writer(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let mode = set_wal(conn)?;
    if !mode.eq_ignore_ascii_case("wal") {
        tracing::warn!(%mode, "ut.db did not switch to WAL");
    }
    conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = OFF;")?;
    Ok(())
}

/// Switching a fresh file to WAL needs an exclusive lock and SQLite answers `SQLITE_BUSY` at once (no busy
/// handler) when another process is opening the same file at that moment; retry within the busy timeout.
fn set_wal(conn: &Connection) -> Result<String, StoreError> {
    let deadline = std::time::Instant::now() + BUSY_TIMEOUT;
    loop {
        match conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)) {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => return Ok(other?),
        }
    }
}

pub(super) fn configure_reader(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = OFF;")?;
    Ok(())
}

pub(super) fn user_version(conn: &Connection) -> rusqlite::Result<u32> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

pub(super) fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let sections = parse(SCHEMA_SQL).map_err(StoreError::BadMigration)?;
    debug_assert_eq!(sections.len(), SCHEMA_VERSION as usize);
    // One section per IMMEDIATE transaction, and the version is read inside it: a second process opening
    // the same file waits on the write lock, then sees the version the first one committed instead of
    // re-running a section it read as pending before the lock.
    loop {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found = user_version(&tx)?;
        if found > SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        let Some(m) = sections.get(found as usize) else {
            return Ok(());
        };
        tx.execute_batch(m.sql)?;
        // The DDL sets user_version itself (checked by `parse`); set it again so it cannot loop.
        tx.execute_batch(&format!("PRAGMA user_version = {}", m.version))?;
        tx.commit()?;
        tracing::info!(version = m.version, "ut.db migrated");
    }
}
