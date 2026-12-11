//! `ut` CLI.
//! - `ut status`: read straight from `ut.db` (read-only, never migrates or creates it) plus the running hub's
//!   `run/status.json` (Feishu, relay, nodes). Prints states, counts and names only, never a secret.
//! - `ut pair-link [--node]`: asks the running hub for a pairing link; says which 0600 file it is in and
//!   never prints the link (stdout ends up in logs and scrollback).

use std::process::ExitCode;

use ut_hub::home::UtHome;
use ut_hub::store::rusqlite::{Connection, OpenFlags};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") => status(),
        Some("pair-link") => pair_link(args.get(1).map(String::as_str)),
        Some("--version" | "-V") => {
            ut_hub::print_bootstrap_banner("ut");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: ut status | ut pair-link [--node] | ut --version");
            ExitCode::from(2)
        }
    }
}

fn pair_link(flag: Option<&str>) -> ExitCode {
    let role = match flag {
        None => ut_protocol::api::types::DeviceRole::Client,
        Some("--node") => ut_protocol::api::types::DeviceRole::Node,
        Some(other) => {
            eprintln!("ut pair-link: unknown option {other}");
            return ExitCode::from(2);
        }
    };
    let Some(home) = UtHome::from_env() else {
        eprintln!("ut: set UT_HOME (or HOME)");
        return ExitCode::FAILURE;
    };
    match ut_hub::pair_link::request(&home, role, std::time::Duration::from_secs(10)) {
        Ok(Some(path)) => {
            println!("pairing link (10 min, single use) in {}", path.display());
            ExitCode::SUCCESS
        }
        Ok(None) => {
            eprintln!(
                "ut pair-link: no answer from ut-hub within 10 s; is it running with this UT_HOME?"
            );
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("ut pair-link: {e}");
            ExitCode::FAILURE
        }
    }
}

fn status() -> ExitCode {
    let Some(home) = UtHome::from_env() else {
        eprintln!("ut: set UT_HOME (or HOME)");
        return ExitCode::FAILURE;
    };
    let db = home.db();
    println!("home     {}", home.root().display());
    print_live(&home);
    if !db.exists() {
        println!("db       missing (start ut-hub once to create it)");
        return ExitCode::FAILURE;
    }
    match read_status(&db) {
        Ok(lines) => {
            for (k, v) in lines {
                println!("{k:<8} {v}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ut: reading {}: {e}", db.display());
            ExitCode::FAILURE
        }
    }
}

/// The running hub's own view (`run/status.json`), or that it is not running.
fn print_live(home: &UtHome) {
    use ut_hub::boot::status;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let Some(s) = status::read(&status::path(home)) else {
        println!("hub      not running (no run/status.json)");
        return;
    };
    if !s.pid_alive() {
        println!("hub      not running (pid {} is gone)", s.pid);
        return;
    }
    if !s.is_fresh(now) {
        println!(
            "hub      not running (last seen {} s ago)",
            (now - s.updated_at) / 1000
        );
        return;
    }
    let on = |b: bool| if b { "on" } else { "off" };
    println!(
        "hub      running (pid {}, v{}, up {} s)",
        s.pid,
        s.version,
        (now - s.started_at) / 1000
    );
    println!("feishu   {}", s.feishu);
    println!("relay    {}", s.relay);
    let nodes = if s.nodes.is_empty() {
        "none paired".to_owned()
    } else {
        s.nodes
            .iter()
            .map(|n| {
                if n.online && n.warm_sessions > 0 {
                    format!(
                        "{} online ({} busy, {} warm)",
                        n.name, n.running_sessions, n.warm_sessions
                    )
                } else if n.online {
                    format!("{} online ({} sessions)", n.name, n.running_sessions)
                } else {
                    format!("{} offline", n.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("nodes    {nodes}");
    println!(
        "services sender {}, cards {}, triage {}, card stream {}, agent-home {}",
        on(s.outbox_sender),
        on(s.approval_cards),
        on(s.triage),
        on(s.card_stream),
        on(s.agent_home)
    );
}

fn read_status(
    db: &std::path::Path,
) -> ut_hub::store::rusqlite::Result<Vec<(&'static str, String)>> {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let one =
        |sql: &str| -> ut_hub::store::rusqlite::Result<i64> { c.query_row(sql, [], |r| r.get(0)) };
    let version: u32 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let seat: Option<(String, i64, Option<String>, String)> = c
        .query_row(
            "SELECT phase, epoch, holder_node, slot FROM seat WHERE role = 'main'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    let seat = match seat {
        Some((phase, epoch, holder, slot)) => format!(
            "{phase} epoch {epoch} on {} ({slot})",
            holder.as_deref().unwrap_or("-")
        ),
        None => "not initialised".into(),
    };
    Ok(vec![
        (
            "schema",
            format!("v{version} (this build v{})", ut_hub::store::SCHEMA_VERSION),
        ),
        (
            "seq",
            one("SELECT COALESCE(MAX(seq), 0) FROM change_log")?.to_string(),
        ),
        (
            "lanes",
            one("SELECT count(*) FROM lanes WHERE archived = 0")?.to_string(),
        ),
        (
            "running",
            one("SELECT count(*) FROM runs WHERE status IN ('starting','running')")?.to_string(),
        ),
        (
            "inbox",
            one("SELECT count(*) FROM inputs WHERE status = 'received' AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1")?.to_string(),
        ),
        (
            "waiting",
            one("SELECT count(*) FROM approvals WHERE status = 'pending'")?.to_string(),
        ),
        ("outbox", outbox_line(&c)?),
        (
            "devices",
            one("SELECT count(*) FROM devices WHERE removed_at IS NULL")?.to_string(),
        ),
        ("seat", seat),
    ])
}

/// Unfinished outbox rows by status (`queued_unsent` waits for approval or the sender).
fn outbox_line(c: &Connection) -> ut_hub::store::rusqlite::Result<String> {
    let mut st = c.prepare(
        "SELECT status, count(*) FROM outbox
         WHERE status IN ('queued_unsent', 'approved', 'sending', 'awaiting_auth', 'unknown')
         GROUP BY status ORDER BY status",
    )?;
    let parts = st
        .query_map([], |r| {
            Ok(format!(
                "{} {}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?
            ))
        })?
        .collect::<ut_hub::store::rusqlite::Result<Vec<_>>>()?;
    Ok(if parts.is_empty() {
        "empty".into()
    } else {
        parts.join(", ")
    })
}
