//! `agent-home` git repository backed by pure-Rust `gix` (12 §1, §4.3, §7.1).
//!
//! Git is the source of truth; the working tree and `ut.db` are derived (review #16). Every write:
//! 1. validates the path (before anything touches disk: case variants of protected names and case
//!    collisions with existing entries are refused — macOS folds case);
//! 2. writes blob + tree + commit on `HEAD`;
//! 3. atomically replaces the file on disk and rewrites `.git/index` from the new tree (keeping stat
//!    data for unchanged entries) so a plain `git status` stays clean;
//! 4. updates `memory_docs` / `memory_fts` and `kv['memory.head']` in ONE `ut.db` transaction.
//!
//! Round 2: a path that is an existing directory, or whose parent is an existing file, is refused
//! before step 2 (gix would otherwise replace a whole subtree with a blob, N6). If any step after
//! the commit fails — including the caller's guard inside the step-4 transaction (run still live,
//! N10) — `HEAD` goes back to the parent commit and the file with it.
//!
//! A crash between steps leaves `kv['memory.head'] != HEAD`; [`MemoryRepo::reconcile`] (run by
//! [`MemoryRepo::open`] at start) then restores files and rebuilds the index from `HEAD`. It only
//! restores files that are missing or still hold the last indexed version: anything else is an
//! uncommitted edit by the owner and is kept, with a warning (N7). A file it cannot restore is a
//! warning too, never a failed start.
//! A lock file (`.git/ut-write.lock`, `flock`) keeps a second hub process from writing the same repo.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gix::objs::tree::EntryKind;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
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
const UNBORN: &str = "unborn";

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

/// The commit a write made, kept so a later failure can undo it.
struct Committed {
    sha: String,
    id: gix::ObjectId,
    parent: Option<gix::ObjectId>,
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
        repo.reconcile().await?;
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
        })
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

    /// [`Self::write_page`] with a `guard` checked in the same `ut.db` transaction that indexes the
    /// write; if it (or anything after the commit) fails, `HEAD` and the file are rolled back.
    pub async fn write_page_guarded(
        &self,
        raw_path: &str,
        content: &str,
        commit_message: &str,
        guard: Option<WriteGuard>,
    ) -> Result<WritePageResult, MemoryError> {
        let rel = normalize_rel_path(raw_path).ok_or(MemoryError::InvalidPath)?;
        let msg = if commit_message.trim().is_empty() {
            format!("memory: update {rel}")
        } else {
            commit_message.trim().to_owned()
        };

        let _guard = self.write_lock.lock().await;
        let root = self.root.clone();
        let rel_clone = rel.clone();
        let content_owned = content.to_owned();
        let committed = tokio::task::spawn_blocking(move || {
            commit_then_write(&root, &rel_clone, &content_owned, &msg)
        })
        .await
        .map_err(|e| MemoryError::Join(e.to_string()))??;

        let visibility = MemoryVisibility::for_path(&rel);
        let title = extract_title(&rel, content);
        let bytes = content.len();
        let doc = IndexedDoc {
            path: rel.clone(),
            visibility,
            title,
            body: content.to_owned(),
        };
        let sha = committed.sha.clone();
        let indexed = self
            .store
            .write(move |tx| {
                if let Some(check) = guard {
                    check(tx).map_err(MemoryError::Refused)?;
                }
                upsert_doc(tx, &doc, &sha)?;
                set_indexed_head(tx, &sha)?;
                Ok::<_, MemoryError>(())
            })
            .await;
        if let Err(e) = indexed {
            let root = self.root.clone();
            let rel_clone = rel.clone();
            let undo =
                tokio::task::spawn_blocking(move || rollback_commit(&root, &rel_clone, &committed))
                    .await
                    .map_err(|e| MemoryError::Join(e.to_string()))
                    .and_then(|r| r);
            if let Err(undo_err) = undo {
                // `kv['memory.head']` still names the old commit, so the next start reconciles.
                tracing::warn!(path = %rel, error = %undo_err, "agent-home: rolling back a failed write failed");
            }
            return Err(e);
        }

        Ok(WritePageResult {
            path: rel,
            commit_sha: committed.sha,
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
        let q = query.to_owned();
        let vis: Vec<String> = visibilities.iter().map(|s| (*s).to_owned()).collect();
        let cap = limit.clamp(1, 50);

        let rows = self
            .store
            .read(move |conn| {
                let refs: Vec<&str> = vis.iter().map(String::as_str).collect();
                let paths = fts::search_memory(conn, &q, &refs, cap)?;
                let mut rows = Vec::with_capacity(paths.len());
                for path in paths {
                    let meta: Option<(String, String)> = conn
                        .query_row(
                            "SELECT COALESCE(title, ''), visibility FROM memory_docs WHERE path = ?1",
                            params![path],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    if let Some((title, visibility)) = meta {
                        rows.push((path, title, visibility));
                    }
                }
                Ok::<_, StoreError>(rows)
            })
            .await?;

        let root = self.root.clone();
        let q_lower = query.to_lowercase();
        tokio::task::spawn_blocking(move || {
            rows.into_iter()
                .map(|(path, title, visibility)| {
                    let body = fs::read_to_string(root.join(&path)).unwrap_or_default();
                    MemorySearchHit {
                        snippet: extract_snippet(&body, &q_lower),
                        path,
                        title,
                        visibility,
                    }
                })
                .collect()
        })
        .await
        .map_err(|e| MemoryError::Join(e.to_string()))
    }

    /// If `ut.db` was not built from the current `HEAD` (crash mid-write, repo edited by hand),
    /// restores working-tree files that are missing or still hold the last indexed version,
    /// rewrites `.git/index`, and rebuilds `memory_docs` / `memory_fts`. Returns whether a rebuild
    /// happened.
    pub async fn reconcile(&self) -> Result<bool, MemoryError> {
        let root = self.root.clone();
        let head = tokio::task::spawn_blocking(move || head_sha(&root))
            .await
            .map_err(|e| MemoryError::Join(e.to_string()))??;
        let indexed = self.indexed_head().await?;
        if indexed.as_deref() == Some(head.as_str()) {
            return Ok(false);
        }
        tracing::info!(indexed = ?indexed, head = %head, "agent-home index out of date; rebuilding from HEAD");
        self.rebuild_index().await?;
        Ok(true)
    }

    async fn indexed_head(&self) -> Result<Option<String>, MemoryError> {
        Ok(self
            .store
            .read(|conn| {
                Ok::<_, StoreError>(
                    conn.query_row(
                        "SELECT value_json FROM kv WHERE key = ?1",
                        params![KV_MEMORY_HEAD],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?,
                )
            })
            .await?
            .and_then(|v| serde_json::from_str(&v).ok()))
    }

    /// Rebuilds the working tree (only files safe to restore, see [`Self::reconcile`]),
    /// `.git/index` and the `ut.db` index from `HEAD`.
    pub async fn rebuild_index(&self) -> Result<usize, MemoryError> {
        let _guard = self.write_lock.lock().await;
        let indexed = self.indexed_head().await?;
        let root = self.root.clone();
        let (head, docs) =
            tokio::task::spawn_blocking(move || restore_from_head(&root, indexed.as_deref()))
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
        let raw = self
            .read_page(LONG_TERM_RULES_PATH)
            .await?
            .map(|p| p.content)
            .unwrap_or_default();
        Ok(build_managed_rules(&raw, &self.secrets)?)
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
        let write_res = self
            .write_page_guarded(LONG_TERM_RULES_PATH, &persisted, msg, guard)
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

fn head_sha(root: &Path) -> Result<String, MemoryError> {
    let repo = gix::open(root).map_err(|e| git_err("open")(&e))?;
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

/// Commits `content` at `rel_path` on `HEAD`, then puts the file on disk and syncs `.git/index`.
/// If either of the last two fails, the commit is rolled back before returning the error.
fn commit_then_write(
    root: &Path,
    rel_path: &str,
    content: &str,
    commit_message: &str,
) -> Result<Committed, MemoryError> {
    let repo = gix::open(root).map_err(|e| git_err("open")(&e))?;
    let (base_tree, parents) = match repo.head_id() {
        Ok(head_id) => {
            let commit = repo
                .find_commit(head_id)
                .map_err(|e| git_err("find_commit")(&e))?;
            let tree = commit.tree().map_err(|e| git_err("commit tree")(&e))?;
            (tree, vec![head_id.detach()])
        }
        Err(_) => (repo.empty_tree(), Vec::new()),
    };
    let old_index = repo
        .index_from_tree(&base_tree.id)
        .map_err(|e| git_err("index_from_tree")(&e))?;
    check_case_collision(&old_index, rel_path)?;
    check_path_kind(&old_index, root, rel_path)?;

    let blob_id = repo
        .write_blob(content.as_bytes())
        .map_err(|e| git_err("write_blob")(&e))?
        .detach();
    let mut editor = base_tree.edit().map_err(|e| git_err("edit tree")(&e))?;
    editor
        .upsert(rel_path, EntryKind::Blob, blob_id)
        .map_err(|e| git_err("upsert")(&e))?;
    let new_tree_id = editor
        .write()
        .map_err(|e| git_err("write tree")(&e))?
        .detach();

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let sig = gix::actor::Signature {
        name: GIT_AUTHOR_NAME.into(),
        email: GIT_AUTHOR_EMAIL.into(),
        time: gix::date::Time::new(now_secs, 0),
    };
    let mut time_buf = gix::date::parse::TimeBuf::default();
    let sig_ref = sig.to_ref(&mut time_buf);
    let parent = parents.first().copied();
    let commit_id = repo
        .commit_as(
            sig_ref,
            sig_ref,
            "HEAD",
            commit_message,
            new_tree_id,
            parents,
        )
        .map_err(|e| git_err("commit_as")(&e))?
        .detach();
    let committed = Committed {
        sha: commit_id.to_hex().to_string(),
        id: commit_id,
        parent,
    };

    let placed = atomic_write(root, rel_path, content.as_bytes())
        .and_then(|()| sync_git_index(&repo, root, &new_tree_id, &[rel_path]));
    if let Err(e) = placed {
        if let Err(undo) = rollback_commit(root, rel_path, &committed) {
            tracing::warn!(path = rel_path, error = %undo, "agent-home: rolling back a failed write failed");
        }
        return Err(e);
    }
    Ok(committed)
}

/// Puts `HEAD` back on the commit's parent (or unborn) and `rel` on disk and in `.git/index` back
/// to the parent's version. Only acts while `HEAD` is still the commit being undone.
fn rollback_commit(root: &Path, rel: &str, c: &Committed) -> Result<(), MemoryError> {
    use gix::refs::Target;
    use gix::refs::transaction::PreviousValue;

    let repo = gix::open(root).map_err(|e| git_err("open")(&e))?;
    let head = repo.head_id().ok().map(|id| id.detach());
    if head != Some(c.id) {
        return Err(MemoryError::Git(
            "HEAD moved since the write; not rolling back".to_owned(),
        ));
    }
    let name = repo
        .head_name()
        .map_err(|e| git_err("head name")(&e))?
        .ok_or_else(|| MemoryError::Git("detached HEAD; not rolling back".to_owned()))?;
    let tree_id = match c.parent {
        Some(parent) => {
            repo.reference(
                name,
                parent,
                PreviousValue::MustExistAndMatch(Target::Object(c.id)),
                "ut: roll back failed memory write",
            )
            .map_err(|e| git_err("reset HEAD")(&e))?;
            repo.find_commit(parent)
                .map_err(|e| git_err("find_commit")(&e))?
                .tree_id()
                .map_err(|e| git_err("tree_id")(&e))?
                .detach()
        }
        None => {
            repo.find_reference(name.as_ref())
                .map_err(|e| git_err("find HEAD ref")(&e))?
                .delete()
                .map_err(|e| git_err("delete HEAD ref")(&e))?;
            repo.empty_tree().id
        }
    };
    let index = repo
        .index_from_tree(&tree_id)
        .map_err(|e| git_err("index_from_tree")(&e))?;
    let previous = index
        .entry_by_path(rel.into())
        .map(|e| e.id)
        .map(|id| repo.find_object(id).map(|o| o.data.clone()))
        .transpose()
        .map_err(|e| git_err("find blob")(&e))?;
    let fresh: Vec<&str> = match previous {
        Some(bytes) => {
            atomic_write(root, rel, &bytes)?;
            vec![rel]
        }
        None => {
            match fs::remove_file(root.join(rel)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            Vec::new()
        }
    };
    sync_git_index(&repo, root, &tree_id, &fresh)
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

/// Rewrites `.git/index` from `tree`. Entries in `fresh` (just written to disk) take their stat from
/// disk; other entries whose blob is unchanged keep the stat of the previous index, so `git status`
/// does not have to re-hash them and nothing modified on disk is hidden.
fn sync_git_index(
    repo: &gix::Repository,
    root: &Path,
    tree: &gix::ObjectId,
    fresh: &[&str],
) -> Result<(), MemoryError> {
    let previous = repo.open_index().ok();
    let mut index = repo
        .index_from_tree(tree)
        .map_err(|e| git_err("index_from_tree")(&e))?;
    let (entries, backing) = index.entries_mut_and_pathbacking();
    for entry in entries.iter_mut() {
        let path = entry.path_in(backing).to_string();
        if fresh.contains(&path.as_str()) {
            let meta = gix::index::fs::Metadata::from_path_no_follow(&root.join(&path))?;
            if let Ok(stat) = gix::index::entry::Stat::from_fs(&meta) {
                entry.stat = stat;
            }
        } else if let Some(prev) = previous.as_ref()
            && let Ok(i) = prev.entry_index_by_path(path.as_str().into())
        {
            let old = &prev.entries()[i];
            if old.id == entry.id {
                entry.stat = old.stat;
            }
        }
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

/// Reads every blob of `HEAD` and syncs `.git/index`. A file on disk that differs from `HEAD` is
/// restored only if it is missing or still holds the version of the last indexed commit (a crash
/// between commit and disk write); any other difference is the owner's uncommitted edit and is kept
/// with a warning (N7). A file that cannot be restored is a warning, not an error (N6).
fn restore_from_head(
    root: &Path,
    indexed: Option<&str>,
) -> Result<(String, Vec<IndexedDoc>), MemoryError> {
    let repo = gix::open(root).map_err(|e| git_err("open")(&e))?;
    let Ok(head_id) = repo.head_id() else {
        return Ok((UNBORN.to_owned(), Vec::new()));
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
    // The tree `ut.db` was last built from: what a file holds if a write crashed before reaching disk.
    let indexed_index = indexed
        .and_then(|sha| gix::ObjectId::from_hex(sha.as_bytes()).ok())
        .and_then(|id| repo.find_commit(id).ok())
        .and_then(|c| c.tree_id().ok().map(|t| t.detach()))
        .and_then(|t| repo.index_from_tree(&t).ok());
    let mut docs = Vec::with_capacity(index.entries().len());
    let mut restored: Vec<String> = Vec::new();
    for entry in index.entries() {
        let rel = entry.path(&index).to_string();
        let blob = repo
            .find_object(entry.id)
            .map_err(|e| git_err("find blob")(&e))?;
        let bytes = blob.data.clone();
        let full = root.join(&rel);
        let on_disk = fs::read(&full);
        let restore = match &on_disk {
            Ok(disk) if disk.as_slice() == bytes.as_slice() => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !full.is_dir() => true,
            Ok(disk) => {
                let was_indexed_version = indexed_index
                    .as_ref()
                    .and_then(|ix| ix.entry_by_path(rel.as_str().into()))
                    .and_then(|e| repo.find_object(e.id).ok())
                    .is_some_and(|o| o.data.as_slice() == disk.as_slice());
                if !was_indexed_version {
                    tracing::warn!(path = %rel, "agent-home: keeping an uncommitted edit that differs from HEAD");
                }
                was_indexed_version
            }
            Err(e) => {
                tracing::warn!(path = %rel, error = %e, "agent-home: cannot read file to reconcile; leaving it");
                false
            }
        };
        if restore {
            match atomic_write(root, &rel, &bytes) {
                Ok(()) => restored.push(rel.clone()),
                Err(e) => {
                    tracing::warn!(path = %rel, error = %e, "agent-home: cannot restore file from HEAD; leaving it");
                }
            }
        }
        let body = String::from_utf8_lossy(&bytes).into_owned();
        docs.push(IndexedDoc {
            visibility: MemoryVisibility::for_path(&rel),
            title: extract_title(&rel, &body),
            path: rel,
            body,
        });
    }
    let fresh: Vec<&str> = restored.iter().map(String::as_str).collect();
    sync_git_index(&repo, root, &tree_id, &fresh)?;
    Ok((head_id.to_hex().to_string(), docs))
}

fn read_history(root: &Path, limit: usize) -> Result<Vec<CommitSummary>, MemoryError> {
    let repo = gix::open(root).map_err(|e| git_err("open")(&e))?;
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

/// The first line containing a query term, cut to 160 chars. Callers only search visibilities the
/// run may read in full, so a matching line is not a leak; no match → empty, never a body cut.
fn extract_snippet(body: &str, query_lower: &str) -> String {
    let terms: Vec<&str> = query_lower.split_whitespace().collect();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        if terms.iter().any(|t| lower.contains(t)) {
            let cut: String = trimmed.chars().take(160).collect();
            return if trimmed.chars().count() > 160 {
                format!("{cut}…")
            } else {
                cut
            };
        }
    }
    String::new()
}
