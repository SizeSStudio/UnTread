//! Standalone `ut-relay` daemon.
//!
//! `ut-relay [--config <relay.yaml>] [--bind <addr>]`; config also via `UT_RELAY_CONFIG`
//! (default `/etc/ut/relay.yaml` when it exists, else built-in defaults with no hubs).
//! Holds no keys and logs only connection metadata.

use std::path::PathBuf;
use std::process::ExitCode;

use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use ut_relay::{RelayConfig, RelayServer, supported_protocol_version};

const DEFAULT_CONFIG: &str = "/etc/ut/relay.yaml";

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let config = match load_config() {
        Ok(c) => c,
        Err(msg) => {
            error!("{msg}");
            return ExitCode::FAILURE;
        }
    };
    let bind_addr = config.bind_addr;
    let server = match RelayServer::bind(config).await {
        Ok(server) => server,
        Err(err) => {
            error!(addr = %bind_addr, error = %err, "failed to bind ut-relay");
            return ExitCode::FAILURE;
        }
    };
    info!(
        version = env!("CARGO_PKG_VERSION"),
        protocol = supported_protocol_version(),
        addr = %server.local_addr(),
        "relay up"
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_stop().await;
        let _ = shutdown_tx.send(true);
    });
    server.serve_until(shutdown_rx).await;
    ExitCode::SUCCESS
}

async fn wait_for_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        // systemd stops with SIGTERM; Ctrl-C for local runs.
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn load_config() -> Result<RelayConfig, String> {
    let mut config_path: Option<PathBuf> = None;
    let mut bind: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .ok_or_else(|| format!("{name} requires a value"))
        };
        match arg.as_str() {
            "--config" => config_path = Some(value("--config")?.into()),
            "--bind" => bind = Some(value("--bind")?),
            other => {
                if let Some(v) = other.strip_prefix("--config=") {
                    config_path = Some(v.into());
                } else if let Some(v) = other.strip_prefix("--bind=") {
                    bind = Some(v.to_owned());
                } else {
                    return Err(format!(
                        "unknown argument '{other}' (supported: --config <path>, --bind <addr>)"
                    ));
                }
            }
        }
    }
    let config_path = config_path
        .or_else(|| std::env::var_os("UT_RELAY_CONFIG").map(PathBuf::from))
        .or_else(|| {
            let p = PathBuf::from(DEFAULT_CONFIG);
            p.exists().then_some(p)
        });
    let mut config = match &config_path {
        Some(p) => {
            let text = std::fs::read_to_string(p)
                .map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            RelayConfig::from_yaml(&text).map_err(|e| e.to_string())?
        }
        None => RelayConfig::default(),
    };
    if let Some(raw) = bind.or_else(|| {
        std::env::var("UT_RELAY_BIND")
            .ok()
            .filter(|s| !s.trim().is_empty())
    }) {
        config.bind_addr = raw
            .trim()
            .parse()
            .map_err(|e| format!("invalid bind address '{raw}': {e}"))?;
    }
    if config.hubs.is_empty() {
        info!("no hubs listed in relay config; every hub registration will be refused");
    }
    Ok(config)
}
