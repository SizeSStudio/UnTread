//! `ut-hub`: opens `ut.db`, loads `roles.yaml`, starts the dispatcher, timers, the node link and both
//! `/api/v1` entries (loopback, and the relay when configured), prints `hub up`, runs until SIGINT/SIGTERM.
//!
//! `ut-deploy` treats the `hub up` line as the health signal: no line within 15 s → roll back (12 §7.2 G1).
//! So print it only after everything the hub needs to serve has opened.
//!
//! Environment (instance settings, not in the repo):
//! - `UT_HOME`: data dir (`ut.db`, `hub.key`, `keys/bridge.key`, `agent-home/`, `blobs/`, `config/`);
//!   an empty directory is fine: everything is created on first start.
//! - `UT_LOOPBACK`: loopback listen address, default `127.0.0.1:7840` (loopback only).
//! - `UT_TAILSCALE_DIRECT`: optional Tailscale-only `/v1/api` listener (`auto` default when
//!   `UT_LOOPBACK` uses a non-zero port, `off`, or an explicit Tailscale `<ip>` / `<ip>:<port>`;
//!   also configurable via `hub.yaml tailscale.direct`; 12 §0 D28).
//! - `UT_RELAY_URL`: relay base URL (`wss://…`); the token is read from `$UT_HOME/config/relay.token`.
//! - `UT_HEARTBEAT_MS`, `UT_LEASE_MS`, `UT_SEAT_TAKEOVER_MS`: node heartbeat, node self-fence lease and
//!   seat takeover (defaults 15 s / 45 s / 60 s, seat-state-machine.md). Must keep
//!   heartbeat < lease < takeover (invariant S3), or the hub refuses to start.
//! - `UT_WARM_MAIN_LANE=off`: don't open the main lane's session ahead of the first run after a start,
//!   node reconnect or seat grant (on by default; `node::warm`).
//! - `RUST_LOG`: log filter (default `info`). Logs go to stderr; secrets never reach them (tokens and keys
//!   are redacted types, Feishu fields go through `feishu::redact`).

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use ut_hub::api::{Api, ApiOptions, HubKeys, loopback, relay};
use ut_hub::config::roles::{ROLES_POLL, watch_roles};
use ut_hub::home::UtHome;
use ut_hub::kb::CaptureQueue;
use ut_hub::lane::{Dispatcher, DispatcherOptions, LaneSpec, Lanes};
use ut_hub::node::{NodeHub, NodeOptions};
use ut_hub::pair_link::{PairLinks, Step};
use ut_hub::store::{Store, StoreOptions};

const DEFAULT_LOOPBACK: &str = "127.0.0.1:7840";

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("ut-hub: {msg}");
    ExitCode::FAILURE
}

/// Crates whose debug/trace output carries request headers, frames or tool payloads (`Authorization`,
/// token exchanges, MCP results). Capped at `info` whatever `RUST_LOG` says.
const CAPPED_LOG_TARGETS: &[&str] = &[
    "hyper",
    "hyper_util",
    "h2",
    "reqwest",
    "rustls",
    "tungstenite",
    "tokio_tungstenite",
    "rmcp",
];

fn init_logs() {
    use std::io::IsTerminal;
    use tracing_subscriber::prelude::*;
    let env = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let cap = tracing_subscriber::filter::filter_fn(|m| {
        *m.level() <= tracing::Level::INFO
            || !CAPPED_LOG_TARGETS.iter().any(|t| {
                m.target()
                    .strip_prefix(t)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
            })
    });
    tracing_subscriber::registry()
        .with(cap)
        .with(env)
        // stderr, so stdout keeps the `hub up` health line for `ut-deploy`. No colour codes in the journal.
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_target(false)
                .with_ansi(std::io::stderr().is_terminal()),
        )
        .init();
}

/// A crash must not leave a core file with every secret in it (`zeroize` cannot reach a crash). The unit
/// also sets `LimitCORE=0`; this covers a hub started by hand.
fn no_core_dumps() {
    #[cfg(unix)]
    {
        let zero = rustix::process::Rlimit {
            current: Some(0),
            maximum: Some(0),
        };
        if let Err(e) = rustix::process::setrlimit(rustix::process::Resource::Core, zero) {
            tracing::warn!(error = %e, "could not turn core dumps off");
        }
        // Also keeps same-account processes from ptrace-reading the hub's memory.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Err(e) =
            rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
        {
            tracing::warn!(error = %e, "could not mark the process non-dumpable");
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    init_logs();
    no_core_dumps();
    let Some(home) = UtHome::from_env() else {
        return fail("set UT_HOME (or HOME)");
    };
    if let Err(e) = home.ensure_private_root() {
        return fail(format!("UT_HOME {}: {e}", home.root().display()));
    }
    // Secrets and config first: a loose or foreign `secrets.env` stops the hub before anything opens.
    let boot = match ut_hub::boot::Boot::load(&home) {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let store = match Store::open(home.db(), StoreOptions::default()) {
        Ok(s) => s,
        Err(e) => return fail(format!("opening {}: {e}", home.db().display())),
    };
    // One outbox and one locked agent-home for the whole process (API hooks, MCP, sender, cards). The
    // agent-home lock refuses a second hub on this home here, before anything else runs.
    let core = match boot.open(&store).await {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let roles = match watch_roles(store.clone(), home.roles_yaml(), ROLES_POLL).await {
        Ok(r) => r,
        Err(e) => return fail(format!("loading roles: {e}")),
    };
    let keys = match HubKeys::load_or_create(&home.hub_key()) {
        Ok(k) => k,
        Err(e) => return fail(format!("hub.key: {e}")),
    };
    let loopback_addr: SocketAddr = match std::env::var("UT_LOOPBACK")
        .ok()
        .filter(|v| !v.is_empty())
        .as_deref()
        .unwrap_or(DEFAULT_LOOPBACK)
        .parse()
    {
        Ok(a) => a,
        Err(e) => return fail(format!("UT_LOOPBACK: {e}")),
    };
    let relay_url = std::env::var("UT_RELAY_URL").ok().filter(|v| !v.is_empty());
    let tailscale_raw = std::env::var("UT_TAILSCALE_DIRECT")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let tailscale_mode = match tailscale_raw
        .as_deref()
        .or_else(|| boot.settings.tailscale_direct())
    {
        Some(raw) => match loopback::TailscaleDirectMode::parse(raw) {
            Ok(mode) => mode,
            Err(e) => return fail(format!("UT_TAILSCALE_DIRECT / tailscale.direct: {e}")),
        },
        None => loopback::TailscaleDirectMode::Auto,
    };

    let lanes = Lanes::new(store.clone());
    if let Err(e) = lanes.ensure(LaneSpec::main()).await {
        return fail(format!("main lane: {e}"));
    }
    let node_opts = match node_options() {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    let nodes = NodeHub::new(store.clone(), lanes.clone(), roles.clone(), node_opts);
    let mut opts = ApiOptions::new(home.blobs());
    opts.home_dir = Some(home.root().to_path_buf());
    opts.lark_cli_home = Some(boot.settings.lark_cli_home());
    opts.active_tz = Some(boot.settings.timer_clock().zone_name());
    let fcm_enabled = boot.settings.fcm_enabled() && boot.secrets.has_fcm_credentials();
    opts.fcm_enabled = fcm_enabled;
    if let Err(e) = store
        .write(move |tx| {
            let val = if fcm_enabled { "true" } else { "false" };
            tx.execute(
                "INSERT INTO kv(key, value_json, updated_at) VALUES ('runtime.fcm_enabled', ?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                ut_hub::store::rusqlite::params![val, tx.now()],
            )?;
            Ok::<_, ut_hub::store::StoreError>(())
        })
        .await
    {
        return fail(format!("runtime.fcm_enabled: {e}"));
    }
    // Pairing links prefer relay when configured, else Tailscale direct (updated once bound),
    // else this machine's loopback entry.
    opts.invite_url = Some(
        relay_url
            .clone()
            .unwrap_or_else(|| format!("ws://{loopback_addr}/v1/api")),
    );
    let capture = match CaptureQueue::from_home(home.root()) {
        Ok(queue) => {
            let queue = Arc::new(queue);
            nodes.attach_capture(queue.clone());
            Some(queue)
        }
        Err(e) => {
            tracing::warn!(error = %e, "migration capture queue unavailable; continuing without capture hooks");
            None
        }
    };
    let api = Api::builder(
        store.clone(),
        lanes.clone(),
        roles.clone(),
        keys.clone(),
        opts,
    )
    .nodes(Arc::new(nodes.clone()))
    // Approvals, outbox, and project commands from clients go through the hub's one outbox and lanes.
    .hooks(core.api_hooks_with_lanes_and_capture_and_nodes(
        lanes.clone(),
        capture,
        Some(nodes.clone()),
    ))
    .with_kb(Arc::new(ut_hub::kb::router_from_home(home.root())))
    .with_memory(core.memory.clone())
    .build();
    nodes.attach(api.clone());

    // The `untread` MCP service (12 §3.2): node bridges call it through the node link, run tokens are
    // signed by its key, and `agent-home` backs memory and the §4.3 managed rules.
    let signer = match ut_hub::mcp::TokenSigner::load_or_create(
        &ut_hub::mcp::TokenSigner::key_path(home.root()),
    ) {
        Ok(s) => s,
        Err(e) => return fail(format!("bridge key: {e}")),
    };
    // Over the process's own outbox, locked agent-home and secret registry (`secrets.env` values and the
    // relay token): tool output is scrubbed of every one of them.
    let mcp = boot.mcp(
        &core,
        store.clone(),
        roles.clone(),
        ut_hub::mcp::TokenAuthority::new(store.clone(), signer),
    );
    nodes.attach_mcp(mcp);

    let _seat = nodes.spawn_ticker();
    let _dispatcher = Dispatcher::new(
        lanes.clone(),
        roles.clone(),
        Arc::new(nodes.clone()),
        DispatcherOptions::default(),
    )
    .spawn();
    // Timers, Feishu, outbox, triage, agent-home (`ut_hub::boot`).
    let deps = ut_hub::boot::Deps {
        store: store.clone(),
        lanes: lanes.clone(),
        roles: roles.clone(),
        api: api.clone(),
        nodes: nodes.clone(),
    };
    let _services = match boot.start(deps, &core).await {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    let (bound, _loopback) = match loopback::serve(api.clone(), loopback_addr).await {
        Ok(x) => x,
        Err(e) => return fail(format!("loopback {loopback_addr}: {e}")),
    };
    let tailscale_direct = match tailscale_mode {
        loopback::TailscaleDirectMode::Off => None,
        loopback::TailscaleDirectMode::Auto => {
            // Skip auto-bind when loopback uses ephemeral port 0 (e.g. isolated local tests)
            // so test runs never touch the host's live Tailscale interface.
            if loopback_addr.port() == 0 {
                None
            } else if let Some(ip) = loopback::detect_local_tailscale_ip() {
                let ts_addr = SocketAddr::new(ip, bound.port());
                match loopback::serve_tailscale(api.clone(), ts_addr).await {
                    Ok(x) => Some(x),
                    Err(e) => {
                        tracing::warn!(
                            addr = %ts_addr,
                            error = %e,
                            "Tailscale direct listener unavailable; continuing on loopback"
                        );
                        None
                    }
                }
            } else {
                None
            }
        }
        loopback::TailscaleDirectMode::Explicit { ip, port } => {
            let ts_addr = SocketAddr::new(ip, port.unwrap_or_else(|| bound.port()));
            match loopback::serve_tailscale(api.clone(), ts_addr).await {
                Ok(x) => Some(x),
                Err(e) => return fail(format!("tailscale direct {ts_addr}: {e}")),
            }
        }
    };
    let (ts_bound, _tailscale_task) = match tailscale_direct {
        Some((addr, task)) => (Some(addr), Some(task)),
        None => (None, None),
    };
    if let Some(ts_addr) = ts_bound {
        let ts_url = format!("ws://{ts_addr}/v1/api");
        api.set_direct_url(Some(ts_url.clone()));
        if relay_url.is_none() {
            api.set_invite_url(Some(ts_url));
        }
    } else if relay_url.is_none() {
        api.set_invite_url(Some(format!("ws://{bound}/v1/api")));
    }
    let _relay = match relay_url {
        Some(url) => match relay::RelayConfig::from_file(url, &home.relay_token()) {
            Ok(cfg) => Some(relay::spawn(api.clone(), cfg)),
            Err(e) => return fail(format!("relay token {}: {e}", home.relay_token().display())),
        },
        None => None,
    };
    // Pairing links on this machine: kept while nothing is paired, answered for `ut pair-link`.
    let _pair_links = match PairLinks::new(api.clone(), home.clone()).await {
        Ok(mut links) => {
            match links.step().await {
                Ok(Step::Wrote { .. }) => println!(
                    "no device paired yet: pairing link (10 min, single use) in {}",
                    home.pair_link().display()
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "writing the pairing link failed"),
            }
            Some(links.spawn())
        }
        Err(e) => {
            tracing::warn!(error = %e, "pairing link upkeep unavailable");
            None
        }
    };

    if let Some(ts_addr) = ts_bound {
        println!(
            "hub up (ut-hub v{}, protocol v{}, schema v{}, roles {}, hub {}, loopback {bound}, tailscale {ts_addr})",
            env!("CARGO_PKG_VERSION"),
            ut_protocol::PROTOCOL_VERSION,
            ut_hub::store::SCHEMA_VERSION,
            roles.current().snapshot_id.as_deref().unwrap_or("defaults"),
            keys.hub_id(),
        );
    } else {
        println!(
            "hub up (ut-hub v{}, protocol v{}, schema v{}, roles {}, hub {}, loopback {bound})",
            env!("CARGO_PKG_VERSION"),
            ut_protocol::PROTOCOL_VERSION,
            ut_hub::store::SCHEMA_VERSION,
            roles.current().snapshot_id.as_deref().unwrap_or("defaults"),
            keys.hub_id(),
        );
    }
    shutdown_signal().await;
    tracing::info!("stopping");
    // Close frame to Feishu, the sender's pass finished, `run/status.json` gone; then the rest drops.
    _services.shutdown(std::time::Duration::from_secs(5)).await;
    drop(roles);
    drop(store);
    ExitCode::SUCCESS
}

/// [`NodeOptions`] with the timing overrides from the environment, checked against invariant S3.
fn node_options() -> Result<NodeOptions, String> {
    let ms = |name: &str| -> Result<Option<i64>, String> {
        match std::env::var(name).ok().filter(|v| !v.is_empty()) {
            None => Ok(None),
            Some(v) => v
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0)
                .map(Some)
                .ok_or_else(|| format!("{name} must be a positive number of milliseconds")),
        }
    };
    let mut o = NodeOptions::default();
    if let Some(v) = ms("UT_HEARTBEAT_MS")? {
        o.heartbeat_ms = u32::try_from(v).map_err(|_| "UT_HEARTBEAT_MS too large")?;
    }
    if let Some(v) = ms("UT_LEASE_MS")? {
        o.lease_ms = u32::try_from(v).map_err(|_| "UT_LEASE_MS too large")?;
    }
    if let Some(v) = ms("UT_SEAT_TAKEOVER_MS")? {
        o.seat.takeover_ms = v;
    }
    match std::env::var("UT_WARM_MAIN_LANE").ok().as_deref() {
        None | Some("" | "on" | "1" | "true") => {}
        Some("off" | "0" | "false") => o.warm_main_lane = false,
        Some(other) => {
            return Err(format!(
                "UT_WARM_MAIN_LANE must be on or off, not `{other}`"
            ));
        }
    }
    // The seat ticker must look at least once per heartbeat when heartbeats are shortened.
    o.tick = o.tick.min(std::time::Duration::from_millis(
        u64::from(o.heartbeat_ms).max(50),
    ));
    if !(i64::from(o.heartbeat_ms) < i64::from(o.lease_ms)
        && i64::from(o.lease_ms) < o.seat.takeover_ms)
    {
        return Err(format!(
            "need heartbeat ({}) < lease ({}) < seat takeover ({}) ms (seat-state-machine.md S3)",
            o.heartbeat_ms, o.lease_ms, o.seat.takeover_ms
        ));
    }
    Ok(o)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
