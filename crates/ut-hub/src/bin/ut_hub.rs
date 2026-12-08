//! `ut-hub`: opens `ut.db`, loads `roles.yaml`, prints `hub up`, runs until SIGINT/SIGTERM.
//!
//! `ut-deploy` treats the `hub up` line as the health signal: no line within 15 s → roll back (12 §7.2 G1).
//! So print it only after everything the hub needs to serve has opened.

use std::process::ExitCode;

use ut_hub::config::roles::{ROLES_POLL, watch_roles};
use ut_hub::home::UtHome;
use ut_hub::store::{Store, StoreOptions};

#[tokio::main]
async fn main() -> ExitCode {
    let Some(home) = UtHome::from_env() else {
        eprintln!("ut-hub: set UT_HOME (or HOME)");
        return ExitCode::FAILURE;
    };
    let store = match Store::open(home.db(), StoreOptions::default()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ut-hub: opening {}: {e}", home.db().display());
            return ExitCode::FAILURE;
        }
    };
    let roles = match watch_roles(store.clone(), home.roles_yaml(), ROLES_POLL).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("ut-hub: loading roles: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "hub up (ut-hub v{}, protocol v{}, schema v{}, roles {})",
        env!("CARGO_PKG_VERSION"),
        ut_protocol::PROTOCOL_VERSION,
        ut_hub::store::SCHEMA_VERSION,
        roles.current().snapshot_id.as_deref().unwrap_or("defaults"),
    );
    shutdown_signal().await;
    drop(roles);
    drop(store);
    ExitCode::SUCCESS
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
