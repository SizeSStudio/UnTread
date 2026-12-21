//! `ut` CLI.
//! - `ut status`: read straight from `ut.db` (read-only, never migrates or creates it) plus the running hub's
//!   `run/status.json` (Feishu, relay, nodes). Prints states, counts and names only, never a secret.
//! - `ut sources status|sync [--only mail|git|plugins]`: external sources from `$UT_HOME/sources.yaml` —
//!   what is configured and how each last ran, or one immediate sync pass. Never prints an env value.
//! - `ut pair-link [--node]`: asks the running hub for a pairing link; says which 0600 file it is in and
//!   never prints the link (stdout ends up in logs and scrollback).
//! - `ut update [--status|--check|--sync|--apply|--tick|--install-launchagent|--uninstall-launchagent]`:
//!   delegates to the local `main`-tracking updater (`local-main-updater.sh`), T3 Code `t3 update` style.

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
        Some("sources") => sources_command(&args[1..]),
        Some("pair-link") => pair_link(args.get(1).map(String::as_str)),
        Some("update") => update_command(&args[1..]),
        Some("--version" | "-V") => {
            ut_hub::print_bootstrap_banner("ut");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "usage: ut status | ut kb status|import|ingest|parity|ontology|mcp ... | ut sources status|sync [--only mail|git|plugins] | ut pair-link [--node] | ut update [--status|--check|--sync|--apply|--install-launchagent|--uninstall-launchagent] | ut --version"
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
        eprintln!("usage: ut kb status|import|ingest|parity|ontology|mcp ...");
        return ExitCode::from(2);
    };
    match subcommand {
        "status" => kb_status(&args[1..]),
        "import" => kb_import(&args[1..]),
        "ingest" => kb_ingest(&args[1..]),
        "parity" => kb_parity(&args[1..]),
        "ontology" => kb_ontology(&args[1..]),
        "mcp" => kb_mcp(&args[1..]),
        other => {
            eprintln!("ut kb: unknown subcommand {other}");
            ExitCode::from(2)
        }
    }
}

fn kb_mcp(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        eprintln!(
            "usage: ut kb mcp [--home <dir> | --kb-db <path>] [--vault-dir <path>] [--scope owner|non_sensitive|work_only]"
        );
        return ExitCode::SUCCESS;
    }
    let scope_raw = flag_value(args, "--scope")
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| std::env::var("UNTREAD_KB_SCOPE").ok());
    let ceiling = match scope_raw.as_deref() {
        Some(raw) => match ut_hub::kb::mcp_stdio::parse_kb_scope(raw) {
            Ok(s) => s,
            Err(e) => return fail_code(format!("ut kb mcp: {e}")),
        },
        None => KbScope::Owner,
    };

    let home = kb_home(args).ok();
    let mut bridge = if let Some(kb_db) = flag_value(args, "--kb-db") {
        let mut b = NativeKbBridge::new(kb_db);
        if let Some(h) = &home {
            b = b.with_home(h.root());
        }
        b
    } else if let Some(h) = &home {
        NativeKbBridge::from_env_or(h.root(), 0)
    } else {
        return fail_code("ut kb mcp: pass --home <dir> or --kb-db <path> (or set UT_HOME)".into());
    };

    if let Some(vault_dir) = flag_value(args, "--vault-dir") {
        bridge = bridge.with_vault_dir(vault_dir);
    }

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail_code(format!("ut kb mcp: tokio runtime init failed: {e}")),
    };
    match rt.block_on(ut_hub::kb::mcp_stdio::serve_stdio(bridge, ceiling)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail_code(e),
    }
}

const KB_ONTOLOGY_USAGE: &str = "usage: ut kb ontology [--home <dir> | --kb-db <path>] \
[--build] [--l3 [--max-packs <N>] [--dry-run] [--project <filter>] [--force] \
[--max-chars <N>] [--timeout-secs <N>] [--l3-cmd <cmd> | --l3-api-base <url> --l3-model <model>]] \
[--stats] [--export-packs <dir>] [--apply-l3 <file|dir>] [--clean-aliases] \
[--backfill-legacy <path>] [--entity <id|name> [--to <id|name>]] [--people [--query <name>]] [--json]";

#[derive(Debug)]
struct OntologyL3Args {
    home: Option<PathBuf>,
    kb_db: Option<PathBuf>,
    build_skeleton: bool,
    max_packs: usize,
    dry_run: bool,
    json: bool,
    project: Option<String>,
    force: bool,
    max_chars: Option<usize>,
    timeout_secs: u64,
    l3_cmd: Option<String>,
    api_base: Option<String>,
    model: Option<String>,
    help: bool,
}

impl Default for OntologyL3Args {
    fn default() -> Self {
        Self {
            home: None,
            kb_db: None,
            build_skeleton: false,
            max_packs: ut_hub::kb::ontology_l3::DEFAULT_L3_MAX_PACKS,
            dry_run: false,
            json: false,
            project: None,
            force: false,
            max_chars: None,
            timeout_secs: ut_hub::kb::ontology_l3::DEFAULT_L3_TIMEOUT_SECS,
            l3_cmd: None,
            api_base: None,
            model: None,
            help: false,
        }
    }
}

#[derive(Debug, Serialize)]
struct OntologyL3CliOutput {
    #[serde(flatten)]
    report: ut_hub::kb::ontology_l3::L3RunReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    skeleton: Option<ut_kb::OntologyReport>,
}

fn parse_ontology_l3_args(args: &[String]) -> Result<OntologyL3Args, String> {
    let mut parsed = OntologyL3Args::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next_val = |flag: &str, idx: &mut usize| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("ut kb ontology --l3: {flag} requires a value"))
        };
        match arg {
            "--l3" => {}
            "--build" => parsed.build_skeleton = true,
            "--home" => parsed.home = Some(PathBuf::from(next_val("--home", &mut i)?)),
            "--kb-db" => parsed.kb_db = Some(PathBuf::from(next_val("--kb-db", &mut i)?)),
            "--max-packs" => {
                let raw = next_val("--max-packs", &mut i)?;
                parsed.max_packs = raw.parse::<usize>().map_err(|_| {
                    format!("ut kb ontology --l3: --max-packs must be a non-negative integer (got `{raw}`)")
                })?;
            }
            "--dry-run" => parsed.dry_run = true,
            "--json" => parsed.json = true,
            "--project" => parsed.project = Some(next_val("--project", &mut i)?),
            "--force" => parsed.force = true,
            "--max-chars" => {
                let raw = next_val("--max-chars", &mut i)?;
                parsed.max_chars = Some(raw.parse::<usize>().map_err(|_| {
                    format!(
                        "ut kb ontology --l3: --max-chars must be a positive integer (got `{raw}`)"
                    )
                })?);
            }
            "--timeout-secs" => {
                let raw = next_val("--timeout-secs", &mut i)?;
                let secs = raw.parse::<u64>().map_err(|_| {
                    format!("ut kb ontology --l3: --timeout-secs must be a positive integer (got `{raw}`)")
                })?;
                if secs == 0 {
                    return Err("ut kb ontology --l3: --timeout-secs must be >= 1".into());
                }
                parsed.timeout_secs = secs;
            }
            "--l3-cmd" => parsed.l3_cmd = Some(next_val("--l3-cmd", &mut i)?),
            "--l3-api-base" => parsed.api_base = Some(next_val("--l3-api-base", &mut i)?),
            "--l3-model" => parsed.model = Some(next_val("--l3-model", &mut i)?),
            "-h" | "--help" => {
                parsed.help = true;
                return Ok(parsed);
            }
            other => return Err(format!("ut kb ontology --l3: unknown option `{other}`")),
        }
        i += 1;
    }
    if parsed.dry_run && parsed.build_skeleton {
        return Err(
            "ut kb ontology --l3: --dry-run is strictly read-only and cannot be combined with --build"
                .into(),
        );
    }
    Ok(parsed)
}

fn kb_ontology_l3(args: &[String]) -> ExitCode {
    let opts = match parse_ontology_l3_args(args) {
        Ok(o) if o.help => {
            println!("{KB_ONTOLOGY_USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{KB_ONTOLOGY_USAGE}");
            return ExitCode::from(2);
        }
    };

    let home = opts.home.clone().map(UtHome::new).or_else(UtHome::from_env);
    let kb_db = if let Some(path) = opts.kb_db.clone() {
        path
    } else if opts.home.is_none()
        && let Some(env_db) = std::env::var_os("UT_KB_DB").filter(|v| !v.is_empty())
    {
        PathBuf::from(env_db)
    } else if let Some(h) = &home {
        h.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb ontology --l3: pass --kb-db or --home (or set UT_HOME)".into());
    };

    if !kb_db.is_file() {
        return fail_code(format!(
            "ut kb ontology --l3: KB database not found: {}",
            kb_db.display()
        ));
    }

    let runner = if opts.dry_run {
        None
    } else {
        let overrides = ut_hub::kb::ontology_l3::L3BackendOverrides {
            l3_cmd: opts.l3_cmd.clone(),
            api_base: opts.api_base.clone(),
            model: opts.model.clone(),
        };
        let secrets_path = home.as_ref().map(UtHome::secrets_env);
        match ut_hub::kb::ontology_l3::resolve_standalone_runner(
            &overrides,
            secrets_path.as_deref(),
        ) {
            Ok(r) => Some(r),
            Err(e) => return fail_code(format!("ut kb ontology --l3: {e}")),
        }
    };

    // Optional L2 skeleton refresh before L3; Store is dropped immediately so no write lock
    // survives into the lock-free model invocation phase.
    let skeleton = if opts.build_skeleton {
        let store = match ut_kb::Store::open(&kb_db) {
            Ok(s) => s,
            Err(e) => {
                return fail_code(format!(
                    "ut kb ontology --l3: opening {} for --build: {e}",
                    kb_db.display()
                ));
            }
        };
        match ut_kb::materialize_skeleton(&store) {
            Ok(rep) => Some(rep),
            Err(e) => return fail_code(format!("ut kb ontology --l3: --build failed: {e}")),
        }
    } else {
        None
    };

    let mut pack_opts = ut_kb::PackBuildOptions {
        project_filter: opts.project.clone(),
        force: opts.force,
        ..Default::default()
    };
    if let Some(max_c) = opts.max_chars {
        pack_opts.max_chars_per_pack = max_c;
    }
    let run_opts = ut_hub::kb::ontology_l3::L3RunOptions {
        pack_opts,
        max_packs: opts.max_packs,
        timeout: std::time::Duration::from_secs(opts.timeout_secs),
        dry_run: opts.dry_run,
    };

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            return fail_code(format!(
                "ut kb ontology --l3: tokio runtime init failed: {e}"
            ));
        }
    };

    let report = match rt.block_on(ut_hub::kb::ontology_l3::run_l3_standalone(
        &kb_db,
        runner.as_deref(),
        &run_opts,
    )) {
        Ok(rep) => rep,
        Err(e) => return fail_code(format!("ut kb ontology --l3: {e}")),
    };

    let has_errors = !report.errors.is_empty();
    let output = OntologyL3CliOutput { report, skeleton };
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&output).unwrap_or_else(|_| "{}".into())
        );
    } else {
        print_ontology_l3_text(&output);
    }

    if has_errors {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn print_ontology_l3_text(output: &OntologyL3CliOutput) {
    let r = &output.report;
    println!("kb_db              {}", r.kb_db);
    println!(
        "mode               {} (backend={}{})",
        if r.dry_run { "dry-run" } else { "extract" },
        r.backend,
        r.model
            .as_deref()
            .map(|m| format!(", model={m}"))
            .unwrap_or_default()
    );
    if let Some(sk) = &output.skeleton {
        println!(
            "skeleton           scanned_artifacts={} entities_created={}",
            sk.scanned_artifacts, sk.entities_created
        );
    }
    println!(
        "packs              available={} planned={} attempted={} succeeded={}",
        r.packs_available, r.packs_planned, r.packs_attempted, r.packs_succeeded
    );
    println!(
        "planned_scope      artifacts={} prompt_chars={} est_tokens={}",
        r.artifacts_planned, r.prompt_chars_planned, r.est_tokens_planned
    );
    if !r.dry_run {
        println!(
            "applied            entities_added={} entities_updated={} relations_added={} merges={} rejected_ungrounded={} rejected_invalid={} skipped_noise={}",
            r.entities_added,
            r.entities_updated,
            r.relations_added,
            r.merges,
            r.rejected_ungrounded,
            r.rejected_invalid,
            r.skipped_noise
        );
    }
    if !r.packs.is_empty() {
        println!("planned_packs ({}):", r.packs.len());
        for p in &r.packs {
            println!(
                "  {} [{}] artifacts={} prompt_chars={} est_tokens={} fp={}",
                p.pack_key, p.label, p.artifacts, p.prompt_chars, p.est_tokens, p.content_fp
            );
        }
    }
    if !r.errors.is_empty() {
        println!("errors ({}):", r.errors.len());
        for err in &r.errors {
            println!("  {} [{}]: {}", err.pack_key, err.stage, err.error);
        }
    }
}

fn kb_ontology(args: &[String]) -> ExitCode {
    if has_flag(args, "--l3") {
        return kb_ontology_l3(args);
    }
    if has_flag(args, "-h") || has_flag(args, "--help") {
        println!("{KB_ONTOLOGY_USAGE}");
        return ExitCode::SUCCESS;
    }
    let kb_db = if let Some(path) = flag_value(args, "--kb-db") {
        path
    } else if let Ok(home) = kb_home(args) {
        home.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb ontology: pass --kb-db or set UT_HOME / --home".into());
    };
    let as_json = has_flag(args, "--json");
    if let Some(legacy_path) = flag_value(args, "--backfill-legacy") {
        let store = match ut_kb::Store::open(&kb_db) {
            Ok(s) => s,
            Err(e) => {
                return fail_code(format!("ut kb ontology: opening {}: {e}", kb_db.display()));
            }
        };
        let report = match ut_kb::backfill_legacy_graph_edges(&legacy_path, &store) {
            Ok(r) => r,
            Err(e) => return fail_code(format!("ut kb ontology: backfill failed: {e}")),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
        return ExitCode::SUCCESS;
    }
    if has_flag(args, "--clean-aliases") {
        let store = match ut_kb::Store::open(&kb_db) {
            Ok(s) => s,
            Err(e) => {
                return fail_code(format!("ut kb ontology: opening {}: {e}", kb_db.display()));
            }
        };
        let cleaned = match ut_kb::clean_generic_aliases(&store) {
            Ok(c) => c,
            Err(e) => return fail_code(format!("ut kb ontology: clean-aliases failed: {e}")),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&cleaned).unwrap_or_else(|_| "[]".into())
        );
        return ExitCode::SUCCESS;
    }
    if let Some(out_dir) = flag_value(args, "--export-packs") {
        let pool = match ut_kb::ReadPool::open(&kb_db) {
            Ok(p) => p,
            Err(e) => {
                return fail_code(format!("ut kb ontology: opening {}: {e}", kb_db.display()));
            }
        };
        let mut opts = ut_kb::PackBuildOptions {
            project_filter: flag_value(args, "--project").map(|p| p.to_string_lossy().into_owned()),
            force: has_flag(args, "--force"),
            ..Default::default()
        };
        if let Some(max_c) =
            flag_value(args, "--max-chars").and_then(|p| p.to_string_lossy().parse::<usize>().ok())
        {
            opts.max_chars_per_pack = max_c;
        }
        let packs = match ut_kb::build_l3_packs(&pool, &opts) {
            Ok(p) => p,
            Err(e) => return fail_code(format!("ut kb ontology: export-packs failed: {e}")),
        };
        if let Err(e) = std::fs::create_dir_all(&out_dir) {
            return fail_code(format!("ut kb ontology: mkdir {}: {e}", out_dir.display()));
        }
        let mut manifest = Vec::new();
        for (idx, pack) in packs.iter().enumerate() {
            let file_name = format!("pack-{:04}.json", idx + 1);
            let file_path = out_dir.join(&file_name);
            let body = serde_json::to_string_pretty(pack).unwrap_or_else(|_| "{}".into());
            if let Err(e) = std::fs::write(&file_path, body) {
                return fail_code(format!(
                    "ut kb ontology: write {}: {e}",
                    file_path.display()
                ));
            }
            manifest.push(serde_json::json!({
                "file": file_name,
                "pack_key": pack.pack_key,
                "label": pack.label,
                "domain": pack.domain,
                "content_fp": pack.content_fp,
                "artifacts": pack.artifacts.len(),
                "prompt_chars": pack.prompt.chars().count(),
            }));
        }
        let manifest_path = out_dir.join("manifest.json");
        let _ = std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "[]".into()),
        );
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "packs_exported": packs.len(),
                "out_dir": out_dir.display().to_string(),
                "manifest": manifest_path.display().to_string(),
            }))
            .unwrap_or_else(|_| "{}".into())
        );
        return ExitCode::SUCCESS;
    }
    if let Some(apply_path) = flag_value(args, "--apply-l3") {
        let store = match ut_kb::Store::open(&kb_db) {
            Ok(s) => s,
            Err(e) => {
                return fail_code(format!("ut kb ontology: opening {}: {e}", kb_db.display()));
            }
        };
        let mut files = Vec::new();
        if apply_path.is_dir() {
            let Ok(rd) = std::fs::read_dir(&apply_path) else {
                return fail_code(format!(
                    "ut kb ontology: reading dir {}",
                    apply_path.display()
                ));
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("json")
                    && p.file_name().and_then(|n| n.to_str()) != Some("manifest.json")
                {
                    files.push(p);
                }
            }
            files.sort();
        } else {
            files.push(apply_path);
        }
        let mut reports = Vec::new();
        for f in files {
            let raw = match std::fs::read_to_string(&f) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb ontology: read {}: {e}", f.display())),
            };
            let payload = match ut_kb::parse_l3_json(&raw) {
                Ok(p) => p,
                Err(e) => return fail_code(format!("ut kb ontology: parse {}: {e}", f.display())),
            };
            match ut_kb::apply_l3_extraction(&store, &payload) {
                Ok(r) => reports.push(r),
                Err(e) => return fail_code(format!("ut kb ontology: apply {}: {e}", f.display())),
            }
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&reports).unwrap_or_else(|_| "[]".into())
        );
        return ExitCode::SUCCESS;
    }
    if has_flag(args, "--stats") {
        let pool = match ut_kb::ReadPool::open(&kb_db) {
            Ok(p) => p,
            Err(e) => {
                return fail_code(format!("ut kb ontology: opening {}: {e}", kb_db.display()));
            }
        };
        let stats = match ut_kb::ontology_stats(&pool) {
            Ok(s) => s,
            Err(e) => return fail_code(format!("ut kb ontology: stats failed: {e}")),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&stats).unwrap_or_else(|_| "{}".into())
        );
        return ExitCode::SUCCESS;
    }
    if has_flag(args, "--build") {
        let store = match ut_kb::Store::open(&kb_db) {
            Ok(s) => s,
            Err(e) => {
                return fail_code(format!("ut kb ontology: opening {}: {e}", kb_db.display()));
            }
        };
        let report = match ut_kb::materialize_skeleton(&store) {
            Ok(r) => r,
            Err(e) => return fail_code(format!("ut kb ontology: build failed: {e}")),
        };
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
            );
        } else {
            println!("kb_db              {}", kb_db.display());
            println!(
                "scanned_artifacts  {} | entities_created {}",
                report.scanned_artifacts, report.entities_created
            );
            println!(
                "skeleton_edges     belongs_to={} participates_in={} interacts_with={} workstream={}",
                report.belongs_to_edges,
                report.participates_in_edges,
                report.interacts_with_edges,
                report.workstream_edges
            );
            println!("entities           {:?}", report.entity_counts);
            println!("relations          {:?}", report.relation_counts);
            if !report.alias_warnings.is_empty() {
                println!("alias_warnings ({}):", report.alias_warnings.len());
                for w in &report.alias_warnings {
                    println!(
                        "  {} ({}, {}) -> generic alias {:?}",
                        w.entity_id, w.entity_name, w.entity_kind, w.generic_alias
                    );
                }
            }
        }
        return ExitCode::SUCCESS;
    }

    let pool = match ut_kb::ReadPool::open(&kb_db) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb ontology: opening {}: {e}", kb_db.display())),
    };
    if let Some(entity) = flag_value(args, "--entity") {
        let query = entity.to_string_lossy();
        let target = flag_value(args, "--to");
        if let Some(to) = target {
            let to_str = to.to_string_lossy();
            let view = match ut_kb::graph_view(
                &pool,
                ut_kb::AccessScope::Owner,
                &ut_kb::GraphQuery {
                    start: &query,
                    target: Some(&to_str),
                    depth: 2,
                    rel_filter: None,
                    include_inferred: true,
                    limit: 60,
                },
            ) {
                Ok(v) => v,
                Err(e) => return fail_code(format!("ut kb ontology: graph failed: {e}")),
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&view).unwrap_or_else(|_| "{}".into())
            );
        } else {
            let card = match ut_kb::entity_card(&pool, ut_kb::AccessScope::Owner, &query, 30, true)
            {
                Ok(c) => c,
                Err(e) => return fail_code(format!("ut kb ontology: entity failed: {e}")),
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&card).unwrap_or_else(|_| "null".into())
            );
        }
        return ExitCode::SUCCESS;
    }
    if has_flag(args, "--people") {
        let q = flag_value(args, "--query").map(|p| p.to_string_lossy().into_owned());
        let people =
            match ut_kb::people_directory(&pool, ut_kb::AccessScope::Owner, q.as_deref(), 40) {
                Ok(p) => p,
                Err(e) => return fail_code(format!("ut kb ontology: people failed: {e}")),
            };
        println!(
            "{}",
            serde_json::to_string_pretty(&people).unwrap_or_else(|_| "[]".into())
        );
        return ExitCode::SUCCESS;
    }

    let warnings = match ut_kb::detect_generic_aliases(&pool) {
        Ok(w) => w,
        Err(e) => return fail_code(format!("ut kb ontology: audit failed: {e}")),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "kb_db": kb_db.display().to_string(),
            "alias_warnings": warnings,
            "usage": KB_ONTOLOGY_USAGE
        }))
        .unwrap_or_else(|_| "{}".into())
    );
    ExitCode::SUCCESS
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
            let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
            println!(
                "sources  {}",
                ut_hub::boot::status::sources_line(home.root(), conn.as_ref())
            );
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
    if let Some(direct) = &s.direct {
        println!("direct   {direct} (tailscale, Noise NK)");
    }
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

fn sources_command(args: &[String]) -> ExitCode {
    let usage = "usage: ut sources status [--home DIR] | ut sources sync [--only mail|git|plugins] [--home DIR] [--json]";
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{usage}");
        return ExitCode::from(2);
    };
    if has_flag(args, "-h") || has_flag(args, "--help") {
        println!("{usage}");
        return ExitCode::SUCCESS;
    }
    let home = match kb_home(args) {
        Ok(h) => h,
        Err(e) => return fail_code(format!("ut sources: {e}")),
    };
    let cfg = match ut_hub::sources::SourcesConfig::load(home.root()) {
        Ok(c) => c,
        Err(e) => return fail_code(format!("ut sources: {e}")),
    };
    match sub {
        "status" => sources_status(&home, cfg.as_ref()),
        "sync" => {
            let only = match flag_value(args, "--only") {
                Some(o) => match o.to_string_lossy().parse::<ut_hub::sources::Only>() {
                    Ok(o) => Some(o),
                    Err(e) => return fail_code(format!("ut sources sync: {e}")),
                },
                None => None,
            };
            let Some(cfg) = cfg else {
                println!(
                    "no {} — every source is off (see docs/tech/v030/sources.example.yaml)",
                    ut_hub::sources::SourcesConfig::path(home.root()).display()
                );
                return ExitCode::SUCCESS;
            };
            sources_sync(&home, &cfg, only, has_flag(args, "--json"))
        }
        other => {
            eprintln!("ut sources: unknown subcommand {other}\n{usage}");
            ExitCode::from(2)
        }
    }
}

fn sources_status(home: &UtHome, cfg: Option<&ut_hub::sources::SourcesConfig>) -> ExitCode {
    use ut_hub::sources::{
        GIT_STATUS_KEY, SourceStatus, ago, mail_status_key, plugin_status_key, read_statuses,
    };
    let path = ut_hub::sources::SourcesConfig::path(home.root());
    let Some(cfg) = cfg else {
        println!(
            "config   none ({} missing): every source off",
            path.display()
        );
        return ExitCode::SUCCESS;
    };
    println!("config   {}", path.display());
    let db = home.db();
    let statuses = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .and_then(|c| read_statuses(&c).ok())
        .unwrap_or_default();
    let now = ut_hub::store::now_ms();
    let run = |key: &str| -> String {
        match statuses.get(key) {
            None => "not run yet".into(),
            Some(s) => run_text(s, now),
        }
    };
    fn run_text(s: &SourceStatus, now: i64) -> String {
        let mut t = format!(
            "last run {} ago, {}: fetched {}, added {}, updated {}, unchanged {}, skipped {}, timeline {} (total written {})",
            ago(now - s.last_run_at),
            if s.ok { "ok" } else { "FAILED" },
            s.fetched,
            s.added,
            s.updated,
            s.unchanged,
            s.skipped,
            s.project_events,
            s.total_written
        );
        if let Some(e) = &s.error {
            t.push_str(&format!("\n           error: {e}"));
        }
        if !s.ok
            && let Some(ok) = s.last_ok_at
        {
            t.push_str(&format!("\n           last ok {} ago", ago(now - ok)));
        }
        t
    }
    let on = |b: bool| if b { "on" } else { "off" };
    println!(
        "mail     {} (every {} s, {} account(s))",
        on(cfg.mail.enabled),
        cfg.mail.interval_secs,
        cfg.mail.accounts.len()
    );
    for a in &cfg.mail.accounts {
        println!(
            "  {:<14} {} · {} · mailbox {} · {}",
            a.id,
            a.kind.as_str(),
            a.domain.as_str(),
            a.mailbox(),
            run(&mail_status_key(&a.id))
        );
    }
    let g = &cfg.git;
    println!(
        "git      {} (every {} s, local repos {}, {} extra GitHub, {} extra GitLab, lookback {} d)",
        on(g.enabled),
        g.interval_secs,
        on(g.scan_local_projects),
        g.github_repos.len(),
        g.gitlab_repos.len(),
        g.lookback_days
    );
    if g.enabled {
        println!("  {:<14} {}", "git", run(GIT_STATUS_KEY));
    }
    println!("plugins  {}", cfg.plugins.len());
    for p in &cfg.plugins {
        // Program name only; env shows key count, never values.
        let program = p
            .command
            .first()
            .map(|c| {
                std::path::Path::new(c)
                    .file_name()
                    .map_or_else(|| c.clone(), |n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        println!(
            "  {:<14} {} · {} · `{}` · every {} s · timeout {} s · env {} key(s) · {}",
            p.id,
            on(p.enabled),
            p.domain.as_str(),
            program,
            p.interval_secs,
            p.timeout_secs,
            p.env.len(),
            run(&plugin_status_key(&p.id))
        );
    }
    for problem in cfg.problems() {
        println!("problem  {problem}");
    }
    ExitCode::SUCCESS
}

fn sources_sync(
    home: &UtHome,
    cfg: &ut_hub::sources::SourcesConfig,
    only: Option<ut_hub::sources::Only>,
    json: bool,
) -> ExitCode {
    let lark_home = ut_hub::boot::Settings::load(home)
        .map(|s| s.lark_cli_home())
        .unwrap_or_else(|_| home.root().join("lark"));
    let ctx = ut_hub::sources::SourcesContext::for_cli(home.root(), lark_home);
    if ctx.hub.is_none() && !json {
        println!("note: no ut.db yet; items go to the KB unattributed and no run state is kept");
    }
    for p in cfg.problems() {
        eprintln!("sources.yaml: {p}");
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail_code(format!("ut sources sync: runtime: {e}")),
    };
    let lines = rt.block_on(ut_hub::sources::sync_once(&ctx, cfg, only));
    if json {
        match serde_json::to_string_pretty(&lines) {
            Ok(t) => println!("{t}"),
            Err(e) => return fail_code(format!("ut sources sync: {e}")),
        }
    } else if lines.is_empty() {
        println!("nothing enabled to sync");
    } else {
        println!(
            "{:<20} {:<6} {:>7} {:>6} {:>7} {:>9} {:>7} {:>8}",
            "source", "result", "fetched", "added", "updated", "unchanged", "skipped", "timeline"
        );
        for l in &lines {
            let s = &l.status;
            println!(
                "{:<20} {:<6} {:>7} {:>6} {:>7} {:>9} {:>7} {:>8}",
                l.source,
                if s.ok { "ok" } else { "error" },
                s.fetched,
                s.added,
                s.updated,
                s.unchanged,
                s.skipped,
                s.project_events
            );
            if let Some(e) = &s.error {
                println!("  error: {e}");
            }
        }
    }
    if lines.iter().all(|l| l.status.ok) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn update_command(args: &[String]) -> ExitCode {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("UT_LOCAL_UPDATER_SCRIPT") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("local-main-updater.sh"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/share/ut-rs/bin/local-main-updater.sh"));
    }
    let Some(script) = candidates.into_iter().find(|p| p.is_file()) else {
        eprintln!(
            "ut update: 未找到 local-main-updater.sh（请在仓库里运行 bash scripts/local-main-updater.sh --install-launchagent）"
        );
        return ExitCode::FAILURE;
    };

    let has_mode = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--status"
                | "--check"
                | "--sync"
                | "--apply"
                | "--tick"
                | "--install-launchagent"
                | "--uninstall-launchagent"
                | "-h"
                | "--help"
        )
    });
    let mut cmd = std::process::Command::new("/usr/bin/env");
    cmd.arg("bash").arg(&script);
    if !has_mode {
        cmd.arg("--sync");
    }
    cmd.args(args);
    match cmd.status() {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        Ok(s) => ExitCode::from(s.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1)),
        Err(e) => {
            eprintln!("ut update: 执行 {} 失败: {e}", script.display());
            ExitCode::FAILURE
        }
    }
}
