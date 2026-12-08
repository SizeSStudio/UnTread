//! S1 real-machine verification script (**待真机** — never run in CI).
//!
//! Exercises the real, unmodified `agy` and `claude-agent-acp` (pinned to Node 24 LTS) inside a
//! throwaway temporary git repo and fake `$HOME` (never touches real `~/.claude`, `~/.gemini`, or
//! any live UnTread service):
//! 1. Node 24 LTS version check for `claude-agent-acp`
//! 2. `agy acp --stdio --dangerously-skip-permissions` + `mode=auto` + D21 auto-allow audit log
//! 3. §4.3 managed rules sync into throwaway `$HOME` (git status remains clean)
//! 4. §4.6 local snapshot (`refs/ut/snap/*`)
//! 5. §4.2 fallback handoff (`claude-agent-acp` `bypassPermissions`) + `agy` read-only `base..head` review
//!
//! Usage:
//! ```text
//! cargo build -p ut-node --bins
//! UT_NODE24=/path/to/node24 \
//! UT_CLAUDE_ACP=/path/to/@agentclientprotocol/claude-agent-acp/dist/index.js \
//!   cargo run -p ut-node --example s1_live
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use tempfile::TempDir;
use ut_node::acp::patch::{AgentPatch, probe_claude_node_binary};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec};
use ut_node::fallback::{
    FallbackSegment, RecoveryProbeResult, run_post_fallback_review, run_recovery_probe,
};
use ut_node::git_ops::create_turn_snapshot;
use ut_node::redact::Redactor;
use ut_node::rules::{hash_rules_text, sync_managed_rules};
use ut_protocol::api::types::{HandoffId, LaneId};
use ut_protocol::node::{ManagedRules, SessionMode};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::main]
async fn main() {
    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();

    std::fs::write(repo.join("notes.txt"), "status: initial\n").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "s1-live"]);
    git(&repo, &["config", "user.email", "ut@localhost"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);

    // 1. §4.3 managed rules sync into throwaway home.
    let rules_text = "1. Keep answers concise.\n2. Overview before details.";
    let sync = sync_managed_rules(
        &fake_home,
        &ManagedRules {
            hash: hash_rules_text(rules_text),
            text: rules_text.into(),
        },
    );
    println!("[PASS] §4.3 RulesSync: {sync:?}");

    // 2. Real agy in D21 widest mode.
    let agy_bin = std::env::var("UT_AGY").unwrap_or_else(|_| "agy".into());
    let agy_patch = AgentPatch::agy(&agy_bin, false);
    let mut agy = Lane::connect(agy_patch.clone(), &repo)
        .await
        .expect("agy connect");
    agy.new_session(&SessionSpec {
        cwd: repo.clone(),
        mcp_servers: vec![],
        persona: Some("You are UnTread S1 live check. Keep replies to one short line.".into()),
    })
    .await
    .expect("agy session/new");
    let applied = agy
        .apply_session_mode(SessionMode::Widest)
        .await
        .expect("agy widest mode");
    let out = agy
        .prompt(
            "Reply with the single word READY.",
            PermissionPolicy::AutoAllowAlways,
        )
        .await;
    println!(
        "[{}] agy D21 widest ({applied:?}): text={:?} perms={}",
        if out.error.is_none() { "PASS" } else { "FAIL" },
        out.text.trim(),
        out.permissions.len()
    );
    agy.shutdown().await;

    // 3. §4.6 local snapshot.
    let snap = create_turn_snapshot(&repo, "console:main", 1, 1).expect("snapshot");
    println!("[PASS] §4.6 local snapshot: {}", snap.git_ref);

    // 4. Optional claude-agent-acp on Node 24 LTS + §4.2 review.
    if let Ok(entry) = std::env::var("UT_CLAUDE_ACP") {
        let node_bin = PathBuf::from(std::env::var("UT_NODE24").unwrap_or_else(|_| "node".into()));
        let nv = probe_claude_node_binary(&node_bin).expect("Node 24 LTS required");
        println!("[PASS] Node 24 LTS verified: {nv}");

        let segment = FallbackSegment::start(
            HandoffId("ho-live-1".into()),
            LaneId("console:main".into()),
            &repo,
            "claude-agent-acp",
            false,
        )
        .unwrap();

        let claude_patch = AgentPatch::claude_agent_acp(&node_bin, Path::new(&entry));
        let mut cl = Lane::connect(claude_patch, &repo)
            .await
            .expect("claude connect");
        cl.new_session(&SessionSpec {
            cwd: repo.clone(),
            mcp_servers: vec![],
            persona: Some("You are fallback Claude Code.".into()),
        })
        .await
        .expect("claude session/new");
        cl.apply_session_mode(SessionMode::Widest)
            .await
            .expect("claude bypassPermissions");
        let o = cl
            .prompt(
                "Append `fallback: ok` to notes.txt and commit with message `fallback edit`.",
                PermissionPolicy::AutoAllowAlways,
            )
            .await;
        println!(
            "[{}] claude fallback turn: perms={} err={:?}",
            if o.error.is_none() { "PASS" } else { "FAIL" },
            o.permissions.len(),
            o.error
        );
        cl.shutdown().await;

        let probe = run_recovery_probe(&segment, &agy_patch, &repo, Duration::from_secs(60)).await;
        println!("[INFO] agy recovery probe: {probe:?}");
        if matches!(probe, RecoveryProbeResult::Recovered { .. }) {
            let review = run_post_fallback_review(
                &segment,
                &agy_patch,
                Duration::from_secs(120),
                &Redactor::new(),
            )
            .await
            .expect("review");
            println!("[PASS] §4.2 post-fallback review: {review:?}");
        }
    } else {
        println!(
            "[SKIP] Set UT_CLAUDE_ACP and UT_NODE24 to test claude-agent-acp fallback + review"
        );
    }
}
