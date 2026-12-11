//! §4.3 Long-term rules managed section in user-level agent rule files & session-level injection.
//!
//! - Writes a single managed block delimited by `<!-- UT:MANAGED:START hash=... -->` /
//!   `<!-- UT:MANAGED:END -->` into each agent's **user-level** rule file (`~/.claude/CLAUDE.md`,
//!   `~/.gemini/GEMINI.md`, `~/.codex/AGENTS.md`).
//! - Preserves all user-authored text outside the markers.
//! - Never writes into any git repository; UT persona and lane context stay strictly session-level.

use std::path::{Path, PathBuf};

use ut_protocol::node::{CommandOutcome, Injection, ManagedRules, RuleFileState};

use crate::progress::ProgressRecord;
use crate::redact::Redactor;

// One block format for hub and node (§4.3): markers, normalized hash and splice live in
// `ut_protocol::mcp`, so a block the hub renders and one the node writes can't drift.
use ut_protocol::mcp::{
    MANAGED_END_MARKER as END_MARKER, MANAGED_START_PREFIX as START_PREFIX,
    MANAGED_START_SUFFIX as START_SUFFIX,
};
pub use ut_protocol::mcp::{extract_managed_hash, hash_rules_text};

/// Prompt-level read-only reminder appended for D23 audited agents (`agy`/`pi`) whose native tool
/// permissions cannot be hard-restricted to read-only (kept across §4.7 session rollovers).
pub const D23_READ_ONLY_AUDIT_SUFFIX: &str = "\n\n[Read-only role (D23)] Do NOT modify, create, delete, or revert any files in the workspace.";

/// User-level rule file paths relative to `$HOME` (12 §4.3).
pub const USER_RULE_TARGETS: &[&str] =
    &[".claude/CLAUDE.md", ".gemini/GEMINI.md", ".codex/AGENTS.md"];

/// Resolve user-level agent rule file paths under `home`.
pub fn rule_file_paths(home: &Path) -> Vec<PathBuf> {
    USER_RULE_TARGETS.iter().map(|rel| home.join(rel)).collect()
}

/// The marked block for `hash` / `text` (`ut_protocol::mcp::render_managed_block`).
pub fn render_managed_block(hash: &str, text: &str) -> String {
    ut_protocol::mcp::render_managed_block(&ManagedRules {
        hash: hash.to_owned(),
        text: text.to_owned(),
    })
}

/// Replace only the UT-managed section in `existing`, preserving all surrounding user content
/// (`ut_protocol::mcp::splice_managed_section`).
pub fn splice_managed_section(existing: &str, hash: &str, text: &str) -> String {
    ut_protocol::mcp::splice_managed_section(
        existing,
        &ManagedRules {
            hash: hash.to_owned(),
            text: text.to_owned(),
        },
    )
}

/// Sync `ManagedRules` into every user-level agent rule file under `home` (`NodeCmd::RulesSync`).
///
/// Refuses to write if `rules.text` appears to contain credential material (defense in depth, 12 §3.1)
/// or managed-section marker strings (`<!-- UT:MANAGED:... -->`) that would corrupt marker boundaries.
pub fn sync_managed_rules(home: &Path, rules: &ManagedRules) -> CommandOutcome {
    if rules.text.contains(START_PREFIX)
        || rules.text.contains(END_MARKER)
        || rules.hash.contains(START_SUFFIX)
        || rules.hash.contains('\n')
        || rules.hash.contains('\r')
    {
        return CommandOutcome::Failed {
            class: ut_protocol::api::types::ErrorClass::Other,
            message:
                "refusing RulesSync: managed rules text/hash contains reserved UT:MANAGED marker"
                    .into(),
        };
    }

    // The hash goes into the marker line: it must be exactly the text's hash (64 lowercase hex), so
    // nothing in it can close the comment early.
    if rules.hash != hash_rules_text(&rules.text) {
        return CommandOutcome::Failed {
            class: ut_protocol::api::types::ErrorClass::Other,
            message: "refusing RulesSync: hash does not match the rules text".into(),
        };
    }

    let redactor = Redactor::new();
    if redactor.redact(&rules.text) != rules.text {
        return CommandOutcome::Failed {
            class: ut_protocol::api::types::ErrorClass::Other,
            message: "refusing RulesSync: managed rules text matched a secret pattern".into(),
        };
    }

    let mut files = Vec::new();
    for path in rule_file_paths(home) {
        let state = sync_one_file(&path, &rules.hash, &rules.text);
        files.push(state);
    }

    CommandOutcome::RulesSynced {
        hash: rules.hash.clone(),
        files,
    }
}

/// Resolve symlink chains so updating a symlinked rule file writes to its target instead of
/// replacing the symlink with a regular file (even when the target does not exist yet).
fn resolve_write_target(path: &Path) -> std::io::Result<PathBuf> {
    let mut cur = path.to_path_buf();
    for _ in 0..16 {
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&cur)?;
                cur = if link.is_absolute() {
                    link
                } else {
                    cur.parent().unwrap_or_else(|| Path::new(".")).join(link)
                };
            }
            Ok(_) => return Ok(cur),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(cur),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("symlink loop resolving {}", path.display()),
    ))
}

fn sync_one_file(path: &Path, hash: &str, text: &str) -> RuleFileState {
    let display = path.display().to_string();
    let result = (|| -> std::io::Result<()> {
        let target = resolve_write_target(path)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing = match std::fs::read_to_string(&target) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        if extract_managed_hash(&existing).as_deref() == Some(hash) {
            // Already up to date; check exact block equality before skipping write.
            let expected = splice_managed_section(&existing, hash, text);
            if expected == existing {
                return Ok(());
            }
        }
        let updated = splice_managed_section(&existing, hash, text);
        let tmp = target.with_extension("md.ut.tmp");
        std::fs::write(&tmp, updated)?;
        std::fs::rename(&tmp, &target)?;
        Ok(())
    })();

    match result {
        Ok(()) => RuleFileState {
            path: display,
            ok: true,
            error: None,
        },
        Err(e) => RuleFileState {
            path: display,
            ok: false,
            error: Some(e.to_string()),
        },
    }
}

/// Read the current managed rules hash under `home` for `NodeHello.rules_hash`.
///
/// Returns `Some(hash)` only if every user-level rule file exists and carries the exact same hash,
/// so a missing or diverged file causes the hub to re-send `RulesSync`.
pub fn read_current_rules_hash(home: &Path) -> Option<String> {
    let mut agreed: Option<String> = None;
    for path in rule_file_paths(home) {
        let content = std::fs::read_to_string(&path).ok()?;
        let hash = extract_managed_hash(&content)?;
        match &agreed {
            None => agreed = Some(hash),
            Some(prev) if prev == &hash => {}
            Some(_) => return None,
        }
    }
    agreed
}

/// Read the managed rules body text (without markers) from the first available user rule file.
pub fn read_managed_rules_text(home: &Path) -> Option<String> {
    rule_file_paths(home).into_iter().find_map(|path| {
        let content = std::fs::read_to_string(&path).ok()?;
        ut_protocol::mcp::extract_managed_text(&content)
    })
}

/// Assemble the session-level system persona string (12 §4.3, §4.7):
/// combines UT persona + lane context (`injection.system`), optional re-injected long-term rules,
/// optional `resume_context` (handoff text), and optional §4.7 progress record.
///
/// Never touches any repository file.
pub fn build_session_persona(
    injection: &Injection,
    rules_text: Option<&str>,
    progress: Option<&ProgressRecord>,
) -> String {
    let mut parts = Vec::new();
    if !injection.system.trim().is_empty() {
        parts.push(injection.system.trim().to_string());
    }
    if let Some(rules) = rules_text.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("## Long-Term Rules\n{}", rules.trim()));
    }
    if let Some(resume) = injection
        .resume_context
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        parts.push(format!("## Session Resume Context\n{}", resume.trim()));
    }
    if let Some(prog) = progress {
        parts.push(prog.render_block());
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn node_and_hub_agree_on_hash_and_block() {
        // The hub renders from normalized text (CRLF, trailing blanks); the node must report and
        // write the very same hash and block, or `NodeHello.rules_hash` never matches.
        let raw = "- Be concise.  \r\n- No metaphors.\r\n\r\n";
        let hub = ut_protocol::mcp::managed_rules(raw);
        assert_eq!(hash_rules_text(raw), hub.hash);
        let dir = tempfile::TempDir::new().unwrap();
        assert!(matches!(
            sync_managed_rules(dir.path(), &hub),
            CommandOutcome::RulesSynced { .. }
        ));
        assert_eq!(read_current_rules_hash(dir.path()), Some(hub.hash.clone()));
        assert_eq!(read_managed_rules_text(dir.path()), Some(hub.text.clone()));
        let written = std::fs::read_to_string(dir.path().join(USER_RULE_TARGETS[0])).unwrap();
        assert!(written.contains(&ut_protocol::mcp::render_managed_block(&hub)));
    }

    #[test]
    fn splice_preserves_user_content_and_updates_idempotently() {
        let user = "# My personal rules\nAlways use tabs.\n";
        let v1 = splice_managed_section(user, "h1", "- Be concise.");
        assert!(v1.starts_with(
            "# My personal rules\nAlways use tabs.\n\n<!-- UT:MANAGED:START hash=h1 -->"
        ));
        assert!(v1.contains("- Be concise."));
        assert_eq!(extract_managed_hash(&v1).as_deref(), Some("h1"));

        let with_footer = format!("{v1}\n# Personal footer\nKeep me.\n");
        let v2 = splice_managed_section(&with_footer, "h2", "- No metaphors.");
        assert!(v2.contains("Always use tabs."));
        assert!(v2.contains("# Personal footer\nKeep me."));
        assert!(v2.contains("- No metaphors."));
        assert!(!v2.contains("- Be concise."));
        assert_eq!(extract_managed_hash(&v2).as_deref(), Some("h2"));
    }

    #[test]
    fn sync_writes_all_user_rule_files_and_rejects_secrets() {
        let home = TempDir::new().unwrap();
        let claude_file = home.path().join(".claude/CLAUDE.md");
        std::fs::create_dir_all(claude_file.parent().unwrap()).unwrap();
        std::fs::write(&claude_file, "User custom line\n").unwrap();

        let text = "1. Overview before details.\n2. Keep replies short.";
        let hash = hash_rules_text(text);
        let outcome = sync_managed_rules(
            home.path(),
            &ManagedRules {
                hash: hash.clone(),
                text: text.into(),
            },
        );
        match outcome {
            CommandOutcome::RulesSynced { hash: h, files } => {
                assert_eq!(h, hash);
                assert_eq!(files.len(), USER_RULE_TARGETS.len());
                assert!(files.iter().all(|f| f.ok));
            }
            other => panic!("expected RulesSynced: {other:?}"),
        }

        assert_eq!(
            read_current_rules_hash(home.path()).as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(read_managed_rules_text(home.path()).as_deref(), Some(text));
        assert!(
            std::fs::read_to_string(&claude_file)
                .unwrap()
                .contains("User custom line")
        );

        // Secret-bearing rules text is rejected.
        let fake_key = ["sk", "ant", "api03-abcdefghij123456"].join("-");
        let bad = sync_managed_rules(
            home.path(),
            &ManagedRules {
                hash: "bad".into(),
                text: format!("use key {fake_key}"),
            },
        );
        assert!(matches!(bad, CommandOutcome::Failed { .. }));

        // Rules text containing UT:MANAGED markers is rejected (prevents repeated growth).
        let marker_bad = sync_managed_rules(
            home.path(),
            &ManagedRules {
                hash: "bad-marker".into(),
                text: format!("rule 1\n{END_MARKER}\nextra"),
            },
        );
        assert!(matches!(marker_bad, CommandOutcome::Failed { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn sync_preserves_symlinks_by_writing_target() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let dotfiles = tmp.path().join("dotfiles");
        std::fs::create_dir_all(home.join(".gemini")).unwrap();
        std::fs::create_dir_all(&dotfiles).unwrap();
        let real_file = dotfiles.join("GEMINI.md");
        std::fs::write(&real_file, "# Dotfile rules\n").unwrap();
        let link = home.join(".gemini/GEMINI.md");
        std::os::unix::fs::symlink(&real_file, &link).unwrap();

        let text = "1. Keep replies crisp.";
        let res = sync_managed_rules(
            &home,
            &ManagedRules {
                hash: hash_rules_text(text),
                text: text.into(),
            },
        );
        assert!(matches!(res, CommandOutcome::RulesSynced { .. }));
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "symlink must not be replaced by a regular file"
        );
        let target_body = std::fs::read_to_string(&real_file).unwrap();
        assert!(target_body.contains("# Dotfile rules"));
        assert!(target_body.contains("1. Keep replies crisp."));
    }
}
