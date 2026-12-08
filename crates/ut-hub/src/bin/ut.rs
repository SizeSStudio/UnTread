//! `ut` CLI. For now only `ut status`, read straight from `ut.db` (read-only, never migrates or creates it);
//! once `/api/v1` lands it asks the running hub instead.

use std::process::ExitCode;

use ut_hub::home::UtHome;
use ut_hub::store::rusqlite::{Connection, OpenFlags};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") => status(),
        Some("--version" | "-V") => {
            ut_hub::print_bootstrap_banner("ut");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: ut status | ut --version");
            ExitCode::from(2)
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
            one("SELECT count(*) FROM inputs WHERE status = 'received'")?.to_string(),
        ),
        (
            "waiting",
            one("SELECT count(*) FROM approvals WHERE status = 'pending'")?.to_string(),
        ),
        (
            "devices",
            one("SELECT count(*) FROM devices WHERE removed_at IS NULL")?.to_string(),
        ),
        ("seat", seat),
    ])
}
