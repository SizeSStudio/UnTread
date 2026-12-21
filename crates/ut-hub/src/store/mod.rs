//! `ut.db` storage (12 §7.2 G2; DDL in `docs/tech/v030/schema.sql`).
//!
//! - One writer thread owns the only read-write connection. Every write is a closure sent over an `mpsc`
//!   channel and run inside an explicit `BEGIN IMMEDIATE`, so `change_log.seq` order is commit order and
//!   no two writers ever race for the lock (`SQLITE_BUSY` cannot happen between our own writes).
//! - N read connections with `query_only = ON`; each read runs in its own deferred transaction, so a
//!   multi-query read (e.g. `Bootstrap`) sees one consistent snapshot.
//! - After each commit the writer publishes the newest `change_log.seq` on a `watch` channel; the event
//!   stream wakes from that instead of polling the database.

mod readers;
mod schema;
mod writer;

pub mod fts;
pub mod ids;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

pub use rusqlite;
pub use schema::SCHEMA_VERSION;
pub use writer::WriteTx;

/// Monotonic `change_log.seq`.
pub type Seq = i64;

/// Entity kind recorded in `change_log.entity` (`snake_case` wire-compatible with `ut.db`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Thread,
    Run,
    Input,
    Item,
    Approval,
    Outbox,
    Task,
    Project,
    Waiting,
    Device,
    Node,
    Seat,
}

use readers::ReadPool;
use writer::Job;

/// Opening options. Defaults suit the hub; tests may shrink them.
#[derive(Debug, Clone)]
pub struct StoreOptions {
    /// Read-only connections in the pool.
    pub readers: usize,
    /// Queued write jobs before `write().await` applies backpressure.
    pub queue: usize,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            readers: 4,
            queue: 256,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The writer thread is gone (store dropped or shutting down).
    #[error("store closed")]
    Closed,
    /// A write or read closure panicked; its transaction was rolled back and the store keeps running.
    #[error("store job panicked")]
    Panicked,
    /// The file was written by a newer `ut-hub` (only-add schema: we never downgrade).
    #[error("ut.db user_version {found} is newer than this build ({supported})")]
    SchemaTooNew { found: u32, supported: u32 },
    /// Bundled SQLite is older than the features the DDL needs (`unixepoch('subsec')`, trigram).
    #[error("sqlite {0} is too old (need >= 3.42)")]
    SqliteTooOld(String),
    /// `schema.sql`'s migration sections are mis-numbered or malformed (a build bug: refuse to open).
    #[error("schema.sql migrations: {0}")]
    BadMigration(String),
}

/// `change_log.op`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOp {
    Upsert,
    Delete,
}

impl ChangeOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Delete => "delete",
        }
    }
}

/// `EntityKind` as stored in `change_log.entity` (its serde name), so new protocol variants need no edit here.
pub fn entity_str(kind: EntityKind) -> String {
    match serde_json::to_value(kind) {
        Ok(serde_json::Value::String(s)) => s,
        // EntityKind is a unit-only enum; anything else is a protocol bug worth surfacing loudly in tests.
        other => panic!("EntityKind serialized to non-string {other:?}"),
    }
}

/// Wall clock in milliseconds (the unit of every time column).
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Cheap to clone; all clones share one writer thread and one read pool.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    // Option so Drop can close the channel before joining the writer.
    jobs: Option<mpsc::Sender<Job>>,
    seq: watch::Receiver<Seq>,
    readers: Arc<ReadPool>,
    writer: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (creating if needed) `ut.db` at `path`, applies pending migrations, and starts the writer.
    pub fn open(path: impl AsRef<Path>, opts: StoreOptions) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        if rusqlite::version_number() < 3_042_000 {
            return Err(StoreError::SqliteTooOld(rusqlite::version().to_owned()));
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        restrict_db_files(&path)?;
        let mut conn = Connection::open(&path)?;
        schema::configure_writer(&conn)?;
        schema::migrate(&mut conn)?;
        let max_seq = writer::max_seq(&conn)?;

        // Readers open after the writer so the WAL and -shm files already exist.
        let readers = Arc::new(ReadPool::open(&path, opts.readers.max(1))?);
        let (seq_tx, seq_rx) = watch::channel(max_seq);
        let (jobs_tx, jobs_rx) = mpsc::channel(opts.queue.max(1));
        let handle = writer::spawn(conn, jobs_rx, seq_tx)?;

        Ok(Self {
            inner: Arc::new(Inner {
                path,
                jobs: Some(jobs_tx),
                seq: seq_rx,
                readers,
                writer: Some(handle),
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction on the writer thread. `Ok` commits, `Err` or a panic
    /// rolls back. Keep closures short and free of I/O other than SQLite: every write in the hub queues
    /// behind them.
    pub async fn write<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&WriteTx<'_>) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<StoreError> + Send + 'static,
    {
        let (job, rx) = Self::job(f);
        self.sender()?
            .send(job)
            .await
            .map_err(|_| StoreError::Closed)?;
        rx.await.map_err(|_| StoreError::Closed)?
    }

    /// Blocking twin of [`Store::write`] for plain threads and `spawn_blocking`. Must not be called from
    /// inside an async task (it parks the thread).
    pub fn write_blocking<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&WriteTx<'_>) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<StoreError> + Send + 'static,
    {
        let (job, rx) = Self::job(f);
        self.sender()?
            .blocking_send(job)
            .map_err(|_| StoreError::Closed)?;
        rx.blocking_recv().map_err(|_| StoreError::Closed)?
    }

    /// Runs `f` on a pooled read-only connection inside one deferred transaction (consistent snapshot).
    pub async fn read<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&Connection) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<StoreError> + Send + 'static,
    {
        let pool = self.inner.readers.clone();
        tokio::task::spawn_blocking(move || pool.with(f))
            .await
            .map_err(|_| StoreError::Panicked)?
    }

    /// Blocking twin of [`Store::read`].
    pub fn read_blocking<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&Connection) -> Result<T, E>,
        E: From<StoreError>,
    {
        self.inner.readers.with(f)
    }

    /// Newest committed `change_log.seq`; changes after every commit that wrote to `change_log`.
    pub fn subscribe_seq(&self) -> watch::Receiver<Seq> {
        self.inner.seq.clone()
    }

    pub fn current_seq(&self) -> Seq {
        *self.inner.seq.borrow()
    }

    fn sender(&self) -> Result<&mpsc::Sender<Job>, StoreError> {
        self.inner.jobs.as_ref().ok_or(StoreError::Closed)
    }

    fn job<T, E, F>(f: F) -> (Job, oneshot::Receiver<Result<T, E>>)
    where
        F: FnOnce(&WriteTx<'_>) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<StoreError> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |conn, seq| {
            let _ = tx.send(writer::run_tx(conn, seq, f));
        });
        (job, rx)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(handle) = self.writer.take() {
            // The last clone can be dropped by a job running on the writer itself; joining there would deadlock.
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests;

/// `ut.db` holds message text: 0600 whatever the umask. The file is created empty with that mode before
/// SQLite opens it (an empty file is an empty database), and SQLite gives `-wal`/`-shm` the database
/// file's mode. Existing files from an older start are tightened too.
#[cfg(unix)]
fn restrict_db_files(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let p = Path::new(&name);
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_file() && m.permissions().mode() & 0o077 != 0 => {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_db_files(_path: &Path) -> std::io::Result<()> {
    Ok(())
}
