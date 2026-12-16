//! Read-only connection pool (G2: `query_only = ON`).

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::sync::{Condvar, Mutex, PoisonError};

use rusqlite::{Connection, OpenFlags};

use super::StoreError;
use super::schema::configure_reader;

pub(super) struct ReadPool {
    idle: Mutex<Vec<Connection>>,
    ready: Condvar,
}

impl ReadPool {
    pub(super) fn open(path: &Path, n: usize) -> Result<Self, StoreError> {
        let mut conns = Vec::with_capacity(n);
        for _ in 0..n {
            // WAL readers may need to create the -shm mapping before the first checkpoint. Keep the
            // OS handle writable and enforce read-only semantics with SQLite's query_only pragma.
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_URI,
            )?;
            configure_reader(&conn)?;
            conns.push(conn);
        }
        Ok(Self {
            idle: Mutex::new(conns),
            ready: Condvar::new(),
        })
    }

    /// Checks out a connection (waiting if all are busy), runs `f` in a deferred transaction, returns it.
    pub(super) fn with<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&Connection) -> Result<T, E>,
        E: From<StoreError>,
    {
        let conn = {
            let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(c) = idle.pop() {
                    break c;
                }
                idle = self
                    .ready
                    .wait(idle)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let out = catch_unwind(AssertUnwindSafe(|| -> Result<T, E> {
            let tx = conn.unchecked_transaction().map_err(StoreError::from)?;
            let value = f(&tx)?;
            // Read-only: finishing vs rolling back is the same; commit just ends the snapshot.
            tx.commit().map_err(StoreError::from)?;
            Ok(value)
        }));
        self.idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(conn);
        self.ready.notify_one();
        match out {
            Ok(r) => r,
            Err(panic) => resume_unwind(panic),
        }
    }
}
