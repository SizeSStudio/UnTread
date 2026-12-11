//! Live 12-10: under launchd the agy probe always timed out after 90 s. agy was stuck loading a skill
//! whose profile link pointed into `~/Documents`, which the launchd job could not read; it never listed
//! its slash commands and never answered. Real turns hung the same way, so the probe was right to fail.
//! These tests reproduce the stall with fake-acp: a FIFO with no writer stands in for the folder the
//! OS holds, so `open()` blocks just like agy's read did.
#![cfg(unix)] // FIFOs and unix symlinks; the stall is a macOS launchd case anyway.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::version::{ProbeBudget, probe_acp_agent};

fn fake_agy(home: &Path, script: Value) -> AgentPatch {
    let mut p = AgentPatch::generic(env!("CARGO_BIN_EXE_fake-acp"), vec![]);
    p.kind = AgentKind::Agy;
    p.set_env
        .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
    p.set_env.push(("HOME".into(), home.display().to_string()));
    p
}

/// A fictional owner profile: one skill linked to a readable folder, one into a folder that blocks.
struct Profile {
    home: TempDir,
    stuck_link: PathBuf,
}

fn profile() -> Profile {
    let home = TempDir::new().unwrap();
    let h = home.path();
    let skills = h.join(".agents/skills");
    std::fs::create_dir_all(&skills).unwrap();
    let held = h.join("Documents/skills");
    std::fs::create_dir_all(&held).unwrap();
    let fifo = held.join("stuck-skill");
    let st = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo");
    assert!(st.success());
    let readable = h.join("tools/fine-skill");
    std::fs::create_dir_all(&readable).unwrap();
    std::os::unix::fs::symlink(&readable, skills.join("fine-skill")).unwrap();
    let stuck_link = skills.join("stuck-skill");
    std::os::unix::fs::symlink(&fifo, &stuck_link).unwrap();
    Profile { home, stuck_link }
}

fn budget() -> ProbeBudget {
    ProbeBudget {
        start: Duration::from_secs(10),
        turn: Duration::from_secs(1),
    }
}

#[tokio::test]
async fn agy_stuck_on_a_profile_link_fails_the_probe_and_names_the_link() {
    let p = profile();
    let agy = fake_agy(
        p.home.path(),
        json!({
            "no_commands": true,
            "turns": [[ {"open": p.stuck_link.display().to_string()}, {"chunk": "OK"} ]]
        }),
    );
    let cwd = TempDir::new().unwrap();
    let probe = probe_acp_agent("agy", &agy, cwd.path(), false, budget()).await;
    let reason = probe.reason.clone().unwrap_or_default();
    assert!(
        !probe.ready,
        "agy can't answer, so the probe must fail: {probe:?}"
    );
    assert!(reason.contains("session/prompt timed out"), "{reason}");
    assert!(reason.contains("agy sent nothing in the turn"), "{reason}");
    assert!(
        reason.contains("never listed its slash commands"),
        "{reason}"
    );
    assert!(
        reason.contains(&p.stuck_link.display().to_string()),
        "the stuck link is named: {reason}"
    );
    assert!(
        !reason.contains("fine-skill"),
        "readable links are not: {reason}"
    );
}

#[tokio::test]
async fn agy_that_answers_passes_even_with_a_stuck_link_in_its_profile() {
    let p = profile();
    let agy = fake_agy(p.home.path(), json!({ "turns": [[ {"chunk": "OK"} ]] }));
    let cwd = TempDir::new().unwrap();
    let probe = probe_acp_agent("agy", &agy, cwd.path(), false, budget()).await;
    assert!(probe.ready, "{probe:?}");
}

#[tokio::test]
async fn agy_silent_for_another_reason_gets_no_link_blame() {
    let home = TempDir::new().unwrap();
    let agy = fake_agy(home.path(), json!({ "turns": [[ {"hang": true} ]] }));
    let cwd = TempDir::new().unwrap();
    let probe = probe_acp_agent("agy", &agy, cwd.path(), false, budget()).await;
    let reason = probe.reason.clone().unwrap_or_default();
    assert!(!probe.ready);
    assert!(reason.contains("agy sent nothing in the turn"), "{reason}");
    // It listed its commands, so no customization-loading claim, and no link was named.
    assert!(!reason.contains("slash commands"), "{reason}");
    assert!(!reason.contains("did not open"), "{reason}");
}
