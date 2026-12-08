//! Standalone `ut-relay` ciphertext-only WebSocket relay daemon.
//!
//! Configuration via `--bind <addr>` or `UT_RELAY_BIND` (defaults to `127.0.0.1:7840`).
//! Holds no cryptographic keys and logs only connection metadata.

use std::net::SocketAddr;
use std::process::ExitCode;

use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use ut_relay::{DEFAULT_RELAY_PORT, RelayConfig, RelayServer, supported_protocol_version};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let bind_addr = match resolve_bind_addr() {
        Ok(addr) => addr,
        Err(msg) => {
            error!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    let config = RelayConfig {
        bind_addr,
        ..RelayConfig::default()
    };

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
        "ut-relay ready"
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = shutdown_tx.send(true);
        }
    });

    server.serve_until(shutdown_rx).await;
    ExitCode::SUCCESS
}

fn resolve_bind_addr() -> Result<SocketAddr, String> {
    let mut args = std::env::args().skip(1);
    if let Some(arg) = args.next() {
        let raw = if arg == "--bind" {
            args.next().ok_or_else(|| {
                "--bind requires a socket address (e.g. 127.0.0.1:7840)".to_string()
            })?
        } else if let Some(val) = arg.strip_prefix("--bind=") {
            val.to_string()
        } else {
            return Err(format!(
                "unknown argument '{arg}' (supported: --bind <addr>)"
            ));
        };
        if let Some(extra) = args.next() {
            return Err(format!("unexpected argument '{extra}'"));
        }
        return raw
            .parse()
            .map_err(|err| format!("invalid --bind address '{raw}': {err}"));
    }

    if let Ok(raw) = std::env::var("UT_RELAY_BIND")
        && !raw.trim().is_empty()
    {
        return raw
            .trim()
            .parse()
            .map_err(|err| format!("invalid UT_RELAY_BIND '{raw}': {err}"));
    }

    Ok(SocketAddr::from(([127, 0, 0, 1], DEFAULT_RELAY_PORT)))
}
