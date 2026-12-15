//! `ut-node` CLI binary (12 §1, §2, §4).
//!
//! Subcommands:
//! - `ut-node version`
//! - `ut-node probe [--agy <bin>] [--node <bin>] [--claude-acp <entry>] [--headless]`
//! - `ut-node run --relay <url> --hub-key <b64> --device-id <id> --identity <file> [...]`
//! - `ut-node pair --relay <url> --hub-key <b64> (--invite-file <path> | --invite-stdin) --name <name> --identity <file>`
//!
//! `--relay` is the pairing link's `relay=`: a relay base URL (each connect dials
//! `/v1/peer/<derive_hub_id(hub-key)>/<new random channel>`) or the hub's loopback `/v1/api`.
//! - `ut-node mcp-bridge serve|connect --socket <path>`
//!
//! `probe` and `run` take `--claude-env-file <path>` (a 0600 `KEY=VALUE` file) or `--no-claude-env`:
//! where `claude-agent-acp` gets its provider login (`acp::provider_env`). Default: the `env` block of
//! the user's Claude settings.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use tokio::sync::{oneshot, watch};
use ut_node::acp::patch::AgentPatch;
use ut_node::acp::provider_env::ProviderEnvSource;
use ut_node::daemon::{
    BrowserMcpConfig, DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES, DEFAULT_RUN_COMMAND_TIMEOUT,
    NodeConfig, NodeRuntime,
};
use ut_node::progress::RolloverConfig;
use ut_node::relay_link::{LinkError, NodeIdentity, RelayLink};
use ut_node::supervisor::SupervisorConfig;
use ut_node::version::build_version_report;
use ut_protocol::api::types::{AgentId, DeviceId, HubId, PairRequest, SecretToken};
use ut_protocol::noise::NOISE_KEY_LEN;
use ut_protocol::relay_deploy::dial;
use ut_protocol::relay_deploy::peer_ws::{self, DialError};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let strs: Vec<&str> = args.iter().map(String::as_str).collect();
    match strs.as_slice() {
        #[cfg(unix)]
        [
            "mcp-bridge",
            mode @ ("serve" | "connect"),
            "--socket",
            socket,
        ] => {
            let socket = PathBuf::from(socket);
            let rt = build_runtime(false);
            let r = rt.block_on(async {
                if *mode == "serve" {
                    ut_node::bridge::serve(&socket).await
                } else {
                    ut_node::bridge::connect(&socket).await
                }
            });
            if let Err(e) = r {
                eprintln!("ut-node mcp-bridge {mode}: {e}");
                std::process::exit(1);
            }
        }
        ["version"] => {
            let rep = build_version_report(vec![]);
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
            );
        }
        ["probe", rest @ ..] => {
            init_tracing();
            let opts = parse_flags(rest);
            let cfg = build_node_config(&opts);
            let rt = build_runtime(true);
            rt.block_on(async {
                let runtime = NodeRuntime::new(cfg);
                let probes = runtime.probe_all_agents().await;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&probes).unwrap_or_else(|_| "[]".into())
                );
            });
        }
        ["pair", rest @ ..] => {
            init_tracing();
            let opts = parse_flags(rest);
            let rt = build_runtime(true);
            if let Err(e) = rt.block_on(cmd_pair(&opts)) {
                eprintln!("ut-node pair: {e}");
                std::process::exit(1);
            }
        }
        ["run", rest @ ..] => {
            init_tracing();
            let opts = parse_flags(rest);
            let rt = build_runtime(true);
            let res = rt.block_on(cmd_run(&opts));
            // Drop runtime cleanly before exit so any background cleanup completes.
            drop(rt);
            if let Err(e) = res {
                eprintln!("ut-node run: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            println!(
                "ut-node v{} (protocol v{})\n\
                 Usage:\n  \
                 ut-node version\n  \
                 ut-node probe [--agy <bin>] [--node <bin>] [--claude-acp <entry>] [--headless]\n  \
                 \x20     [--claude-env-file <0600 file> | --no-claude-env]  (also for run)\n  \
                 ut-node pair --relay <url> --hub-key <b64> (--invite-file <path> | --invite-stdin) --name <name> --identity <path>\n  \
                 ut-node run --relay <url> --hub-key <b64> --device-id <id> --identity <path> [--expect-hub <id>]\n  \
                 \x20     [--browser-mcp-cmd=<path> --browser-mcp-args=<args> --browser-mcp-name=<name>]  (opt-in, off by default)\n  \
                 ut-node mcp-bridge serve|connect --socket <path>",
                env!("CARGO_PKG_VERSION"),
                ut_protocol::PROTOCOL_VERSION
            );
        }
    }
}

fn build_runtime(multi: bool) -> tokio::runtime::Runtime {
    let mut b = if multi {
        tokio::runtime::Builder::new_multi_thread()
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    b.enable_all().build().unwrap_or_else(|e| {
        eprintln!("ut-node: runtime: {e}");
        std::process::exit(1);
    })
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn parse_flags(args: &[&str]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(key) = args[i].strip_prefix("--") {
            if let Some((k, v)) = key.split_once('=') {
                map.insert(k.to_string(), v.to_string());
                i += 1;
            } else if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                map.insert(key.to_string(), args[i + 1].to_string());
                i += 2;
            } else {
                map.insert(key.to_string(), "true".to_string());
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    map
}

fn require_flag<'a>(opts: &'a HashMap<String, String>, name: &str) -> Result<&'a str, String> {
    opts.get(name)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required flag --{name}"))
}

fn decode_hub_key(b64: &str) -> Result<[u8; NOISE_KEY_LEN], String> {
    let bytes = B64
        .decode(b64.trim())
        .map_err(|e| format!("invalid --hub-key base64: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("--hub-key must decode to {NOISE_KEY_LEN} bytes"))
}

fn build_node_config(opts: &HashMap<String, String>) -> NodeConfig {
    let home_dir = opts
        .get("home")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    let cache_dir = opts
        .get("cache")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".config/ut/node"));
    let node_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ut-node"));
    let headless = opts.get("headless").is_some_and(|v| v == "true");
    let expect_hub = opts.get("expect-hub").map(|s| HubId(s.clone()));

    let mut agents = HashMap::new();
    let agy_bin = opts.get("agy").cloned().unwrap_or_else(|| "agy".into());
    agents.insert(AgentId("agy".into()), AgentPatch::agy(agy_bin, false));
    if let Some(entry) = opts.get("claude-acp") {
        let node_bin = opts
            .get("node")
            .cloned()
            .or_else(|| std::env::var("UT_NODE").ok())
            .unwrap_or_else(|| "node".into());
        // Its own provider login: an explicit env file, else the user's Claude settings `env` block
        // (D22 light roles run with `settingSources: []` and would not read it themselves).
        let provider_env = if opts.contains_key("no-claude-env") {
            None
        } else if let Some(file) = opts.get("claude-env-file") {
            Some(ProviderEnvSource::EnvFile(PathBuf::from(file)))
        } else {
            ProviderEnvSource::default_claude_settings()
        };
        agents.insert(
            AgentId("claude-agent-acp".into()),
            AgentPatch::claude_agent_acp(node_bin, &PathBuf::from(entry))
                .with_provider_env(provider_env),
        );
    }
    if let Some(pi_acp_bin) = opts.get("pi-acp") {
        agents.insert(AgentId("pi".into()), AgentPatch::pi_acp(pi_acp_bin, vec![]));
    }

    NodeConfig {
        platform: NodeConfig::current_platform(),
        home_dir,
        cache_dir,
        node_exe,
        expect_hub,
        headless,
        agents,
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
        run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
        probe_on_connect: opts.get("no-probe-on-connect").is_none(),
        probe: ut_node::probes::ProbeOptions::default(),
    }
}

/// Parses optional `--browser-mcp-cmd=<path> [--browser-mcp-args=<space-separated>] [--browser-mcp-name=<name>]`.
/// Strictly `None` (disabled) unless `--browser-mcp-cmd` is explicitly provided with a real path.
fn build_browser_mcp_config(opts: &HashMap<String, String>) -> Option<BrowserMcpConfig> {
    let cmd = opts
        .get("browser-mcp-cmd")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "true")?;
    let name = opts
        .get("browser-mcp-name")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "true")
        .unwrap_or("browser")
        .to_owned();
    let args = opts
        .get("browser-mcp-args")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "true")
        .map(|s| s.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    Some(BrowserMcpConfig {
        name,
        command: PathBuf::from(cmd),
        args,
    })
}

/// Read the pairing invite secret from `--invite-file <path>` or `--invite-stdin`, refusing
/// `--invite <secret>` on argv where it would be visible in `ps`.
fn read_invite_secret(opts: &HashMap<String, String>) -> Result<SecretToken, String> {
    if opts.contains_key("invite") {
        return Err(
            "refusing --invite on command line (visible via ps); pass --invite-file <path> or --invite-stdin"
                .into(),
        );
    }
    if let Some(path) = opts.get("invite-file") {
        let raw =
            std::fs::read_to_string(path).map_err(|e| format!("read --invite-file {path}: {e}"))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("--invite-file {path} is empty"));
        }
        return Ok(SecretToken(trimmed.to_string()));
    }
    if opts.get("invite-stdin").is_some_and(|v| v == "true") {
        let mut raw = String::new();
        std::io::stdin()
            .read_to_string(&mut raw)
            .map_err(|e| format!("read --invite-stdin: {e}"))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty invite secret on stdin".into());
        }
        return Ok(SecretToken(trimmed.to_string()));
    }
    Err("missing invite secret: pass --invite-file <path> or --invite-stdin".into())
}

async fn cmd_pair(opts: &HashMap<String, String>) -> Result<(), String> {
    let relay = require_flag(opts, "relay")?;
    let hub_key = decode_hub_key(require_flag(opts, "hub-key")?)?;
    let invite_secret = read_invite_secret(opts)?;
    let name = require_flag(opts, "name")?;
    let identity_path = PathBuf::from(require_flag(opts, "identity")?);

    let identity = NodeIdentity::load_or_create(&identity_path).map_err(|e| e.to_string())?;
    let cfg = build_node_config(opts);
    let mut runtime = NodeRuntime::new(cfg);
    if let Some(browser_mcp) = build_browser_mcp_config(opts) {
        tracing::info!(
            name = %browser_mcp.name,
            "opt-in browser MCP enabled for writable sessions"
        );
        runtime = runtime.with_browser_mcp(browser_mcp);
    }
    let hello = runtime.build_hello(false).await;

    let mut link = RelayLink::connect_peer(relay, &hub_key)
        .await
        .map_err(|e| e.to_string())?;
    let res = link
        .pair(
            hello,
            PairRequest {
                invite_secret,
                public_key: identity.public_key_b64(),
                name: name.to_string(),
                platform: NodeConfig::current_platform(),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    link.close().await;
    runtime.shutdown_all().await;
    println!(
        "{}",
        serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())
    );
    Ok(())
}

/// Wait for `SIGINT` (Ctrl-C) or `SIGTERM` (launchd / systemd stop).
async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Wait until the shutdown watch flips to `true`.
///
/// Uses `watch::Receiver::wait_for`, which inspects the current value before parking so a signal
/// arriving before the waiter is first polled can never be lost.
async fn wait_for_stop(stop_rx: &mut watch::Receiver<bool>) {
    let _ = stop_rx.wait_for(|stopped| *stopped).await;
}

/// Bridge a `watch::Receiver<bool>` shutdown signal onto a `oneshot::Receiver<()>` for
/// [`NodeRuntime::run_loop`], with zero lost-wakeup window if stop fired before the task is polled.
fn spawn_stop_bridge(
    mut stop_rx: watch::Receiver<bool>,
) -> (oneshot::Receiver<()>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        if stop_rx.wait_for(|stopped| *stopped).await.is_ok() {
            let _ = tx.send(());
        }
    });
    (rx, handle)
}

async fn cmd_run(opts: &HashMap<String, String>) -> Result<(), String> {
    let relay = require_flag(opts, "relay")?;
    let hub_key = decode_hub_key(require_flag(opts, "hub-key")?)?;
    let device_id = DeviceId(require_flag(opts, "device-id")?.to_string());
    let identity_path = PathBuf::from(require_flag(opts, "identity")?);

    let identity = NodeIdentity::load_or_create(&identity_path).map_err(|e| e.to_string())?;
    let cfg = build_node_config(opts);
    let mut runtime = NodeRuntime::new(cfg);
    if let Some(browser_mcp) = build_browser_mcp_config(opts) {
        tracing::info!(
            name = %browser_mcp.name,
            "opt-in browser MCP enabled for writable sessions"
        );
        runtime = runtime.with_browser_mcp(browser_mcp);
    }

    let (stop_tx, mut stop_rx) = watch::channel(false);
    {
        let tx = stop_tx.clone();
        tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            let _ = tx.send(true);
        });
    }

    // B: Reconnect loop (seat-state-machine.md §5). Terminal hub refusals (WrongHub /
    // DeviceRevoked / UpgradeRequired, G5) stop immediately without silently switching hubs.
    // Relay contract dial rules: full-jitter backoff, HTTP floors (429/503 ≥ 3 s, 401/403 ≥ 60 s),
    // 400/404 stop (retrying can't fix the URL).
    let mut attempt: u32 = 0;
    let mut final_err: Option<String> = None;

    while !*stop_rx.borrow() {
        let hello = runtime.build_hello(false).await;
        let connect_res = tokio::select! {
            biased;
            _ = wait_for_stop(&mut stop_rx) => break,
            r = RelayLink::connect_peer(relay, &hub_key) => r,
        };
        let mut link = match connect_res {
            Ok(l) => l,
            Err(e) => {
                let wait = match retry_after(&e, attempt) {
                    Ok(w) => w,
                    Err(why) => {
                        final_err = Some(why);
                        break;
                    }
                };
                attempt = attempt.saturating_add(1);
                tracing::warn!(error = %e, retry_in_ms = wait.as_millis() as u64, "relay connect failed; retrying");
                tokio::select! {
                    biased;
                    _ = wait_for_stop(&mut stop_rx) => break,
                    _ = tokio::time::sleep(wait) => {}
                }
                continue;
            }
        };

        let auth_res = tokio::select! {
            biased;
            _ = wait_for_stop(&mut stop_rx) => {
                link.close().await;
                break;
            }
            r = link.authenticate(hello, device_id.clone(), &identity) => r,
        };
        let welcome = match auth_res {
            Ok(w) => {
                attempt = 0;
                w
            }
            Err(LinkError::Refused(r)) => {
                link.close().await;
                final_err = Some(format!(
                    "hub refused connection ({:?}): {}",
                    r.reason, r.message
                ));
                break;
            }
            Err(e) => {
                link.close().await;
                let wait = dial::backoff(attempt, Duration::ZERO, peer_ws::jitter());
                attempt = attempt.saturating_add(1);
                tracing::warn!(error = %e, retry_in_ms = wait.as_millis() as u64, "node auth failed; retrying");
                tokio::select! {
                    biased;
                    _ = wait_for_stop(&mut stop_rx) => break,
                    _ = tokio::time::sleep(wait) => {}
                }
                continue;
            }
        };

        if *stop_rx.borrow() {
            link.close().await;
            break;
        }
        let (loop_stop_rx, bridge_stop) = spawn_stop_bridge(stop_rx.clone());

        let run_res = runtime.run_loop(&mut link, welcome, loop_stop_rx).await;
        bridge_stop.abort();
        link.close().await;

        if *stop_rx.borrow() {
            break;
        }
        match run_res {
            Err(LinkError::Refused(r)) => {
                final_err = Some(format!(
                    "hub refused connection ({:?}): {}",
                    r.reason, r.message
                ));
                break;
            }
            Ok(()) | Err(_) => {
                // A link that ran is a fresh start: the first redial waits up to 1 s (jittered),
                // so nodes behind one NAT don't redial in lockstep.
                let wait = dial::backoff(attempt, Duration::ZERO, peer_ws::jitter());
                attempt = attempt.saturating_add(1);
                tracing::warn!(
                    retry_in_ms = wait.as_millis() as u64,
                    "relay link closed; reconnecting"
                );
                tokio::select! {
                    biased;
                    _ = wait_for_stop(&mut stop_rx) => break,
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }
    }

    // Keep `stop_tx` alive across the loop so `wait_for_stop` never sees premature channel closure.
    drop(stop_tx);

    // B: Always explicitly shut down all active lanes (killing agent process groups) before exit.
    runtime.shutdown_all().await;
    match final_err {
        Some(msg) => Err(msg),
        None => Ok(()),
    }
}

/// Wait before the next dial after `err`, or `Err` when retrying can't help (relay contract).
fn retry_after(err: &LinkError, attempt: u32) -> Result<Duration, String> {
    let floor = match err {
        LinkError::Dial(DialError::Http(s)) => match dial::on_http(*s) {
            (dial::PeerAction::Stop, _) => {
                return Err(format!(
                    "relay refused the connection with HTTP {s}; check the relay URL"
                ));
            }
            (_, floor) => floor,
        },
        _ => Duration::ZERO,
    };
    Ok(dial::backoff(attempt, floor, peer_ws::jitter()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dial_retries_follow_the_relay_rules() {
        let http = |s| LinkError::Dial(DialError::Http(s));
        assert!(retry_after(&http(404), 0).is_err());
        assert!(retry_after(&http(400), 3).is_err());
        assert!(retry_after(&http(429), 0).unwrap() >= dial::MIN_BACKOFF_BUSY);
        assert!(retry_after(&http(503), 9).unwrap() >= dial::MIN_BACKOFF_BUSY);
        assert!(retry_after(&http(401), 0).unwrap() >= dial::MIN_BACKOFF_AUTH);
        assert!(retry_after(&LinkError::Closed, 0).unwrap() <= Duration::from_secs(1));
        assert!(retry_after(&LinkError::Closed, 20).unwrap() <= dial::MAX_BACKOFF);
    }

    #[tokio::test]
    async fn stop_watch_never_loses_signal_sent_before_waiter_polls() {
        // Case 1: stop fires BEFORE `spawn_stop_bridge` is even created or polled.
        let (stop_tx, mut stop_rx) = watch::channel(false);
        stop_tx.send(true).unwrap();
        let (loop_stop_rx, bridge_handle) = spawn_stop_bridge(stop_rx.clone());
        tokio::time::timeout(Duration::from_secs(2), loop_stop_rx)
            .await
            .expect("bridge must not hang when stop fired before spawn")
            .expect("bridge oneshot must deliver ()");
        let _ = bridge_handle.await;

        // Case 2: `wait_for_stop` future created BEFORE stop, polled AFTER stop fires.
        let (stop_tx2, mut stop_rx2) = watch::channel(false);
        let fut = wait_for_stop(&mut stop_rx2);
        stop_tx2.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), fut)
            .await
            .expect("wait_for_stop must resolve immediately when stop fired before first poll");

        // Case 3: `spawn_stop_bridge` spawned (not yet polled), then stop fires immediately.
        let (stop_tx3, stop_rx3) = watch::channel(false);
        let (loop_stop_rx3, bridge_handle3) = spawn_stop_bridge(stop_rx3);
        stop_tx3.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), loop_stop_rx3)
            .await
            .expect("bridge must not hang when stop fires before spawned task polls")
            .expect("bridge oneshot must deliver ()");
        let _ = bridge_handle3.await;

        // Case 4: backoff `select!` exits immediately when stop was already set.
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::select! {
                biased;
                _ = wait_for_stop(&mut stop_rx) => {}
                _ = tokio::time::sleep(Duration::from_secs(60)) => {
                    panic!("backoff sleep must not run after stop was already signalled");
                }
            }
        })
        .await
        .expect("select! must wake immediately on pre-signalled watch");
    }
}
