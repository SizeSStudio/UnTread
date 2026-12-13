//! `ut` CLI.
//! - `ut status`: read straight from `ut.db` (read-only, never migrates or creates it) plus the running hub's
//!   `run/status.json` (Feishu, relay, nodes). Prints states, counts and names only, never a secret.
//! - `ut pair-link [--node]`: asks the running hub for a pairing link; says which 0600 file it is in and
//!   never prints the link (stdout ends up in logs and scrollback).

use std::path::PathBuf;
use std::process::ExitCode;

use serde::Serialize;
use serde_json::json;
use ut_hub::home::UtHome;
use ut_hub::kb::{
    BridgeStatus, CaptureDrainReport, EventsSyncReport, KbScope, LegacyKbBridge, NativeKbBridge,
    ProjectsIngestSummary,
};
use ut_hub::store::rusqlite::{Connection, OpenFlags};
use ut_kb::importer::{ImportReport, Importer};
use ut_kb::ingest::IngestReport;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") => status(),
        Some("kb") => kb_command(&args[1..]),
        Some("pair-link") => pair_link(args.get(1).map(String::as_str)),
        Some("--version" | "-V") => {
            ut_hub::print_bootstrap_banner("ut");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "usage: ut status | ut kb status|import|ingest|parity ... | ut pair-link [--node] | ut --version"
            );
            ExitCode::from(2)
        }
    }
}

#[derive(Debug, Serialize)]
struct KbStatusJson {
    native: BridgeStatus,
    legacy: BridgeStatus,
    migration_capture: CaptureState,
}

#[derive(Debug, Serialize)]
struct CaptureState {
    path: String,
    available: bool,
    pending: u64,
    total: u64,
}

fn kb_command(args: &[String]) -> ExitCode {
    let Some(subcommand) = args.first().map(String::as_str) else {
        eprintln!("usage: ut kb status|import|ingest|parity ...");
        return ExitCode::from(2);
    };
    match subcommand {
        "status" => kb_status(&args[1..]),
        "import" => kb_import(&args[1..]),
        "ingest" => kb_ingest(&args[1..]),
        "parity" => kb_parity(&args[1..]),
        other => {
            eprintln!("ut kb: unknown subcommand {other}");
            ExitCode::from(2)
        }
    }
}

fn flag_value(args: &[String], name: &str) -> Option<PathBuf> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| PathBuf::from(&pair[1]))
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

fn kb_home(args: &[String]) -> Result<UtHome, String> {
    flag_value(args, "--home")
        .map(UtHome::new)
        .or_else(UtHome::from_env)
        .ok_or_else(|| "set UT_HOME (or HOME), or pass --home".into())
}

fn kb_status(args: &[String]) -> ExitCode {
    let home = match kb_home(args) {
        Ok(home) => home,
        Err(e) => {
            eprintln!("ut kb status: {e}");
            return ExitCode::FAILURE;
        }
    };
    let capture_path = home.root().join("migration-capture.sqlite");
    let capture_stats = ut_hub::kb::read_capture_stats(&capture_path);
    let pending = ut_hub::kb::count_pending_capture(home.root());
    let capture_state = CaptureState {
        path: capture_path.display().to_string(),
        available: capture_stats.is_some(),
        pending,
        total: capture_stats.as_ref().map_or(0, |s| s.total),
    };
    let native =
        NativeKbBridge::from_env_or(home.root(), capture_state.pending).status(KbScope::Owner);
    let legacy = LegacyKbBridge::from_env_or(home.root())
        .with_capture_pending(capture_state.pending)
        .status(KbScope::Owner);
    let value = KbStatusJson {
        native,
        legacy,
        migration_capture: capture_state,
    };
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
        );
    } else {
        print_status_text(&value);
    }
    ExitCode::SUCCESS
}

fn print_status_text(value: &KbStatusJson) {
    let show = |name: &str, status: &BridgeStatus| {
        println!(
            "{name:<18} {} ({})",
            if status.available {
                "available"
            } else {
                "offline"
            },
            status.path
        );
        println!(
            "  source={:?} freshness={:?} last_updated_at={:?} scope={} pending={}",
            status.provenance.source,
            status.provenance.freshness,
            status.provenance.last_updated_at,
            status.provenance.scope,
            status.provenance.capture_queue_pending
        );
    };
    show("native ut-kb", &value.native);
    show("legacy bridge", &value.legacy);
    println!(
        "{:<18} available={} pending={} total={} ({})",
        "migration capture",
        value.migration_capture.available,
        value.migration_capture.pending,
        value.migration_capture.total,
        value.migration_capture.path
    );
}

fn kb_import(args: &[String]) -> ExitCode {
    let home = match kb_home(args) {
        Ok(home) => home,
        Err(e) => {
            eprintln!("ut kb import: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(legacy_db) = flag_value(args, "--legacy-db") else {
        eprintln!("ut kb import: --legacy-db is required");
        return ExitCode::from(2);
    };
    let out = flag_value(args, "--out").unwrap_or_else(|| home.root().join("ut-kb.sqlite"));
    let vault = flag_value(args, "--vault-dir");
    let store = match ut_kb::Store::open(&out).or_else(|_| ut_kb::Store::create(&out)) {
        Ok(store) => store,
        Err(e) => return fail_code(format!("ut kb import: opening {}: {e}", out.display())),
    };
    let importer = Importer::default();
    let mut reports = Vec::new();
    match importer.import_legacy(&legacy_db, &store) {
        Ok(report) => reports.push(report),
        Err(e) => return fail_code(format!("ut kb import: legacy import failed: {e}")),
    }
    if let Some(capture) = flag_value(args, "--capture-db") {
        match importer.import_capture_queue(&capture, &store) {
            Ok(report) => reports.push(report),
            Err(e) => return fail_code(format!("ut kb import: capture import failed: {e}")),
        }
    }
    if let Some(vault) = vault {
        let verified = match importer.verify_vault(&store, &vault) {
            Ok(count) => count,
            Err(e) => return fail_code(format!("ut kb import: vault verification failed: {e}")),
        };
        if let Some(report) = reports.first_mut() {
            report.blobs_verified = verified;
        }
    }
    print_json_reports(&reports);
    ExitCode::SUCCESS
}

#[derive(Debug, Default)]
struct IngestArgs {
    home: Option<PathBuf>,
    kb_db: Option<PathBuf>,
    dir: Option<PathBuf>,
    domain: Option<String>,
    mount_id: Option<String>,
    projects: bool,
    drain_capture: bool,
    sync_events: bool,
    json: bool,
    help: bool,
}

#[derive(Debug, Serialize)]
struct DirIngestJson {
    dir: String,
    domain: String,
    mount_id: String,
    report: IngestReport,
}

#[derive(Debug, Serialize)]
struct KbIngestJson {
    kb_db: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    directory: Option<DirIngestJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture: Option<CaptureDrainReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    events: Option<EventsSyncReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    projects: Option<ProjectsIngestSummary>,
}

const KB_INGEST_USAGE: &str = "usage: ut kb ingest [--home <dir>] [--kb-db <path>] \
[--dir <path> [--domain <domain>] [--mount-id <id>]] \
[--projects] [--drain-capture] [--sync-events] [--json]";

fn parse_ingest_args(args: &[String]) -> Result<IngestArgs, String> {
    let mut parsed = IngestArgs::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next_val = |flag: &str, idx: &mut usize| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("ut kb ingest: {flag} requires a value"))
        };
        match arg {
            "--home" => parsed.home = Some(PathBuf::from(next_val("--home", &mut i)?)),
            "--kb-db" => parsed.kb_db = Some(PathBuf::from(next_val("--kb-db", &mut i)?)),
            "--dir" => parsed.dir = Some(PathBuf::from(next_val("--dir", &mut i)?)),
            "--domain" => parsed.domain = Some(next_val("--domain", &mut i)?),
            "--mount-id" => parsed.mount_id = Some(next_val("--mount-id", &mut i)?),
            "--projects" => parsed.projects = true,
            "--drain-capture" => parsed.drain_capture = true,
            "--sync-events" => parsed.sync_events = true,
            "--json" => parsed.json = true,
            "-h" | "--help" => {
                parsed.help = true;
                return Ok(parsed);
            }
            other => return Err(format!("ut kb ingest: unknown option `{other}`")),
        }
        i += 1;
    }
    if (parsed.domain.is_some() || parsed.mount_id.is_some()) && parsed.dir.is_none() {
        return Err("ut kb ingest: --domain and --mount-id require --dir".into());
    }
    if parsed.dir.is_none() && !parsed.projects && !parsed.drain_capture && !parsed.sync_events {
        parsed.drain_capture = true;
        parsed.sync_events = true;
        parsed.projects = true;
    }
    Ok(parsed)
}

fn kb_ingest(args: &[String]) -> ExitCode {
    let opts = match parse_ingest_args(args) {
        Ok(opts) if opts.help => {
            println!("{KB_INGEST_USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(opts) => opts,
        Err(e) => {
            eprintln!("{e}\n{KB_INGEST_USAGE}");
            return ExitCode::from(2);
        }
    };

    let needs_home =
        opts.projects || opts.drain_capture || opts.sync_events || opts.kb_db.is_none();
    let home = if needs_home {
        match opts.home.clone().map(UtHome::new).or_else(UtHome::from_env) {
            Some(home) => Some(home),
            None => {
                return fail_code("ut kb ingest: set UT_HOME (or HOME), or pass --home".into());
            }
        }
    } else {
        opts.home.clone().map(UtHome::new)
    };

    let kb_db = if let Some(path) = opts.kb_db.clone() {
        path
    } else if opts.home.is_none()
        && let Some(env_db) = std::env::var_os("UT_KB_DB").filter(|v| !v.is_empty())
    {
        PathBuf::from(env_db)
    } else {
        home.as_ref()
            .expect("home resolved when --kb-db omitted")
            .root()
            .join("ut-kb.sqlite")
    };

    let mut output = KbIngestJson {
        kb_db: kb_db.display().to_string(),
        directory: None,
        capture: None,
        events: None,
        projects: None,
    };

    if let Some(dir) = opts.dir.as_deref() {
        let domain = opts.domain.as_deref().unwrap_or("work:local");
        let mount_id = opts
            .mount_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| ut_hub::kb::derive_mount_id(dir));
        match ut_hub::kb::ingest_directory(&kb_db, dir, domain, opts.mount_id.as_deref()) {
            Ok(report) => {
                output.directory = Some(DirIngestJson {
                    dir: dir.display().to_string(),
                    domain: domain.to_owned(),
                    mount_id,
                    report,
                });
            }
            Err(e) => return fail_code(format!("ut kb ingest: directory ingest failed: {e}")),
        }
    }

    if opts.drain_capture {
        let root = home.as_ref().expect("home resolved").root();
        match ut_hub::kb::drain_capture_into_kb(root, &kb_db) {
            Ok(report) => output.capture = Some(report),
            Err(e) => return fail_code(format!("ut kb ingest: capture drain failed: {e}")),
        }
    }

    if opts.sync_events {
        let root = home.as_ref().expect("home resolved").root();
        match ut_hub::kb::sync_project_events_into_kb(root, &kb_db) {
            Ok(report) => output.events = Some(report),
            Err(e) => return fail_code(format!("ut kb ingest: project events sync failed: {e}")),
        }
    }

    if opts.projects {
        let root = home.as_ref().expect("home resolved").root();
        match ut_hub::kb::ingest_configured_projects(root, &kb_db) {
            Ok(summary) => output.projects = Some(summary),
            Err(e) => return fail_code(format!("ut kb ingest: projects ingest failed: {e}")),
        }
    }

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&output).unwrap_or_else(|_| "{}".into())
        );
    } else {
        print_ingest_text(&output);
    }

    let has_errors = output
        .directory
        .as_ref()
        .is_some_and(|d| d.report.errors > 0)
        || output
            .projects
            .as_ref()
            .is_some_and(|p| p.totals.errors > 0);
    if has_errors {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn print_ingest_text(output: &KbIngestJson) {
    println!("{:<10} {}", "kb_db", output.kb_db);
    if let Some(dir) = &output.directory {
        println!(
            "{:<10} {} (domain={} mount={}): scanned={} added={} updated={} unchanged={} retired={} chunks={} errors={}",
            "dir",
            dir.dir,
            dir.domain,
            dir.mount_id,
            dir.report.scanned,
            dir.report.added,
            dir.report.updated,
            dir.report.unchanged,
            dir.report.retired,
            dir.report.chunks_written,
            dir.report.errors,
        );
    }
    if let Some(cap) = &output.capture {
        println!(
            "{:<10} drained={} added={} updated={} unchanged={} private_self={} chunks={} cursor={}->{}",
            "capture",
            cap.drained,
            cap.added,
            cap.updated,
            cap.unchanged,
            cap.private_self,
            cap.chunks_written,
            cap.cursor_before,
            cap.cursor_after,
        );
    }
    if let Some(ev) = &output.events {
        println!(
            "{:<10} synced={} added={} updated={} unchanged={} chunks={} cursor={}->{}",
            "events",
            ev.synced,
            ev.added,
            ev.updated,
            ev.unchanged,
            ev.chunks_written,
            ev.cursor_before,
            ev.cursor_after,
        );
    }
    if let Some(proj) = &output.projects {
        println!(
            "{:<10} projects={} dirs={} skipped_missing={} scanned={} added={} updated={} unchanged={} retired={} chunks={} errors={}",
            "projects",
            proj.projects_scanned,
            proj.dirs_ingested,
            proj.dirs_skipped_missing,
            proj.totals.scanned,
            proj.totals.added,
            proj.totals.updated,
            proj.totals.unchanged,
            proj.totals.retired,
            proj.totals.chunks_written,
            proj.totals.errors,
        );
    }
}

fn kb_parity(args: &[String]) -> ExitCode {
    let home = match kb_home(args) {
        Ok(home) => home,
        Err(e) => return fail_code(format!("ut kb parity: {e}")),
    };
    let Some(legacy) = flag_value(args, "--legacy-db") else {
        return fail_code("ut kb parity: --legacy-db is required".into());
    };
    let native_path =
        flag_value(args, "--kb-db").unwrap_or_else(|| home.root().join("ut-kb.sqlite"));
    let pool = match ut_kb::store::ReadPool::open(&native_path) {
        Ok(pool) => pool,
        Err(e) => return fail_code(format!("ut kb parity: native database: {e}")),
    };
    let vault = flag_value(args, "--vault-dir");
    let report = match ut_kb::parity::compare_with_vault(&legacy, &pool, vault.as_deref()) {
        Ok(report) => report,
        Err(e) => return fail_code(format!("ut kb parity: {e}")),
    };
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
    } else {
        println!("{}", ut_hub::kb::format_parity_text(&report));
    }
    if report.counts_match
        && report.lifecycle_match
        && report.vault_hashes_match
        && report.private_self_work_only_zero
        && report.zero_hit_differences.is_empty()
    {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_json_reports(reports: &[ImportReport]) {
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"reports": reports})).unwrap_or_else(|_| "{}".into())
    );
}

fn fail_code(message: String) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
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
        "kb       {} (capture pending {})",
        s.kb_engine, s.kb_capture_queue_pending
    );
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
