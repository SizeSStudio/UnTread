//! `ut.db` for source sync: inside the hub every write goes through the one writer ([`Store`]); the
//! `ut` CLI (`ut sources sync`) opens the existing file directly and never migrates or creates it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use super::SourceError;
use crate::store::{Store, now_ms};

const BUSY: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub enum HubDb {
    /// The running hub's store.
    Store(Store),
    /// An existing `ut.db` opened per call (CLI; WAL lets it run beside a live hub).
    Path(PathBuf),
}

impl HubDb {
    /// `ut.db` under `home` when it exists.
    pub fn existing(home: &Path) -> Option<Self> {
        let p = home.join("ut.db");
        p.is_file().then_some(Self::Path(p))
    }

    /// Blocking: call from `spawn_blocking` or a plain thread.
    pub fn read<T>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, SourceError> {
        match self {
            Self::Store(s) => s.read_blocking(|c| f(c).map_err(SourceError::from)),
            Self::Path(p) => {
                let c = Connection::open_with_flags(
                    p,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                c.busy_timeout(BUSY)?;
                Ok(f(&c)?)
            }
        }
    }

    /// One `BEGIN IMMEDIATE` transaction; `f` gets the connection and the write's timestamp (ms).
    /// Blocking: call from `spawn_blocking` or a plain thread, never from async code.
    pub fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection, i64) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, SourceError> {
        match self {
            Self::Store(s) => s.write_blocking(move |tx| {
                let now = tx.now();
                f(tx, now).map_err(SourceError::from)
            }),
            Self::Path(p) => {
                let mut c = Connection::open_with_flags(
                    p,
                    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                c.busy_timeout(BUSY)?;
                let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let v = f(&tx, now_ms())?;
                tx.commit()?;
                Ok(v)
            }
        }
    }
}
