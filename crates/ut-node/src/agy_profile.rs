//! Why an agy turn can hang before its first token (live 12-10).
//!
//! agy loads the skills and plugins of the owner's profile before it answers a turn, following the
//! symlinks under `~/.gemini/config` and `~/.agents` (D25: agy runs on the owner's own profile). When a
//! link points into a folder the node's process can't read without the OS stepping in (macOS: a launchd
//! job reading `~/Documents`, `~/Desktop`, `~/Downloads`, iCloud), the read blocks, agy never lists its
//! slash commands and the turn never answers. The node can't fix that itself; it names the links so the
//! owner can grant access or move the skill.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// Profile folders agy walks for skills and plugins, relative to the agent's `HOME`.
pub const PROFILE_ROOTS: &[&str] = &[
    ".gemini/config",
    ".gemini/antigravity-cli/skills",
    ".agents",
];

/// How long one link may take to open before it counts as stuck.
pub const LINK_OPEN_TIMEOUT: Duration = Duration::from_secs(3);

const MAX_DEPTH: usize = 6;
const MAX_LINKS: usize = 256;

/// A profile symlink whose target did not open in time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckLink {
    pub link: PathBuf,
    pub target: PathBuf,
}

/// Targets whose open is still blocked from an earlier check. A blocked open can't be cancelled, so a
/// later check reports it again instead of starting one more stuck thread per probe retry.
static IN_FLIGHT: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

/// Profile symlinks under `home` whose targets don't open within `timeout`, in walk order.
///
/// Opens run on plain threads, not tokio's blocking pool: a runtime waits for blocking-pool tasks on
/// shutdown, and an open stuck in the kernel would hold the node's exit forever.
pub async fn stuck_links(home: &Path, timeout: Duration) -> Vec<StuckLink> {
    let walk_home = home.to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(profile_links(&walk_home));
    });
    let Ok(Ok(links)) = tokio::time::timeout(timeout, rx).await else {
        return vec![];
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    for (link, target) in links {
        if !seen.insert(target.clone()) {
            continue;
        }
        let already_stuck = {
            let mut busy = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
            !busy.insert(target.clone())
        };
        if already_stuck {
            pending.push((link, target, None));
            continue;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let open_target = target.clone();
        std::thread::spawn(move || {
            // Only "does it come back" matters; a missing or refused target fails fast and agy skips it.
            let _ = std::fs::File::open(&open_target);
            IN_FLIGHT
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&open_target);
            let _ = tx.send(());
        });
        pending.push((link, target, Some(rx)));
    }

    let mut stuck = Vec::new();
    for (link, target, rx) in pending {
        let returned = match rx {
            Some(rx) => tokio::time::timeout_at(deadline, rx).await.is_ok(),
            None => false,
        };
        if !returned {
            stuck.push(StuckLink { link, target });
        }
    }
    stuck
}

/// `(link, target)` for every symlink under the profile roots, without following any of them.
fn profile_links(home: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    for root in PROFILE_ROOTS {
        walk(&home.join(root), 0, &mut out);
    }
    out
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, PathBuf)>) {
    if depth > MAX_DEPTH || out.len() >= MAX_LINKS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_LINKS {
            return;
        }
        let Ok(ft) = entry.file_type() else { continue };
        let path = entry.path();
        if ft.is_symlink() {
            if let Ok(t) = std::fs::read_link(&path) {
                let target = if t.is_absolute() { t } else { dir.join(t) };
                out.push((path, target));
            }
        } else if ft.is_dir() && entry.file_name() != "node_modules" {
            walk(&path, depth + 1, out);
        }
    }
}

/// Text appended to a failed agy probe turn that sent nothing: what agy was likely doing, and which
/// profile links the node itself could not open.
pub async fn stall_hint(home: Option<&Path>, listed_commands: bool) -> String {
    let mut hint = String::from("; agy sent nothing in the turn");
    if !listed_commands {
        hint.push_str(
            " and never listed its slash commands, so it was likely still loading its skills/plugins",
        );
    }
    let Some(home) = home else {
        return hint;
    };
    let stuck = stuck_links(home, LINK_OPEN_TIMEOUT).await;
    if stuck.is_empty() {
        return hint;
    }
    let shown: Vec<String> = stuck
        .iter()
        .take(5)
        .map(|s| format!("{} -> {}", s.link.display(), s.target.display()))
        .collect();
    let more = stuck.len().saturating_sub(shown.len());
    hint.push_str(&format!(
        "; these profile links did not open within {}s from the node's process: {}{}. Give the node's process access to that folder (macOS: a launchd job needs its own grant) or move the skill out of it",
        LINK_OPEN_TIMEOUT.as_secs(),
        shown.join(", "),
        if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        }
    ));
    hint
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn walk_finds_absolute_and_relative_links_without_following_them() {
        let home = TempDir::new().unwrap();
        let skills = home.path().join(".agents/skills");
        std::fs::create_dir_all(&skills).unwrap();
        let real = home.path().join("elsewhere/skill-a");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, skills.join("a")).unwrap();
        std::os::unix::fs::symlink("../../elsewhere/skill-a", skills.join("b")).unwrap();
        // A link to a folder full of links must not be walked into.
        std::os::unix::fs::symlink(home.path().join(".agents"), skills.join("loop")).unwrap();

        let links = profile_links(home.path());
        let names: Vec<_> = links
            .iter()
            .map(|(l, _)| l.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(links.len(), 3, "{links:?}");
        assert!(names.contains(&"a".into()) && names.contains(&"b".into()));
        let b = links.iter().find(|(l, _)| l.ends_with("b")).unwrap();
        assert_eq!(b.1, skills.join("../../elsewhere/skill-a"));
    }

    #[tokio::test]
    async fn readable_and_dangling_links_are_not_stuck() {
        let home = TempDir::new().unwrap();
        let skills = home.path().join(".gemini/config/skills");
        std::fs::create_dir_all(&skills).unwrap();
        let real = home.path().join("skill-ok");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, skills.join("ok")).unwrap();
        std::os::unix::fs::symlink(home.path().join("gone"), skills.join("dangling")).unwrap();
        assert!(
            stuck_links(home.path(), Duration::from_secs(2))
                .await
                .is_empty()
        );
    }
}
