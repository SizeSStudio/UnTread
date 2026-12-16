//! Local git branch discovery for the dossier's branch picker. Runs the system `git` with a short
//! timeout and treats every failure (not a directory, not a repo, no git, slow disk) as "no
//! branches": the picker then only offers `当前分支`.

use std::io::Read as _;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Each `git` call gets this long before it is killed.
pub const GIT_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Branches listed at most.
pub const MAX_BRANCHES: usize = 200;

fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let mut child = crate::platform::command_with_resolved_path("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Read on a side thread so a long listing can't fill the pipe and stall the child.
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = reader.join().ok()?;
    status.success().then_some(text)
}

/// `(current branch, local branches)` of the repo holding `dir`; `(None, [])` when `dir` is not a
/// local git working tree. A detached `HEAD` has no current branch.
pub fn list_local_git_branches(dir: &Path) -> (Option<String>, Vec<String>) {
    if !dir.is_absolute() || !dir.is_dir() {
        return (None, Vec::new());
    }
    let Some(listing) = git_output(dir, &["branch", "--format=%(refname:short)"]) else {
        return (None, Vec::new());
    };
    let branches: Vec<String> = listing
        .lines()
        .map(str::trim)
        .filter(|b| !b.is_empty() && !b.starts_with('('))
        .take(MAX_BRANCHES)
        .map(str::to_owned)
        .collect();
    let current = git_output(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s != "HEAD");
    (current, branches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_repos_and_missing_dirs_have_no_branches() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(list_local_git_branches(dir.path()), (None, Vec::new()));
        assert_eq!(
            list_local_git_branches(&dir.path().join("missing")),
            (None, Vec::new())
        );
        assert_eq!(
            list_local_git_branches(Path::new("relative/dir")),
            (None, Vec::new())
        );
    }

    #[test]
    fn lists_local_branches_of_a_repo() {
        let dir = tempfile::TempDir::new().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .env("GIT_AUTHOR_NAME", "demo")
                .env("GIT_AUTHOR_EMAIL", "ut@localhost")
                .env("GIT_COMMITTER_NAME", "demo")
                .env("GIT_COMMITTER_EMAIL", "ut@localhost")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        // No git on this machine: nothing to check.
        if !git(&["init", "-q", "-b", "main"]) {
            return;
        }
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        assert!(git(&["add", "."]));
        assert!(git(&["commit", "-q", "-m", "init"]));
        assert!(git(&["branch", "feat/x"]));
        let (current, branches) = list_local_git_branches(dir.path());
        assert_eq!(current.as_deref(), Some("main"));
        assert_eq!(branches, ["feat/x", "main"]);
    }
}
