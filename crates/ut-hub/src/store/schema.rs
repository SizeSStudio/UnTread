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

/// The file split at each marker; a section keeps its marker line, so it still starts with a comment.
pub(super) fn migrations() -> Vec<&'static str> {
    let mut cuts: Vec<usize> = SCHEMA_SQL.match_indices(MARKER).map(|(i, _)| i).collect();
    cuts.push(SCHEMA_SQL.len());
    let mut from = 0;
    cuts.into_iter()
        .map(|to| {
            let part = &SCHEMA_SQL[from..to];
            from = to;
            part
        })
        .collect()
}

const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);

pub(super) fn configure_writer(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        tracing::warn!(%mode, "ut.db did not switch to WAL");
    }
    conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = OFF;")?;
    Ok(())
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
    let found = user_version(conn)?;
    if found > SCHEMA_VERSION {
        return Err(StoreError::SchemaTooNew {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    for (i, sql) in migrations().into_iter().enumerate().skip(found as usize) {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(sql)?;
        // The DDL sets user_version itself; set it again so a migration file that forgets cannot loop.
        tx.execute_batch(&format!("PRAGMA user_version = {}", i + 1))?;
        tx.commit()?;
        tracing::info!(version = i + 1, "ut.db migrated");
    }
    Ok(())
}
