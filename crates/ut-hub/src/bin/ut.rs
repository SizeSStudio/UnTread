//! `ut` CLI — UnTread knowledge-base, read-only MCP server, and multi-source collector CLI.
//! - `ut kb status|import|ingest|parity|ontology [--build|--l3]|mcp ...`: native `ut-kb` operations
//!   and standalone read-only stdio MCP server.
//! - `ut sources status|sync [--only mail|git|plugins] [--home DIR] [--json]`: external sources from
//!   `$UT_HOME/sources.yaml` — what is configured and how each last ran, or one immediate sync pass.
//! - `ut status`: read-only summary of `UT_HOME`, `ut-kb`, external sources, and optional `ut.db`.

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

const UT_USAGE: &str = "usage: ut kb status|import|ingest|parity|ontology|override|relation|people|staffing|view|pending|context-pack|decision|mcp ... | ut sources status|sync [--only mail|git|plugins|plugin:<id>|decisions] | ut status | ut --version";
const KB_USAGE: &str = "usage: ut kb status|import|ingest|parity|ontology|override|relation|people|staffing|view|pending|context-pack|decision|mcp ...";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") => status(),
        Some("kb") => kb_command(&args[1..]),
        Some("sources") => sources_command(&args[1..]),
        Some("--version" | "-V") => {
            ut_hub::print_bootstrap_banner("ut");
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") => {
            println!("{UT_USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{UT_USAGE}");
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
        eprintln!("{KB_USAGE}");
        return ExitCode::from(2);
    };
    match subcommand {
        "-h" | "--help" => {
            println!("{KB_USAGE}");
            ExitCode::SUCCESS
        }
        "status" => kb_status(&args[1..]),
        "import" => kb_import(&args[1..]),
        "ingest" => kb_ingest(&args[1..]),
        "parity" => kb_parity(&args[1..]),
        "ontology" => kb_ontology(&args[1..]),
        "override" => kb_override(&args[1..]),
        "relation" => kb_relation(&args[1..]),
        "people" => kb_people(&args[1..]),
        "staffing" => kb_staffing(&args[1..]),
        "view" => kb_view(&args[1..]),
        "pending" => kb_pending(&args[1..]),
        "context-pack" => kb_context_pack(&args[1..]),
        "decision" => kb_decision(&args[1..]),
        "mcp" => kb_mcp(&args[1..]),
        other => {
            eprintln!("ut kb: unknown subcommand {other}\n{KB_USAGE}");
            ExitCode::from(2)
        }
    }
}

fn resolve_scope_policy_path(args: &[String], home: Option<&UtHome>) -> Option<PathBuf> {
    if let Some(p) = flag_value(args, "--scope-policy") {
        return Some(p);
    }
    if let Some(p) = std::env::var_os("UT_SCOPE_POLICY").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    home.map(|h| h.root().join("scope-policy.json"))
}

fn resolve_runtime_config(
    args: &[String],
    home: Option<&UtHome>,
) -> Result<ut_kb::UtRuntimeConfig, String> {
    let explicit = flag_value(args, "--runtime-config")
        .or_else(|| {
            std::env::var_os("UT_RUNTIME_CONFIG")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| home.map(|h| h.root().join("ut-runtime-config.json")));
    ut_kb::UtRuntimeConfig::load_optional(explicit.as_deref()).map_err(|e| e.to_string())
}

fn kb_mcp(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        eprintln!(
            "usage: ut kb mcp [--home <dir> | --kb-db <path>] [--vault-dir <path>] \
[--scope owner|owner_full|non_sensitive|work_only] [--scope-policy <path>] \
[--runtime-config <path>] [--allow-decision-inbox]"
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
    let allow_decision_inbox = has_flag(args, "--allow-decision-inbox");
    if allow_decision_inbox && ceiling != KbScope::Owner {
        return fail_code(
            "ut kb mcp: --allow-decision-inbox is forbidden unless --scope is owner/owner_full"
                .into(),
        );
    }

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

    let policy_path = resolve_scope_policy_path(args, home.as_ref());
    let pool = match bridge.read_pool() {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb mcp: {e}")),
    };
    let policy = match ut_kb::ScopePolicy::resolve_for_startup(
        &pool,
        ceiling.into(),
        policy_path.as_deref(),
    ) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb mcp: fail-closed scope policy error: {e}")),
    };
    let runtime_cfg = match resolve_runtime_config(args, home.as_ref()) {
        Ok(c) => c,
        Err(e) => return fail_code(format!("ut kb mcp: {e}")),
    };
    bridge = bridge.with_policy(policy).with_runtime_config(runtime_cfg);

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail_code(format!("ut kb mcp: tokio runtime init failed: {e}")),
    };
    match rt.block_on(ut_hub::kb::mcp_stdio::serve_stdio_with_options(
        bridge,
        ceiling,
        allow_decision_inbox,
    )) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail_code(e),
    }
}

fn flag_str(args: &[String], flag: &str) -> Option<String> {
    flag_value(args, flag).map(|p| p.to_string_lossy().into_owned())
}

fn kb_pending(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        println!(
            "usage: ut kb pending [--scope owner|owner_full|non_sensitive|work_only] \
[--min-age-mins <N>] [--limit <N>] [--lookback-days <N>] [--dm-only] \
[--home <dir> | --kb-db <path>] [--scope-policy <path>] [--json]"
        );
        return ExitCode::SUCCESS;
    }
    let scope_raw = flag_str(args, "--scope").unwrap_or_else(|| "owner".to_owned());
    let scope = match ut_kb::policy::parse_scope(Some(&scope_raw)) {
        Ok(s) => s,
        Err(e) => return fail_code(format!("ut kb pending: {e}")),
    };
    let min_age_mins = match flag_str(args, "--min-age-mins") {
        Some(v) => match v.trim().parse::<u64>() {
            Ok(n) => n,
            Err(_) => {
                return fail_code(format!(
                    "ut kb pending: invalid --min-age-mins {v:?} (expected non-negative integer)"
                ));
            }
        },
        None => 0,
    };
    let limit = match flag_str(args, "--limit") {
        Some(v) => match v.trim().parse::<u32>() {
            Ok(n) if (1..=100).contains(&n) => n,
            _ => {
                return fail_code(format!(
                    "ut kb pending: invalid --limit {v:?} (expected 1..=100)"
                ));
            }
        },
        None => 20,
    };
    let lookback_days = match flag_str(args, "--lookback-days") {
        Some(v) => match v.trim().parse::<u64>() {
            Ok(n) if (1..=365).contains(&n) => n,
            _ => {
                return fail_code(format!(
                    "ut kb pending: invalid --lookback-days {v:?} (expected 1..=365)"
                ));
            }
        },
        None => 30,
    };
    let include_groups = !has_flag(args, "--dm-only");
    let json_out = has_flag(args, "--json");

    let home = kb_home(args).ok();
    let kb_db = if let Some(p) = flag_value(args, "--kb-db") {
        p
    } else if let Some(h) = &home {
        h.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb pending: pass --home or --kb-db (or set UT_HOME)".into());
    };
    let pool = match ut_kb::ReadPool::open(&kb_db) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb pending: {e}")),
    };
    let policy_path = resolve_scope_policy_path(args, home.as_ref());
    let policy =
        match ut_kb::ScopePolicy::resolve_for_startup(&pool, scope, policy_path.as_deref()) {
            Ok(p) => p,
            Err(e) => {
                return fail_code(format!(
                    "ut kb pending: fail-closed scope policy error: {e}"
                ));
            }
        };

    match ut_kb::pending_replies_with_policy(
        &pool,
        scope,
        &policy,
        &ut_kb::PendingRepliesQuery {
            min_age_mins,
            limit,
            lookback_days,
            include_groups,
            ..Default::default()
        },
    ) {
        Ok(res) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())
                );
            } else if res.items.is_empty() {
                println!(
                    "pending replies (scope={}, min_age={}m, lookback={}d): 0 pending (scanned {} conversations)",
                    res.scope, res.min_age_mins, res.lookback_days, res.scanned_conversations
                );
            } else {
                println!(
                    "pending replies (scope={}, min_age={}m, lookback={}d): showing {}/{} (scanned {} conversations)",
                    res.scope,
                    res.min_age_mins,
                    res.lookback_days,
                    res.items.len(),
                    res.total_pending,
                    res.scanned_conversations
                );
                for (idx, item) in res.items.iter().enumerate() {
                    println!(
                        "{:>2}. [{}|{}] {} ({}) · wait {} · {} — {}",
                        idx + 1,
                        item.priority,
                        item.source_kind,
                        item.conversation_title,
                        item.sender,
                        item.waiting_human,
                        item.last_message_summary,
                        item.artifact_id,
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail_code(format!("ut kb pending: {e}")),
    }
}

fn kb_context_pack(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        println!(
            "usage: ut kb context-pack --topic <topic> [--scope owner|owner_full|non_sensitive|work_only] \
[--entity-id <id>] [--domain <domain>] [--lookback-days <N>] [--token-budget <N>] \
[--include-decisions true|false] [--home <dir> | --kb-db <path>] \
[--scope-policy <path>] [--runtime-config <path>] [--json]"
        );
        return ExitCode::SUCCESS;
    }
    let Some(topic) = flag_str(args, "--topic").filter(|s| !s.trim().is_empty()) else {
        return fail_code("ut kb context-pack: --topic is required".into());
    };
    let scope_raw = flag_str(args, "--scope").unwrap_or_else(|| "owner".to_owned());
    let scope = match ut_kb::policy::parse_scope(Some(&scope_raw)) {
        Ok(s) => s,
        Err(e) => return fail_code(format!("ut kb context-pack: {e}")),
    };
    let home = kb_home(args).ok();
    let kb_db = if let Some(p) = flag_value(args, "--kb-db") {
        p
    } else if let Some(h) = &home {
        h.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb context-pack: pass --home or --kb-db (or set UT_HOME)".into());
    };
    let pool = match ut_kb::ReadPool::open(&kb_db) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb context-pack: {e}")),
    };
    let policy_path = resolve_scope_policy_path(args, home.as_ref());
    let policy =
        match ut_kb::ScopePolicy::resolve_for_startup(&pool, scope, policy_path.as_deref()) {
            Ok(p) => p,
            Err(e) => {
                return fail_code(format!(
                    "ut kb context-pack: fail-closed scope policy error: {e}"
                ));
            }
        };
    let cfg = match resolve_runtime_config(args, home.as_ref()) {
        Ok(c) => c,
        Err(e) => return fail_code(format!("ut kb context-pack: {e}")),
    };
    let lookback_days = flag_str(args, "--lookback-days")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(14);
    let token_budget = match flag_str(args, "--token-budget") {
        Some(v) => match v.parse::<i64>() {
            Ok(n) => Some(n),
            Err(_) => {
                return fail_code(format!(
                    "ut kb context-pack: invalid --token-budget {v:?}"
                ));
            }
        },
        None => None,
    };
    let include_decisions = flag_str(args, "--include-decisions")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true);
    let entity_id = flag_str(args, "--entity-id");
    let domain = flag_str(args, "--domain");
    let home_dir = home
        .as_ref()
        .map(|h| h.root().to_path_buf())
        .or_else(|| kb_db.parent().map(PathBuf::from));

    let capture_queue_pending = home_dir
        .as_deref()
        .map(ut_hub::kb::count_pending_capture)
        .unwrap_or(0);

    match ut_kb::build_context_pack(
        &pool,
        home_dir.as_deref(),
        scope,
        &policy,
        &cfg,
        &ut_kb::ContextPackQuery {
            topic: &topic,
            entity_id: entity_id.as_deref(),
            domain: domain.as_deref(),
            lookback_days,
            token_budget,
            include_decisions,
            capture_queue_pending,
        },
    ) {
        Ok(pack) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&pack).unwrap_or_else(|_| "{}".into())
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail_code(format!("ut kb context-pack: {e}")),
    }
}

const KB_DECISION_USAGE: &str = "usage: ut kb decision <record|sync|rebuild|due|recall|conflicts|apply-calibration|verify|import-revisits|import-events|drop> [options]";

fn kb_decision_subcommand_usage(sub: &str) -> Option<&'static str> {
    match sub {
        "record" => Some(
            "usage: ut kb decision record --topic <text> --decision-text <text> [--visibility work|private] \
[--domain <domain>] [--entity-id <id>] [--kind decision|commitment|counsel|forecast] [--key <key>] \
[--context-summary <text>] [--rationale <text>] [--expected-outcome <text>] [--confidence <0..1>] \
[--revisit-at YYYY-MM-DD] [--source-agent <name>] [--source-artifact <id>] [--source-ref <ref>] \
[--supersedes-key <key>] [--expected-version <N>] [--confirm | --inbox] [--home <dir>] [--kb-db <path>] \
[--scope-policy <path>] [--runtime-config <path>] [--json]",
        ),
        "sync" => Some(
            "usage: ut kb decision sync [--home <dir>] [--scope-policy <path>] [--runtime-config <path>] [--json]",
        ),
        "rebuild" => Some(
            "usage: ut kb decision rebuild [--home <dir>] [--runtime-config <path>] [--json]",
        ),
        "due" => Some(
            "usage: ut kb decision due [--before YYYY-MM-DD] [--scope owner|owner_full|non_sensitive|work_only] \
[--limit <N>] [--home <dir>] [--scope-policy <path>] [--runtime-config <path>] [--json]",
        ),
        "recall" => Some(
            "usage: ut kb decision recall [--query <text>] [--entity-id <id>] [--domain <domain>] \
[--status proposed|open|calibrated|superseded|dropped|all] \
[--verdict pending_owner|hit|partial|miss|inconclusive] [--due-before YYYY-MM-DD] \
[--include-proposed] [--scope owner|owner_full|non_sensitive|work_only] [--limit <N>] \
[--home <dir>] [--scope-policy <path>] [--runtime-config <path>] [--json]",
        ),
        "conflicts" => Some(
            "usage: ut kb decision conflicts [--scope owner|owner_full|non_sensitive|work_only] \
[--home <dir>] [--scope-policy <path>] [--runtime-config <path>] [--json]",
        ),
        "apply-calibration" => Some(
            "usage: ut kb decision apply-calibration (--stdin-json | --key <key> \
[--run-kind auto_digest|owner_manual|weekly_review] \
[--verdict pending_owner|hit|partial|miss|inconclusive] [--facts <text>] [--lesson <text>] \
[--model <name>] [--confidence <0..1>] [--owner-verified] [--next-revisit-at YYYY-MM-DD]) \
[--home <dir>] [--runtime-config <path>] [--json]",
        ),
        "verify" => Some(
            "usage: ut kb decision verify (<decision_key> | --key <key>) \
--verdict <hit|partial|miss|inconclusive> [--facts <text>] [--lesson <text>] \
[--next-revisit-at YYYY-MM-DD] [--home <dir>] [--runtime-config <path>] [--json]",
        ),
        "import-revisits" => Some(
            "usage: ut kb decision import-revisits (<path> | --file <path>) \
[--home <dir>] [--runtime-config <path>] [--json]",
        ),
        "import-events" => Some(
            "usage: ut kb decision import-events [--dry-run] [--prune-non-decisions] [--reason <text>] \
[--home <dir>] [--kb-db <path>] [--scope-policy <path>] [--runtime-config <path>] [--json]",
        ),
        "drop" => Some(
            "usage: ut kb decision drop <key>... [--key <key>]... [--reason <text>] [--dry-run] \
[--home <dir>] [--runtime-config <path>] [--json]",
        ),
        _ => None,
    }
}

fn parse_drop_keys(args: &[String]) -> Vec<String> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--reason" | "--home" | "--kb-db" | "--scope-policy" | "--runtime-config" => {
                i += 2;
            }
            "--key" => {
                if let Some(v) = args.get(i + 1) {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        keys.push(trimmed.to_owned());
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--dry-run" | "--json" | "-h" | "--help" => {
                i += 1;
            }
            s if s.starts_with('-') => {
                i += 1;
            }
            pos => {
                let trimmed = pos.trim();
                if !trimmed.is_empty() {
                    keys.push(trimmed.to_owned());
                }
                i += 1;
            }
        }
    }
    keys
}

fn kb_decision(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{KB_DECISION_USAGE}");
        return ExitCode::from(2);
    };
    if matches!(sub, "-h" | "--help") {
        println!("{KB_DECISION_USAGE}");
        return ExitCode::SUCCESS;
    }
    let rest = &args[1..];
    if has_flag(rest, "-h") || has_flag(rest, "--help") {
        if let Some(usage) = kb_decision_subcommand_usage(sub) {
            println!("{usage}");
            return ExitCode::SUCCESS;
        }
        eprintln!("ut kb decision: unknown subcommand {sub}\n{KB_DECISION_USAGE}");
        return ExitCode::from(2);
    }
    let home = match kb_home(rest) {
        Ok(h) => h,
        Err(e) => return fail_code(format!("ut kb decision: {e}")),
    };
    let cfg = match resolve_runtime_config(rest, Some(&home)) {
        Ok(c) => c,
        Err(e) => return fail_code(format!("ut kb decision: {e}")),
    };
    let policy_path = resolve_scope_policy_path(rest, Some(&home));
    let policy = match policy_path.as_deref() {
        Some(p) => match ut_kb::ScopePolicy::load_optional_strict(p) {
            Ok(Some(pol)) => pol,
            Ok(None) => ut_kb::ScopePolicy::default(),
            Err(e) => return fail_code(format!("ut kb decision: scope policy error: {e}")),
        },
        None => ut_kb::ScopePolicy::default(),
    };
    let kb_db = flag_value(rest, "--kb-db").unwrap_or_else(|| home.root().join("ut-kb.sqlite"));
    let kb_pool = ut_kb::ReadPool::open(&kb_db).ok();

    match sub {
        "record" => {
            let Some(topic) = flag_str(rest, "--topic") else {
                return fail_code("ut kb decision record: --topic is required".into());
            };
            let Some(decision_text) = flag_str(rest, "--decision-text").or_else(|| flag_str(rest, "--text")) else {
                return fail_code("ut kb decision record: --decision-text (or --text) is required".into());
            };
            let visibility = flag_str(rest, "--visibility").unwrap_or_else(|| "work".to_owned());
            let confidence = flag_str(rest, "--confidence").and_then(|v| v.parse::<f64>().ok());
            let expected_version = match flag_str(rest, "--expected-version") {
                Some(v) => match v.trim().parse::<u64>() {
                    Ok(n) => Some(n),
                    Err(_) => {
                        return fail_code(format!(
                            "ut kb decision record: invalid --expected-version {v:?} (expected non-negative integer)"
                        ));
                    }
                },
                None => None,
            };
            let input = ut_kb::DecisionInput {
                decision_key: flag_str(rest, "--decision-key").or_else(|| flag_str(rest, "--key")),
                topic,
                decision_text,
                visibility,
                domain: flag_str(rest, "--domain"),
                entity_id: flag_str(rest, "--entity-id"),
                kind: flag_str(rest, "--kind"),
                context_summary: flag_str(rest, "--context-summary"),
                rationale: flag_str(rest, "--rationale"),
                expected_outcome: flag_str(rest, "--expected-outcome"),
                confidence,
                revisit_at: flag_str(rest, "--revisit-at"),
                source_agent: flag_str(rest, "--source-agent").or_else(|| Some("owner_cli".into())),
                source_artifact: flag_str(rest, "--source-artifact"),
                source_ref: flag_str(rest, "--source-ref"),
                supersedes_key: flag_str(rest, "--supersedes-key"),
                expected_version,
            };
            let res = if has_flag(rest, "--inbox") {
                ut_kb::append_inbox_proposal(home.root(), kb_pool.as_ref(), &policy, &cfg, &input)
            } else {
                let confirm = has_flag(rest, "--confirm")
                    || cfg.decisions.default_trust == ut_kb::DecisionTrust::OwnerConfirmed;
                ut_kb::record_decision_direct(
                    home.root(),
                    kb_pool.as_ref(),
                    &policy,
                    &cfg,
                    &input,
                    confirm,
                )
            };
            match res {
                Ok(out) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision record: {e}")),
            }
        }
        "sync" => match ut_kb::sync_decisions(home.root(), &policy, &cfg) {
            Ok(rep) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
                );
                ExitCode::SUCCESS
            }
            Err(e) => fail_code(format!("ut kb decision sync: {e}")),
        },
        "rebuild" => match ut_kb::rebuild_from_ledger(home.root(), &cfg) {
            Ok(replayed) => {
                println!("{}", json!({"ok": true, "replayed": replayed}));
                ExitCode::SUCCESS
            }
            Err(e) => fail_code(format!("ut kb decision rebuild: {e}")),
        },
        "due" => {
            let scope_raw = flag_str(rest, "--scope").unwrap_or_else(|| "owner".to_owned());
            let scope = match ut_kb::policy::parse_scope(Some(&scope_raw)) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb decision due: {e}")),
            };
            let before = flag_str(rest, "--before").unwrap_or_else(|| "9999-12-31".to_owned());
            let limit = flag_str(rest, "--limit")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(5);
            match ut_kb::due_decisions(home.root(), scope, &policy, &cfg, &before, limit) {
                Ok(items) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision due: {e}")),
            }
        }
        "recall" => {
            let scope_raw = flag_str(rest, "--scope").unwrap_or_else(|| "owner".to_owned());
            let scope = match ut_kb::policy::parse_scope(Some(&scope_raw)) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb decision recall: {e}")),
            };
            let query = flag_str(rest, "--query");
            let entity_id = flag_str(rest, "--entity-id");
            let domain = flag_str(rest, "--domain");
            let status = flag_str(rest, "--status");
            let verdict = flag_str(rest, "--verdict");
            let due_before = flag_str(rest, "--due-before");
            let include_proposed = has_flag(rest, "--include-proposed");
            let limit = flag_str(rest, "--limit")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(10);
            match ut_kb::recall_decisions(
                home.root(),
                scope,
                &policy,
                &cfg,
                &ut_kb::RecallQuery {
                    query: query.as_deref(),
                    entity_id: entity_id.as_deref(),
                    domain: domain.as_deref(),
                    status: status.as_deref(),
                    verdict: verdict.as_deref(),
                    due_before: due_before.as_deref(),
                    include_proposed,
                    limit,
                },
            ) {
                Ok(items) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision recall: {e}")),
            }
        }
        "conflicts" => {
            let scope_raw = flag_str(rest, "--scope").unwrap_or_else(|| "owner".to_owned());
            let scope = match ut_kb::policy::parse_scope(Some(&scope_raw)) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb decision conflicts: {e}")),
            };
            match ut_kb::list_decision_conflicts(home.root(), scope, &policy, &cfg) {
                Ok(items) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision conflicts: {e}")),
            }
        }
        "apply-calibration" => {
            let input: ut_kb::CalibrationInput = if has_flag(rest, "--stdin-json") {
                let mut raw = String::new();
                if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut raw) {
                    return fail_code(format!("ut kb decision apply-calibration: read stdin: {e}"));
                }
                match serde_json::from_str(&raw) {
                    Ok(v) => v,
                    Err(e) => {
                        return fail_code(format!(
                            "ut kb decision apply-calibration: invalid JSON: {e}"
                        ));
                    }
                }
            } else {
                let Some(decision_key) = flag_str(rest, "--key") else {
                    return fail_code(
                        "ut kb decision apply-calibration: pass --stdin-json or --key".into(),
                    );
                };
                ut_kb::CalibrationInput {
                    decision_key,
                    run_kind: flag_str(rest, "--run-kind")
                        .unwrap_or_else(|| "auto_digest".to_owned()),
                    verdict: flag_str(rest, "--verdict")
                        .unwrap_or_else(|| "pending_owner".to_owned()),
                    observed_facts: flag_str(rest, "--facts").unwrap_or_default(),
                    lesson: flag_str(rest, "--lesson").unwrap_or_default(),
                    evidence_refs: Vec::new(),
                    model: flag_str(rest, "--model").unwrap_or_default(),
                    confidence: flag_str(rest, "--confidence")
                        .and_then(|v| v.parse::<f64>().ok()),
                    owner_verified: has_flag(rest, "--owner-verified"),
                    next_revisit_at: flag_str(rest, "--next-revisit-at"),
                }
            };
            match ut_kb::apply_calibration(home.root(), &cfg, &input) {
                Ok(cal) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&cal).unwrap_or_else(|_| "{}".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision apply-calibration: {e}")),
            }
        }
        "verify" => {
            let key = flag_str(rest, "--key").or_else(|| {
                rest.first()
                    .filter(|a| !a.starts_with('-'))
                    .cloned()
            });
            let Some(decision_key) = key else {
                return fail_code("ut kb decision verify: pass <decision_key> or --key".into());
            };
            let Some(verdict) = flag_str(rest, "--verdict") else {
                return fail_code(
                    "ut kb decision verify: --verdict <hit|partial|miss|inconclusive> is required"
                        .into(),
                );
            };
            let input = ut_kb::CalibrationInput {
                decision_key,
                run_kind: "owner_manual".to_owned(),
                verdict,
                observed_facts: flag_str(rest, "--facts").unwrap_or_default(),
                lesson: flag_str(rest, "--lesson").unwrap_or_default(),
                evidence_refs: Vec::new(),
                model: "owner".to_owned(),
                confidence: Some(1.0),
                owner_verified: true,
                next_revisit_at: flag_str(rest, "--next-revisit-at"),
            };
            match ut_kb::apply_calibration(home.root(), &cfg, &input) {
                Ok(cal) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&cal).unwrap_or_else(|_| "{}".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision verify: {e}")),
            }
        }
        "import-revisits" => {
            let file = flag_value(rest, "--file").or_else(|| {
                rest.first()
                    .filter(|a| !a.starts_with('-'))
                    .map(PathBuf::from)
            });
            let Some(path) = file else {
                return fail_code(
                    "ut kb decision import-revisits: pass <path> or --file <path>".into(),
                );
            };
            match ut_kb::import_revisits_jsonl(home.root(), &path, &cfg) {
                Ok(rep) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision import-revisits: {e}")),
            }
        }
        "import-events" => {
            let dry_run = has_flag(rest, "--dry-run");
            let json_out = has_flag(rest, "--json");
            let prune = has_flag(rest, "--prune-non-decisions");
            let prune_reason = flag_str(rest, "--reason");
            let prune_rep = if prune {
                match ut_kb::prune_non_decision_entries(
                    home.root(),
                    &cfg,
                    prune_reason.as_deref(),
                    dry_run,
                ) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        return fail_code(format!(
                            "ut kb decision import-events --prune-non-decisions: {e}"
                        ));
                    }
                }
            } else {
                None
            };
            let Some(pool) = kb_pool.as_ref() else {
                return fail_code(format!(
                    "ut kb decision import-events: KB database not found or unreadable: {}",
                    kb_db.display()
                ));
            };
            match ut_kb::import_decision_events(home.root(), pool, &policy, &cfg, dry_run) {
                Ok(rep) => {
                    if json_out {
                        let out = if let Some(p) = &prune_rep {
                            json!({
                                "dry_run": rep.dry_run,
                                "scanned": rep.scanned,
                                "imported": rep.imported,
                                "skipped": rep.skipped,
                                "skipped_reasons": rep.skipped_reasons,
                                "by_agent": rep.by_agent,
                                "by_visibility": rep.by_visibility,
                                "by_trust": rep.by_trust,
                                "prune": p,
                            })
                        } else {
                            serde_json::to_value(&rep).unwrap_or_else(|_| json!({}))
                        };
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        let mode = if rep.dry_run { " (dry-run)" } else { "" };
                        if let Some(p) = &prune_rep {
                            println!(
                                "prune-non-decisions{mode}: dropped={} lowered_trust={} reason={}",
                                p.dropped_count, p.lowered_trust_count, p.reason
                            );
                        }
                        println!(
                            "import-events{mode}: scanned={} imported={} skipped={}",
                            rep.scanned, rep.imported, rep.skipped
                        );
                        if !rep.skipped_reasons.is_empty() {
                            println!("  skipped_reasons: {:?}", rep.skipped_reasons);
                        }
                        if !rep.by_agent.is_empty() {
                            println!("  by_agent: {:?}", rep.by_agent);
                        }
                        if !rep.by_visibility.is_empty() {
                            println!("  by_visibility: {:?}", rep.by_visibility);
                        }
                        if !rep.by_trust.is_empty() {
                            println!("  by_trust: {:?}", rep.by_trust);
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision import-events: {e}")),
            }
        }
        "drop" => {
            let keys = parse_drop_keys(rest);
            if keys.is_empty() {
                return fail_code(
                    "ut kb decision drop: pass one or more <decision_key> arguments (or --key <key>)"
                        .into(),
                );
            }
            let reason = flag_str(rest, "--reason");
            let dry_run = has_flag(rest, "--dry-run");
            let json_out = has_flag(rest, "--json");
            match ut_kb::drop_decisions(home.root(), &cfg, &keys, reason.as_deref(), dry_run) {
                Ok(rep) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        let mode = if rep.dry_run { " (dry-run)" } else { "" };
                        println!(
                            "drop{mode}: dropped={} already_dropped={} reason={:?}",
                            rep.dropped_count, rep.already_dropped_count, rep.reason
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail_code(format!("ut kb decision drop: {e}")),
            }
        }
        other => {
            eprintln!("ut kb decision: unknown subcommand {other}\n{KB_DECISION_USAGE}");
            ExitCode::from(2)
        }
    }
}

const KB_ONTOLOGY_USAGE: &str = "usage: ut kb ontology [--home <dir> | --kb-db <path>] \
[--build] [--macro [--macro-file <path>]] [--relink [--aliases <path>] [--mount <id>] [--dry-run] [--force]] \
[--merge <src> --to <dst> [--reason <text>] [--dry-run]] \
[--l3 [--max-packs <N>] [--dry-run] [--project <filter>] [--force] \
[--max-chars <N>] [--timeout-secs <N>] [--l3-cmd <cmd> | --l3-api-base <url> --l3-model <model>]] \
[--stats] [--export-packs <dir>] [--apply-l3 <file|dir>] [--clean-aliases] \
[--backfill-legacy <path>] [--entity <id|name> [--to <id|name>]] [--people [--query <name>]] [--json]";

const KB_RELATION_USAGE: &str = "usage: ut kb relation set --src <entity_id> --rel <rel_kind> --dst <entity_id> \
[--weight <f>] [--confidence <curated|confirmed|observed|inferred>] \
[--evidence-artifact <id>] [--evidence-quote <text>] [--visibility <standard|private_self>] [--note <text>] \
[--home <dir> | --kb-db <path>] [--json] | \
ut kb relation list [--src <id>] [--dst <id>] [--rel <rel>] [--kind <person-person|project-project|all>] \
[--confidence <curated|confirmed|observed|inferred>] [--limit <N>] [--home <dir> | --kb-db <path>] [--json] | \
ut kb relation delete --src <id> --rel <rel> --dst <id> [--home <dir> | --kb-db <path>] [--json]";

const KB_OVERRIDE_USAGE: &str = "usage: ut kb override set --key <target_key> --kind <artifact|doc|entity|relation|event|claim|view> \
--verdict <keep|confirm|noise|override> [--lifecycle <canonical|draft|legacy|superseded>] [--pin] \
[--entity <entity_id>] [--note <text>] [--home <dir> | --kb-db <path>] [--json] | \
ut kb override list [--kind <kind>] [--key <prefix>] [--limit <N>] [--home <dir> | --kb-db <path>] [--json] | \
ut kb override delete --key <target_key> [--home <dir> | --kb-db <path>] [--json]";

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

fn kb_ontology_relink(args: &[String]) -> ExitCode {
    if has_flag(args, "-h") || has_flag(args, "--help") {
        println!("{KB_ONTOLOGY_USAGE}");
        return ExitCode::SUCCESS;
    }
    let home_opt = flag_value(args, "--home")
        .map(UtHome::new)
        .or_else(UtHome::from_env);
    let kb_db = if let Some(path) = flag_value(args, "--kb-db") {
        path
    } else if flag_value(args, "--home").is_none()
        && let Some(env_db) = std::env::var_os("UT_KB_DB").filter(|v| !v.is_empty())
    {
        PathBuf::from(env_db)
    } else if let Some(h) = &home_opt {
        h.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb ontology --relink: pass --kb-db or --home (or set UT_HOME)".into());
    };

    let home_root = home_opt
        .as_ref()
        .map(|h| h.root().to_path_buf())
        .or_else(|| kb_db.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let hub = ut_hub::sources::HubDb::existing(&home_root);
    let aliases_path = flag_value(args, "--aliases");
    let projects = match ut_hub::sources::kb_writer::ProjectIndex::load_for_home(
        &home_root,
        hub.as_ref(),
        aliases_path.as_deref(),
    ) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb ontology --relink: {e}")),
    };

    let mounts = flag_values(args, "--mount");
    let opts = ut_hub::kb::relink::RelinkOptions {
        dry_run: has_flag(args, "--dry-run"),
        force: has_flag(args, "--force"),
        mounts,
    };
    let report = match ut_hub::kb::relink::relink_unattributed(&kb_db, &projects, &opts) {
        Ok(r) => r,
        Err(e) => return fail_code(format!("ut kb ontology --relink: {e}")),
    };
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
    } else {
        println!("kb_db              {}", report.kb_db);
        println!(
            "mode               {} (force={}, projects_loaded={})",
            if report.dry_run { "dry-run" } else { "apply" },
            report.force,
            report.projects_loaded
        );
        println!(
            "scanned            {} | matched={} unmatched={} skipped_private={}",
            report.scanned, report.matched, report.unmatched, report.skipped_private
        );
        if !report.dry_run {
            println!(
                "updated            artifacts={} chunks={} events={}",
                report.updated_artifacts, report.updated_chunks, report.updated_events
            );
        }
        println!(
            "overall            {}/{} ({:.1}%) -> {}/{} ({:.1}%)",
            report.overall_before.linked,
            report.overall_before.total,
            report.overall_before.rate_pct,
            report.overall_after.linked,
            report.overall_after.total,
            report.overall_after.rate_pct
        );
        if !report.by_mount.is_empty() {
            println!("by_mount:");
            for m in report.by_mount.iter().filter(|m| m.newly_linked > 0).take(15) {
                println!(
                    "  {:<24} {}/{} ({:.1}%) -> {}/{} ({:.1}%) [+{}]",
                    m.mount_id,
                    m.linked_before,
                    m.total,
                    m.rate_before_pct,
                    m.linked_after,
                    m.total,
                    m.rate_after_pct,
                    m.newly_linked
                );
            }
        }
        if !report.by_project.is_empty() {
            println!("by_project:");
            for p in report.by_project.iter().take(20) {
                println!("  {:<32} {:>4}  {}", p.entity_id, p.matched, p.name);
            }
        }
    }
    ExitCode::SUCCESS
}

fn kb_ontology_merge(args: &[String], kb_db: &std::path::Path) -> ExitCode {
    let src = flag_value(args, "--merge")
        .filter(|p| !p.to_string_lossy().starts_with("--"))
        .or_else(|| flag_value(args, "--entity"));
    let dst = flag_value(args, "--to");
    let (Some(src), Some(dst)) = (src, dst) else {
        eprintln!(
            "ut kb ontology --merge: requires `<src> --to <dst>`\n{KB_ONTOLOGY_USAGE}"
        );
        return ExitCode::from(2);
    };
    let src_str = src.to_string_lossy().into_owned();
    let dst_str = dst.to_string_lossy().into_owned();
    let reason = flag_value(args, "--reason")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "manual CLI merge".into());
    let dry_run = has_flag(args, "--dry-run");
    let as_json = has_flag(args, "--json");

    let report = if dry_run {
        let pool = match ut_kb::ReadPool::open(kb_db) {
            Ok(p) => p,
            Err(e) => return fail_code(format!("ut kb ontology --merge: opening {}: {e}", kb_db.display())),
        };
        match ut_kb::preview_merge_entity(&pool, &src_str, &dst_str) {
            Ok(r) => r,
            Err(e) => return fail_code(format!("ut kb ontology --merge: {e}")),
        }
    } else {
        let store = match ut_kb::Store::open(kb_db) {
            Ok(s) => s,
            Err(e) => return fail_code(format!("ut kb ontology --merge: opening {}: {e}", kb_db.display())),
        };
        match ut_kb::merge_entity_detailed(
            &store,
            &src_str,
            &dst_str,
            &reason,
            ut_kb::RelationConfidence::Confirmed,
            None,
        ) {
            Ok(r) => r,
            Err(e) => return fail_code(format!("ut kb ontology --merge: {e}")),
        }
    };

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
    } else if report.merged {
        println!(
            "{} {} -> {} (artifacts={}, chunks={}, events={}, claims={}, views={}, relations={}, self_loops_dropped={}, overrides={}, aliases_added={:?})",
            if report.dry_run { "would merge" } else { "merged" },
            report.alias_id,
            report.canonical_id,
            report.artifacts_updated,
            report.chunks_updated,
            report.events_updated,
            report.claims_updated,
            report.views_updated,
            report.relations_rewritten,
            report.self_loops_dropped,
            report.overrides_updated,
            report.aliases_added
        );
    } else {
        eprintln!(
            "ut kb ontology --merge: refused or no-op merging `{}` -> `{}` (verify both entities exist, have compatible kinds, share privacy domain, and are not identical or ent:person:owner)",
            src_str, dst_str
        );
    }

    if report.merged {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn kb_override(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{KB_OVERRIDE_USAGE}");
        return ExitCode::from(2);
    };
    if matches!(sub, "-h" | "--help") || has_flag(args, "-h") || has_flag(args, "--help") {
        println!("{KB_OVERRIDE_USAGE}");
        return ExitCode::SUCCESS;
    }
    let rest = &args[1..];
    let kb_db = if let Some(path) = flag_value(rest, "--kb-db") {
        path
    } else if flag_value(rest, "--home").is_none()
        && let Some(env_db) = std::env::var_os("UT_KB_DB").filter(|v| !v.is_empty())
    {
        PathBuf::from(env_db)
    } else if let Ok(home) = kb_home(rest) {
        home.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb override: pass --kb-db or --home (or set UT_HOME)".into());
    };
    let as_json = has_flag(rest, "--json");

    match sub {
        "set" => {
            let Some(key) = flag_value(rest, "--key").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb override set: --key is required\n{KB_OVERRIDE_USAGE}");
                return ExitCode::from(2);
            };
            let Some(kind) = flag_value(rest, "--kind").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb override set: --kind is required\n{KB_OVERRIDE_USAGE}");
                return ExitCode::from(2);
            };
            let verdict = flag_value(rest, "--verdict")
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "override".into());
            let input = ut_kb::OverrideInput {
                target_key: key,
                target_kind: kind,
                verdict,
                override_lifecycle: flag_value(rest, "--lifecycle")
                    .map(|p| p.to_string_lossy().into_owned()),
                pin_canonical: has_flag(rest, "--pin"),
                note: flag_value(rest, "--note")
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                entity_id: flag_value(rest, "--entity").map(|p| p.to_string_lossy().into_owned()),
            };
            let store = match ut_kb::Store::open(&kb_db) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb override set: opening {}: {e}", kb_db.display())),
            };
            let saved = match ut_kb::set_override(&store, &input) {
                Ok(v) => v,
                Err(e) => return fail_code(format!("ut kb override set: {e}")),
            };
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&saved).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "saved override {} (kind={}, verdict={}, pin={}, lifecycle={:?}, updated_at={})",
                    saved.target_key,
                    saved.target_kind,
                    saved.verdict,
                    saved.pin_canonical,
                    saved.override_lifecycle,
                    saved.updated_at
                );
            }
            ExitCode::SUCCESS
        }
        "list" => {
            let kind = flag_value(rest, "--kind").map(|p| p.to_string_lossy().into_owned());
            let prefix = flag_value(rest, "--key").map(|p| p.to_string_lossy().into_owned());
            let limit = flag_value(rest, "--limit")
                .and_then(|p| p.to_string_lossy().parse::<u32>().ok())
                .unwrap_or(100);
            let pool = match ut_kb::ReadPool::open(&kb_db) {
                Ok(p) => p,
                Err(e) => return fail_code(format!("ut kb override list: opening {}: {e}", kb_db.display())),
            };
            let rows = match ut_kb::list_overrides(&pool, kind.as_deref(), prefix.as_deref(), limit)
            {
                Ok(r) => r,
                Err(e) => return fail_code(format!("ut kb override list: {e}")),
            };
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into())
                );
            } else if rows.is_empty() {
                println!("(no human_overrides)");
            } else {
                for r in rows {
                    println!(
                        "{}  [{}] verdict={} pin={} lifecycle={} updated={}  {}",
                        r.target_key,
                        r.target_kind,
                        r.verdict,
                        r.pin_canonical,
                        r.override_lifecycle.as_deref().unwrap_or("-"),
                        r.updated_at,
                        r.note
                    );
                }
            }
            ExitCode::SUCCESS
        }
        "delete" => {
            let Some(key) = flag_value(rest, "--key").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb override delete: --key is required\n{KB_OVERRIDE_USAGE}");
                return ExitCode::from(2);
            };
            let store = match ut_kb::Store::open(&kb_db) {
                Ok(s) => s,
                Err(e) => {
                    return fail_code(format!(
                        "ut kb override delete: opening {}: {e}",
                        kb_db.display()
                    ));
                }
            };
            let deleted = match ut_kb::delete_override(&store, &key) {
                Ok(d) => d,
                Err(e) => return fail_code(format!("ut kb override delete: {e}")),
            };
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"target_key": key, "deleted": deleted}))
                        .unwrap_or_else(|_| "{}".into())
                );
            } else if deleted {
                println!("deleted override {key}");
            } else {
                println!("override not found: {key}");
            }
            if deleted {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        other => {
            eprintln!("ut kb override: unknown subcommand {other}\n{KB_OVERRIDE_USAGE}");
            ExitCode::from(2)
        }
    }
}

fn kb_relation(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{KB_RELATION_USAGE}");
        return ExitCode::from(2);
    };
    if matches!(sub, "-h" | "--help") || has_flag(args, "-h") || has_flag(args, "--help") {
        println!("{KB_RELATION_USAGE}");
        return ExitCode::SUCCESS;
    }
    let rest = &args[1..];
    let kb_db = if let Some(path) = flag_value(rest, "--kb-db") {
        path
    } else if flag_value(rest, "--home").is_none()
        && let Some(env_db) = std::env::var_os("UT_KB_DB").filter(|v| !v.is_empty())
    {
        PathBuf::from(env_db)
    } else if let Ok(home) = kb_home(rest) {
        home.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb relation: pass --kb-db or --home (or set UT_HOME)".into());
    };
    let as_json = has_flag(rest, "--json");

    match sub {
        "set" => {
            let Some(src) = flag_value(rest, "--src").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb relation set: --src is required\n{KB_RELATION_USAGE}");
                return ExitCode::from(2);
            };
            let Some(rel) = flag_value(rest, "--rel").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb relation set: --rel is required\n{KB_RELATION_USAGE}");
                return ExitCode::from(2);
            };
            let Some(dst) = flag_value(rest, "--dst").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb relation set: --dst is required\n{KB_RELATION_USAGE}");
                return ExitCode::from(2);
            };
            let weight = match flag_value(rest, "--weight") {
                Some(raw) => match raw.to_string_lossy().parse::<f64>() {
                    Ok(v) => v,
                    Err(_) => {
                        return fail_code(format!(
                            "ut kb relation set: invalid --weight `{}`",
                            raw.to_string_lossy()
                        ));
                    }
                },
                None => 1.0,
            };
            let confidence = match flag_value(rest, "--confidence") {
                Some(raw) => {
                    let s = raw.to_string_lossy();
                    match ut_kb::RelationConfidence::parse_strict(&s) {
                        Some(c) => c,
                        None => {
                            return fail_code(format!(
                                "ut kb relation set: invalid --confidence `{s}` (expected curated|confirmed|observed|inferred)"
                            ));
                        }
                    }
                }
                None => ut_kb::RelationConfidence::Curated,
            };
            let input = ut_kb::RelationSetInput {
                src,
                rel,
                dst,
                weight,
                confidence,
                evidence_artifact: flag_value(rest, "--evidence-artifact")
                    .map(|p| p.to_string_lossy().into_owned()),
                evidence_quote: flag_value(rest, "--evidence-quote")
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                visibility: flag_value(rest, "--visibility")
                    .map(|p| p.to_string_lossy().into_owned()),
                note: flag_value(rest, "--note")
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            };
            let store = match ut_kb::Store::open(&kb_db) {
                Ok(s) => s,
                Err(e) => {
                    return fail_code(format!(
                        "ut kb relation set: opening {}: {e}",
                        kb_db.display()
                    ));
                }
            };
            let saved = match ut_kb::set_relation(&store, &input) {
                Ok(v) => v,
                Err(e) => return fail_code(format!("ut kb relation set: {e}")),
            };
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&saved).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "saved relation {} --[{}]--> {} (weight={:.2}, confidence={}, visibility={}, note={:?})",
                    saved.src,
                    saved.rel,
                    saved.dst,
                    saved.weight,
                    saved.confidence,
                    saved.visibility,
                    saved.note
                );
            }
            ExitCode::SUCCESS
        }
        "list" => {
            let kind = match flag_value(rest, "--kind") {
                Some(raw) => {
                    let s = raw.to_string_lossy();
                    match ut_kb::RelationKindFilter::parse(&s) {
                        Some(k) => k,
                        None => {
                            return fail_code(format!(
                                "ut kb relation list: invalid --kind `{s}` (expected person-person|project-project|all)"
                            ));
                        }
                    }
                }
                None => ut_kb::RelationKindFilter::All,
            };
            let confidence = match flag_value(rest, "--confidence") {
                Some(raw) => {
                    let s = raw.to_string_lossy();
                    match ut_kb::RelationConfidence::parse_strict(&s) {
                        Some(c) => Some(c),
                        None => {
                            return fail_code(format!(
                                "ut kb relation list: invalid --confidence `{s}` (expected curated|confirmed|observed|inferred)"
                            ));
                        }
                    }
                }
                None => None,
            };
            let limit = flag_value(rest, "--limit")
                .and_then(|p| p.to_string_lossy().parse::<u32>().ok())
                .unwrap_or(200);
            let filter = ut_kb::RelationListFilter {
                src: flag_value(rest, "--src").map(|p| p.to_string_lossy().into_owned()),
                dst: flag_value(rest, "--dst").map(|p| p.to_string_lossy().into_owned()),
                rel: flag_value(rest, "--rel").map(|p| p.to_string_lossy().into_owned()),
                kind,
                confidence,
                limit,
            };
            let pool = match ut_kb::ReadPool::open(&kb_db) {
                Ok(p) => p,
                Err(e) => {
                    return fail_code(format!(
                        "ut kb relation list: opening {}: {e}",
                        kb_db.display()
                    ));
                }
            };
            let rows = match ut_kb::list_relations(&pool, &filter) {
                Ok(r) => r,
                Err(e) => return fail_code(format!("ut kb relation list: {e}")),
            };
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into())
                );
            } else if rows.is_empty() {
                println!("(no matching relations)");
            } else {
                for r in rows {
                    println!(
                        "{} ({}) --[{} | {} | w={:.2} | vis={}]--> {} ({})  {}",
                        r.src,
                        r.src_name,
                        r.rel,
                        r.confidence,
                        r.weight,
                        r.visibility,
                        r.dst,
                        r.dst_name,
                        r.note
                    );
                }
            }
            ExitCode::SUCCESS
        }
        "delete" => {
            let Some(src) = flag_value(rest, "--src").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb relation delete: --src is required\n{KB_RELATION_USAGE}");
                return ExitCode::from(2);
            };
            let Some(rel) = flag_value(rest, "--rel").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb relation delete: --rel is required\n{KB_RELATION_USAGE}");
                return ExitCode::from(2);
            };
            let Some(dst) = flag_value(rest, "--dst").map(|p| p.to_string_lossy().into_owned())
            else {
                eprintln!("ut kb relation delete: --dst is required\n{KB_RELATION_USAGE}");
                return ExitCode::from(2);
            };
            let store = match ut_kb::Store::open(&kb_db) {
                Ok(s) => s,
                Err(e) => {
                    return fail_code(format!(
                        "ut kb relation delete: opening {}: {e}",
                        kb_db.display()
                    ));
                }
            };
            let deleted = match ut_kb::delete_relation(&store, &src, &rel, &dst) {
                Ok(d) => d,
                Err(e) => return fail_code(format!("ut kb relation delete: {e}")),
            };
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "src": src,
                        "rel": rel,
                        "dst": dst,
                        "deleted": deleted
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else if deleted {
                println!("deleted relation {src} --[{rel}]--> {dst}");
            } else {
                println!("relation not found: {src} --[{rel}]--> {dst}");
            }
            if deleted {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        other => {
            eprintln!("ut kb relation: unknown subcommand {other}\n{KB_RELATION_USAGE}");
            ExitCode::from(2)
        }
    }
}

fn kb_ontology(args: &[String]) -> ExitCode {
    if has_flag(args, "--l3") {
        return kb_ontology_l3(args);
    }
    if has_flag(args, "--relink") {
        return kb_ontology_relink(args);
    }
    if has_flag(args, "-h") || has_flag(args, "--help") {
        println!("{KB_ONTOLOGY_USAGE}");
        return ExitCode::SUCCESS;
    }
    let kb_db = if let Some(path) = flag_value(args, "--kb-db") {
        path
    } else if flag_value(args, "--home").is_none()
        && let Some(env_db) = std::env::var_os("UT_KB_DB").filter(|v| !v.is_empty())
    {
        PathBuf::from(env_db)
    } else if let Ok(home) = kb_home(args) {
        home.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb ontology: pass --kb-db or set UT_HOME / --home".into());
    };
    if has_flag(args, "--merge") {
        return kb_ontology_merge(args, &kb_db);
    }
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
    let run_build = has_flag(args, "--build");
    let run_macro = has_flag(args, "--macro");
    if run_build || run_macro {
        let mut build_report: Option<ut_kb::OntologyReport> = None;
        let mut macro_report: Option<ut_kb::MacroApplyReport> = None;

        if run_build {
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
            build_report = Some(report);
        }

        if run_macro {
            let home_root = flag_value(args, "--home")
                .or_else(|| UtHome::from_env().map(|h| h.root().to_path_buf()))
                .or_else(|| kb_db.parent().map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("."));
            let explicit_file = flag_value(args, "--macro-file");
            let cfg_path = ut_hub::kb::macro_relations::resolve_macro_relations_path(
                &home_root,
                explicit_file.as_deref(),
            );
            let report = match ut_hub::kb::macro_relations::apply_macro_relations_file(
                &kb_db,
                &cfg_path,
            ) {
                Ok(r) => r,
                Err(e) => return fail_code(format!("ut kb ontology --macro: {e}")),
            };
            macro_report = Some(report);
        }

        if as_json {
            let payload = match (&build_report, &macro_report) {
                (Some(b), Some(m)) => json!({"skeleton": b, "macro": m}),
                (Some(b), None) => serde_json::to_value(b).unwrap_or_else(|_| json!({})),
                (None, Some(m)) => serde_json::to_value(m).unwrap_or_else(|_| json!({})),
                (None, None) => json!({}),
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
            );
        } else {
            println!("kb_db              {}", kb_db.display());
            if let Some(report) = &build_report {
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
            if let Some(m) = &macro_report {
                println!(
                    "macro_config       {} (found={})",
                    m.config_path, m.config_found
                );
                println!(
                    "macro_applied      merges={} (skipped={}) profiles_created={} profiles_updated={} relations={} (skipped={})",
                    m.merges_applied,
                    m.merges_skipped,
                    m.profiles_created,
                    m.profiles_updated,
                    m.relations_upserted,
                    m.relations_skipped
                );
                if !m.warnings.is_empty() {
                    println!("macro_warnings ({}):", m.warnings.len());
                    for w in &m.warnings {
                        println!("  {w}");
                    }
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

const KB_PEOPLE_USAGE: &str = "usage: ut kb people [query] [--status idle|overloaded|on_leave|active|offboarded] [--tag TAG] [--project PROJ] [--org ORG] [--limit N] [--scope owner|work_only] [--home DIR] [--kb-db PATH] [--json]";
const KB_STAFFING_USAGE: &str = "usage: ut kb staffing <status|import|sync-roster> [options] [--help]";

fn kb_people(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        println!("{KB_PEOPLE_USAGE}");
        return ExitCode::SUCCESS;
    }
    let home = kb_home(args).ok();
    let kb_db = if let Some(p) = flag_value(args, "--kb-db") {
        p
    } else if let Some(h) = &home {
        h.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb people: set UT_HOME or pass --home/--kb-db".into());
    };
    let scope = match flag_value(args, "--scope").map(|p| p.to_string_lossy().into_owned()) {
        Some(raw) => match ut_hub::kb::mcp_stdio::parse_kb_scope(&raw) {
            Ok(KbScope::Owner) => ut_kb::AccessScope::Owner,
            Ok(KbScope::NonSensitive) => ut_kb::AccessScope::NonSensitive,
            Ok(KbScope::WorkOnly) => ut_kb::AccessScope::WorkOnly,
            Err(e) => return fail_code(format!("ut kb people: {e}")),
        },
        None => ut_kb::AccessScope::Owner,
    };
    let pool = match ut_kb::ReadPool::open(&kb_db) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb people: opening {}: {e}", kb_db.display())),
    };
    let policy_path = resolve_scope_policy_path(args, home.as_ref());
    let policy = match ut_kb::ScopePolicy::resolve_for_startup(&pool, scope, policy_path.as_deref())
    {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb people: loading scope policy: {e}")),
    };
    let mut query = flag_value(args, "--query").map(|p| p.to_string_lossy().into_owned());
    if query.is_none()
        && let Some(first) = args.first()
        && !first.starts_with('-')
    {
        query = Some(first.clone());
    }
    let status = flag_value(args, "--status").map(|p| p.to_string_lossy().into_owned());
    let tag = flag_value(args, "--tag").map(|p| p.to_string_lossy().into_owned());
    let project = flag_value(args, "--project").map(|p| p.to_string_lossy().into_owned());
    let org = flag_value(args, "--org").map(|p| p.to_string_lossy().into_owned());
    let limit = flag_value(args, "--limit")
        .and_then(|p| p.to_string_lossy().parse::<u32>().ok())
        .unwrap_or(30);
    let people = match ut_kb::people_directory_filtered_with_policy(
        &pool,
        scope,
        &policy,
        &ut_kb::PeopleDirectoryFilter {
            query: query.as_deref(),
            status: status.as_deref(),
            tag: tag.as_deref(),
            project: project.as_deref(),
            org: org.as_deref(),
            limit,
            today: None,
        },
    ) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb people: {e}")),
    };
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&people).unwrap_or_else(|_| "[]".into())
        );
    } else if people.is_empty() {
        println!("(no matching people)");
    } else {
        for p in &people {
            let st_desc = match &p.staffing {
                Some(s) if s.on_leave => "on_leave".to_owned(),
                Some(s) if s.overloaded => format!("OVERLOADED {}% ({} locks)", s.this_week_pct, s.concurrent_locks),
                Some(s) if s.idle => "idle 0%".to_owned(),
                Some(s) => format!("{}% ({:.2} FTE)", s.this_week_pct, s.this_week_fte),
                None => "-".to_owned(),
            };
            let orgs = if p.orgs.is_empty() {
                "-".to_owned()
            } else {
                p.orgs.join(",")
            };
            println!("{} ({})  org={}  load={}  {}", p.name, p.id, orgs, st_desc, p.summary);
        }
    }
    ExitCode::SUCCESS
}

fn kb_staffing(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{KB_STAFFING_USAGE}");
        return ExitCode::from(2);
    };
    if matches!(sub, "-h" | "--help") {
        println!("{KB_STAFFING_USAGE}");
        return ExitCode::SUCCESS;
    }
    let rest = &args[1..];
    match sub {
        "status" => {
            if has_flag(rest, "--help") || has_flag(rest, "-h") {
                println!("usage: ut kb staffing status [--home DIR] [--kb-db PATH] [--json]");
                return ExitCode::SUCCESS;
            }
            let home = kb_home(rest).ok();
            let kb_db = if let Some(p) = flag_value(rest, "--kb-db") {
                p
            } else if let Some(h) = &home {
                h.root().join("ut-kb.sqlite")
            } else {
                return fail_code("ut kb staffing status: set UT_HOME or pass --home/--kb-db".into());
            };
            let pool = match ut_kb::ReadPool::open(&kb_db) {
                Ok(p) => p,
                Err(e) => return fail_code(format!("ut kb staffing status: {e}")),
            };
            let st = match ut_kb::staffing_status(&pool, None) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb staffing status: {e}")),
            };
            if has_flag(rest, "--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "roster={} (pool={} active={} on_leave={} offboarded={})",
                    st.roster_count, st.pool_count, st.active_count, st.on_leave_count, st.offboarded_count
                );
                println!(
                    "this_week: idle={} overloaded={} pending_bookings={}",
                    st.idle_this_week, st.overloaded_this_week, st.pending_bookings
                );
                if let Some(ok) = &st.latest_ok_run {
                    println!(
                        "latest_ok: run#{} source={} snapshot_at={} week0={} people={} bookings={} projects={}",
                        ok.id, ok.source, ok.snapshot_at, ok.week0, ok.people_count, ok.booking_count, ok.project_count
                    );
                } else {
                    println!("latest_ok: (none)");
                }
                if let Some(err) = &st.latest_error_run {
                    println!(
                        "latest_error: run#{} at={} error={}",
                        err.id, err.created_at, err.error
                    );
                }
            }
            ExitCode::SUCCESS
        }
        "import" => {
            if has_flag(rest, "--help") || has_flag(rest, "-h") {
                println!("usage: ut kb staffing import <payload.json> [--map <staffing-project-map.yaml>] [--home DIR] [--kb-db PATH] [--json]");
                return ExitCode::SUCCESS;
            }
            let Some(file_arg) = rest.first().filter(|a| !a.starts_with('-')) else {
                return fail_code("ut kb staffing import: missing <payload.json>".into());
            };
            let home = kb_home(rest).ok();
            let kb_db = if let Some(p) = flag_value(rest, "--kb-db") {
                p
            } else if let Some(h) = &home {
                h.root().join("ut-kb.sqlite")
            } else {
                return fail_code("ut kb staffing import: set UT_HOME or pass --home/--kb-db".into());
            };
            let raw = match std::fs::read_to_string(file_arg) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb staffing import: reading {file_arg}: {e}")),
            };
            let payload: ut_kb::StaffingSnapshotPayload = match serde_json::from_str(&raw) {
                Ok(p) => p,
                Err(e) => return fail_code(format!("ut kb staffing import: parsing JSON: {e}")),
            };
            let map_path = flag_value(rest, "--map")
                .or_else(|| home.as_ref().map(|h| h.root().join("config").join("staffing-project-map.yaml")));
            let map_cfg: Option<ut_kb::StaffingProjectMapConfig> = match map_path {
                Some(ref p) if p.is_file() => match std::fs::read_to_string(p)
                    .map_err(|e| e.to_string())
                    .and_then(|s| serde_yaml_ng::from_str(&s).map_err(|e| e.to_string()))
                {
                    Ok(cfg) => Some(cfg),
                    Err(e) => return fail_code(format!("ut kb staffing import: map {}: {e}", p.display())),
                },
                _ => None,
            };
            let store = match ut_kb::Store::create(&kb_db) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb staffing import: opening {}: {e}", kb_db.display())),
            };
            let rep = match ut_kb::apply_staffing_snapshot(&store, &payload, map_cfg.as_ref()) {
                Ok(r) => r,
                Err(e) => return fail_code(format!("ut kb staffing import: {e}")),
            };
            if has_flag(rest, "--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "imported run#{} ({}) people={} bookings={} projects={} mapped={} enriched={} role_edges={} merge_candidates={}",
                    rep.run_id, rep.week0, rep.people_upserted, rep.bookings_written,
                    rep.projects_written, rep.mapped_projects, rep.entities_enriched,
                    rep.role_edges_written, rep.merge_candidates.len()
                );
            }
            ExitCode::SUCCESS
        }
        "sync-roster" => {
            if has_flag(rest, "--help") || has_flag(rest, "-h") {
                println!("usage: ut kb staffing sync-roster [--file <work-roster.yaml>] [--home DIR] [--kb-db PATH] [--json]");
                return ExitCode::SUCCESS;
            }
            let home = kb_home(rest).ok();
            let kb_db = if let Some(p) = flag_value(rest, "--kb-db") {
                p
            } else if let Some(h) = &home {
                h.root().join("ut-kb.sqlite")
            } else {
                return fail_code("ut kb staffing sync-roster: set UT_HOME or pass --home/--kb-db".into());
            };
            let roster_path = flag_value(rest, "--file")
                .or_else(|| home.as_ref().map(|h| h.root().join("config").join("work-roster.yaml")));
            let Some(path) = roster_path else {
                return fail_code("ut kb staffing sync-roster: pass --file or set UT_HOME".into());
            };
            let raw = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb staffing sync-roster: reading {}: {e}", path.display())),
            };
            let roster: ut_kb::WorkRosterFile = match serde_yaml_ng::from_str(&raw) {
                Ok(r) => r,
                Err(e) => return fail_code(format!("ut kb staffing sync-roster: parsing {}: {e}", path.display())),
            };
            let store = match ut_kb::Store::create(&kb_db) {
                Ok(s) => s,
                Err(e) => return fail_code(format!("ut kb staffing sync-roster: opening {}: {e}", kb_db.display())),
            };
            let rep = match ut_kb::apply_work_roster(&store, &roster, "work-roster.yaml") {
                Ok(r) => r,
                Err(e) => return fail_code(format!("ut kb staffing sync-roster: {e}")),
            };
            if has_flag(rest, "--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "synced roster people={} created={} enriched={} org_edges={} merge_candidates={}",
                    rep.people_upserted, rep.entities_created, rep.entities_enriched,
                    rep.org_edges_written, rep.merge_candidates.len()
                );
            }
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("ut kb staffing: unknown subcommand {other}\n{KB_STAFFING_USAGE}");
            ExitCode::from(2)
        }
    }
}

const KB_VIEW_USAGE: &str = "usage: ut kb view [--out <dir-or-file>] [--project <id|slug|name>] [--scope owner|work_only] [--max-projects N] [--open] [--home DIR] [--kb-db PATH] [--scope-policy PATH] [--runtime-config PATH] [--json]";

fn kb_view(args: &[String]) -> ExitCode {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        println!("{KB_VIEW_USAGE}");
        return ExitCode::SUCCESS;
    }
    let home = kb_home(args).ok();
    let kb_db = if let Some(p) = flag_value(args, "--kb-db") {
        p
    } else if let Some(h) = &home {
        h.root().join("ut-kb.sqlite")
    } else {
        return fail_code("ut kb view: set UT_HOME or pass --home/--kb-db".into());
    };
    let scope = match flag_value(args, "--scope").map(|p| p.to_string_lossy().into_owned()) {
        Some(raw) => match ut_hub::kb::mcp_stdio::parse_kb_scope(&raw) {
            Ok(s) => s,
            Err(e) => return fail_code(format!("ut kb view: {e}")),
        },
        None => KbScope::Owner,
    };
    let access = match scope {
        KbScope::Owner => ut_kb::AccessScope::Owner,
        KbScope::NonSensitive => ut_kb::AccessScope::NonSensitive,
        KbScope::WorkOnly => ut_kb::AccessScope::WorkOnly,
    };
    let pool = match ut_kb::ReadPool::open(&kb_db) {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb view: opening {}: {e}", kb_db.display())),
    };
    let policy_path = resolve_scope_policy_path(args, home.as_ref());
    let policy = match ut_kb::ScopePolicy::resolve_for_startup(&pool, access, policy_path.as_deref())
    {
        Ok(p) => p,
        Err(e) => return fail_code(format!("ut kb view: loading scope policy: {e}")),
    };
    let runtime_config = match resolve_runtime_config(args, home.as_ref()) {
        Ok(c) => c,
        Err(e) => return fail_code(format!("ut kb view: loading runtime config: {e}")),
    };

    if let Some(proj_arg) = flag_value(args, "--project") {
        let query = proj_arg.to_string_lossy();
        let (slug, html) = match ut_hub::kb::kb_view::render_single_project_view(
            home.as_ref().map(|h| h.root()),
            &kb_db,
            &query,
            scope,
            &policy,
        ) {
            Ok(r) => r,
            Err(e) => return fail_code(format!("ut kb view --project: {e}")),
        };
        let out_file = match flag_value(args, "--out") {
            Some(p) if p.extension().and_then(|e| e.to_str()) == Some("html") => p,
            Some(dir) => dir.join(format!("{slug}.html")),
            None => home
                .as_ref()
                .map(|h| {
                    h.root()
                        .join("views")
                        .join("projects")
                        .join(format!("{slug}.html"))
                })
                .unwrap_or_else(|| PathBuf::from(format!("{slug}.html"))),
        };
        if let Some(parent) = out_file.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return fail_code(format!("ut kb view: creating {}: {e}", parent.display()));
        }
        if let Err(e) = std::fs::write(&out_file, &html) {
            return fail_code(format!("ut kb view: writing {}: {e}", out_file.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&out_file, std::fs::Permissions::from_mode(0o600));
        }
        if has_flag(args, "--open") {
            let _ = open_in_browser(&out_file);
        }
        if has_flag(args, "--json") {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "project": query,
                    "slug": slug,
                    "scope": scope.as_str(),
                    "html_path": out_file.display().to_string(),
                }))
                .unwrap_or_else(|_| "{}".into())
            );
        } else {
            println!("rendered project ontology -> {}", out_file.display());
        }
        return ExitCode::SUCCESS;
    }

    let out_dir = flag_value(args, "--out")
        .or_else(|| home.as_ref().map(|h| h.root().join("views")))
        .unwrap_or_else(|| PathBuf::from("ut-views"));
    let max_projects = flag_value(args, "--max-projects")
        .and_then(|p| p.to_string_lossy().parse::<usize>().ok())
        .unwrap_or(40)
        .clamp(1, 200);

    let report = match ut_hub::kb::kb_view::generate_kb_views(&ut_hub::kb::kb_view::KbViewOptions {
        home: home.as_ref().map(|h| h.root()),
        kb_db: &kb_db,
        out_dir: &out_dir,
        scope,
        policy: &policy,
        runtime_config: &runtime_config,
        max_project_pages: max_projects,
    }) {
        Ok(r) => r,
        Err(e) => return fail_code(format!("ut kb view: {e}")),
    };
    if has_flag(args, "--open") {
        let _ = open_in_browser(std::path::Path::new(&report.index_html));
    }
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
    } else {
        println!(
            "rendered ut-kb view ({}) -> {} (people={} projects={} ontology_pages={} decisions={})",
            report.scope,
            report.index_html,
            report.people_count,
            report.projects_count,
            report.project_pages_rendered,
            report.decisions_count
        );
    }
    ExitCode::SUCCESS
}

fn open_in_browser(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .spawn()?;
        Ok(())
    }
}

fn flag_value(args: &[String], name: &str) -> Option<PathBuf> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| PathBuf::from(&pair[1]))
}

fn flag_values(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .collect()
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

fn status() -> ExitCode {
    let Some(home) = UtHome::from_env() else {
        eprintln!("ut: set UT_HOME (or HOME)");
        return ExitCode::FAILURE;
    };
    println!("home     {}", home.root().display());
    let pending = ut_hub::kb::count_pending_capture(home.root());
    let native = NativeKbBridge::from_env_or(home.root(), pending).status(KbScope::Owner);
    println!(
        "kb       {} ({})",
        if native.available {
            "available"
        } else {
            "offline"
        },
        native.path
    );
    let db = home.db();
    let conn = if db.exists() {
        match Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(c) => {
                if let Ok(version) = c.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                {
                    println!(
                        "ut.db    schema v{version} (this build v{})",
                        ut_hub::store::SCHEMA_VERSION
                    );
                }
                Some(c)
            }
            Err(e) => {
                eprintln!("ut: reading {}: {e}", db.display());
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("ut.db    not present (optional; KB & sources operate standalone)");
        None
    };
    let cfg = ut_hub::sources::SourcesConfig::load(home.root()).ok().flatten();
    let statuses = conn
        .as_ref()
        .and_then(|c| ut_hub::sources::read_statuses(c).ok())
        .unwrap_or_default();
    println!(
        "sources  {}",
        ut_hub::sources::status_summary(cfg.as_ref(), &statuses, ut_hub::store::now_ms())
    );
    ExitCode::SUCCESS
}

fn sources_command(args: &[String]) -> ExitCode {
    let usage = "usage: ut sources status [--home DIR] | ut sources sync [--only mail|git|plugins|plugin:<id>|decisions] [--home DIR] [--json]";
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
            let cfg = match cfg {
                Some(c) => c,
                None if matches!(only, Some(ut_hub::sources::Only::Decisions)) => {
                    ut_hub::sources::SourcesConfig::default()
                }
                None => {
                    println!(
                        "no {} — every source is off (see docs/tech/v030/sources.example.yaml)",
                        ut_hub::sources::SourcesConfig::path(home.root()).display()
                    );
                    return ExitCode::SUCCESS;
                }
            };
            if let Some(ut_hub::sources::Only::Plugin(ref id)) = only {
                match cfg.plugins.iter().find(|p| p.id == *id) {
                    None => {
                        return fail_code(format!("ut sources sync: unknown plugin `{id}`"));
                    }
                    Some(p) if !p.enabled => {
                        return fail_code(format!("ut sources sync: plugin `{id}` is disabled"));
                    }
                    Some(_) => {}
                }
            }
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
        DECISIONS_STATUS_KEY, GIT_STATUS_KEY, SourceStatus, ago, mail_status_key,
        plugin_status_key, read_statuses,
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
    println!(
        "decisions auto (with sources sync) · {}",
        run(DECISIONS_STATUS_KEY)
    );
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
    let lark_home = ut_hub::boot::lark_cli_home(home);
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
