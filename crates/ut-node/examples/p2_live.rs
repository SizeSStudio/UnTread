//! P2 live probe (12 §8): the generic adapter against the real, unmodified `agy acp --stdio` and against
//! `claude-agent-acp`, in a throwaway git repo. Not a test: it needs the owner's own agy / Claude logins.
//!
//! ```text
//! cargo build -p ut-node --bins
//! UT_CLAUDE_ACP=<dir>/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js \
//!   cargo run -p ut-node --example p2_live -- <empty work dir>
//! ```
//! Env: `UT_AGY` (default `agy`), `UT_NODE_BIN` (default `node`), `UT_CLAUDE_ACP` (skip claude when unset),
//! `UT_NODE_EXE` (default: the `ut-node` next to this example's target dir).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use ut_node::acp::patch::AgentPatch;
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec, TurnOutcome};
use ut_node::bridge::{Bridge, TokenClaims, mint_token};

const PERSONA: &str =
    "UnTread probe persona: your name is Tester-7. End every reply with the exact word PINEAPPLE.";

struct Report {
    rows: Vec<(String, bool, String)>,
    numbers: Vec<(String, f64)>,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: impl Into<String>) {
        let detail = detail.into();
        println!("[{}] {name}: {detail}", if ok { "PASS" } else { "FAIL" });
        self.rows.push((name.into(), ok, detail));
    }
    fn num(&mut self, name: &str, d: Duration) {
        let ms = d.as_secs_f64() * 1000.0;
        println!("  # {name} = {ms:.0} ms");
        self.numbers.push((name.into(), ms));
    }
}

fn sh(dir: &Path, cmd: &[&str]) -> String {
    let out = Command::new(cmd[0])
        .args(&cmd[1..])
        .current_dir(dir)
        .output()
        .expect("run");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn short(s: &str) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() > 160 {
        format!("{}…", s.chars().take(160).collect::<String>())
    } else {
        s
    }
}

fn turn_detail(o: &TurnOutcome) -> String {
    format!(
        "stop={:?} err={:?} perms={} text={:?}",
        o.stop_reason,
        o.error.as_ref().map(|e| format!("{e}")),
        o.permissions.len(),
        short(&o.text)
    )
}

/// The env of a process and of everything under it, as `ps -E` prints it (same user only).
fn env_dump(pid: u32) -> String {
    let mut pids = vec![pid.to_string()];
    let mut i = 0;
    while i < pids.len() {
        let kids = Command::new("pgrep")
            .args(["-P", &pids[i]])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        pids.extend(kids.split_whitespace().map(str::to_string));
        i += 1;
    }
    pids.iter()
        .map(|p| {
            Command::new("ps")
                .args(["-wwE", "-p", p, "-o", "command="])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::main]
async fn main() {
    let work = PathBuf::from(std::env::args().nth(1).expect("work dir"));
    std::fs::create_dir_all(&work).unwrap();
    let repo = work.join("repo");
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("notes.txt"), "title: probe\ncolor: red\n").unwrap();
    sh(&repo, &["git", "init", "-q"]);
    sh(
        &repo,
        &[
            "git",
            "-c",
            "user.name=probe",
            "-c",
            "user.email=probe@localhost",
            "add",
            ".",
        ],
    );
    sh(
        &repo,
        &[
            "git",
            "-c",
            "user.name=probe",
            "-c",
            "user.email=probe@localhost",
            "commit",
            "-qm",
            "init",
        ],
    );
    let base = sh(&repo, &["git", "rev-parse", "HEAD"]);

    let exe = std::env::var("UT_NODE_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let me = std::env::current_exe().unwrap();
            me.parent().unwrap().parent().unwrap().join("ut-node")
        });
    let claims = TokenClaims {
        lane: "lane-p2".into(),
        run: "run-p2-0001".into(),
        source: "owner".into(),
        exp: now() + 3600,
    };
    let token = mint_token(&claims, &format!("probe{}", now()));
    let bridge = Bridge::start(&exe, &token).await.expect("bridge");
    let mcp = vec![bridge.mcp_server("untread")];
    let spec = SessionSpec {
        cwd: repo.clone(),
        mcp_servers: mcp.clone(),
        persona: Some(PERSONA.into()),
    };
    let mut r = Report {
        rows: vec![],
        numbers: vec![],
    };
    let mcp_text = serde_json::to_string(&mcp).unwrap();
    r.check(
        "mcpServers text has no token",
        !mcp_text.contains(&token),
        short(&mcp_text),
    );

    // ---------------- agy ----------------
    let agy = std::env::var("UT_AGY").unwrap_or_else(|_| "agy".into());
    let ver = Command::new(&agy)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("== agy {ver}");
    let t = Instant::now();
    let mut lane = Lane::connect(AgentPatch::agy(&agy, false), &repo)
        .await
        .expect("agy initialize");
    r.num("agy spawn+initialize", t.elapsed());
    let t = Instant::now();
    lane.new_session(&spec).await.expect("agy session/new");
    r.num("agy session/new", t.elapsed());
    let sid = lane.session_id.clone();
    let mode_before = lane
        .session_info
        .pointer("/modes/currentModeId")
        .cloned()
        .unwrap_or(Value::Null);
    match lane.apply_widest_mode().await {
        Ok(w) => r.check(
            "agy set_config_option mode=auto",
            true,
            format!("{w:?}, was {mode_before}"),
        ),
        Err(e) => r.check("agy set_config_option mode=auto", false, e.to_string()),
    }
    if let Some(pid) = lane.pid() {
        let env = env_dump(pid);
        r.check(
            "token absent from agy + children env",
            !env.is_empty() && !env.contains(&token),
            format!("{} bytes of env scanned", env.len()),
        );
    }

    let t = Instant::now();
    let o = lane
        .prompt(
            "Say hello in one short sentence and tell me your name.",
            PermissionPolicy::AllowOnce,
        )
        .await;
    if let Some(ft) = o.first_text {
        r.num("agy first token (first agent_message_chunk)", ft);
    }
    if let Some(fa) = o.first_activity {
        r.num("agy first activity (thought/text/tool)", fa);
    }
    r.num("agy turn 1 total", t.elapsed());
    r.check(
        "agy prompt + streaming",
        o.error.is_none() && !o.chunks.is_empty(),
        turn_detail(&o),
    );
    r.check(
        "agy session-level persona",
        o.text.contains("PINEAPPLE") && o.text.contains("Tester-7"),
        short(&o.text),
    );

    let o = lane.prompt("Call the `ut_whoami` tool of the `untread` MCP server and report the `run` field it returns, verbatim.", PermissionPolicy::AllowOnce).await;
    r.check(
        "agy MCP bridge tool call bound to run",
        o.text.contains("run-p2-0001"),
        turn_detail(&o),
    );
    r.check(
        "agy output does not contain token",
        !o.text.contains(&token),
        "",
    );

    // request_permission: a second session left in agy's `default` mode asks before commands.
    let ask_spec = SessionSpec {
        cwd: repo.clone(),
        mcp_servers: vec![],
        persona: None,
    };
    let mut ask = Lane::connect(AgentPatch::agy_with_options(&agy, false, false), &repo)
        .await
        .expect("agy 2");
    ask.new_session(&ask_spec).await.expect("agy 2 new");
    let o = ask.prompt("Run this exact shell command in the workspace with your terminal tool: touch perm-probe.txt", PermissionPolicy::Reject).await;
    let created = repo.join("perm-probe.txt").exists();
    r.check(
        "agy request_permission (default mode, rejected)",
        !o.permissions.is_empty() && !created,
        format!(
            "{:?} created={created} {}",
            o.permissions
                .iter()
                .map(|p| (&p.kind, &p.title, &p.answered))
                .collect::<Vec<_>>(),
            turn_detail(&o)
        ),
    );
    ask.shutdown().await;

    // A real edit under the widest mode; afterwards only agy's change may be in the tree.
    let o = lane.prompt("In notes.txt change the line `color: red` to `color: blue`. Edit only that file; create no other files. Do not commit.", PermissionPolicy::AllowOnce).await;
    let status = sh(
        &repo,
        &["git", "status", "--porcelain", "--untracked-files=all"],
    );
    r.check(
        "agy edits file in auto mode",
        std::fs::read_to_string(repo.join("notes.txt"))
            .unwrap_or_default()
            .contains("color: blue"),
        turn_detail(&o),
    );
    r.check(
        "git status = only agy's change, no rules files",
        status == "M notes.txt",
        format!("{status:?}; perms asked={}", o.permissions.len()),
    );

    // Steer: a second session/prompt during a long turn. agy applies it at the next model step, so the turn
    // uses tool steps (sleep commands) to give it boundaries.
    let h = lane.handle();
    let t0 = Instant::now();
    let steer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let sent = t0.elapsed();
        let r = h
            .steer("Change of plan: do not run any more commands. Reply with only the word KIWI.")
            .await;
        (sent, r)
    });
    let o = lane.prompt("Run the shell command `sleep 3` eight times, one terminal call at a time, waiting for each to finish. After the eighth, reply DONE.", PermissionPolicy::AllowOnce).await;
    let (sent, steer_r) = steer.await.unwrap();
    let tools_before = o.tool_calls().len();
    match o.text_seen_at("KIWI") {
        Some(at) if at > sent => {
            r.num(
                "agy steer effect latency, tool turn (steer sent -> KIWI streamed)",
                at - sent,
            );
            r.check(
                "agy mid-turn session/prompt steers",
                !o.text.contains("DONE"),
                format!(
                    "tool calls={tools_before} steer reply={:?}; {}",
                    steer_r
                        .as_ref()
                        .map(|v| short(&v.to_string()))
                        .map_err(|e| e.to_string()),
                    turn_detail(&o)
                ),
            );
        }
        _ => r.check(
            "agy mid-turn session/prompt steers",
            false,
            format!(
                "steer sent at {sent:?}, reply {steer_r:?}; tools={tools_before} {}",
                turn_detail(&o)
            ),
        ),
    }

    // Cancel.
    let h = lane.handle();
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(6)).await;
        let at = Instant::now();
        let _ = h.cancel();
        at
    });
    let o = lane
        .prompt(
            "Write a 1500-word essay about rivers. Do not use tools.",
            PermissionPolicy::AllowOnce,
        )
        .await;
    let cancelled_at = canceller.await.unwrap();
    r.num("agy cancel -> turn ended", cancelled_at.elapsed());
    r.check(
        "agy session/cancel",
        o.stop_reason.as_deref() == Some("cancelled"),
        turn_detail(&o),
    );

    // Compact (raw method).
    let t = Instant::now();
    let c = lane.compact(None).await;
    r.num("agy session/compact", t.elapsed());
    r.check(
        "agy compact (session/compact or /compact)",
        c.as_ref()
            .is_ok_and(|v| v["via"] == json!("/compact") || v["via"] == json!("session/compact")),
        format!(
            "{:?}",
            c.as_ref()
                .map(|v| short(&v.to_string()))
                .map_err(|e| e.to_string())
        ),
    );

    // Model / thought config through the same typed request.
    let m = lane.set_config_option("thought_level", "low").await;
    r.check(
        "agy set_config_option thought_level",
        m.is_ok(),
        format!("{:?}", m.as_ref().map(|_| "ok").map_err(|e| e.to_string())),
    );
    lane.shutdown().await;

    // Resume in a fresh process: memory kept, persona re-injected.
    let t = Instant::now();
    let mut lane = Lane::connect(AgentPatch::agy(&agy, false), &repo)
        .await
        .expect("agy 3");
    let rs = lane.resume_session(&sid, &spec).await.map(|_| ());
    r.num("agy fresh process + session/resume", t.elapsed());
    let o = lane.prompt("Earlier in this conversation you changed a colour in notes.txt. To which colour? Answer with one word.", PermissionPolicy::AllowOnce).await;
    r.check(
        "agy session/resume keeps context",
        rs.is_ok() && o.text.to_lowercase().contains("blue"),
        format!("{rs:?} {}", turn_detail(&o)),
    );
    lane.shutdown().await;

    let t = Instant::now();
    let mut lane = Lane::connect(AgentPatch::agy(&agy, false), &repo)
        .await
        .expect("agy 4");
    let ld = lane.load_session(&sid, &spec).await.map(|_| ());
    r.num("agy fresh process + session/load", t.elapsed());
    r.check(
        "agy session/load replays history",
        ld.is_ok() && !lane.idle_updates.is_empty(),
        format!("{ld:?}, {} replayed updates", lane.idle_updates.len()),
    );
    lane.shutdown().await;

    let status = sh(
        &repo,
        &["git", "status", "--porcelain", "--untracked-files=all"],
    );
    r.check(
        "git status after all agy runs",
        status == "M notes.txt",
        format!("{status:?}"),
    );

    // ---------------- claude-agent-acp: handoff ----------------
    if let Ok(entry) = std::env::var("UT_CLAUDE_ACP") {
        let node = std::env::var("UT_NODE_BIN").unwrap_or_else(|_| "node".into());
        let nv = Command::new(&node)
            .arg("--version")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        println!("== claude-agent-acp on node {nv}");
        let t = Instant::now();
        let mut cl = Lane::connect(
            AgentPatch::claude_agent_acp(&node, Path::new(&entry)),
            &repo,
        )
        .await
        .expect("claude initialize");
        r.num("claude spawn+initialize", t.elapsed());
        let t = Instant::now();
        cl.new_session(&spec).await.expect("claude session/new");
        r.num("claude session/new", t.elapsed());
        let default_mode = cl
            .session_info
            .pointer("/modes/currentModeId")
            .cloned()
            .unwrap_or(Value::Null);
        let modes: Vec<String> = cl
            .session_info
            .pointer("/modes/availableModes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| m["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        r.check(
            "claude default mode recorded",
            true,
            format!("default={default_mode} available={modes:?}"),
        );
        let w = cl.apply_widest_mode().await;
        r.check(
            "claude set_mode bypassPermissions",
            w.is_ok() && modes.iter().any(|m| m == "bypassPermissions"),
            format!("{:?}", w.map_err(|e| e.to_string())),
        );

        let head = sh(&repo, &["git", "rev-parse", "HEAD"]);
        let diff = sh(&repo, &["git", "diff", "--stat"]);
        let handoff = format!(
            "Handoff from the previous agent (Antigravity), which ran out of capacity.\n\
             Progress: changed `color: red` to `color: blue` in notes.txt (uncommitted).\n\
             Branch base..head: {base}..{head}; working tree: {diff}.\n\
             Next step: append a new last line `handoff: ok` to notes.txt. Edit only that file, do not commit.\n\
             Then call the `ut_whoami` tool of the `untread` MCP server and report its `run` field."
        );
        let t = Instant::now();
        let o = cl.prompt(&handoff, PermissionPolicy::Reject).await;
        if let Some(ft) = o.first_text {
            r.num("claude first token", ft);
        }
        r.num("claude handoff turn total", t.elapsed());
        let notes = std::fs::read_to_string(repo.join("notes.txt")).unwrap_or_default();
        r.check(
            "claude handoff: new session + handoff text completes the step",
            notes.contains("color: blue") && notes.contains("handoff: ok"),
            turn_detail(&o),
        );
        r.check(
            "claude bypassPermissions sends no permission requests",
            o.permissions.is_empty(),
            format!("{} asks", o.permissions.len()),
        );
        r.check(
            "claude MCP bridge tool call",
            o.text.contains("run-p2-0001"),
            short(&o.text),
        );
        r.check(
            "claude session-level persona",
            o.text.contains("PINEAPPLE"),
            "",
        );
        if let Some(pid) = cl.pid() {
            let env = env_dump(pid);
            r.check(
                "token absent from claude + children env",
                !env.contains(&token),
                format!("{} bytes scanned", env.len()),
            );
        }
        cl.shutdown().await;
        let status = sh(
            &repo,
            &["git", "status", "--porcelain", "--untracked-files=all"],
        );
        r.check(
            "git status after handoff",
            status == "M notes.txt",
            format!("{status:?}"),
        );
    }

    bridge.stop().await;
    let failed = r.rows.iter().filter(|(_, ok, _)| !ok).count();
    println!("\n== {} checks, {failed} failed", r.rows.len());
    let summary = json!({
        "checks": r.rows.iter().map(|(n, ok, d)| json!({"name": n, "ok": ok, "detail": d})).collect::<Vec<_>>(),
        "numbers_ms": r.numbers.iter().map(|(n, v)| json!({"name": n, "ms": v.round()})).collect::<Vec<_>>(),
    });
    std::fs::write(
        work.join("p2-report.json"),
        serde_json::to_string_pretty(&summary).unwrap(),
    )
    .unwrap();
}
