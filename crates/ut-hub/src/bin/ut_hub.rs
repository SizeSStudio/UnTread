//! `ut-hub`: opens `ut.db`, loads `roles.yaml`, starts the dispatcher, timers, the node link and both
//! `/api/v1` entries (loopback, and the relay when configured), prints `hub up`, runs until SIGINT/SIGTERM.
//!
//! `ut-deploy` treats the `hub up` line as the health signal: no line within 15 s → roll back (12 §7.2 G1).
//! So print it only after everything the hub needs to serve has opened.
//!
//! Environment (instance settings, not in the repo):
//! - `UT_HOME`: data dir (`ut.db`, `hub.key`, `blobs/`, `config/`).
//! - `UT_LOOPBACK`: loopback listen address, default `127.0.0.1:7840` (loopback only).
//! - `UT_RELAY_URL`: relay base URL (`wss://…`); the token is read from `$UT_HOME/config/relay.token`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use ut_hub::api::{Api, ApiOptions, HubKeys, loopback, relay};
use ut_hub::config::roles::{ROLES_POLL, watch_roles};
use ut_hub::home::UtHome;
use ut_hub::lane::{Dispatcher, DispatcherOptions, LaneSpec, Lanes};
use ut_hub::node::{NodeHub, NodeOptions};
use ut_hub::store::{Store, StoreOptions};
use ut_hub::timers::{TimerClock, Timers};
use ut_protocol::api::types::DeviceRole;

const DEFAULT_LOOPBACK: &str = "127.0.0.1:7840";

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("ut-hub: {msg}");
    ExitCode::FAILURE
}

#[tokio::main]
async fn main() -> ExitCode {
    let Some(home) = UtHome::from_env() else {
        return fail("set UT_HOME (or HOME)");
    };
    let store = match Store::open(home.db(), StoreOptions::default()) {
        Ok(s) => s,
        Err(e) => return fail(format!("opening {}: {e}", home.db().display())),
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

    let lanes = Lanes::new(store.clone());
    if let Err(e) = lanes.ensure(LaneSpec::main()).await {
        return fail(format!("main lane: {e}"));
    }
    let nodes = NodeHub::new(
        store.clone(),
        lanes.clone(),
        roles.clone(),
        NodeOptions::default(),
    );
    let mut opts = ApiOptions::new(home.blobs());
    // Pairing links point at the relay when there is one, else at this machine's loopback entry.
    opts.invite_url = Some(
        relay_url
            .clone()
            .unwrap_or_else(|| format!("ws://{loopback_addr}/v1/api")),
    );
    let api = Api::builder(
        store.clone(),
        lanes.clone(),
        roles.clone(),
        keys.clone(),
        opts,
    )
    .nodes(Arc::new(nodes.clone()))
    .build();
    nodes.attach(api.clone());

    let _seat = nodes.spawn_ticker();
    let _dispatcher = Dispatcher::new(
        lanes.clone(),
        roles.clone(),
        Arc::new(nodes.clone()),
        DispatcherOptions::default(),
    )
    .spawn();
    let _timers = Timers::new(store.clone(), TimerClock::from_env()).spawn(HashMap::new());
    let (bound, _loopback) = match loopback::serve(api.clone(), loopback_addr).await {
        Ok(x) => x,
        Err(e) => return fail(format!("loopback {loopback_addr}: {e}")),
    };
    let _relay = match relay_url {
        Some(url) => match relay::RelayConfig::from_file(url, &home.relay_token()) {
            Ok(cfg) => Some(relay::spawn(api.clone(), cfg)),
            Err(e) => return fail(format!("relay token {}: {e}", home.relay_token().display())),
        },
        None => None,
    };
    if let Err(e) = first_invite(&api, &home).await {
        tracing::warn!(error = %e, "writing first-device invite failed");
    }

    println!(
        "hub up (ut-hub v{}, protocol v{}, schema v{}, roles {}, hub {}, loopback {bound})",
        env!("CARGO_PKG_VERSION"),
        ut_protocol::PROTOCOL_VERSION,
        ut_hub::store::SCHEMA_VERSION,
        roles.current().snapshot_id.as_deref().unwrap_or("defaults"),
        keys.hub_id(),
    );
    shutdown_signal().await;
    drop(roles);
    drop(store);
    ExitCode::SUCCESS
}

/// With no client paired yet, nobody can issue an invite over `/api/v1`; write one link to a 0600 file
/// (never stdout, which ends up in the journal) and say only where it is.
async fn first_invite(api: &Api, home: &UtHome) -> std::io::Result<()> {
    let path = home.first_invite();
    let clients: i64 = api
        .store()
        .read(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM devices WHERE role = 'client' AND removed_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(ut_hub::store::StoreError::from)
        })
        .await
        .map_err(std::io::Error::other)?;
    if clients > 0 {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let Some((link, _expires)) = api
        .invite(DeviceRole::Client)
        .await
        .map_err(std::io::Error::other)?
    else {
        return Ok(());
    };
    let _ = std::fs::remove_file(&path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    use std::io::Write;
    let mut f = opts.open(&path)?;
    f.write_all(link.0.as_bytes())?;
    f.write_all(b"\n")?;
    println!(
        "no device paired yet: pairing link (10 min, single use) in {}",
        path.display()
    );
    Ok(())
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
