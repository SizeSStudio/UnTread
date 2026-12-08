//! `ut-node` CLI binary (12 §1, §2, §4).
//!
//! Subcommands:
//! - `ut-node version`
//! - `ut-node probe [--agy <bin>] [--node <bin>] [--claude-acp <entry>] [--headless]`
//! - `ut-node run --relay <ws_url> --channel <32-hex> --hub-key <b64> --device-id <id> --identity <file> [...]`
//! - `ut-node pair --relay <ws_url> --channel <32-hex> --hub-key <b64> --invite <secret> --name <name> --identity <file>`
//! - `ut-node mcp-bridge serve|connect --socket <path>`

use std::collections::HashMap;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use tokio::sync::oneshot;
use ut_node::acp::patch::AgentPatch;
use ut_node::daemon::{NodeConfig, NodeRuntime};
use ut_node::progress::RolloverConfig;
use ut_node::relay_link::{NodeIdentity, RelayLink};
use ut_node::supervisor::SupervisorConfig;
use ut_node::version::build_version_report;
use ut_protocol::api::types::{AgentId, DeviceId, HubId, PairRequest, SecretToken};
use ut_protocol::frame::ChannelId;
use ut_protocol::noise::NOISE_KEY_LEN;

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
            if let Err(e) = rt.block_on(cmd_run(&opts)) {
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
                 ut-node pair --relay <url> --channel <hex> --hub-key <b64> --invite <secret> --name <name> --identity <path>\n  \
                 ut-node run --relay <url> --channel <hex> --hub-key <b64> --device-id <id> --identity <path> [--expect-hub <id>]\n  \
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
        let node_bin = opts.get("node").cloned().unwrap_or_else(|| "node".into());
        agents.insert(
            AgentId("claude-agent-acp".into()),
            AgentPatch::claude_agent_acp(node_bin, &PathBuf::from(entry)),
        );
    }
    if let Some(pi_bin) = opts.get("pi") {
        agents.insert(
            AgentId("pi".into()),
            AgentPatch::pi_acp(pi_bin, vec!["acp".into(), "--stdio".into()]),
        );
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
    }
}

async fn cmd_pair(opts: &HashMap<String, String>) -> Result<(), String> {
    let relay = require_flag(opts, "relay")?;
    let channel: ChannelId = require_flag(opts, "channel")?
        .parse()
        .map_err(|e| format!("invalid --channel: {e}"))?;
    let hub_key = decode_hub_key(require_flag(opts, "hub-key")?)?;
    let invite = require_flag(opts, "invite")?;
    let name = require_flag(opts, "name")?;
    let identity_path = PathBuf::from(require_flag(opts, "identity")?);

    let identity = NodeIdentity::load_or_create(&identity_path).map_err(|e| e.to_string())?;
    let cfg = build_node_config(opts);
    let runtime = NodeRuntime::new(cfg);
    let hello = runtime.build_hello(false).await;

    let mut link = RelayLink::connect(relay, channel, &hub_key)
        .await
        .map_err(|e| e.to_string())?;
    let res = link
        .pair(
            hello,
            PairRequest {
                invite_secret: SecretToken(invite.to_string()),
                public_key: identity.public_key_b64(),
                name: name.to_string(),
                platform: NodeConfig::current_platform(),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    link.close().await;
    println!(
        "{}",
        serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())
    );
    Ok(())
}

async fn cmd_run(opts: &HashMap<String, String>) -> Result<(), String> {
    let relay = require_flag(opts, "relay")?;
    let channel: ChannelId = require_flag(opts, "channel")?
        .parse()
        .map_err(|e| format!("invalid --channel: {e}"))?;
    let hub_key = decode_hub_key(require_flag(opts, "hub-key")?)?;
    let device_id = DeviceId(require_flag(opts, "device-id")?.to_string());
    let identity_path = PathBuf::from(require_flag(opts, "identity")?);

    let identity = NodeIdentity::load_or_create(&identity_path).map_err(|e| e.to_string())?;
    let cfg = build_node_config(opts);
    let mut runtime = NodeRuntime::new(cfg);
    let hello = runtime.build_hello(false).await;

    let mut link = RelayLink::connect(relay, channel, &hub_key)
        .await
        .map_err(|e| e.to_string())?;
    let welcome = link
        .authenticate(hello, device_id, &identity)
        .await
        .map_err(|e| e.to_string())?;

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(());
    });

    runtime
        .run_loop(&mut link, welcome, shutdown_rx)
        .await
        .map_err(|e| e.to_string())?;
    link.close().await;
    Ok(())
}
