//! `agent-home` git repository backed by pure-Rust `gix` (12 §1, §4.3, §7.1).
//!
//! Git is the source of truth; the working tree and `ut.db` are derived (review #16). Every write
//! runs inside one `ut.db` write transaction (※ round 3 new finding 5):
//! 1. the caller's guard (run still live, seat epoch unchanged) — refused means nothing is committed;
//! 2. the path is validated (case variants, case collisions — macOS folds case —, a path that is an
//!    existing directory or under an existing file, N6);
//! 3. ※ new finding 4: if the file on disk differs from `HEAD`, that version is committed first
//!    (「保存 owner 未提交的改动」), so an owner's hand edit is never lost;
//! 4. the write's commit object, then a journal entry (`.git/ut-write.journal`: path, parent, new
//!    commit, state), then `HEAD` moves;
//! 5. the file is replaced atomically and only its `.git/index` entry is updated (round 3 #10:
//!    whatever the owner staged elsewhere stays staged; the index is derived, so failing to write it
//!    is a warning);
//! 6. `memory_docs` / `memory_fts` and `kv['memory.head']` are updated, the transaction commits and
//!    the journal entry is removed.
//!
//! A failure after `HEAD` moved is undone from the journal entry. A crash leaves the entry behind;
//! [`MemoryRepo::reconcile`] (run by [`MemoryRepo::open`]) rolls it forward if `kv` names the new
//! commit (the transaction landed) and back otherwise. Without a journal entry, a `kv` behind `HEAD`
//! only means the owner committed by hand: the `ut.db` index is rebuilt and missing files restored,
//! existing files never overwritten. Nothing in reconcile fails the start (round 3 #9).
//! A lock file (`.git/ut-write.lock`, `flock`) keeps a second hub process from writing the same repo.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gix::objs::tree::EntryKind;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, watch};
use ut_protocol::node::ManagedRules;

use super::rules::{LONG_TERM_RULES_PATH, RulesError, build_managed_rules};
use crate::mcp::policy::{
    fold_path, is_birth_profile_path, memory_visibility, normalize_rel_path, scoped_summary,
};
use crate::mcp::redact::SecretRegistry;
use crate::store::WriteTx;
use crate::store::{Store, StoreError, fts};

const GIT_AUTHOR_NAME: &str = "UnTread";
const GIT_AUTHOR_EMAIL: &str = "ut@localhost";
/// `kv` key holding the commit `memory_docs` / `memory_fts` were built from.
const KV_MEMORY_HEAD: &str = "memory.head";
const LOCK_FILE: &str = "ut-write.lock";
/// The write in flight (see [`Journal`]).
const JOURNAL_FILE: &str = "ut-write.journal";
const UNBORN: &str = "unborn";
/// Blobs larger than this are skipped from the `memory_docs` / `memory_fts` text index so large
/// files committed by hand never bloat SQLite FTS5 or memory (aligned with G3's 1 MiB threshold).
pub(crate) const MAX_INDEX_BLOB_BYTES: usize = 1024 * 1024;

/// Errors from `agent-home` git operations, validation, or index updates.
#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("invalid memory path: must be relative inside agent-home")]
    InvalidPath,
    #[error("path differs only in letter case from existing `{0}`; use that spelling")]
    CaseCollision(String),
    #[error("`{0}` is an existing directory; write a file inside it")]
    PathIsDirectory(String),
    #[error("`{0}` is an existing file, so it cannot be a directory")]
    ParentIsFile(String),
    /// The caller's guard refused inside the indexing transaction; the commit was rolled back.
    #[error("refused: {0}")]
    Refused(String),
    #[error(
        "conflict: `{0}` changed or already exists. Re-read it and merge using expected_content_hash before retrying"
    )]
    Conflict(String),
    #[error("agent-home is locked by another hub process")]
    Locked,
    #[error("rules validation failed: {0}")]
    Rules(#[from] RulesError),
    #[error("git: {0}")]
    Git(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("task join: {0}")]
    Join(String),
    /// Test hook: the process "died" at a [`Crash`] point; nothing was cleaned up.
    #[cfg(test)]
    #[error("simulated crash")]
    SimulatedCrash,
}

/// Where a test makes the next write "crash" (see [`MemoryRepo::crash_next_write`]).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Crash {
    /// After `HEAD` moved and the file was written, before `ut.db` indexed the commit.
    BeforeIndex,
    /// After `ut.db` indexed the commit, before the journal was removed.
    AfterIndex,
}

impl From<rusqlite::Error> for MemoryError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}

/// Visibility bucket stored in `memory_docs.visibility` (`schema.sql`); decided by
/// [`memory_visibility`] (※ review #5: only `work/`, `projects/`, `rules.md` are `work`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryVisibility {
    Owner,
    Personal,
    Work,
}

impl MemoryVisibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Personal => "personal",
            Self::Work => "work",
        }
    }

    pub fn for_path(rel_path: &str) -> Self {
        match memory_visibility(rel_path) {
            "work" => Self::Work,
            "personal" => Self::Personal,
            _ => Self::Owner,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WritePageResult {
    pub path: String,
    pub commit_sha: String,
    pub content_hash: String,
    pub bytes: usize,
    pub visibility: MemoryVisibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryPage {
    pub path: String,
    pub title: String,
    pub visibility: MemoryVisibility,
    pub bytes: usize,
    pub content: String,
}

/// One entry of a listing. Never carries body text: only the title, size and the explicit
/// `ut_summary:` field the owner wrote ([`scoped_summary`]; none for birth/profile files, review #3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryListItem {
    pub path: String,
    pub title: String,
    pub visibility: MemoryVisibility,
    pub bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySearchHit {
    pub path: String,
    pub title: String,
    pub visibility: String,
    pub snippet: String,
    /// The commit whose indexed body produced this hit.
    pub revision: String,
    pub content_hash: String,
    /// The on-disk bytes differ, are missing or could not be verified.
    pub dirty: bool,
    pub snippet_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySearchCoverage {
    pub status: String,
    pub reasons: Vec<String>,
    pub returned: usize,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySearchResult {
    pub hits: Vec<MemorySearchHit>,
    pub coverage: MemorySearchCoverage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitSummary {
    pub sha: String,
    pub summary: String,
    pub time_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfProfileDoc {
    pub path: String,
    pub raw_yaml: String,
    pub parsed: serde_json::Value,
    pub history: Vec<CommitSummary>,
}

/// Runs inside the `ut.db` transaction that indexes a write. An `Err` rolls the commit back
/// (round 2 N10: the run must still be live and its seat epoch unchanged when the write lands).
pub type WriteGuard = Box<dyn FnOnce(&WriteTx<'_>) -> Result<(), String> + Send>;

/// Hash the exact file bytes, including line endings. The normalized node rules hash has a
/// different purpose and cannot detect whitespace-only owner edits.
pub(crate) fn content_hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) enum WriteBase {
    /// For trusted internal replacements only. MCP and read-modify-write paths always use `Match`.
    Unconditional,
    Match(Option<String>),
}

impl WriteBase {
    fn from_content(expected: Option<&str>) -> Self {
        Self::Match(expected.map(|s| content_hash(s.as_bytes())))
    }

    fn check(&self, rel: &str, disk: Option<&[u8]>, tracked: bool) -> Result<(), MemoryError> {
        let matches = match self {
            Self::Unconditional => true,
            Self::Match(None) => disk.is_none() && !tracked,
            Self::Match(Some(hash)) => disk.is_some_and(|bytes| content_hash(bytes) == *hash),
        };
        if !matches {
            return Err(MemoryError::Conflict(rel.to_owned()));
        }
        Ok(())
    }
}

/// Manages the `agent-home` git repository and its SQLite FTS5 mirror.
#[derive(Clone)]
pub struct MemoryRepo {
    root: PathBuf,
    store: Store,
    secrets: Arc<SecretRegistry>,
    write_lock: Arc<Mutex<()>>,
    /// Held for the repo's lifetime; dropping the last clone releases the `flock`.
    _process_lock: Arc<fs::File>,
    /// "Rules changed" signal for `NodeCmd::RulesSync` (review #15). The node side subscribes in
    /// the cross-package PR.
    rules_tx: Arc<watch::Sender<Option<ManagedRules>>>,
    #[cfg(test)]
    crash: Arc<std::sync::Mutex<Option<Crash>>>,
}

impl std::fmt::Debug for MemoryRepo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryRepo")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl MemoryRepo {
    /// Opens (or `gix::init`s) the repo, takes the cross-process write lock, and reconciles
    /// `ut.db` with `HEAD`. Use this at hub start.
    pub async fn open(
        root: impl Into<PathBuf>,
        store: Store,
        secrets: Arc<SecretRegistry>,
    ) -> Result<Self, MemoryError> {
        let repo = Self::open_or_init(root, store, secrets)?;
        // ※ Round 3 #9: `ut.db` and `.git/index` are derived; a reconcile problem is a warning, the
        // hub still starts (git keeps everything; the next start tries again).
        if let Err(e) = repo.reconcile().await {
            tracing::warn!(error = %e, "agent-home: reconcile at start failed; continuing");
        }
        Ok(repo)
    }

    /// Opens or initializes the repo and takes the write lock, without reconciling.
    pub fn open_or_init(
        root: impl Into<PathBuf>,
        store: Store,
        secrets: Arc<SecretRegistry>,
    ) -> Result<Self, MemoryError> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        if !root.join(".git").exists() {
            gix::init(&root).map_err(|e| MemoryError::Git(format!("init failed: {e}")))?;
        } else {
            gix::open(&root).map_err(|e| MemoryError::Git(format!("open failed: {e}")))?;
        }
        // Round 4 #1: production `ut` accounts may have no global `~/.gitconfig`, which makes
        // `move_head` fail when gix writes a reflog entry. Seed local `[user]` if absent.
        ensure_local_committer(&root)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(".git").join(LOCK_FILE))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => MemoryError::Locked,
            fs::TryLockError::Error(e) => MemoryError::Io(e),
        })?;
        let (rules_tx, _) = watch::channel(None);
        Ok(Self {
            root,
            store,
            secrets,
            write_lock: Arc::new(Mutex::new(())),
            _process_lock: Arc::new(lock),
            rules_tx: Arc::new(rules_tx),
            #[cfg(test)]
            crash: Arc::default(),
        })
    }

    /// Test hook: the next write stops at `at` as if the process died there.
    #[cfg(test)]
    pub(crate) fn crash_next_write(&self, at: Crash) {
        if let Ok(mut c) = self.crash.lock() {
            *c = Some(at);
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Latest rules after each successful `rules.md` write (`None` until the first one).
    pub fn subscribe_rules(&self) -> watch::Receiver<Option<ManagedRules>> {
        self.rules_tx.subscribe()
    }

    /// Writes `content` to `rel_path`: commit, then disk, then `ut.db` (see module docs).
    pub async fn write_page(
        &self,
        raw_path: &str,
        content: &str,
        commit_message: &str,
    ) -> Result<WritePageResult, MemoryError> {
        self.write_page_guarded(raw_path, content, commit_message, None)
            .await
    }

    /// [`Self::write_page`] with a `guard` checked first, inside the same `ut.db` write transaction
    /// that commits and indexes the write (※ round 3 new finding 5): if the guard refuses, nothing
    /// is committed. If anything after the commit fails, the journal entry undoes it.
    pub async fn write_page_guarded(
        &self,
        raw_path: &str,
        content: &str,
        commit_message: &str,
        guard: Option<WriteGuard>,
    ) -> Result<WritePageResult, MemoryError> {
        self.write_with_base(
            raw_path,
            content,
            commit_message,
            WriteBase::Unconditional,
            guard,
        )
        .await
    }

    pub(super) async fn write_page_if_unchanged(
        &self,
        path: &str,
        content: &str,
        msg: &str,
        expected: Option<&str>,
    ) -> Result<WritePageResult, MemoryError> {
        self.write_with_base(path, content, msg, WriteBase::from_content(expected), None)
            .await
    }

    pub(crate) async fn write_with_base(
        &self,
        raw_path: &str,
        content: &str,
        commit_message: &str,
        base: WriteBase,
        guard: Option<WriteGuard>,
    ) -> Result<WritePageResult, MemoryError> {
        let _lock = self.write_lock.lock().await;
        self.write_locked(raw_path, content, commit_message, base, guard)
            .await
    }

    async fn write_locked(
        &self,
        raw_path: &str,
        content: &str,
        commit_message: &str,
        base: WriteBase,
        guard: Option<WriteGuard>,
    ) -> Result<WritePageResult, MemoryError> {
        let rel = normalize_rel_path(raw_path).ok_or(MemoryError::InvalidPath)?;
        let msg = if commit_message.trim().is_empty() {
            format!("memory: update {rel}")
        } else {
            commit_message.trim().to_owned()
        };

        let visibility = MemoryVisibility::for_path(&rel);
        let bytes = content.len();
        let doc = IndexedDoc {
            path: rel.clone(),
            visibility,
            title: extract_title(&rel, content),
            body: content.to_owned(),
        };
        let root = self.root.clone();
        let rel_clone = rel.clone();
        let content_owned = content.to_owned();
        // The journal of a commit that made it into `HEAD`, for clean-up if the transaction fails.
        let staged: Arc<std::sync::Mutex<Option<Journal>>> = Arc::default();
        let slot = Arc::clone(&staged);
        #[cfg(test)]
        let crash = self.crash.lock().ok().and_then(|mut c| c.take());
        // Git work runs on the store's writer thread, inside the transaction, so the guard's view
        // (run live, epoch unchanged) holds until the commit is indexed. Memory writes are rare.
        let indexed = self
            .store
            .write(move |tx| {
                let journal = commit_and_place(&root, &rel_clone, &content_owned, &msg, &base, || {
                    if let Some(check) = guard {
                        check(tx).map_err(MemoryError::Refused)?;
                    }
                    Ok(())
                })?;
                if let Ok(mut s) = slot.lock() {
                    *s = Some(journal.clone());
                }
                #[cfg(test)]
                if crash == Some(Crash::BeforeIndex) {
                    return Err(MemoryError::SimulatedCrash);
                }
                // Round 4 #4 & follow-up: if the owner committed by hand while the hub was
                // running, `kv['memory.head']` lags behind `journal.parent`. Never silently jump
                // `kv['memory.head']` to `journal.new` (which would leave the owner's commit
                // permanently unindexed); apply an incremental tree diff from `prev_indexed` to
                // `journal.new` (falling back to a full rebuild only if `prev_indexed` is missing
                // or unreachable), skipping binary and oversized blobs.
                let prev_indexed = read_indexed_head(tx)?;
                let head_matched = match (prev_indexed.as_deref(), journal.parent.as_deref()) {
                    (None, None) | (Some(UNBORN), None) => true,
                    (Some(indexed), Some(parent)) => indexed == parent,
                    _ => false,
                };
                if head_matched {
                    if indexable_text(doc.body.as_bytes()).is_some() {
                        upsert_doc(tx, &doc, &journal.new)?;
                    } else {
                        delete_doc(tx, &doc.path)?;
                    }
                } else {
                    tracing::info!(
                        indexed = ?prev_indexed,
                        parent = ?journal.parent,
                        new = %journal.new,
                        "agent-home: HEAD moved outside hub; syncing index incrementally from tree diff"
                    );
                    let sync = plan_tree_sync(&root, prev_indexed.as_deref(), &journal.new)?;
                    apply_tree_sync(tx, &sync, &journal.new)?;
                }
                set_indexed_head(tx, &journal.new)?;
                Ok::<_, MemoryError>(journal)
            })
            .await;

        let journal = match indexed {
            Ok(journal) => journal,
            #[cfg(test)]
            Err(MemoryError::SimulatedCrash) => return Err(MemoryError::SimulatedCrash),
            Err(e) => {
                let Some(journal) = staged.lock().ok().and_then(|mut s| s.take()) else {
                    return Err(e);
                };
                // A commit error can still have committed: then the write stands.
                let landed = self.indexed_head().await.ok().flatten().as_deref()
                    == Some(journal.new.as_str());
                let root = self.root.clone();
                let j = journal.clone();
                tokio::task::spawn_blocking(move || settle_journal(&root, &j, landed))
                    .await
                    .map_err(|e| MemoryError::Join(e.to_string()))?;
                if !landed {
                    return Err(e);
                }
                journal
            }
        };
        #[cfg(test)]
        if crash == Some(Crash::AfterIndex) {
            return Ok(WritePageResult {
                path: rel,
                commit_sha: journal.new,
                content_hash: content_hash(content.as_bytes()),
                bytes,
                visibility,
            });
        }
        if let Err(e) = remove_journal(&self.root) {
            // Harmless: at start `kv` names this commit, so the journal is rolled forward (a no-op).
            tracing::warn!(path = %rel, error = %e, "agent-home: cannot remove the write journal");
        }

        Ok(WritePageResult {
            path: rel,
            commit_sha: journal.new,
            content_hash: content_hash(content.as_bytes()),
            bytes,
            visibility,
        })
    }

    /// Reads a page by relative path inside `agent-home`. Returns `Ok(None)` if it does not exist.
    pub async fn read_page(&self, raw_path: &str) -> Result<Option<MemoryPage>, MemoryError> {
        let rel = normalize_rel_path(raw_path).ok_or(MemoryError::InvalidPath)?;
        let full = self.root.join(&rel);
        let content = tokio::task::spawn_blocking(move || match fs::read_to_string(&full) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(MemoryError::Io(e)),
        })
        .await
        .map_err(|e| MemoryError::Join(e.to_string()))??;

        Ok(content.map(|text| MemoryPage {
            title: extract_title(&rel, &text),
            visibility: MemoryVisibility::for_path(&rel),
            bytes: text.len(),
            path: rel,
            content: text,
        }))
    }

    /// Lists files under `prefix` (e.g. `"self"` or `""`) with title, size and explicit summary
    /// field only — never body text, for any caller (review #3).
    pub async fn list_prefix(&self, prefix: &str) -> Result<Vec<MemoryListItem>, MemoryError> {
        let clean_prefix = if prefix.trim().is_empty() || prefix.trim() == "." {
            String::new()
        } else {
            normalize_rel_path(prefix).ok_or(MemoryError::InvalidPath)?
        };
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let start = if clean_prefix.is_empty() {
                root.clone()
            } else {
                root.join(&clean_prefix)
            };
            if !start.exists() {
                return Ok(Vec::new());
            }
            let mut rels = Vec::new();
            collect_files(&root, &start, &mut rels)?;
            rels.sort();
            let mut items = Vec::with_capacity(rels.len());
            for rel in rels {
                let text = fs::read_to_string(root.join(&rel)).unwrap_or_default();
                items.push(MemoryListItem {
                    title: extract_title(&rel, &text),
                    visibility: MemoryVisibility::for_path(&rel),
                    bytes: text.len(),
                    summary: scoped_summary(&rel, &text),
                    path: rel,
                });
            }
            Ok(items)
        })
        .await
        .map_err(|e| MemoryError::Join(e.to_string()))?
    }

    /// Full-text searches `memory_fts` restricted to `visibilities` (trigram + LIKE fallback via G2).
    pub async fn search(
        &self,
        query: &str,
        visibilities: &[&str],
        limit: u32,
    ) -> Result<Vec<MemorySearchHit>, MemoryError> {
        Ok(self
            .search_with_coverage(query, visibilities, limit)
            .await?
            .hits)
    }

    pub async fn search_with_coverage(
        &self,
        query: &str,
        visibilities: &[&str],
        limit: u32,
    ) -> Result<MemorySearchResult, MemoryError> {
        let q = query.to_owned();
        let vis: Vec<String> = visibilities.iter().map(|s| (*s).to_owned()).collect();
        let cap = limit.clamp(1, 50);
        let q_lower = query.to_lowercase();
        let (mut hits, indexed_head, indexed_count, vis) = self
            .store
            .read(move |conn| {
                let refs: Vec<&str> = vis.iter().map(String::as_str).collect();
                let hits = fts::memory_matches(conn, &q, &refs, cap + 1, |row| {
                    let body = row.get_ref(4)?.as_str()?;
                    let (snippet, snippet_truncated) = extract_snippet(body, &q_lower);
                    Ok(MemorySearchHit {
                        path: row.get(0)?,
                        title: row.get(1)?,
                        visibility: row.get(2)?,
                        revision: row.get(3)?,
                        content_hash: content_hash(body.as_bytes()),
                        snippet,
                        snippet_truncated,
                        dirty: false,
                    })
                })?;
                let mut count = 0;
                for bucket in ["work", "owner", "personal"] {
                    if refs.contains(&bucket) {
                        count += conn.query_row(
                            "SELECT count(*) FROM memory_docs WHERE visibility=?1",
                            [bucket],
                            |r| r.get::<_, i64>(0).map(|n| n.max(0) as usize),
                        )?;
                    }
                }
                Ok::<_, StoreError>((hits, read_indexed_head(conn)?, count, vis))
            })
            .await?;
        let mut reasons = Vec::new();
        if !["work", "owner", "personal"]
            .iter()
            .all(|v| visibilities.contains(v))
        {
            reasons.push("scope_restricted".to_owned());
        }
        if hits.len() > cap as usize {
            hits.truncate(cap as usize);
            reasons.push("result_limit".to_owned());
        }
        if hits.iter().any(|h| h.snippet.is_empty()) {
            reasons.push("title_only".to_owned());
        }
        if hits.iter().any(|h| h.snippet_truncated) {
            reasons.push("snippet_truncated".to_owned());
        }
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            for hit in &mut hits {
                hit.dirty = !read_search_file(&root.join(&hit.path))
                    .is_some_and(|bytes| content_hash(&bytes) == hit.content_hash);
            }
            // A dirty page can also contain a new term the index has never seen.
            match scope_in_sync(&root, indexed_head.as_deref(), &vis, indexed_count) {
                Ok(true) if !hits.iter().any(|h| h.dirty) => {}
                Ok(_) => reasons.push("working_tree_changed_since_index".to_owned()),
                Err(_) => reasons.push("index_verification_failed".to_owned()),
            }
            let status = if !reasons.is_empty() {
                "partial"
            } else if hits.is_empty() {
                reasons.push("no_match".to_owned());
                "not_found"
            } else {
                "complete"
            };
            let coverage = MemorySearchCoverage {
                status: status.to_owned(),
                reasons,
                returned: hits.len(),
                limit: cap,
            };
            MemorySearchResult { hits, coverage }
        })
        .await
        .map_err(|e| MemoryError::Join(e.to_string()))
    }

    /// Run at start. First settles an interrupted write from its journal (※ round 3 new finding
    /// 5): rolled forward when `ut.db` indexed its commit (the transaction landed), rolled back
    /// otherwise. Then, if `ut.db` still was not built from `HEAD` (the owner committed by hand),
    /// rebuilds the index from `HEAD`, restoring only files that are missing on disk — an existing
    /// file is never overwritten. Returns whether anything was settled or rebuilt.
    pub async fn reconcile(&self) -> Result<bool, MemoryError> {
        let mut changed = false;
        // Keep HEAD and the indexed base stable through the entire reconciliation.
        let _guard = self.write_lock.lock().await;
        {
            let root = self.root.clone();
            let journal = tokio::task::spawn_blocking(move || read_journal(&root))
                .await
                .map_err(|e| MemoryError::Join(e.to_string()))?;
            if let Some(journal) = journal {
                let landed = self.indexed_head().await?.as_deref() == Some(journal.new.as_str());
                tracing::info!(path = %journal.path, landed, "agent-home: settling an interrupted write");
                let root = self.root.clone();
                tokio::task::spawn_blocking(move || settle_journal(&root, &journal, landed))
                    .await
                    .map_err(|e| MemoryError::Join(e.to_string()))?;
                changed = true;
            }
        }
        let root = self.root.clone();
        let head = tokio::task::spawn_blocking(move || head_sha(&root))
            .await
            .map_err(|e| MemoryError::Join(e.to_string()))??;
        let indexed = self.indexed_head().await?;
        if indexed.as_deref() == Some(head.as_str()) {
            return Ok(changed);
        }
        tracing::info!(indexed = ?indexed, head = %head, "agent-home index out of date; syncing from HEAD");
        let root = self.root.clone();
        let prev = indexed.clone();
        let head_clone = head.clone();
        let sync = tokio::task::spawn_blocking(move || -> Result<TreeSync, MemoryError> {
            restore_missing_from_head(&root)?;
            plan_tree_sync(&root, prev.as_deref(), &head_clone)
        })
        .await
        .map_err(|e| MemoryError::Join(e.to_string()))??;
        self.store
            .write(move |tx| {
                apply_tree_sync(tx, &sync, &head)?;
                set_indexed_head(tx, &head)?;
                Ok::<_, StoreError>(())
            })
            .await?;
        Ok(true)
    }

    async fn indexed_head(&self) -> Result<Option<String>, MemoryError> {
        Ok(self
            .store
            .read(|conn| Ok::<_, StoreError>(read_indexed_head(conn)?))
            .await?)
    }

    /// Rebuilds the `ut.db` index from `HEAD`, restoring only files missing on disk (see
    /// [`Self::reconcile`]).
    pub async fn rebuild_index(&self) -> Result<usize, MemoryError> {
        let _guard = self.write_lock.lock().await;
        let root = self.root.clone();
        let (head, docs) = tokio::task::spawn_blocking(move || restore_from_head(&root))
            .await
            .map_err(|e| MemoryError::Join(e.to_string()))??;

        let count = docs.len();
        self.store
            .write(move |tx| {
                tx.execute("DELETE FROM memory_docs", [])?;
                tx.execute("DELETE FROM memory_fts", [])?;
                for doc in &docs {
                    upsert_doc(tx, doc, &head)?;
                }
                set_indexed_head(tx, &head)?;
                Ok::<_, StoreError>(())
            })
            .await?;
        Ok(count)
    }

    /// Lists up to `limit` most recent commits from `HEAD` using pure-Rust `gix`.
    pub async fn history(&self, limit: usize) -> Result<Vec<CommitSummary>, MemoryError> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || read_history(&root, limit))
            .await
            .map_err(|e| MemoryError::Join(e.to_string()))?
    }

    /// Reads the owner's `self.yaml` (or `self/profile.yaml`) birth info & chart profile plus recent history.
    /// Callers MUST have already enforced `ToolId::SelfProfile` (`Owner + Full`).
    pub async fn read_self_profile(&self) -> Result<Option<SelfProfileDoc>, MemoryError> {
        let candidate = if let Some(p) = self.read_page("self.yaml").await? {
            Some(p)
        } else {
            self.read_page("self/profile.yaml").await?
        };
        let Some(page) = candidate else {
            return Ok(None);
        };
        let parsed: serde_json::Value = serde_yaml_ng::from_str(&page.content)
            .unwrap_or_else(|_| serde_json::Value::String(page.content.clone()));
        let history = self.history(8).await?;
        Ok(Some(SelfProfileDoc {
            path: page.path,
            raw_yaml: page.content,
            parsed,
            history,
        }))
    }

    /// Reads `rules.md` and returns the validated [`ManagedRules`] for `NodeCmd::RulesSync`.
    /// Returns an empty `ManagedRules` if `rules.md` does not exist yet.
    pub async fn read_managed_rules(&self) -> Result<ManagedRules, MemoryError> {
        Ok(self.read_rules_with_hash().await?.0)
    }

    pub(crate) async fn read_rules_with_hash(
        &self,
    ) -> Result<(ManagedRules, Option<String>), MemoryError> {
        let raw = self.read_page(LONG_TERM_RULES_PATH).await?;
        let text = raw.as_ref().map(|p| p.content.as_str());
        Ok((
            build_managed_rules(text.unwrap_or_default(), &self.secrets)?,
            text.map(|s| content_hash(s.as_bytes())),
        ))
    }

    /// Validates `content` (rejects secrets and marker injection), commits `rules.md`, and signals
    /// [`Self::subscribe_rules`] so the hub pushes `NodeCmd::RulesSync` (review #15).
    pub async fn write_long_term_rules(
        &self,
        content: &str,
        commit_message: Option<&str>,
    ) -> Result<(WritePageResult, ManagedRules), MemoryError> {
        self.write_long_term_rules_guarded(content, commit_message, None)
            .await
    }

    /// [`Self::write_long_term_rules`] with a [`WriteGuard`] (see [`Self::write_page_guarded`]).
    pub async fn write_long_term_rules_guarded(
        &self,
        content: &str,
        commit_message: Option<&str>,
        guard: Option<WriteGuard>,
    ) -> Result<(WritePageResult, ManagedRules), MemoryError> {
        self.write_rules_with_base(content, commit_message, WriteBase::Unconditional, guard)
            .await
    }

    /// Compare against the exact previous file text (`None` means create only). The guard runs
    /// after this check, in the same transaction as the Git journal's `memory.head` decision.
    pub async fn write_rules_if_unchanged(
        &self,
        text: &str,
        expected: Option<&str>,
        guard: Option<WriteGuard>,
    ) -> Result<(WritePageResult, ManagedRules), MemoryError> {
        self.write_rules_with_base(text, None, WriteBase::from_content(expected), guard)
            .await
    }

    pub(crate) async fn write_rules_with_base(
        &self,
        content: &str,
        commit_message: Option<&str>,
        base: WriteBase,
        guard: Option<WriteGuard>,
    ) -> Result<(WritePageResult, ManagedRules), MemoryError> {
        // Validate BEFORE touching disk or git so a rejected edit leaves the repo untouched.
        let managed = build_managed_rules(content, &self.secrets)?;
        let msg = commit_message
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("rules: update long-term rules");
        let persisted = if managed.text.is_empty() {
            String::new()
        } else {
            format!("{}\n", managed.text)
        };
        // Keep notification order identical to commit order for concurrent updates.
        let _lock = self.write_lock.lock().await;
        let write_res = self
            .write_locked(LONG_TERM_RULES_PATH, &persisted, msg, base, guard)
            .await?;
        self.rules_tx.send_replace(Some(managed.clone()));
        Ok((write_res, managed))
    }
}

/// A document as indexed into `memory_docs` / `memory_fts`.
struct IndexedDoc {
    path: String,
    visibility: MemoryVisibility,
    title: String,
    body: String,
}

fn delete_doc(tx: &crate::store::WriteTx<'_>, path: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM memory_docs WHERE path = ?1", params![path])?;
    tx.execute("DELETE FROM memory_fts WHERE path = ?1", params![path])?;
    Ok(())
}

fn upsert_doc(
    tx: &crate::store::WriteTx<'_>,
    doc: &IndexedDoc,
    commit_sha: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO memory_docs(path, visibility, title, commit_sha, bytes, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(path) DO UPDATE SET
           visibility = excluded.visibility,
           title = excluded.title,
           commit_sha = excluded.commit_sha,
           bytes = excluded.bytes,
           updated_at = excluded.updated_at",
        params![
            doc.path,
            doc.visibility.as_str(),
            doc.title,
            commit_sha,
            doc.body.len() as i64,
            tx.now()
        ],
    )?;
    tx.execute("DELETE FROM memory_fts WHERE path = ?1", params![doc.path])?;
    tx.execute(
        "INSERT INTO memory_fts(path, title, body) VALUES (?1, ?2, ?3)",
        params![doc.path, doc.title, doc.body],
    )?;
    Ok(())
}

fn read_indexed_head(conn: &rusqlite::Connection) -> rusqlite::Result<Option<String>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value_json FROM kv WHERE key = ?1",
            params![KV_MEMORY_HEAD],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|v| serde_json::from_str(&v).ok()))
}

fn set_indexed_head(tx: &crate::store::WriteTx<'_>, sha: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![
            KV_MEMORY_HEAD,
            serde_json::Value::String(sha.to_owned()).to_string(),
            tx.now()
        ],
    )?;
    Ok(())
}

fn git_err(what: &'static str) -> impl Fn(&dyn std::fmt::Display) -> MemoryError {
    move |e| MemoryError::Git(format!("{what}: {e}"))
}

/// Ensures `agent-home/.git/config` has local `[user] name` and `[user] email` so `gix` reflog
/// writes (`move_head`) work on accounts without a global `~/.gitconfig` (round 4 #1). Existing
/// local values are preserved.
fn ensure_local_committer(root: &Path) -> Result<(), MemoryError> {
    let config_path = root.join(".git").join("config");
    let mut cfg = if config_path.exists() {
        gix::config::File::from_path_no_includes(config_path, gix::config::Source::Local)
            .map_err(|e| git_err("read .git/config")(&e))?
    } else {
        gix::config::File::new(gix::config::file::Metadata::from(
            gix::config::Source::Local,
        ))
    };
    let mut changed = false;
    if cfg.string("user.name").is_none() {
        cfg.set_raw_value("user.name", GIT_AUTHOR_NAME)
            .map_err(|e| git_err("set user.name")(&e))?;
        changed = true;
    }
    if cfg.string("user.email").is_none() {
        cfg.set_raw_value("user.email", GIT_AUTHOR_EMAIL)
            .map_err(|e| git_err("set user.email")(&e))?;
        changed = true;
    }
    if changed {
        atomic_write(root, ".git/config", cfg.to_bstring().as_ref())?;
    }
    Ok(())
}

/// Opens the `agent-home` repo, injecting a fallback committer override if neither local nor
/// global git config provides one (belt-and-suspenders for round 4 #1).
fn open_gix_repo(root: &Path) -> Result<gix::Repository, MemoryError> {
    let repo = gix::open(root).map_err(|e| git_err("open")(&e))?;
    if repo.committer().is_some() {
        return Ok(repo);
    }
    gix::open_opts(
        root,
        gix::open::Options::default().config_overrides([
            format!("user.name={GIT_AUTHOR_NAME}"),
            format!("user.email={GIT_AUTHOR_EMAIL}"),
        ]),
    )
    .map_err(|e| git_err("open with committer override")(&e))
}

fn head_sha(root: &Path) -> Result<String, MemoryError> {
    let repo = open_gix_repo(root)?;
    Ok(repo
        .head_id()
        .map(|id| id.to_hex().to_string())
        .unwrap_or_else(|_| UNBORN.to_owned()))
}

/// Refuses `rel` if it, or one of its parent directories, differs only in case from an existing
/// entry (on a case-folding filesystem they are the same file).
fn check_case_collision(index: &gix::index::File, rel: &str) -> Result<(), MemoryError> {
    let mut seen: HashMap<String, String> = HashMap::new();
    for entry in index.entries() {
        let path = entry.path(index).to_string();
        let mut acc = String::new();
        for seg in path.split('/') {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            seen.entry(fold_path(&acc)).or_insert_with(|| acc.clone());
        }
    }
    let mut acc = String::new();
    for seg in rel.split('/') {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(seg);
        if let Some(existing) = seen.get(&fold_path(&acc))
            && *existing != acc
        {
            return Err(MemoryError::CaseCollision(existing.clone()));
        }
    }
    Ok(())
}

/// Refuses `rel` if it is an existing directory, or if one of its parents is an existing file —
/// in `HEAD` or on disk (N6: the tree editor would swap a whole subtree for a blob, and the next
/// start could not put that on disk).
fn check_path_kind(index: &gix::index::File, root: &Path, rel: &str) -> Result<(), MemoryError> {
    let as_dir = format!("{rel}/");
    for entry in index.entries() {
        let path = entry.path(index).to_string();
        if path.starts_with(&as_dir) {
            return Err(MemoryError::PathIsDirectory(rel.to_owned()));
        }
        if rel.starts_with(&format!("{path}/")) {
            return Err(MemoryError::ParentIsFile(path));
        }
    }
    if root.join(rel).is_dir() {
        return Err(MemoryError::PathIsDirectory(rel.to_owned()));
    }
    let mut acc = PathBuf::new();
    let segs: Vec<&str> = rel.split('/').collect();
    for seg in &segs[..segs.len().saturating_sub(1)] {
        acc.push(seg);
        let on_disk = root.join(&acc);
        if on_disk.exists() && !on_disk.is_dir() {
            return Err(MemoryError::ParentIsFile(
                acc.to_string_lossy().replace('\\', "/"),
            ));
        }
    }
    Ok(())
}

/// The write in flight, on disk at `.git/ut-write.journal` from just before `HEAD` moves until
/// `ut.db` indexed it (※ round 3 new finding 5). Startup settles a leftover entry by whether `kv`
/// names `new` (the indexing transaction landed) — no guessing from `HEAD` and `kv` alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Journal {
    path: String,
    /// `HEAD` before the write; `None` = unborn.
    parent: Option<String>,
    /// Commit that first saved the owner's uncommitted edit of `path` (new finding 4).
    saved: Option<String>,
    new: String,
    state: String,
}

fn journal_path(root: &Path) -> PathBuf {
    root.join(".git").join(JOURNAL_FILE)
}

fn write_journal(root: &Path, j: &Journal) -> Result<(), MemoryError> {
    let bytes = serde_json::to_vec(j).map_err(|e| MemoryError::Git(format!("journal: {e}")))?;
    atomic_write(root, &format!(".git/{JOURNAL_FILE}"), &bytes)
}

fn read_journal(root: &Path) -> Option<Journal> {
    let raw = match fs::read(journal_path(root)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(error = %e, "agent-home: cannot read the write journal; ignoring it");
            return None;
        }
    };
    match serde_json::from_slice(&raw) {
        Ok(j) => Some(j),
        Err(e) => {
            // Written atomically, so a torn entry means no write got as far as moving `HEAD`.
            tracing::warn!(error = %e, "agent-home: unreadable write journal; dropping it");
            let _ = fs::remove_file(journal_path(root));
            None
        }
    }
}

fn remove_journal(root: &Path) -> std::io::Result<()> {
    match fs::remove_file(journal_path(root)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Rolls the journal's write forward (`landed`) or back, then drops the entry. Failures are warnings:
/// git stays the source of truth and the next start tries again only if the entry is still there.
fn settle_journal(root: &Path, j: &Journal, landed: bool) {
    let res = if landed {
        roll_forward(root, j)
    } else {
        roll_back(root, j)
    };
    match res {
        Ok(()) => {
            if let Err(e) = remove_journal(root) {
                tracing::warn!(error = %e, "agent-home: cannot remove the write journal");
            }
        }
        Err(e) => {
            tracing::warn!(path = %j.path, landed, error = %e, "agent-home: cannot settle an interrupted write; keeping its journal");
        }
    }
}

fn oid(hex: &str) -> Result<gix::ObjectId, MemoryError> {
    gix::ObjectId::from_hex(hex.as_bytes()).map_err(|e| git_err("object id")(&e))
}

fn signature_now() -> gix::actor::Signature {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    gix::actor::Signature {
        name: GIT_AUTHOR_NAME.into(),
        email: GIT_AUTHOR_EMAIL.into(),
        time: gix::date::Time::new(now_secs, 0),
    }
}

/// Blob id and bytes of `rel` in `commit` (`None` = unborn or no such file).
fn blob_at(
    repo: &gix::Repository,
    commit: Option<gix::ObjectId>,
    rel: &str,
) -> Result<Option<(gix::ObjectId, Vec<u8>)>, MemoryError> {
    let Some(commit) = commit else {
        return Ok(None);
    };
    let tree = repo
        .find_commit(commit)
        .map_err(|e| git_err("find_commit")(&e))?
        .tree_id()
        .map_err(|e| git_err("tree_id")(&e))?
        .detach();
    let index = repo
        .index_from_tree(&tree)
        .map_err(|e| git_err("index_from_tree")(&e))?;
    let Some(entry) = index.entry_by_path(rel.into()) else {
        return Ok(None);
    };
    let data = repo
        .find_object(entry.id)
        .map_err(|e| git_err("find blob")(&e))?
        .data
        .clone();
    Ok(Some((entry.id, data)))
}

/// Moves the current branch from `from` to `to` (`None` = unborn / delete the ref).
fn move_head(
    repo: &gix::Repository,
    from: Option<gix::ObjectId>,
    to: Option<gix::ObjectId>,
    why: &str,
) -> Result<(), MemoryError> {
    use gix::refs::Target;
    use gix::refs::transaction::PreviousValue;

    let name = repo
        .head_name()
        .map_err(|e| git_err("head name")(&e))?
        .ok_or_else(|| MemoryError::Git("detached HEAD; not moving it".to_owned()))?;
    match to {
        Some(to) => {
            let previous = match from {
                Some(f) => PreviousValue::MustExistAndMatch(Target::Object(f)),
                None => PreviousValue::MustNotExist,
            };
            repo.reference(name, to, previous, why.to_owned())
                .map_err(|e| git_err("move HEAD")(&e))?;
        }
        None => {
            repo.find_reference(name.as_ref())
                .map_err(|e| git_err("find HEAD ref")(&e))?
                .delete()
                .map_err(|e| git_err("delete HEAD ref")(&e))?;
        }
    }
    Ok(())
}

/// Commits `content` at `rel` and puts it on disk: (※ round 3 new finding 4) if the file on disk
/// is not what `HEAD` holds, that version is committed first as the owner's; then the write's
/// commit; then the journal entry; then `HEAD` moves; then the file and its `.git/index` entry.
/// A failure after `HEAD` moved puts everything back before returning.
fn commit_and_place(
    root: &Path,
    rel: &str,
    content: &str,
    commit_message: &str,
    base: &WriteBase,
    guard: impl FnOnce() -> Result<(), MemoryError>,
) -> Result<Journal, MemoryError> {
    let repo = open_gix_repo(root)?;
    if repo
        .head_name()
        .map_err(|e| git_err("head name")(&e))?
        .is_none()
    {
        return Err(MemoryError::Git(
            "detached HEAD; refusing to write".to_owned(),
        ));
    }
    let (base_tree, parent) = match repo.head_id() {
        Ok(head_id) => {
            let commit = repo
                .find_commit(head_id)
                .map_err(|e| git_err("find_commit")(&e))?;
            let tree = commit.tree().map_err(|e| git_err("commit tree")(&e))?;
            (tree.id, Some(head_id.detach()))
        }
        Err(_) => (repo.empty_tree().id, None),
    };
    let old_index = repo
        .index_from_tree(&base_tree)
        .map_err(|e| git_err("index_from_tree")(&e))?;
    check_case_collision(&old_index, rel)?;
    check_path_kind(&old_index, root, rel)?;
    let head_bytes = blob_at(&repo, parent, rel)?.map(|(_, b)| b);
    let read_disk = || match fs::read(root.join(rel)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(MemoryError::Io(e)),
    };
    let disk = read_disk()?;
    base.check(rel, disk.as_deref(), head_bytes.is_some())?;
    guard()?;

    let sig = signature_now();
    let mut time_buf = gix::date::parse::TimeBuf::default();
    let sig_ref = sig.to_ref(&mut time_buf);
    let upsert = |tree: gix::ObjectId, bytes: &[u8]| -> Result<_, MemoryError> {
        let blob = repo
            .write_blob(bytes)
            .map_err(|e| git_err("write_blob")(&e))?
            .detach();
        let mut editor = repo
            .find_tree(tree)
            .map_err(|e| git_err("find tree")(&e))?
            .edit()
            .map_err(|e| git_err("edit tree")(&e))?;
        editor
            .upsert(rel, EntryKind::Blob, blob)
            .map_err(|e| git_err("upsert")(&e))?;
        let tree = editor
            .write()
            .map_err(|e| git_err("write tree")(&e))?
            .detach();
        Ok((blob, tree))
    };

    let mut tip_tree = base_tree;
    let mut tip = parent;
    let mut saved = None;
    if let Some(bytes) = &disk
        && Some(bytes) != head_bytes.as_ref()
    {
        let (_, tree) = upsert(tip_tree, bytes)?;
        let id = repo
            .new_commit_as(
                sig_ref,
                sig_ref,
                format!("保存 owner 未提交的改动：{rel}"),
                tree,
                tip,
            )
            .map_err(|e| git_err("commit owner edit")(&e))?
            .id;
        saved = Some(id);
        tip = Some(id);
        tip_tree = tree;
    }
    let (blob, tree) = upsert(tip_tree, content.as_bytes())?;
    let new = repo
        .new_commit_as(sig_ref, sig_ref, commit_message, tree, tip)
        .map_err(|e| git_err("commit")(&e))?
        .id;

    let journal = Journal {
        path: rel.to_owned(),
        parent: parent.map(|p| p.to_hex().to_string()),
        saved: saved.map(|s| s.to_hex().to_string()),
        new: new.to_hex().to_string(),
        state: "pending".to_owned(),
    };
    // An editor does not take the hub lock. Check again after the guard and Git object writes.
    if read_disk()? != disk {
        return Err(MemoryError::Conflict(rel.to_owned()));
    }
    write_journal(root, &journal)?;
    if let Err(e) = move_head(&repo, parent, Some(new), "ut: memory write") {
        let _ = remove_journal(root);
        return Err(e);
    }
    if let Err(e) = atomic_write(root, rel, content.as_bytes()) {
        settle_journal(root, &journal, false);
        return Err(e);
    }
    // ※ Round 3 #9: `.git/index` is derived; failing to update it never fails the write.
    if let Err(e) = update_index_entry(&repo, root, rel, Some(blob), true) {
        tracing::warn!(path = rel, error = %e, "agent-home: cannot update .git/index");
    }
    Ok(journal)
}

/// Undoes the journal's write: `HEAD` back to its parent (only while it is still the write), the
/// file back to what was on disk before (the owner's saved edit, else the parent's version) — only
/// if it still holds what the write put there — and its `.git/index` entry back to the parent's.
fn roll_back(root: &Path, j: &Journal) -> Result<(), MemoryError> {
    let repo = open_gix_repo(root)?;
    let new = oid(&j.new)?;
    let parent = j.parent.as_deref().map(oid).transpose()?;
    let saved = j.saved.as_deref().map(oid).transpose()?;
    let head = repo.head_id().ok().map(|id| id.detach());
    if head == Some(new) {
        move_head(&repo, Some(new), parent, "ut: roll back memory write")?;
    } else if head != parent {
        tracing::warn!(path = %j.path, "agent-home: HEAD moved since the interrupted write; leaving HEAD");
    }
    let written = blob_at(&repo, Some(new), &j.path)?.map(|(_, b)| b);
    let before = blob_at(&repo, saved.or(parent), &j.path)?.map(|(_, b)| b);
    let full = root.join(&j.path);
    match fs::read(&full) {
        Ok(disk) if Some(&disk) == written.as_ref() => match &before {
            Some(b) => atomic_write(root, &j.path, b)?,
            None => fs::remove_file(&full)?,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(b) = &before {
                atomic_write(root, &j.path, b)?;
            }
        }
        Ok(_) => {
            tracing::warn!(path = %j.path, "agent-home: keeping a file that differs from the write being undone");
        }
        Err(e) => return Err(e.into()),
    }
    let parent_blob = blob_at(&repo, parent, &j.path)?;
    let disk = fs::read(&full).ok();
    let fresh = parent_blob.as_ref().map(|(_, b)| b) == disk.as_ref();
    if let Err(e) = update_index_entry(&repo, root, &j.path, parent_blob.map(|(id, _)| id), fresh) {
        tracing::warn!(path = %j.path, error = %e, "agent-home: cannot update .git/index");
    }
    Ok(())
}

/// Completes the journal's write: `HEAD` on it (moved from its parent if needed), the file holding
/// it unless the owner changed it since, and its `.git/index` entry.
fn roll_forward(root: &Path, j: &Journal) -> Result<(), MemoryError> {
    let repo = open_gix_repo(root)?;
    let new = oid(&j.new)?;
    let parent = j.parent.as_deref().map(oid).transpose()?;
    let saved = j.saved.as_deref().map(oid).transpose()?;
    let head = repo.head_id().ok().map(|id| id.detach());
    if head == parent {
        move_head(&repo, parent, Some(new), "ut: complete memory write")?;
    } else if head != Some(new) {
        tracing::warn!(path = %j.path, "agent-home: HEAD moved since the interrupted write; leaving HEAD");
    }
    let Some((blob, written)) = blob_at(&repo, Some(new), &j.path)? else {
        return Ok(());
    };
    let before = blob_at(&repo, saved.or(parent), &j.path)?.map(|(_, b)| b);
    let restore = match fs::read(root.join(&j.path)) {
        Ok(disk) if disk == written => false,
        Ok(disk) if Some(&disk) == before.as_ref() => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        _ => {
            tracing::warn!(path = %j.path, "agent-home: keeping a file the owner changed after the write");
            false
        }
    };
    if restore {
        atomic_write(root, &j.path, &written)?;
    }
    let fresh = fs::read(root.join(&j.path)).ok().as_ref() == Some(&written);
    if let Err(e) = update_index_entry(&repo, root, &j.path, Some(blob), fresh) {
        tracing::warn!(path = %j.path, error = %e, "agent-home: cannot update .git/index");
    }
    Ok(())
}

/// Writes via a temp file in the same directory + fsync + rename.
fn atomic_write(root: &Path, rel_path: &str, bytes: &[u8]) -> Result<(), MemoryError> {
    let dest = root.join(rel_path);
    let parent = dest.parent().unwrap_or(root).to_path_buf();
    fs::create_dir_all(&parent)?;
    let tmp = parent.join(format!(
        ".ut-tmp-{}-{:08x}",
        std::process::id(),
        fastrand::u32(..)
    ));
    let res = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, &dest)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(res?)
}

/// Sets (or with `None` removes) the `.git/index` entry for `rel` only (※ round 3 #10): whatever
/// the owner staged for other paths stays staged. `fresh` = the file on disk holds exactly this
/// blob, so its stat is recorded and `git status` need not re-hash it. Without an index yet, one is
/// built from `HEAD` first. The cached-tree extension is dropped: it no longer matches.
fn update_index_entry(
    repo: &gix::Repository,
    root: &Path,
    rel: &str,
    id: Option<gix::ObjectId>,
    fresh: bool,
) -> Result<(), MemoryError> {
    let mut index = match repo.open_index() {
        Ok(index) => index,
        Err(_) => {
            let tree = match repo.head_id() {
                Ok(head) => repo
                    .find_commit(head)
                    .map_err(|e| git_err("find_commit")(&e))?
                    .tree_id()
                    .map_err(|e| git_err("tree_id")(&e))?
                    .detach(),
                Err(_) => repo.empty_tree().id,
            };
            repo.index_from_tree(&tree)
                .map_err(|e| git_err("index_from_tree")(&e))?
        }
    };
    index.remove_tree();
    index.remove_entries(|_, path, _| path == rel);
    if let Some(id) = id {
        let stat = if fresh {
            let meta = gix::index::fs::Metadata::from_path_no_follow(&root.join(rel))?;
            gix::index::entry::Stat::from_fs(&meta).unwrap_or_default()
        } else {
            gix::index::entry::Stat::default()
        };
        index.dangerously_push_entry(
            stat,
            id,
            gix::index::entry::Flags::empty(),
            gix::index::entry::Mode::FILE,
            rel.into(),
        );
        index.sort_entries();
    }
    index
        .write(
            gix::index::write::Options::default(),
            // `gix::fs` is not public with our features; the default (umask) is what we want.
            Default::default(),
        )
        .map_err(|e| git_err("write index")(&e))?;
    Ok(())
}

/// Plan produced by comparing `prev_indexed` against `new_commit_sha`.
enum TreeSync {
    /// Only paths added, modified, or deleted between the two commits.
    Incremental {
        upserts: Vec<IndexedDoc>,
        deletes: Vec<String>,
    },
    /// Fallback when `prev_indexed` is absent, unborn, or no longer reachable in git.
    Full(Vec<IndexedDoc>),
}

fn apply_tree_sync(
    tx: &crate::store::WriteTx<'_>,
    sync: &TreeSync,
    commit_sha: &str,
) -> rusqlite::Result<()> {
    match sync {
        TreeSync::Incremental { upserts, deletes } => {
            for path in deletes {
                delete_doc(tx, path)?;
            }
            for doc in upserts {
                upsert_doc(tx, doc, commit_sha)?;
            }
        }
        TreeSync::Full(docs) => {
            tx.execute("DELETE FROM memory_docs", [])?;
            tx.execute("DELETE FROM memory_fts", [])?;
            for doc in docs {
                upsert_doc(tx, doc, commit_sha)?;
            }
        }
    }
    Ok(())
}

/// Returns `Some(text)` if `bytes` fits within [`MAX_INDEX_BLOB_BYTES`] and is non-binary UTF-8
/// (no NUL byte, valid UTF-8).
fn indexable_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() > MAX_INDEX_BLOB_BYTES || bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

fn is_blob_kind(kind: EntryKind) -> bool {
    matches!(kind, EntryKind::Blob | EntryKind::BlobExecutable)
}

/// Loads one git blob for text indexing, checking object header size before reading its payload so
/// oversized blobs are never allocated. Unreadable, binary, or oversized blobs are skipped.
fn read_indexable_blob(
    repo: &gix::Repository,
    rel: &str,
    blob_id: gix::ObjectId,
) -> Option<IndexedDoc> {
    match repo.find_header(blob_id) {
        Ok(hdr) if hdr.size() > MAX_INDEX_BLOB_BYTES as u64 => {
            tracing::info!(
                path = %rel,
                bytes = hdr.size(),
                max = MAX_INDEX_BLOB_BYTES,
                "agent-home: skipping oversized blob from text index"
            );
            return None;
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(path = %rel, error = %e, "agent-home: cannot inspect blob header; skipping it");
            return None;
        }
    }
    let blob = match repo.find_object(blob_id) {
        Ok(blob) => blob,
        Err(e) => {
            tracing::warn!(path = %rel, error = %e, "agent-home: cannot read blob; skipping it");
            return None;
        }
    };
    let Some(body) = indexable_text(&blob.data) else {
        tracing::info!(
            path = %rel,
            bytes = blob.data.len(),
            "agent-home: skipping binary or oversized blob from text index"
        );
        return None;
    };
    Some(IndexedDoc {
        visibility: MemoryVisibility::for_path(rel),
        title: extract_title(rel, &body),
        path: rel.to_owned(),
        body,
    })
}

fn tree_children(
    repo: &gix::Repository,
    tree_id: gix::ObjectId,
) -> Result<BTreeMap<String, (EntryKind, gix::ObjectId)>, MemoryError> {
    let tree = repo
        .find_tree(tree_id)
        .map_err(|e| git_err("find_tree")(&e))?;
    let mut map = BTreeMap::new();
    for entry in tree.iter() {
        let entry = entry.map_err(|e| git_err("tree entry")(&e))?;
        let name = String::from_utf8_lossy(entry.filename()).into_owned();
        map.insert(name, (entry.mode().kind(), entry.oid().to_owned()));
    }
    Ok(map)
}

/// Recursively diffs `old_tree` against `new_tree`, skipping identical subtrees and unchanged
/// blobs in O(1), and skipping binary / oversized blobs from `upserts` (removing any stale index
/// entry if an existing path turned binary, oversized, or non-blob).
fn diff_tree_pair(
    repo: &gix::Repository,
    prefix: &str,
    old_tree: Option<gix::ObjectId>,
    new_tree: Option<gix::ObjectId>,
    upserts: &mut Vec<IndexedDoc>,
    deletes: &mut Vec<String>,
) -> Result<(), MemoryError> {
    if old_tree == new_tree {
        return Ok(());
    }
    let mut old_children = match old_tree {
        Some(id) => tree_children(repo, id)?,
        None => BTreeMap::new(),
    };
    let new_children = match new_tree {
        Some(id) => tree_children(repo, id)?,
        None => BTreeMap::new(),
    };
    for (name, (new_kind, new_oid)) in new_children {
        let child_path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let old_entry = old_children.remove(&name);
        match (old_entry, new_kind) {
            (Some((old_kind, old_oid)), nk) if old_kind == nk && old_oid == new_oid => {}
            (Some((EntryKind::Tree, old_tid)), EntryKind::Tree) => {
                diff_tree_pair(
                    repo,
                    &child_path,
                    Some(old_tid),
                    Some(new_oid),
                    upserts,
                    deletes,
                )?;
            }
            (None, EntryKind::Tree) => {
                diff_tree_pair(repo, &child_path, None, Some(new_oid), upserts, deletes)?;
            }
            (Some((old_kind, _)), EntryKind::Tree) => {
                if is_blob_kind(old_kind) {
                    deletes.push(child_path.clone());
                }
                diff_tree_pair(repo, &child_path, None, Some(new_oid), upserts, deletes)?;
            }
            (Some((EntryKind::Tree, old_tid)), nk) => {
                diff_tree_pair(repo, &child_path, Some(old_tid), None, upserts, deletes)?;
                if is_blob_kind(nk)
                    && let Some(doc) = read_indexable_blob(repo, &child_path, new_oid)
                {
                    upserts.push(doc);
                }
            }
            (old_opt, nk) => {
                if is_blob_kind(nk) {
                    if let Some(doc) = read_indexable_blob(repo, &child_path, new_oid) {
                        upserts.push(doc);
                    } else if old_opt.is_some_and(|(ok, _)| is_blob_kind(ok)) {
                        // Previously indexed text file became binary / oversized: drop stale row.
                        deletes.push(child_path);
                    }
                } else if old_opt.is_some_and(|(ok, _)| is_blob_kind(ok)) {
                    deletes.push(child_path);
                }
            }
        }
    }
    for (name, (old_kind, old_oid)) in old_children {
        let child_path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if old_kind == EntryKind::Tree {
            diff_tree_pair(repo, &child_path, Some(old_oid), None, upserts, deletes)?;
        } else if is_blob_kind(old_kind) {
            deletes.push(child_path);
        }
    }
    Ok(())
}

/// Plans an incremental tree diff between `prev_indexed` and `new_commit_sha`, falling back to a
/// full walk of `new_commit_sha` if `prev_indexed` is missing, unborn, or unreachable.
fn plan_tree_sync(
    root: &Path,
    prev_indexed: Option<&str>,
    new_commit_sha: &str,
) -> Result<TreeSync, MemoryError> {
    if new_commit_sha == UNBORN {
        return Ok(TreeSync::Full(Vec::new()));
    }
    let repo = open_gix_repo(root)?;
    let new_commit_id = oid(new_commit_sha)?;
    let new_tree_id = repo
        .find_commit(new_commit_id)
        .map_err(|e| git_err("find_commit")(&e))?
        .tree_id()
        .map_err(|e| git_err("tree_id")(&e))?
        .detach();
    let old_tree_id = prev_indexed
        .filter(|s| *s != UNBORN)
        .and_then(|s| oid(s).ok())
        .and_then(|id| repo.find_commit(id).ok())
        .and_then(|c| c.tree_id().ok())
        .map(|t| t.detach());
    if let Some(old_tid) = old_tree_id {
        let mut upserts = Vec::new();
        let mut deletes = Vec::new();
        match diff_tree_pair(
            &repo,
            "",
            Some(old_tid),
            Some(new_tree_id),
            &mut upserts,
            &mut deletes,
        ) {
            Ok(()) => return Ok(TreeSync::Incremental { upserts, deletes }),
            Err(e) => {
                // If an old subtree object was pruned/corrupted while the top-level commit/tree
                // remained readable, self-heal by falling back to a full rebuild from `new_tree_id`.
                tracing::warn!(
                    prev = ?prev_indexed,
                    error = %e,
                    "agent-home: incremental tree diff failed; falling back to full rebuild"
                );
            }
        }
    }
    let mut docs = Vec::new();
    let mut _deletes = Vec::new();
    diff_tree_pair(&repo, "", None, Some(new_tree_id), &mut docs, &mut _deletes)?;
    Ok(TreeSync::Full(docs))
}

/// Restores any `HEAD` files missing on disk without overwriting existing files (see
/// [`MemoryRepo::reconcile`]). Errors on individual files or `.git/index` are logged and skipped.
fn restore_missing_from_head(root: &Path) -> Result<(), MemoryError> {
    let repo = open_gix_repo(root)?;
    let Ok(head_id) = repo.head_id() else {
        return Ok(());
    };
    let tree_id = repo
        .find_commit(head_id)
        .map_err(|e| git_err("find_commit")(&e))?
        .tree_id()
        .map_err(|e| git_err("tree_id")(&e))?
        .detach();
    let index = repo
        .index_from_tree(&tree_id)
        .map_err(|e| git_err("index_from_tree")(&e))?;
    let mut restored: Vec<(String, gix::ObjectId)> = Vec::new();
    for entry in index.entries() {
        let rel = entry.path(&index).to_string();
        let full = root.join(&rel);
        match fs::symlink_metadata(&full) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let blob = match repo.find_object(entry.id) {
                    Ok(blob) => blob,
                    Err(e) => {
                        tracing::warn!(path = %rel, error = %e, "agent-home: cannot read a HEAD blob; skipping it");
                        continue;
                    }
                };
                match atomic_write(root, &rel, &blob.data) {
                    Ok(()) => restored.push((rel.clone(), entry.id)),
                    Err(e) => {
                        tracing::warn!(path = %rel, error = %e, "agent-home: cannot restore file from HEAD; leaving it");
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(path = %rel, error = %e, "agent-home: cannot read file to reconcile; leaving it");
            }
        }
    }
    for (rel, id) in &restored {
        if let Err(e) = update_index_entry(&repo, root, rel, Some(*id), true) {
            tracing::warn!(path = %rel, error = %e, "agent-home: cannot update .git/index");
        }
    }
    Ok(())
}

/// Reads every indexable blob of `HEAD` for a full `ut.db` index rebuild, restoring any files
/// missing on disk (never overwriting existing files) and skipping binary / oversized blobs.
fn restore_from_head(root: &Path) -> Result<(String, Vec<IndexedDoc>), MemoryError> {
    let repo = open_gix_repo(root)?;
    let Ok(head_id) = repo.head_id() else {
        return Ok((UNBORN.to_owned(), Vec::new()));
    };
    restore_missing_from_head(root)?;
    let head_hex = head_id.to_hex().to_string();
    let TreeSync::Full(docs) = plan_tree_sync(root, None, &head_hex)? else {
        unreachable!("plan_tree_sync(None) always returns Full");
    };
    Ok((head_hex, docs))
}

fn read_history(root: &Path, limit: usize) -> Result<Vec<CommitSummary>, MemoryError> {
    let repo = open_gix_repo(root)?;
    let Ok(head_id) = repo.head_id() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let walk = repo
        .rev_walk([head_id])
        .all()
        .map_err(|e| git_err("rev_walk")(&e))?;
    for entry in walk.take(limit) {
        let info = entry.map_err(|e| git_err("walk entry")(&e))?;
        let commit = repo
            .find_commit(info.id)
            .map_err(|e| git_err("find_commit")(&e))?;
        let summary = commit
            .message()
            .ok()
            .map(|m| m.summary().to_string())
            .unwrap_or_default();
        let time_secs = commit.time().map(|t| t.seconds).unwrap_or(0);
        out.push(CommitSummary {
            sha: info.id.to_hex().to_string(),
            summary,
            time_secs,
        });
    }
    Ok(out)
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    if dir.is_file() {
        if let Ok(rel) = dir.strip_prefix(root) {
            let s = rel.to_string_lossy().replace('\\', "/");
            if !s.is_empty() && !fold_path(&s).starts_with(".git") {
                out.push(s);
            }
        }
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if fold_path(&name_str) == ".git" || name_str.starts_with(".ut-tmp-") {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

/// Markdown `# ` heading for `.md` files, else the file stem. Birth/profile files always use the
/// stem: a YAML comment line also starts with `# ` and could carry the birth data (review #3).
fn extract_title(rel_path: &str, body: &str) -> String {
    let stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_owned();
    if is_birth_profile_path(rel_path) || !fold_path(rel_path).ends_with(".md") {
        return stem;
    }
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("# "))
        .map(str::trim)
        .find(|h| !h.is_empty())
        .map(str::to_owned)
        .unwrap_or(stem)
}

/// Compare only regular, bounded files. Never return disk text as evidence for an indexed hit.
fn read_search_file(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_INDEX_BLOB_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_INDEX_BLOB_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= MAX_INDEX_BLOB_BYTES).then_some(bytes)
}

/// Compare the scoped working tree with the indexed Git tree, including non-hits. Use the Git
/// stat cache only for unchanged tracked files and hash any uncertain content. A changed file
/// outside this search scope must never influence its coverage.
fn scope_in_sync(
    root: &Path,
    indexed: Option<&str>,
    vis: &[String],
    indexed_count: usize,
) -> Result<bool, MemoryError> {
    let visible = |path: &str| vis.iter().any(|v| v == memory_visibility(path));
    let repo = open_gix_repo(root)?;
    let tree = match indexed {
        None | Some(UNBORN) => repo.empty_tree().id,
        Some(sha) => repo
            .find_commit(oid(sha)?)
            .map_err(|e| git_err("indexed commit")(&e))?
            .tree_id()
            .map_err(|e| git_err("indexed tree")(&e))?
            .detach(),
    };
    let indexed = repo
        .index_from_tree(&tree)
        .map_err(|e| git_err("indexed files")(&e))?;
    let cache = repo.open_index().ok();
    let mut expected = HashMap::new();
    for entry in indexed.entries() {
        let path = entry.path(&indexed).to_string();
        if visible(&path) {
            expected.insert(path, entry.id);
        }
    }
    // A tree blob excluded by the text index (binary, oversized or unreadable) leaves a gap.
    if expected.len() != indexed_count {
        return Err(MemoryError::Git("incomplete scoped text index".into()));
    }
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let name = item.file_name();
            let name = name.to_string_lossy();
            if fold_path(&name) == ".git" || name.starts_with(".ut-tmp-") {
                continue;
            }
            let path = item.path();
            let rel = path
                .strip_prefix(root)
                .map_err(|_| MemoryError::InvalidPath)?
                .to_string_lossy()
                .replace('\\', "/");
            if item.file_type()?.is_dir() {
                if visible(&format!("{rel}/_")) || vis.iter().any(|v| v == "owner") {
                    dirs.push(path);
                }
                continue;
            }
            if !visible(&rel) {
                continue;
            }
            let Some(id) = expected.remove(&rel) else {
                return Ok(false);
            };
            if !item.file_type()?.is_file() {
                return Ok(false);
            }
            if let Some(entry) = cache
                .as_ref()
                .and_then(|idx| idx.entry_by_path(rel.as_str().into()))
                && entry.id == id
                && let Ok(meta) = gix::index::fs::Metadata::from_path_no_follow(&path)
                && let Ok(stat) = gix::index::entry::Stat::from_fs(&meta)
                && stat == entry.stat
            {
                continue;
            }
            let Some(bytes) = read_search_file(&path) else {
                return Ok(false);
            };
            if gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &bytes).ok()
                != Some(id)
            {
                return Ok(false);
            }
        }
    }
    Ok(expected.is_empty())
}

/// Locate the term before clipping. Lowercase mappings such as `İ` may expand to multiple
/// scalars, so a byte offset into the folded line cannot index the original line.
fn extract_snippet(body: &str, query_lower: &str) -> (String, bool) {
    const WINDOW: usize = 160;
    for line in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let lower = line.to_lowercase();
        let Some((offset, width)) = query_lower
            .split_whitespace()
            .filter_map(|term| lower.find(term).map(|at| (at, term.chars().count())))
            .min()
        else {
            continue;
        };
        let mut remaining = offset;
        let start = line
            .chars()
            .take_while(|c| {
                let len: usize = c.to_lowercase().map(char::len_utf8).sum();
                if remaining < len {
                    return false;
                }
                remaining -= len;
                true
            })
            .count()
            .saturating_sub(WINDOW.saturating_sub(width) / 2);
        let mut chars = line.chars().skip(start);
        let mut snippet = String::new();
        if start > 0 {
            snippet.push('…');
        }
        snippet.extend(chars.by_ref().take(WINDOW));
        let more = chars.next().is_some();
        if more {
            snippet.push('…');
        }
        return (snippet, start > 0 || more);
    }
    (String::new(), false)
}
