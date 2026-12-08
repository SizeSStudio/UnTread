//! The single writer thread (G2).

use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread::JoinHandle;

use rusqlite::{Connection, Transaction, TransactionBehavior};
use tokio::sync::{mpsc, watch};
use ut_protocol::api::types::Seq;
use ut_protocol::api::views::EntityKind;

use super::{ChangeOp, StoreError, entity_str, now_ms};

pub(super) type Job = Box<dyn FnOnce(&mut Connection, &watch::Sender<Seq>) + Send>;

pub(super) fn spawn(
    mut conn: Connection,
    mut jobs: mpsc::Receiver<Job>,
    seq: watch::Sender<Seq>,
) -> Result<JoinHandle<()>, StoreError> {
    let handle = std::thread::Builder::new()
        .name("ut-db-writer".into())
        .spawn(move || {
            while let Some(job) = jobs.blocking_recv() {
                job(&mut conn, &seq);
            }
        })?;
    Ok(handle)
}

pub(super) fn max_seq(conn: &Connection) -> rusqlite::Result<Seq> {
    conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
        r.get(0)
    })
}

/// One write transaction. Derefs to the connection, so callers use the plain `rusqlite` API
/// (`execute`, `prepare_cached`, `query_row` …) plus the helpers below.
pub struct WriteTx<'c> {
    tx: Transaction<'c>,
    now: i64,
}

impl WriteTx<'_> {
    /// Timestamp taken when the transaction began; use it for every `*_at` column in this write so one
    /// logical change carries one time.
    pub fn now(&self) -> i64 {
        self.now
    }

    /// Explicit `change_log` entry for entities without a trigger (`project`, `device`, `node`, `waiting`,
    /// `seat` side tables — schema.md「change_log 覆盖」). Returns the new `seq`.
    pub fn emit(&self, entity: EntityKind, id: &str, op: ChangeOp) -> rusqlite::Result<Seq> {
        self.tx
            .prepare_cached("INSERT INTO change_log(ts, entity, ref, op) VALUES (?1, ?2, ?3, ?4)")?
            .execute(rusqlite::params![
                self.now,
                entity_str(entity),
                id,
                op.as_str()
            ])?;
        Ok(self.tx.last_insert_rowid())
    }
}

impl<'c> Deref for WriteTx<'c> {
    type Target = Transaction<'c>;
    fn deref(&self) -> &Self::Target {
        &self.tx
    }
}

pub(super) fn run_tx<T, E, F>(conn: &mut Connection, seq: &watch::Sender<Seq>, f: F) -> Result<T, E>
where
    F: FnOnce(&WriteTx<'_>) -> Result<T, E>,
    E: From<StoreError>,
{
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(StoreError::from)?;
    let w = WriteTx { tx, now: now_ms() };
    // A panicking closure must not take the writer thread (and so the whole hub's writes) down with it.
    match catch_unwind(AssertUnwindSafe(|| f(&w))) {
        Ok(Ok(value)) => {
            let newest = max_seq(&w.tx).map_err(StoreError::from)?;
            w.tx.commit().map_err(StoreError::from)?;
            seq.send_if_modified(|cur| {
                let changed = *cur != newest;
                *cur = newest;
                changed
            });
            Ok(value)
        }
        // Dropping the transaction rolls it back.
        Ok(Err(e)) => Err(e),
        Err(_) => Err(StoreError::Panicked.into()),
    }
}
