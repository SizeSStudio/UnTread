//! Local git snapshots (§4.6), per-lane worktrees, headless remote checkouts (D19), and `GitDiff`.
//!
//! Uses the host `git` CLI rather than pulling in heavy `gix` write/index crates: `git` gives exact
//! parity with worktrees, `.gitignore`, and temporary `GIT_INDEX_FILE` snapshots without disturbing
//! the user's real index or HEAD.
//!
//! **Strict §4.6 invariant**: snapshots live exclusively under local `refs/ut/snap/<lane>/<epoch>/<n>`
//! and are NEVER pushed to any remote.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use ut_protocol::api::types::Epoch;
use ut_protocol::api::views::{DiffFileStat, DiffPayload};
use ut_protocol::node::{DiffRequest, HeadState, SnapshotRef, WorkdirSpec};

/// Local-only snapshot ref prefix (12 §4.6).
pub const SNAPSHOT_REF_PREFIX: &str = "refs/ut/snap/";

/// Default timeout for local git commands (snapshot, status, diff, worktree).
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Default timeout for remote git network operations (`fetch`).
pub const DEFAULT_GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git command failed ({args}): {stderr}")]
    CommandFailed { args: String, stderr: String },
    #[error("git command timed out after {timeout_secs}s ({args})")]
    TimedOut { args: String, timeout_secs: u64 },
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid workdir specification: {0}")]
    InvalidWorkdir(String),
    #[error("refusing non-snapshot ref: {0}")]
    InvalidSnapshotRef(String),
}

/// Process-wide per-mirror lock table so concurrent worktree/fetch operations targeting the same
/// headless bare mirror serialize cleanly without racing `git init` / `git fetch`.
fn mirror_lock(mirror: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let table = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = table.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .entry(mirror.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn kill_git_group(pid: u32) {
    // `kill -- -0` would signal our own process group (R3-L3); callers check too, this is the backstop.
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid;
}

fn git_cmd(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Result<String, GitError> {
    git_cmd_with_timeout(dir, args, extra_env, DEFAULT_GIT_TIMEOUT)
}

fn git_cmd_with_timeout(
    dir: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> Result<String, GitError> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(st) => break st,
            None => {
                if Instant::now() >= deadline {
                    kill_git_group(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(GitError::TimedOut {
                        args: args.join(" "),
                        timeout_secs: timeout.as_secs(),
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };

    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    if !status.success() {
        return Err(GitError::CommandFailed {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&stdout).to_string())
}

/// Sanitize a lane ID for safe, collision-free use as a single git ref path component.
///
/// Appends a short SHA-256 digest of the raw input so distinct lane IDs such as `console:main`
/// and `console_main` never map to the same ref or worktree path.
pub fn sanitize_ref_segment(raw: &str) -> String {
    let mut readable = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            readable.push(ch);
        } else {
            readable.push('_');
        }
    }
    if readable.is_empty() {
        readable.push_str("lane");
    }
    let mut h = Sha256::new();
    h.update(raw.as_bytes());
    let digest = h.finalize();
    let suffix: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("{readable}-{suffix}")
}

/// Strip embedded `user:pass@` credentials from a git remote URL before reporting over `/node/v1`.
pub fn sanitize_remote_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://")
        && let Some((_, host_and_path)) = rest.split_once('@')
    {
        return format!("{scheme}://{host_and_path}");
    }
    trimmed.to_string()
}

/// Return `true` if `path` is inside a git working tree.
pub fn is_git_repo(path: &Path) -> bool {
    git_cmd(path, &["rev-parse", "--is-inside-work-tree"], &[])
        .map(|s| s.trim() == "true")
        .unwrap_or(false)
}

/// Return the next unused monotonic `turn_seq` under `refs/ut/snap/<lane>/<epoch>/` so restarting
/// a session never overwrites prior snapshots.
pub fn next_snapshot_seq(repo: &Path, lane: &str, epoch: Epoch) -> u64 {
    if !is_git_repo(repo) {
        return 1;
    }
    let prefix = format!(
        "{SNAPSHOT_REF_PREFIX}{}/{epoch}/",
        sanitize_ref_segment(lane)
    );
    let Ok(out) = git_cmd(repo, &["for-each-ref", "--format=%(refname)", &prefix], &[]) else {
        return 1;
    };
    let max_existing = out
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .filter_map(|s| s.trim().parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    max_existing.saturating_add(1)
}

/// Create a local-only snapshot commit at `refs/ut/snap/<lane>/<epoch>/<turn_seq>` (12 §4.6).
///
/// Uses an isolated temporary `GIT_INDEX_FILE` so the user's real staging area, working tree, and
/// `HEAD` remain completely untouched. Never touches any git remote.
pub fn create_turn_snapshot(
    repo: &Path,
    lane: &str,
    epoch: Epoch,
    turn_seq: u64,
) -> Result<SnapshotRef, GitError> {
    if !is_git_repo(repo) {
        return Err(GitError::InvalidWorkdir(format!(
            "{} is not a git repository",
            repo.display()
        )));
    }
    let tmp_index = NamedTempFile::new()?;
    let index_path = tmp_index.path().to_string_lossy().into_owned();
    // Remove the empty temp file first so git creates a valid fresh index file.
    let _ = std::fs::remove_file(tmp_index.path());
    let env = [("GIT_INDEX_FILE", index_path.as_str())];

    let parent_head = git_cmd(repo, &["rev-parse", "--verify", "HEAD"], &[])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(ref head) = parent_head {
        git_cmd(repo, &["read-tree", head], &env)?;
    }
    git_cmd(repo, &["add", "-A"], &env)?;
    let tree = git_cmd(repo, &["write-tree"], &env)?.trim().to_string();

    let safe_lane = sanitize_ref_segment(lane);
    let git_ref = format!("{SNAPSHOT_REF_PREFIX}{safe_lane}/{epoch}/{turn_seq}");
    let msg = format!("ut local snapshot lane={lane} epoch={epoch} turn={turn_seq}");

    let commit_env = [
        ("GIT_AUTHOR_NAME", "UnTread Snapshot"),
        ("GIT_AUTHOR_EMAIL", "ut@localhost"),
        ("GIT_COMMITTER_NAME", "UnTread Snapshot"),
        ("GIT_COMMITTER_EMAIL", "ut@localhost"),
    ];
    let commit = match parent_head {
        Some(ref head) => git_cmd(
            repo,
            &["commit-tree", &tree, "-p", head, "-m", &msg],
            &commit_env,
        )?,
        None => git_cmd(repo, &["commit-tree", &tree, "-m", &msg], &commit_env)?,
    }
    .trim()
    .to_string();

    git_cmd(repo, &["update-ref", &git_ref, &commit], &[])?;
    let _ = std::fs::remove_file(&index_path);

    Ok(SnapshotRef { git_ref, commit })
}

/// Restore the working tree to a previously created local snapshot under `refs/ut/snap/`.
///
/// Uses a temporary `GIT_INDEX_FILE` so the user's real staging index is NOT overwritten, and
/// removes non-ignored working-tree files that were added after the snapshot was taken.
pub fn restore_snapshot(repo: &Path, git_ref: &str) -> Result<(), GitError> {
    if !git_ref.starts_with(SNAPSHOT_REF_PREFIX) {
        return Err(GitError::InvalidSnapshotRef(git_ref.to_string()));
    }
    let snap_tree_raw = git_cmd(repo, &["ls-tree", "-r", "-z", "--name-only", git_ref], &[])?;
    let snap_files: HashSet<&str> = snap_tree_raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .collect();

    let current_raw = git_cmd(
        repo,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        &[],
    )?;
    for rel in current_raw.split('\0').filter(|s| !s.is_empty()) {
        if !snap_files.contains(rel) {
            let full = repo.join(rel);
            if full.exists() {
                let _ = std::fs::remove_file(&full);
                // Clean up newly emptied parent directories inside the repo.
                let mut cur = full.parent();
                while let Some(dir) = cur {
                    if dir == repo {
                        break;
                    }
                    if std::fs::remove_dir(dir).is_err() {
                        break;
                    }
                    cur = dir.parent();
                }
            }
        }
    }

    let tmp_index = NamedTempFile::new()?;
    let index_path = tmp_index.path().to_string_lossy().into_owned();
    let _ = std::fs::remove_file(tmp_index.path());
    let env = [("GIT_INDEX_FILE", index_path.as_str())];

    git_cmd(repo, &["read-tree", git_ref], &env)?;
    git_cmd(repo, &["checkout-index", "-a", "-f"], &env)?;
    let _ = std::fs::remove_file(&index_path);
    Ok(())
}

/// Inspect the repository's current branch, HEAD commit, unpushed commit count, and dirty files.
pub fn inspect_head_state(repo: &Path) -> Option<HeadState> {
    if !is_git_repo(repo) {
        return None;
    }
    let commit = git_cmd(repo, &["rev-parse", "--verify", "HEAD"], &[])
        .ok()?
        .trim()
        .to_string();
    let branch = git_cmd(repo, &["symbolic-ref", "--short", "HEAD"], &[])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let repo_id = git_cmd(repo, &["remote", "get-url", "origin"], &[])
        .ok()
        .map(|s| sanitize_remote_url(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| repo.display().to_string());
    // Prefer upstream comparison when configured; otherwise count commits unreachable from any remote.
    let ahead = git_cmd(repo, &["rev-list", "--count", "@{u}..HEAD"], &[])
        .or_else(|_| {
            git_cmd(
                repo,
                &["rev-list", "--count", "HEAD", "--not", "--remotes"],
                &[],
            )
        })
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let dirty = git_cmd(
        repo,
        &["status", "--porcelain", "--untracked-files=all"],
        &[],
    )
    .ok()
    .map(|out| {
        out.lines()
            .filter_map(|line| line.get(3..).map(|p| p.trim().to_string()))
            .filter(|p| !p.is_empty())
            .collect()
    })
    .unwrap_or_default();

    Some(HeadState {
        repo: repo_id,
        branch,
        commit,
        ahead,
        dirty,
    })
}

/// List untracked files that exist only on this machine (not committed in git).
pub fn list_local_only_files(repo: &Path) -> Vec<String> {
    if !is_git_repo(repo) {
        return vec![];
    }
    git_cmd(repo, &["ls-files", "--others", "--exclude-standard"], &[])
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Snapshot of a git workspace's `HEAD` and working tree (including untracked files) for D23
/// before/after review & patrol auditing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    pub head: Option<String>,
    /// Map of relative path → `(porcelain_status, Option<file_sha256>)`.
    pub entries: BTreeMap<String, (String, Option<[u8; 32]>)>,
}

fn hash_file_if_present(path: &Path) -> Option<[u8; 32]> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).ok()?;
        let mut h = Sha256::new();
        h.update(b"symlink:");
        h.update(target.to_string_lossy().as_bytes());
        return Some(h.finalize().into());
    }
    if !meta.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().into())
}

/// Capture `HEAD` and `git status --porcelain --untracked-files=all` (plus file hashes for dirty /
/// untracked paths) so D23 review/patrol can detect any mutation including further edits to
/// already-dirty files.
pub fn capture_workspace_snapshot(repo: &Path) -> Option<WorkspaceSnapshot> {
    if !is_git_repo(repo) {
        return None;
    }
    let head = git_cmd(repo, &["rev-parse", "--verify", "HEAD"], &[])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let porcelain = git_cmd(
        repo,
        &["status", "--porcelain=v1", "--untracked-files=all", "-z"],
        &[],
    )
    .ok()?;
    let mut entries = BTreeMap::new();
    let mut iter = porcelain.split('\0').filter(|s| !s.is_empty());
    while let Some(rec) = iter.next() {
        if rec.len() < 4 {
            continue;
        }
        let status = rec[..2].to_string();
        let path = rec[3..].to_string();
        // Renamed / copied entries emit a second NUL-terminated original path in `-z` output.
        // Record the original path too so `git mv old new` reports both `old` and `new`.
        if (status.starts_with('R')
            || status.starts_with('C')
            || status.ends_with('R')
            || status.ends_with('C'))
            && let Some(orig_path) = iter.next()
        {
            let orig_digest = hash_file_if_present(&repo.join(orig_path));
            entries
                .entry(orig_path.to_string())
                .or_insert_with(|| (format!("{status}:orig"), orig_digest));
        }
        let digest = hash_file_if_present(&repo.join(&path));
        entries.insert(path, (status, digest));
    }
    Some(WorkspaceSnapshot { head, entries })
}

/// Compare two [`WorkspaceSnapshot`]s captured before and after a D23 review/patrol turn.
///
/// Returns the sorted deduplicated list of files (or HEAD change) modified during the turn.
pub fn diff_workspace_snapshots(
    repo: &Path,
    before: &WorkspaceSnapshot,
    after: &WorkspaceSnapshot,
) -> Vec<String> {
    let mut changed = BTreeSet::new();
    if before.head != after.head {
        let mut added_commit_files = false;
        if let (Some(b), Some(a)) = (&before.head, &after.head)
            && let Ok(out) = git_cmd(repo, &["diff", "--name-only", b, a, "--"], &[])
        {
            for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
                changed.insert(line.to_string());
                added_commit_files = true;
            }
        }
        if !added_commit_files {
            let b_short = before
                .head
                .as_deref()
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("none");
            let a_short = after
                .head
                .as_deref()
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("none");
            changed.insert(format!("HEAD ({b_short}..{a_short})"));
        }
    }
    for path in before.entries.keys().chain(after.entries.keys()) {
        if before.entries.get(path) != after.entries.get(path) {
            changed.insert(path.clone());
        }
    }
    changed.into_iter().collect()
}

/// Ensure a per-lane git worktree exists for `repo` (12 §4.6).
pub fn ensure_worktree(
    repo: &Path,
    worktrees_root: &Path,
    lane: &str,
    branch: Option<&str>,
) -> Result<PathBuf, GitError> {
    ensure_worktree_inner(repo, worktrees_root, lane, branch, false)
}

fn ensure_worktree_inner(
    repo: &Path,
    worktrees_root: &Path,
    lane: &str,
    branch: Option<&str>,
    from_remote_mirror: bool,
) -> Result<PathBuf, GitError> {
    std::fs::create_dir_all(worktrees_root)?;
    let safe_lane = sanitize_ref_segment(lane);
    let target = worktrees_root.join(&safe_lane);

    // If the worktree already exists, resolving `start_point` is best-effort: a deleted remote
    // branch must NOT block opening an existing worktree!
    if target.exists() && is_git_repo(&target) {
        let start_point = if from_remote_mirror {
            resolve_mirror_start_ref(repo, branch).ok()
        } else {
            Some(branch.unwrap_or("HEAD").to_string())
        };
        if let Some(sp) = start_point {
            // Fast-forward cleanly to the latest fetched commit when possible (D19), without ever
            // discarding unpushed local commits or dirty working-tree edits.
            let clean = git_cmd(&target, &["status", "--porcelain"], &[])
                .map(|s| s.trim().is_empty())
                .unwrap_or(false);
            if clean {
                let _ = git_cmd(&target, &["merge", "--ff-only", &sp], &[]);
            }
        }
        return Ok(target);
    }

    let start_point = if from_remote_mirror {
        resolve_mirror_start_ref(repo, branch)?
    } else {
        branch.unwrap_or("HEAD").to_string()
    };

    let target_str = target.to_string_lossy().into_owned();
    let wt_branch = format!("ut/{safe_lane}");
    // Create branch `ut/<lane>` at `start_point`; if already created, check it out or detach.
    let created_branch = git_cmd(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            &wt_branch,
            &target_str,
            &start_point,
        ],
        &[],
    )
    .is_ok();
    if created_branch {
        if from_remote_mirror && start_point.starts_with("origin/") {
            let _ = git_cmd(
                &target,
                &["branch", "--set-upstream-to", &start_point, &wt_branch],
                &[],
            );
            // Local branch `ut/<lane>` differs from upstream `origin/<branch>`; set
            // `push.default=upstream` so bare `git push` inside the VPS worktree works.
            let _ = git_cmd(&target, &["config", "push.default", "upstream"], &[]);
        }
    } else if git_cmd(repo, &["worktree", "add", &target_str, &wt_branch], &[]).is_ok() {
        if from_remote_mirror {
            let _ = git_cmd(&target, &["config", "push.default", "upstream"], &[]);
        }
    } else {
        git_cmd(
            repo,
            &["worktree", "add", "--detach", &target_str, &start_point],
            &[],
        )?;
    }
    Ok(target)
}

fn resolve_mirror_start_ref(mirror: &Path, branch: Option<&str>) -> Result<String, GitError> {
    if let Some(b) = branch {
        let remote_ref = format!("origin/{b}");
        if git_cmd(mirror, &["rev-parse", "--verify", &remote_ref], &[]).is_ok() {
            return Ok(remote_ref);
        }
        if git_cmd(mirror, &["rev-parse", "--verify", b], &[]).is_ok() {
            return Ok(b.to_string());
        }
        return Err(GitError::InvalidWorkdir(format!(
            "branch `{b}` not found in remote mirror"
        )));
    }
    // No branch specified: pick `origin/HEAD`, or `origin/main`, or `origin/master`, or first remote ref.
    for candidate in ["origin/HEAD", "origin/main", "origin/master"] {
        if git_cmd(mirror, &["rev-parse", "--verify", candidate], &[]).is_ok() {
            return Ok(candidate.to_string());
        }
    }
    let refs = git_cmd(
        mirror,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/remotes/origin/",
        ],
        &[],
    )?;
    refs.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "origin/HEAD")
        .map(str::to_string)
        .ok_or_else(|| GitError::InvalidWorkdir("remote mirror has no branches".into()))
}

/// Remove a worktree previously created for a lane (only invoked on explicit `WorktreeRemove`).
pub fn remove_worktree(worktree_path: &Path) -> Result<(), GitError> {
    if !worktree_path.exists() {
        return Ok(());
    }
    // Find the main common git dir so `git worktree remove` succeeds even from outside the repo.
    let path_str = worktree_path.to_string_lossy().into_owned();
    if let Ok(common) = git_cmd(worktree_path, &["rev-parse", "--git-common-dir"], &[]) {
        let common_dir = PathBuf::from(common.trim());
        let repo_root = common_dir.parent().unwrap_or(worktree_path);
        let _ = git_cmd(
            repo_root,
            &["worktree", "remove", "--force", &path_str],
            &[],
        );
    }
    if worktree_path.exists() {
        std::fs::remove_dir_all(worktree_path)?;
    }
    Ok(())
}

/// Node-owned parent of workdir-less lanes' cwds (`<cache_root>/scratch/<key>`).
pub const SCRATCH_DIR: &str = "scratch";
/// Lanes whose scratch dir goes away with them (one task / action each).
const ONE_SHOT_PREFIXES: &[&str] = &["task:", "act:"];
/// A one-shot lane's scratch dir left behind (node crashed before `Release`) is swept after this.
const SCRATCH_STALE: Duration = Duration::from_secs(24 * 3600);

fn scratch_key(lane: &str) -> String {
    // 128 bits: lanes never share a dir by collision.
    Sha256::digest(lane.as_bytes())[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `path` as a real, private (0700) directory: created without following anything; an existing
/// symlink or non-directory is refused, so a planted link can't redirect the agent's cwd.
fn ensure_private_dir(path: &Path) -> Result<(), GitError> {
    let refuse = || {
        GitError::InvalidWorkdir(format!(
            "{} is not a plain directory (symlink or file); refusing",
            path.display()
        ))
    };
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => return Err(refuse()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                b.mode(0o700);
            }
            match b.create(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            let m = std::fs::symlink_metadata(path)?;
            if m.file_type().is_symlink() || !m.is_dir() {
                return Err(refuse());
            }
        }
        Err(e) => return Err(e.into()),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// `true` when `path` is a workdir-less lane's scratch dir: not a project, no snapshots or HEAD
/// reports for it.
pub fn is_scratch_dir(cache_root: &Path, path: &Path) -> bool {
    path.parent() == Some(cache_root.join(SCRATCH_DIR).as_path())
}

/// The cwd of a lane with no directory and no repo (the main chat, a thread outside any project):
/// `<cache_root>/scratch/<key>`, private and symlink-checked. It is made its own (empty) git repo,
/// so git discovery stops there and never climbs into a repo above it (a dotfiles repo holding
/// `$HOME` or `~/.config`).
fn lane_scratch_dir(cache_root: &Path, lane: &str) -> Result<PathBuf, GitError> {
    std::fs::create_dir_all(cache_root)?;
    let root = cache_root.join(SCRATCH_DIR);
    ensure_private_dir(&root)?;
    #[cfg(unix)]
    {
        // A cache root someone else owns (e.g. under a shared temp dir) could be swapped under us.
        use std::os::unix::fs::MetadataExt;
        let ours = std::fs::symlink_metadata(&root)?.uid();
        let cache_meta = std::fs::symlink_metadata(cache_root)?;
        if cache_meta.file_type().is_symlink() || cache_meta.uid() != ours {
            return Err(GitError::InvalidWorkdir(format!(
                "{} is a symlink or belongs to another user; refusing it as the node cache",
                cache_root.display()
            )));
        }
    }
    let key = scratch_key(lane);
    let dir = root.join(&key);
    ensure_private_dir(&dir)?;
    let git = dir.join(".git");
    match std::fs::symlink_metadata(&git) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(GitError::InvalidWorkdir(format!(
                "{} is not a plain directory; refusing",
                git.display()
            )));
        }
        Err(_) => {
            git_cmd(&dir, &["init", "-q"], &[])?;
        }
    }
    // Which lane a dir belongs to, for the sweep (kept outside the agent's cwd).
    let _ = std::fs::write(root.join(format!("{key}.lane")), lane);
    Ok(dir)
}

fn is_one_shot(lane: &str) -> bool {
    ONE_SHOT_PREFIXES.iter().any(|p| lane.starts_with(p))
}

/// Removes a one-shot lane's scratch dir (called on `Release`); other lanes keep theirs.
pub fn remove_lane_scratch_dir(cache_root: &Path, lane: &str) {
    if !is_one_shot(lane) {
        return;
    }
    let root = cache_root.join(SCRATCH_DIR);
    let key = scratch_key(lane);
    let dir = root.join(&key);
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_file(root.join(format!("{key}.lane")));
}

/// Startup sweep: one-shot lanes' scratch dirs untouched for [`SCRATCH_STALE`] (a crash skipped
/// their `Release`).
pub fn sweep_scratch_dirs(cache_root: &Path) {
    let root = cache_root.join(SCRATCH_DIR);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for e in entries.flatten() {
        let marker = e.path();
        if marker.extension().and_then(|x| x.to_str()) != Some("lane") {
            continue;
        }
        let Ok(lane) = std::fs::read_to_string(&marker) else {
            continue;
        };
        let stale = std::fs::metadata(&marker)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= SCRATCH_STALE);
        if stale {
            remove_lane_scratch_dir(cache_root, lane.trim());
        }
    }
}

/// Resolve a [`WorkdirSpec`] into a concrete working directory, supporting local paths, worktrees
/// (§4.6), and headless VPS remote clone/fetch (D19).
pub fn prepare_workdir(
    spec: &WorkdirSpec,
    cache_root: &Path,
    lane: &str,
) -> Result<PathBuf, GitError> {
    let worktrees_root = cache_root.join("worktrees");
    if let Some(ref local_path) = spec.path {
        let p = PathBuf::from(local_path);
        if spec.worktree && is_git_repo(&p) {
            return ensure_worktree(&p, &worktrees_root, lane, spec.branch.as_deref());
        }
        return Ok(p);
    }

    // Headless VPS takeover (D19): keep remote branches strictly under `refs/remotes/origin/*`
    // so `fetch --prune` NEVER prunes or conflicts with local `refs/heads/ut/*` worktree branches.
    // No directory and no repo (the main chat, a thread outside any project): the agent still needs
    // a cwd. Give the lane its own scratch dir under the node cache, its own empty repo so git never
    // climbs into a repo above it.
    let Some(remote) = spec.remote.as_deref() else {
        return lane_scratch_dir(cache_root, lane);
    };
    let mut h = Sha256::new();
    h.update(remote.as_bytes());
    let key: String = h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mirrors_root = cache_root.join("mirrors");
    std::fs::create_dir_all(&mirrors_root)?;
    let mirror = mirrors_root.join(key);
    let mirror_str = mirror.to_string_lossy().into_owned();

    // Serialize bare mirror init, fetch, and worktree creation per mirror path so concurrent
    // lanes targeting the same remote never race `git init` or `git fetch`.
    let lock = mirror_lock(&mirror);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

    if !mirror.join("HEAD").exists() {
        git_cmd(&mirrors_root, &["init", "--bare", "-q", &mirror_str], &[])?;
    }
    if git_cmd(&mirror, &["remote", "get-url", "origin"], &[]).is_err() {
        git_cmd(&mirror, &["remote", "add", "origin", remote], &[])?;
    } else {
        git_cmd(&mirror, &["remote", "set-url", "origin", remote], &[])?;
    }
    git_cmd(
        &mirror,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
        &[],
    )?;
    // Allow bare `git push` from per-lane `ut/<lane>` worktrees tracking `origin/<branch>`.
    git_cmd(&mirror, &["config", "push.default", "upstream"], &[])?;

    git_cmd_with_timeout(
        &mirror,
        &[
            "fetch",
            "--prune",
            "origin",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
        &[],
        DEFAULT_GIT_FETCH_TIMEOUT,
    )?;

    ensure_worktree_inner(&mirror, &worktrees_root, lane, spec.branch.as_deref(), true)
}

/// Async (`spawn_blocking`) wrapper around [`prepare_workdir`].
pub async fn prepare_workdir_async(
    spec: WorkdirSpec,
    cache_root: PathBuf,
    lane: String,
) -> Result<PathBuf, GitError> {
    tokio::task::spawn_blocking(move || prepare_workdir(&spec, &cache_root, &lane))
        .await
        .map_err(|e| GitError::InvalidWorkdir(format!("git task join error: {e}")))?
}

/// Async (`spawn_blocking`) wrapper around [`compute_git_diff`].
pub async fn compute_git_diff_async(req: DiffRequest) -> Result<DiffPayload, GitError> {
    tokio::task::spawn_blocking(move || compute_git_diff(&req))
        .await
        .map_err(|e| GitError::InvalidWorkdir(format!("git task join error: {e}")))?
}

/// Async (`spawn_blocking`) wrapper around [`create_turn_snapshot`].
pub async fn create_turn_snapshot_async(
    repo: PathBuf,
    lane: String,
    epoch: Epoch,
    turn_seq: u64,
) -> Result<SnapshotRef, GitError> {
    tokio::task::spawn_blocking(move || create_turn_snapshot(&repo, &lane, epoch, turn_seq))
        .await
        .map_err(|e| GitError::InvalidWorkdir(format!("git task join error: {e}")))?
}

/// Safely restores `snapshot_ref` after capturing an automatic undo backup snapshot of the current
/// working tree so every rewind remains reversible.
pub fn restore_snapshot_with_backup(
    repo: &Path,
    lane: &str,
    snapshot_ref: &str,
) -> Result<Option<String>, GitError> {
    if !is_git_repo(repo) {
        return Err(GitError::InvalidWorkdir(format!(
            "{} is not a git repository",
            repo.display()
        )));
    }
    let backup_seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1);
    let backup = create_turn_snapshot(repo, &format!("{lane}/pre-rewind"), 0, backup_seq)
        .ok()
        .map(|s| s.git_ref);
    restore_snapshot(repo, snapshot_ref)?;
    Ok(backup)
}

/// Async (`spawn_blocking`) wrapper around [`restore_snapshot_with_backup`].
pub async fn restore_snapshot_with_backup_async(
    repo: PathBuf,
    lane: String,
    snapshot_ref: String,
) -> Result<Option<String>, GitError> {
    tokio::task::spawn_blocking(move || restore_snapshot_with_backup(&repo, &lane, &snapshot_ref))
        .await
        .map_err(|e| GitError::InvalidWorkdir(format!("git task join error: {e}")))?
}

/// Async (`spawn_blocking`) wrapper around [`inspect_head_state`].
pub async fn inspect_head_state_async(repo: PathBuf) -> Option<HeadState> {
    tokio::task::spawn_blocking(move || inspect_head_state(&repo))
        .await
        .ok()
        .flatten()
}

/// Async (`spawn_blocking`) wrapper around [`next_snapshot_seq`].
pub async fn next_snapshot_seq_async(repo: PathBuf, lane: String, epoch: Epoch) -> u64 {
    tokio::task::spawn_blocking(move || next_snapshot_seq(&repo, &lane, epoch))
        .await
        .unwrap_or(1)
}

/// Async (`spawn_blocking`) wrapper around [`remove_worktree`].
pub async fn remove_worktree_async(worktree_path: PathBuf) -> Result<(), GitError> {
    tokio::task::spawn_blocking(move || remove_worktree(&worktree_path))
        .await
        .map_err(|e| GitError::InvalidWorkdir(format!("git task join error: {e}")))?
}

/// Async (`spawn_blocking`) wrapper around [`capture_workspace_snapshot`].
pub async fn capture_workspace_snapshot_async(repo: PathBuf) -> Option<WorkspaceSnapshot> {
    tokio::task::spawn_blocking(move || capture_workspace_snapshot(&repo))
        .await
        .ok()
        .flatten()
}

/// Async (`spawn_blocking`) wrapper around [`diff_workspace_snapshots`].
pub async fn diff_workspace_snapshots_async(
    repo: PathBuf,
    before: WorkspaceSnapshot,
    after: WorkspaceSnapshot,
) -> Vec<String> {
    tokio::task::spawn_blocking(move || diff_workspace_snapshots(&repo, &before, &after))
        .await
        .unwrap_or_default()
}

/// Compute unified diff and per-file stats for `/node/v1` `NodeCmd::GitDiff` and §4.2 reviews.
pub fn compute_git_diff(req: &DiffRequest) -> Result<DiffPayload, GitError> {
    let repo = Path::new(&req.path);
    if !is_git_repo(repo) {
        return Err(GitError::InvalidWorkdir(format!(
            "{} is not a git repository",
            repo.display()
        )));
    }
    for (label, val) in [("base", req.base.as_deref()), ("head", req.head.as_deref())] {
        if let Some(v) = val
            && v.starts_with('-')
        {
            return Err(GitError::InvalidWorkdir(format!(
                "invalid git revision for {label}: {v:?}"
            )));
        }
    }

    let range_arg: Option<String> = match (&req.base, &req.head) {
        (Some(b), Some(h)) => Some(format!("{b}..{h}")),
        (Some(b), None) => Some(b.clone()),
        (None, Some(h)) => Some(h.clone()),
        (None, None) => None,
    };

    let mut numstat_args = vec!["diff", "--numstat", "--end-of-options"];
    let mut diff_args = vec!["diff", "--end-of-options"];
    if let Some(ref r) = range_arg {
        numstat_args.push(r.as_str());
        diff_args.push(r.as_str());
    }
    numstat_args.push("--");
    diff_args.push("--");

    let numstat = git_cmd(repo, &numstat_args, &[])?;
    let mut files = Vec::new();
    for line in numstat.lines() {
        let mut parts = line.split('\t');
        let added = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let removed = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        if let Some(path) = parts.next()
            && !path.is_empty()
        {
            files.push(DiffFileStat {
                path: path.to_string(),
                added,
                removed,
            });
        }
    }

    let unified_raw = git_cmd(repo, &diff_args, &[])?;
    let max_bytes = req.max_inline_bytes.map(|n| n as usize);
    let unified = match max_bytes {
        Some(limit) if unified_raw.len() > limit => None,
        _ => Some(unified_raw),
    };

    Ok(DiffPayload {
        files,
        unified,
        blob: None,
    })
}

#[cfg(test)]
mod tests {

    use super::*;
    use tempfile::TempDir;

    fn no_workdir() -> WorkdirSpec {
        WorkdirSpec {
            path: None,
            remote: None,
            branch: None,
            worktree: false,
        }
    }

    #[test]
    fn a_lane_without_path_or_remote_gets_its_own_scratch_dir() {
        let cache = TempDir::new().unwrap();
        let a = prepare_workdir(&no_workdir(), cache.path(), "console:main").unwrap();
        assert!(a.is_dir() && a.starts_with(cache.path().join(SCRATCH_DIR)));
        assert!(is_scratch_dir(cache.path(), &a));
        assert_eq!(
            prepare_workdir(&no_workdir(), cache.path(), "console:main").unwrap(),
            a
        );
        assert_ne!(
            prepare_workdir(&no_workdir(), cache.path(), "th_other").unwrap(),
            a
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&a).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
    }

    /// Wiring ⑤ M4: the node cache inside a dotfiles repo (`$HOME` or `~/.config` under git) must
    /// not make the scratch lane part of that repo: discovery stops at the scratch dir.
    #[test]
    fn scratch_dir_inside_a_repo_never_resolves_to_that_repo() {
        let home = TempDir::new().unwrap();
        init_repo(home.path());
        git_cmd(
            home.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/dotfiles.git",
            ],
            &[],
        )
        .unwrap();
        let cache = home.path().join(".config/ut/node");
        let dir = prepare_workdir(&no_workdir(), &cache, "console:main").unwrap();
        let top = git_cmd(&dir, &["rev-parse", "--show-toplevel"], &[]).unwrap();
        assert_eq!(
            std::fs::canonicalize(top.trim()).unwrap(),
            std::fs::canonicalize(&dir).unwrap(),
            "git resolves to the scratch dir itself"
        );
        assert!(git_cmd(&dir, &["remote", "get-url", "origin"], &[]).is_err());
        // Nothing of the outer repo shows up from inside.
        let status = git_cmd(&dir, &["status", "--porcelain"], &[]).unwrap();
        assert!(!status.contains("app.txt"), "{status}");
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_symlink_is_refused_as_a_scratch_dir() {
        let cache = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        let root = cache.path().join(SCRATCH_DIR);
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.join(scratch_key("console:main")))
            .unwrap();
        assert!(prepare_workdir(&no_workdir(), cache.path(), "console:main").is_err());
        // The scratch root itself as a link is refused too.
        let cache2 = TempDir::new().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), cache2.path().join(SCRATCH_DIR)).unwrap();
        assert!(prepare_workdir(&no_workdir(), cache2.path(), "console:main").is_err());
    }

    #[test]
    fn one_shot_scratch_dirs_go_with_the_lane() {
        let cache = TempDir::new().unwrap();
        let task = prepare_workdir(&no_workdir(), cache.path(), "task:t1").unwrap();
        let main = prepare_workdir(&no_workdir(), cache.path(), "console:main").unwrap();
        remove_lane_scratch_dir(cache.path(), "task:t1");
        remove_lane_scratch_dir(cache.path(), "console:main");
        assert!(!task.exists(), "one-shot lane's dir removed");
        assert!(main.exists(), "the main chat keeps its dir");
        // The sweep leaves fresh dirs alone.
        let again = prepare_workdir(&no_workdir(), cache.path(), "act:a1").unwrap();
        sweep_scratch_dirs(cache.path());
        assert!(again.exists());
    }

    fn init_repo(dir: &Path) {
        git_cmd(dir, &["init", "-q"], &[]).unwrap();
        git_cmd(dir, &["config", "user.name", "tester"], &[]).unwrap();
        git_cmd(dir, &["config", "user.email", "ut@localhost"], &[]).unwrap();
        std::fs::write(dir.join("app.txt"), "v1\n").unwrap();
        git_cmd(dir, &["add", "."], &[]).unwrap();
        git_cmd(dir, &["commit", "-qm", "init"], &[]).unwrap();
    }

    #[test]
    fn sanitize_ref_segment_avoids_collisions() {
        assert_ne!(
            sanitize_ref_segment("console:main"),
            sanitize_ref_segment("console_main")
        );
    }

    #[test]
    fn local_snapshot_preserves_index_removes_extra_files_and_never_pushes_to_remote() {
        let tmp = TempDir::new().unwrap();
        let remote = tmp.path().join("remote.git");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        git_cmd(&remote, &["init", "--bare", "-q"], &[]).unwrap();

        init_repo(&repo);
        git_cmd(
            &repo,
            &["remote", "add", "origin", &remote.display().to_string()],
            &[],
        )
        .unwrap();
        let head_branch = git_cmd(&repo, &["symbolic-ref", "--short", "HEAD"], &[])
            .unwrap()
            .trim()
            .to_string();
        git_cmd(&repo, &["push", "-u", "origin", &head_branch], &[]).unwrap();

        // Stage a distinct change in the user's real index, plus uncommitted edit & untracked file.
        std::fs::write(repo.join("staged.txt"), "user-staged\n").unwrap();
        git_cmd(&repo, &["add", "staged.txt"], &[]).unwrap();
        std::fs::write(repo.join("app.txt"), "v2-unsaved\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "local-only\n").unwrap();

        let index_before = git_cmd(&repo, &["diff", "--cached", "--name-only"], &[]).unwrap();
        let status_before = git_cmd(&repo, &["status", "--porcelain"], &[]).unwrap();
        let head_before = git_cmd(&repo, &["rev-parse", "HEAD"], &[]).unwrap();

        assert_eq!(next_snapshot_seq(&repo, "console:main", 7), 1);
        let snap = create_turn_snapshot(&repo, "console:main", 7, 1).unwrap();
        assert!(snap.git_ref.starts_with("refs/ut/snap/console_main-"));
        assert!(snap.git_ref.ends_with("/7/1"));
        assert_eq!(next_snapshot_seq(&repo, "console:main", 7), 2);

        // Real git index, working tree, and HEAD are untouched.
        assert_eq!(
            git_cmd(&repo, &["status", "--porcelain"], &[]).unwrap(),
            status_before
        );
        assert_eq!(
            git_cmd(&repo, &["rev-parse", "HEAD"], &[]).unwrap(),
            head_before
        );

        // Even after explicit `git push origin --all`, remote has ZERO refs/ut/snap/* refs.
        git_cmd(&repo, &["push", "origin", "--all"], &[]).unwrap();
        let remote_refs = git_cmd(&remote, &["for-each-ref", "refs/ut/snap"], &[]).unwrap();
        assert!(remote_refs.trim().is_empty(), "snapshot leaked to remote!");

        // Clobber file and create an extra file after snapshot, then restore:
        // restored content matches snapshot, extra file is deleted, and real index is preserved!
        std::fs::write(repo.join("app.txt"), "corrupted\n").unwrap();
        std::fs::write(repo.join("added_later.txt"), "remove me\n").unwrap();
        restore_snapshot(&repo, &snap.git_ref).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("app.txt")).unwrap(),
            "v2-unsaved\n"
        );
        assert!(
            !repo.join("added_later.txt").exists(),
            "file added after snapshot must be removed on restore"
        );
        assert_eq!(
            git_cmd(&repo, &["diff", "--cached", "--name-only"], &[]).unwrap(),
            index_before,
            "restore_snapshot must not clobber user's git index"
        );
    }

    #[test]
    fn headless_remote_mirror_preserves_unpushed_commits_and_fast_forwards_on_reuse() {
        let tmp = TempDir::new().unwrap();
        let remote = tmp.path().join("remote.git");
        let src = tmp.path().join("src");
        let cache = tmp.path().join("vps-cache");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        git_cmd(&remote, &["init", "--bare", "-q"], &[]).unwrap();
        init_repo(&src);
        let branch = git_cmd(&src, &["symbolic-ref", "--short", "HEAD"], &[])
            .unwrap()
            .trim()
            .to_string();
        git_cmd(
            &src,
            &["remote", "add", "origin", &remote.display().to_string()],
            &[],
        )
        .unwrap();
        git_cmd(&src, &["push", "origin", &branch], &[]).unwrap();

        let spec = WorkdirSpec {
            path: None,
            remote: Some(remote.display().to_string()),
            branch: Some(branch.clone()),
            worktree: true,
        };

        // 1. Initial checkout on lane A; make an unpushed local commit on `ut/<lane>`.
        let wt_a = prepare_workdir(&spec, &cache, "lane-a").unwrap();
        assert_eq!(
            std::fs::read_to_string(wt_a.join("app.txt")).unwrap(),
            "v1\n"
        );
        git_cmd(&wt_a, &["config", "user.name", "tester"], &[]).unwrap();
        git_cmd(&wt_a, &["config", "user.email", "ut@localhost"], &[]).unwrap();
        std::fs::write(wt_a.join("local.txt"), "unpushed\n").unwrap();
        git_cmd(&wt_a, &["add", "local.txt"], &[]).unwrap();
        git_cmd(&wt_a, &["commit", "-qm", "unpushed local commit"], &[]).unwrap();
        let head_a = git_cmd(&wt_a, &["rev-parse", "HEAD"], &[]).unwrap();

        // 2. Push a new commit to remote from `src`; re-running `prepare_workdir` for lane A
        //    must NOT drop lane A's unpushed commit or fail with exit 128!
        std::fs::write(src.join("app.txt"), "v2-remote\n").unwrap();
        git_cmd(&src, &["add", "app.txt"], &[]).unwrap();
        git_cmd(&src, &["commit", "-qm", "remote v2"], &[]).unwrap();
        git_cmd(&src, &["push", "origin", &branch], &[]).unwrap();

        let wt_a_again = prepare_workdir(&spec, &cache, "lane-a").unwrap();
        assert_eq!(wt_a_again, wt_a);
        assert_eq!(
            git_cmd(&wt_a_again, &["rev-parse", "HEAD"], &[]).unwrap(),
            head_a,
            "mirror fetch must never drop unpushed local worktree commits"
        );
        assert!(wt_a_again.join("local.txt").exists());

        // 3. Lane B has no local commits; push v3 to remote and verify reusing lane B fast-forwards!
        let wt_b = prepare_workdir(&spec, &cache, "lane-b").unwrap();
        assert_eq!(
            std::fs::read_to_string(wt_b.join("app.txt")).unwrap(),
            "v2-remote\n"
        );
        std::fs::write(src.join("app.txt"), "v3-remote\n").unwrap();
        git_cmd(&src, &["add", "app.txt"], &[]).unwrap();
        git_cmd(&src, &["commit", "-qm", "remote v3"], &[]).unwrap();
        git_cmd(&src, &["push", "origin", &branch], &[]).unwrap();

        let wt_b_again = prepare_workdir(&spec, &cache, "lane-b").unwrap();
        assert_eq!(
            std::fs::read_to_string(wt_b_again.join("app.txt")).unwrap(),
            "v3-remote\n",
            "reused clean worktree must fast-forward to latest remote commit"
        );

        remove_worktree(&wt_a).unwrap();
        remove_worktree(&wt_b).unwrap();
        assert!(!wt_a.exists() && !wt_b.exists());
    }

    #[test]
    fn inspect_head_state_counts_unpushed_commits_without_upstream() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        // No remote / no upstream configured: 1 commit exists locally, unreachable from remotes.
        let st1 = inspect_head_state(&repo).unwrap();
        assert_eq!(st1.ahead, 1);

        std::fs::write(repo.join("app.txt"), "v2\n").unwrap();
        git_cmd(&repo, &["add", "app.txt"], &[]).unwrap();
        git_cmd(&repo, &["commit", "-qm", "second"], &[]).unwrap();
        let st2 = inspect_head_state(&repo).unwrap();
        assert_eq!(st2.ahead, 2);
    }

    #[test]
    fn compute_git_diff_rejects_option_like_revisions() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let err = compute_git_diff(&DiffRequest {
            path: repo.display().to_string(),
            base: Some("--output=/tmp/evil".into()),
            head: None,
            max_inline_bytes: None,
        })
        .unwrap_err();
        assert!(matches!(err, GitError::InvalidWorkdir(_)));
    }

    #[test]
    fn sanitize_remote_strips_credentials() {
        let with_creds = ["https://user:pass", "git.localhost/org/repo.git"].join("@");
        assert_eq!(
            sanitize_remote_url(&with_creds),
            "https://git.localhost/org/repo.git"
        );
        assert_eq!(
            sanitize_remote_url("git@github.com:org/repo.git"),
            "git@github.com:org/repo.git"
        );
    }

    #[test]
    fn vps_worktree_supports_bare_git_push_and_deleted_remote_branch_reuse() {
        let tmp = TempDir::new().unwrap();
        let remote = tmp.path().join("remote.git");
        let src = tmp.path().join("src");
        let cache = tmp.path().join("vps-cache");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        git_cmd(&remote, &["init", "--bare", "-q"], &[]).unwrap();
        init_repo(&src);
        git_cmd(
            &src,
            &["remote", "add", "origin", &remote.display().to_string()],
            &[],
        )
        .unwrap();
        git_cmd(&src, &["checkout", "-b", "feat/topic"], &[]).unwrap();
        git_cmd(&src, &["push", "origin", "feat/topic"], &[]).unwrap();

        let spec = WorkdirSpec {
            path: None,
            remote: Some(remote.display().to_string()),
            branch: Some("feat/topic".into()),
            worktree: true,
        };
        let wt = prepare_workdir(&spec, &cache, "lane-push").unwrap();
        git_cmd(&wt, &["config", "user.name", "tester"], &[]).unwrap();
        git_cmd(&wt, &["config", "user.email", "ut@localhost"], &[]).unwrap();
        std::fs::write(wt.join("pushed.txt"), "from vps\n").unwrap();
        git_cmd(&wt, &["add", "pushed.txt"], &[]).unwrap();
        git_cmd(&wt, &["commit", "-qm", "vps commit"], &[]).unwrap();

        // Item 8: bare `git push` inside VPS worktree (branch `ut/<lane>` -> upstream `origin/feat/topic`) must succeed!
        git_cmd(&wt, &["push"], &[]).unwrap();
        let remote_log =
            git_cmd(&remote, &["log", "-1", "--pretty=%s", "feat/topic"], &[]).unwrap();
        assert_eq!(remote_log.trim(), "vps commit");

        // Item 6: deleting the remote branch must NOT prevent re-opening the existing worktree!
        git_cmd(&src, &["push", "origin", "--delete", "feat/topic"], &[]).unwrap();
        let wt_again = prepare_workdir(&spec, &cache, "lane-push").unwrap();
        assert_eq!(wt_again, wt);
        assert!(wt_again.join("pushed.txt").exists());
    }

    #[tokio::test]
    async fn concurrent_mirror_prepare_workdir_is_serialized_without_race() {
        let tmp = TempDir::new().unwrap();
        let remote = tmp.path().join("remote.git");
        let src = tmp.path().join("src");
        let cache = tmp.path().join("vps-cache");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        git_cmd(&remote, &["init", "--bare", "-q"], &[]).unwrap();
        init_repo(&src);
        let branch = git_cmd(&src, &["symbolic-ref", "--short", "HEAD"], &[])
            .unwrap()
            .trim()
            .to_string();
        git_cmd(
            &src,
            &["remote", "add", "origin", &remote.display().to_string()],
            &[],
        )
        .unwrap();
        git_cmd(&src, &["push", "origin", &branch], &[]).unwrap();

        let mut handles = Vec::new();
        for i in 0..8 {
            let spec = WorkdirSpec {
                path: None,
                remote: Some(remote.display().to_string()),
                branch: Some(branch.clone()),
                worktree: true,
            };
            let cache_c = cache.clone();
            handles.push(tokio::spawn(async move {
                prepare_workdir_async(spec, cache_c, format!("concurrent-lane-{i}")).await
            }));
        }
        for h in handles {
            let path = h
                .await
                .unwrap()
                .expect("concurrent prepare_workdir must succeed");
            assert!(path.join("app.txt").exists());
        }
    }

    #[test]
    fn workspace_snapshot_diff_detects_new_edited_already_dirty_and_head_changes() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        // Pre-existing dirty file before review starts.
        std::fs::write(repo.join("app.txt"), "dirty-before\n").unwrap();
        let before = capture_workspace_snapshot(&repo).unwrap();
        let no_diff = diff_workspace_snapshots(&repo, &before, &before);
        assert!(no_diff.is_empty());

        // During review: mutate already-dirty file, create untracked file, and create a commit.
        std::fs::write(repo.join("app.txt"), "dirty-after-review\n").unwrap();
        std::fs::write(repo.join("sneaky.txt"), "untracked\n").unwrap();
        std::fs::write(repo.join("committed.txt"), "oops\n").unwrap();
        git_cmd(&repo, &["add", "committed.txt"], &[]).unwrap();
        git_cmd(&repo, &["commit", "-qm", "unexpected commit"], &[]).unwrap();

        let after = capture_workspace_snapshot(&repo).unwrap();
        let changed = diff_workspace_snapshots(&repo, &before, &after);
        assert!(changed.contains(&"app.txt".to_string()), "{changed:?}");
        assert!(changed.contains(&"sneaky.txt".to_string()), "{changed:?}");
        assert!(
            changed.contains(&"committed.txt".to_string()),
            "{changed:?}"
        );
    }

    #[test]
    fn workspace_snapshot_diff_reports_both_paths_on_uncommitted_git_mv() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let before = capture_workspace_snapshot(&repo).unwrap();
        git_cmd(&repo, &["mv", "app.txt", "renamed.txt"], &[]).unwrap();
        let after = capture_workspace_snapshot(&repo).unwrap();

        let changed = diff_workspace_snapshots(&repo, &before, &after);
        assert!(
            changed.contains(&"app.txt".to_string()),
            "git mv must report original path: {changed:?}"
        );
        assert!(
            changed.contains(&"renamed.txt".to_string()),
            "git mv must report new path: {changed:?}"
        );

        // No further changes -> diff must be empty.
        let again = capture_workspace_snapshot(&repo).unwrap();
        assert!(diff_workspace_snapshots(&repo, &after, &again).is_empty());
    }

    #[test]
    fn restore_snapshot_with_backup_creates_undoable_backup_and_restores_cleanly() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        std::fs::write(repo.join("app.txt"), "turn-1\n").unwrap();
        let snap1 = create_turn_snapshot(&repo, "th_rewind", 1, 1).unwrap();

        std::fs::write(repo.join("app.txt"), "turn-2\n").unwrap();
        std::fs::write(repo.join("extra.txt"), "added-in-turn-2\n").unwrap();

        let backup = restore_snapshot_with_backup(&repo, "th_rewind", &snap1.git_ref)
            .unwrap()
            .expect("expected pre-rewind backup ref");
        assert_eq!(
            std::fs::read_to_string(repo.join("app.txt")).unwrap(),
            "turn-1\n"
        );
        assert!(!repo.join("extra.txt").exists());

        // Restoring the automatic backup brings turn-2 back cleanly (undoable rewind).
        restore_snapshot(&repo, &backup).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("app.txt")).unwrap(),
            "turn-2\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("extra.txt")).unwrap(),
            "added-in-turn-2\n"
        );
    }
}
