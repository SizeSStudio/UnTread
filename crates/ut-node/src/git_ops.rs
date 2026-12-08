//! Local git snapshots (§4.6), per-lane worktrees, headless remote checkouts (D19), and `GitDiff`.
//!
//! Uses the host `git` CLI rather than pulling in heavy `gix` write/index crates: `git` gives exact
//! parity with worktrees, `.gitignore`, and temporary `GIT_INDEX_FILE` snapshots without disturbing
//! the user's real index or HEAD.
//!
//! **Strict §4.6 invariant**: snapshots live exclusively under local `refs/ut/snap/<lane>/<epoch>/<n>`
//! and are NEVER pushed to any remote.

use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use ut_protocol::api::types::Epoch;
use ut_protocol::api::views::{DiffFileStat, DiffPayload};
use ut_protocol::node::{DiffRequest, HeadState, SnapshotRef, WorkdirSpec};

/// Local-only snapshot ref prefix (12 §4.6).
pub const SNAPSHOT_REF_PREFIX: &str = "refs/ut/snap/";

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git command failed ({args}): {stderr}")]
    CommandFailed { args: String, stderr: String },
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid workdir specification: {0}")]
    InvalidWorkdir(String),
    #[error("refusing non-snapshot ref: {0}")]
    InvalidSnapshotRef(String),
}

fn git_cmd(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Result<String, GitError> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(GitError::CommandFailed {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Sanitize a lane ID for safe use as a single git ref path component.
pub fn sanitize_ref_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "lane".to_string()
    } else {
        out
    }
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
pub fn restore_snapshot(repo: &Path, git_ref: &str) -> Result<(), GitError> {
    if !git_ref.starts_with(SNAPSHOT_REF_PREFIX) {
        return Err(GitError::InvalidSnapshotRef(git_ref.to_string()));
    }
    git_cmd(repo, &["checkout", git_ref, "--", "."], &[])?;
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
    let ahead = git_cmd(repo, &["rev-list", "--count", "@{u}..HEAD"], &[])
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

/// Ensure a per-lane git worktree exists for `repo` (12 §4.6).
pub fn ensure_worktree(
    repo: &Path,
    worktrees_root: &Path,
    lane: &str,
    branch: Option<&str>,
) -> Result<PathBuf, GitError> {
    std::fs::create_dir_all(worktrees_root)?;
    let target = worktrees_root.join(sanitize_ref_segment(lane));
    if target.exists() && is_git_repo(&target) {
        return Ok(target);
    }
    let target_str = target.to_string_lossy().into_owned();
    let wt_branch = format!("ut/{}", sanitize_ref_segment(lane));
    let start_point = branch.unwrap_or("HEAD");
    // Try creating a new branch for the worktree; if it already exists, attach detached at start_point.
    if git_cmd(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            &wt_branch,
            &target_str,
            start_point,
        ],
        &[],
    )
    .is_err()
    {
        git_cmd(
            repo,
            &["worktree", "add", "--detach", &target_str, start_point],
            &[],
        )?;
    }
    Ok(target)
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

    // Headless VPS takeover (D19): pull latest branch from remote into cache and open a worktree.
    let remote = spec.remote.as_deref().ok_or_else(|| {
        GitError::InvalidWorkdir("workdir has neither local `path` nor `remote`".into())
    })?;
    let mut h = Sha256::new();
    h.update(remote.as_bytes());
    let key: String = h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mirror = cache_root.join("mirrors").join(key);
    std::fs::create_dir_all(cache_root.join("mirrors"))?;
    let mirror_str = mirror.to_string_lossy().into_owned();

    if !mirror.exists() {
        let out = Command::new("git")
            .args(["clone", "--bare", remote, &mirror_str])
            .output()?;
        if !out.status.success() {
            return Err(GitError::CommandFailed {
                args: format!("clone --bare {remote}"),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
    } else {
        git_cmd(
            &mirror,
            &["fetch", "--prune", "origin", "+refs/heads/*:refs/heads/*"],
            &[],
        )?;
    }

    ensure_worktree(&mirror, &worktrees_root, lane, spec.branch.as_deref())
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

    let range_arg: Option<String> = match (&req.base, &req.head) {
        (Some(b), Some(h)) => Some(format!("{b}..{h}")),
        (Some(b), None) => Some(b.clone()),
        (None, Some(h)) => Some(h.clone()),
        (None, None) => None,
    };

    let mut numstat_args = vec!["diff", "--numstat"];
    let mut diff_args = vec!["diff"];
    if let Some(ref r) = range_arg {
        numstat_args.push(r.as_str());
        diff_args.push(r.as_str());
    }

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

    fn init_repo(dir: &Path) {
        git_cmd(dir, &["init", "-q"], &[]).unwrap();
        git_cmd(dir, &["config", "user.name", "tester"], &[]).unwrap();
        git_cmd(dir, &["config", "user.email", "ut@localhost"], &[]).unwrap();
        std::fs::write(dir.join("app.txt"), "v1\n").unwrap();
        git_cmd(dir, &["add", "."], &[]).unwrap();
        git_cmd(dir, &["commit", "-qm", "init"], &[]).unwrap();
    }

    #[test]
    fn local_snapshot_preserves_status_restores_and_never_pushes_to_remote() {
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

        // Uncommitted modification + untracked file.
        std::fs::write(repo.join("app.txt"), "v2-unsaved\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "local-only\n").unwrap();

        let status_before = git_cmd(&repo, &["status", "--porcelain"], &[]).unwrap();
        let head_before = git_cmd(&repo, &["rev-parse", "HEAD"], &[]).unwrap();

        let snap = create_turn_snapshot(&repo, "console:main", 7, 1).unwrap();
        assert_eq!(snap.git_ref, "refs/ut/snap/console_main/7/1");

        // Real git index, working tree, and HEAD are untouched.
        assert_eq!(
            git_cmd(&repo, &["status", "--porcelain"], &[]).unwrap(),
            status_before
        );
        assert_eq!(
            git_cmd(&repo, &["rev-parse", "HEAD"], &[]).unwrap(),
            head_before
        );

        // Remote has ZERO refs/ut/snap/* refs.
        let remote_refs = git_cmd(&remote, &["for-each-ref", "refs/ut/snap"], &[]).unwrap();
        assert!(remote_refs.trim().is_empty(), "snapshot leaked to remote!");

        // Clobber file and restore from local snapshot.
        std::fs::write(repo.join("app.txt"), "corrupted\n").unwrap();
        restore_snapshot(&repo, &snap.git_ref).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("app.txt")).unwrap(),
            "v2-unsaved\n"
        );
    }

    #[test]
    fn headless_remote_checkout_and_worktree_lifecycle() {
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
            branch: Some(branch),
            worktree: true,
        };
        let wt = prepare_workdir(&spec, &cache, "th_42").unwrap();
        assert!(wt.join("app.txt").exists());
        assert_eq!(std::fs::read_to_string(wt.join("app.txt")).unwrap(), "v1\n");

        remove_worktree(&wt).unwrap();
        assert!(!wt.exists());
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
}
