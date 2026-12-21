//! L3 semantic ontology extraction runners and background refresher.
//!
//! Architecture:
//! - Extraction strictly runs in three phases so SQLite write locks are never held during model or
//!   external command execution:
//!   1. Read-only pack build via `ut_kb::build_l3_packs` (drops `ReadPool` immediately).
//!   2. Lock-free model / command invocation via [`L3Runner`].
//!   3. Short transactional persistence via `ut_kb::apply_l3_extraction` (enforces
//!      `verify_quote_grounding` and records `ontology_l3_runs`).
//! - Standalone CLI (`ut kb ontology --l3`) supports two lock-free backends without `ut-hub` or
//!   `ut-node`:
//!   - Mode A: OpenAI-compatible / LiteLLM HTTP Chat Completions API ([`OpenAiCompatRunner`]).
//!   - Mode B: External command stdin->stdout callback ([`CommandL3Runner`]).
//! - Legacy hub background loop (`spawn_kb_l3_loop`) remains intact via [`OneShotL3Runner`] until
//!   Wave 3C removes the hub daemon.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;
use ut_kb::search::estimate_tokens;
use ut_kb::{
    L3ApplyReport, L3Pack, PackBuildOptions, ReadPool, Store, apply_l3_extraction, build_l3_packs,
    parse_l3_json,
};
use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::{AgentSpec, RoleName};

use crate::boot::secrets::Secrets;
use crate::boot::triage::OneShotPort;
use crate::config::roles::RolesHandle;
use crate::feishu::openapi::BoxFut;
use crate::feishu::redact::SecretString;
use crate::store::Store as HubStore;

pub const DEFAULT_KB_L3_SECS: u64 = 900;
pub const DEFAULT_L3_MAX_PACKS: usize = 2;
pub const DEFAULT_L3_TIMEOUT_SECS: u64 = 180;
pub const DEFAULT_L3_MAX_RETRIES: u32 = 2;

const KB_L3_INITIAL_DELAY: Duration = Duration::from_secs(90);
const KB_L3_CALL_TIMEOUT: Duration = Duration::from_secs(DEFAULT_L3_TIMEOUT_SECS);
const KB_L3_PACKS_PER_TICK: usize = DEFAULT_L3_MAX_PACKS;
const MAX_CMD_STDOUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_CMD_STDERR_BYTES: usize = 256 * 1024;
const MAX_ERROR_SNIPPET_CHARS: usize = 400;

const L3_SYSTEM_PROMPT: &str = "You are a strict semantic ontology extraction engine. \
Return a single valid JSON object matching the exact schema requested by the user prompt, \
with verifiable verbatim evidence_quote values from the provided artifacts and nothing else.";

/// Output of a single L3 runner invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L3RunOutput {
    pub raw_output: String,
    pub model: Option<String>,
}

/// Pluggable backend for invoking an L3 extractor on a prepared [`L3Pack`].
///
/// Implementations must never touch SQLite; callers always execute them outside any DB lock.
pub trait L3Runner: Send + Sync {
    /// Human-readable backend name for logs and JSON reports (must never contain secrets).
    fn backend_name(&self) -> &str;

    /// Optional configured model identifier used as fallback metadata in `ontology_l3_runs`.
    fn model_hint(&self) -> Option<&str> {
        None
    }

    /// Executes a single L3 extraction prompt for `pack` within `timeout`.
    fn run<'a>(
        &'a self,
        pack: &'a L3Pack,
        timeout: Duration,
    ) -> BoxFut<'a, Result<L3RunOutput, String>>;
}

/// Legacy background tick summary retained for `spawn_kb_l3_loop` compatibility.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct L3TickSummary {
    pub packs_attempted: usize,
    pub packs_succeeded: usize,
    pub entities_created: u64,
    pub relations_written: u64,
    pub merges_applied: u64,
    pub rejected_ungrounded: u64,
}

/// Planned pack summary emitted in dry-run and standalone JSON reports.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct L3PackPreview {
    pub pack_key: String,
    pub label: String,
    pub domain: String,
    pub content_fp: String,
    pub artifacts: usize,
    pub prompt_chars: usize,
    pub est_tokens: usize,
}

/// Per-pack failure recorded during standalone L3 runs without aborting unrelated packs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct L3PackError {
    pub pack_key: String,
    pub stage: String,
    pub error: String,
}

/// Machine-readable report for `ut kb ontology --l3`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct L3RunReport {
    pub kb_db: String,
    pub dry_run: bool,
    pub backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub packs_available: usize,
    pub packs_planned: usize,
    pub packs_attempted: usize,
    pub packs_succeeded: usize,
    pub artifacts_planned: usize,
    pub prompt_chars_planned: usize,
    pub est_tokens_planned: usize,
    pub entities_added: u64,
    pub entities_updated: u64,
    pub relations_added: u64,
    pub merges: u64,
    pub rejected_ungrounded: u64,
    pub rejected_invalid: u64,
    pub skipped_noise: u64,
    pub packs: Vec<L3PackPreview>,
    pub errors: Vec<L3PackError>,
}

/// Options controlling a standalone L3 run.
#[derive(Debug, Clone)]
pub struct L3RunOptions {
    pub pack_opts: PackBuildOptions,
    pub max_packs: usize,
    pub timeout: Duration,
    pub dry_run: bool,
}

impl Default for L3RunOptions {
    fn default() -> Self {
        Self {
            pack_opts: PackBuildOptions::default(),
            max_packs: DEFAULT_L3_MAX_PACKS,
            timeout: Duration::from_secs(DEFAULT_L3_TIMEOUT_SECS),
            dry_run: false,
        }
    }
}

/// CLI overrides for selecting a standalone L3 backend.
#[derive(Debug, Default, Clone)]
pub struct L3BackendOverrides {
    pub l3_cmd: Option<String>,
    pub api_base: Option<String>,
    pub model: Option<String>,
}

/// Configuration for Mode A: OpenAI-compatible / LiteLLM Chat Completions API.
#[derive(Clone)]
pub struct OpenAiCompatConfig {
    pub endpoint: String,
    pub api_key: Option<SecretString>,
    pub model: String,
    pub max_retries: u32,
    pub retry_base_delay: Duration,
}

impl fmt::Debug for OpenAiCompatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatConfig")
            .field("endpoint", &self.endpoint)
            .field("has_api_key", &self.api_key.is_some())
            .field("model", &self.model)
            .field("max_retries", &self.max_retries)
            .field("retry_base_delay", &self.retry_base_delay)
            .finish()
    }
}

/// Mode A runner: direct HTTP call to an OpenAI-compatible / LiteLLM `/chat/completions` endpoint.
pub struct OpenAiCompatRunner {
    cfg: OpenAiCompatConfig,
    client: reqwest::Client,
}

impl fmt::Debug for OpenAiCompatRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatRunner")
            .field("cfg", &self.cfg)
            .finish()
    }
}

impl OpenAiCompatRunner {
    pub fn new(
        api_base: &str,
        api_key: Option<SecretString>,
        model: String,
        max_retries: u32,
        retry_base_delay: Duration,
    ) -> Result<Self, String> {
        let model = model.trim().to_owned();
        if model.is_empty() {
            return Err(
                "L3 HTTP backend requires a non-empty model (--l3-model or UT_KB_L3_MODEL)".into(),
            );
        }
        let endpoint = normalize_chat_completions_url(api_base)?;
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| format!("failed to build HTTP client: {e}"))?;
        Ok(Self {
            cfg: OpenAiCompatConfig {
                endpoint,
                api_key: api_key.filter(|k| !k.expose().trim().is_empty()),
                model,
                max_retries,
                retry_base_delay,
            },
            client,
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.cfg.endpoint
    }

    fn redact(&self, text: &str) -> String {
        let Some(key) = self.cfg.api_key.as_ref() else {
            return text.to_owned();
        };
        let secret = key.expose().trim();
        if secret.is_empty() {
            text.to_owned()
        } else {
            text.replace(secret, "[REDACTED]")
        }
    }
}

impl L3Runner for OpenAiCompatRunner {
    fn backend_name(&self) -> &str {
        "openai_compat"
    }

    fn model_hint(&self) -> Option<&str> {
        Some(&self.cfg.model)
    }

    fn run<'a>(
        &'a self,
        pack: &'a L3Pack,
        timeout: Duration,
    ) -> BoxFut<'a, Result<L3RunOutput, String>> {
        Box::pin(async move {
            let deadline = Instant::now() + timeout;
            let body = serde_json::json!({
                "model": self.cfg.model,
                "temperature": 0.0,
                "messages": [
                    { "role": "system", "content": L3_SYSTEM_PROMPT },
                    { "role": "user", "content": pack.prompt },
                ],
            });

            let mut last_err = String::new();
            for attempt in 0..=self.cfg.max_retries {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(format!(
                        "OpenAI-compatible request timed out after {}s",
                        timeout.as_secs()
                    ));
                };
                if remaining.is_zero() {
                    return Err(format!(
                        "OpenAI-compatible request timed out after {}s",
                        timeout.as_secs()
                    ));
                }

                let mut req = self
                    .client
                    .post(&self.cfg.endpoint)
                    .timeout(remaining)
                    .json(&body);
                if let Some(key) = &self.cfg.api_key {
                    req = req.bearer_auth(key.expose().trim());
                }

                let send_res = tokio::time::timeout(remaining, req.send()).await;
                let resp = match send_res {
                    Ok(Ok(r)) => r,
                    Ok(Err(err)) => {
                        last_err = self.redact(&format!("HTTP transport error: {err}"));
                        if attempt < self.cfg.max_retries {
                            sleep_backoff(self.cfg.retry_base_delay, attempt, deadline).await;
                            continue;
                        }
                        return Err(last_err);
                    }
                    Err(_) => {
                        return Err(format!(
                            "OpenAI-compatible request timed out after {}s",
                            timeout.as_secs()
                        ));
                    }
                };

                let status = resp.status();
                let Some(body_remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(format!(
                        "OpenAI-compatible response body timed out after {}s",
                        timeout.as_secs()
                    ));
                };
                let resp_text = match tokio::time::timeout(body_remaining, resp.text()).await {
                    Ok(Ok(t)) => t,
                    Ok(Err(err)) => {
                        last_err = self.redact(&format!("HTTP body read error: {err}"));
                        if attempt < self.cfg.max_retries {
                            sleep_backoff(self.cfg.retry_base_delay, attempt, deadline).await;
                            continue;
                        }
                        return Err(last_err);
                    }
                    Err(_) => {
                        return Err(format!(
                            "OpenAI-compatible response body timed out after {}s",
                            timeout.as_secs()
                        ));
                    }
                };

                if status.is_success() {
                    let (content, resp_model) =
                        parse_openai_chat_content(&resp_text).map_err(|e| self.redact(&e))?;
                    return Ok(L3RunOutput {
                        raw_output: content,
                        model: resp_model.or_else(|| Some(self.cfg.model.clone())),
                    });
                }

                let snippet = self.redact(&truncate_snippet(&resp_text, MAX_ERROR_SNIPPET_CHARS));
                last_err = format!(
                    "HTTP {} from {}: {}",
                    status.as_u16(),
                    self.cfg.endpoint,
                    snippet
                );

                if is_retryable_status(status.as_u16()) && attempt < self.cfg.max_retries {
                    sleep_backoff(self.cfg.retry_base_delay, attempt, deadline).await;
                    continue;
                }
                return Err(last_err);
            }
            Err(last_err)
        })
    }
}

/// Mode B runner: pipes the L3 prompt into an external command's stdin and reads JSON from stdout.
#[derive(Debug, Clone)]
pub struct CommandL3Runner {
    command: String,
    model_label: String,
}

impl CommandL3Runner {
    pub fn new(command: String) -> Result<Self, String> {
        let trimmed = command.trim().to_owned();
        if trimmed.is_empty() {
            return Err("L3 external command (--l3-cmd / UT_KB_L3_CMD) cannot be empty".into());
        }
        let first_token = trimmed
            .split_whitespace()
            .next()
            .and_then(|t| Path::new(t).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "external".into());
        Ok(Self {
            command: trimmed,
            model_label: format!("cmd:{first_token}"),
        })
    }
}

impl L3Runner for CommandL3Runner {
    fn backend_name(&self) -> &str {
        "command"
    }

    fn model_hint(&self) -> Option<&str> {
        Some(&self.model_label)
    }

    fn run<'a>(
        &'a self,
        pack: &'a L3Pack,
        timeout: Duration,
    ) -> BoxFut<'a, Result<L3RunOutput, String>> {
        Box::pin(async move {
            let mut cmd = shell_command(&self.command);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .env("UT_KB_L3_PACK_KEY", &pack.pack_key)
                .env("UT_KB_L3_PACK_LABEL", &pack.label)
                .env("UT_KB_L3_PACK_DOMAIN", &pack.domain)
                .env("UT_KB_L3_CONTENT_FP", &pack.content_fp)
                .env("UT_KB_L3_ARTIFACT_COUNT", pack.artifacts.len().to_string());

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("failed to spawn l3-cmd: {e}"))?;

            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| "l3-cmd stdin pipe unavailable".to_owned())?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "l3-cmd stdout pipe unavailable".to_owned())?;
            let stderr = child
                .stderr
                .take()
                .ok_or_else(|| "l3-cmd stderr pipe unavailable".to_owned())?;

            let prompt_bytes = pack.prompt.as_bytes().to_vec();

            let io_and_wait = async {
                let write_fut = async move {
                    let res = stdin.write_all(&prompt_bytes).await;
                    let _ = stdin.shutdown().await;
                    drop(stdin);
                    res
                };
                let stdout_fut = read_bounded(stdout, MAX_CMD_STDOUT_BYTES);
                let stderr_fut = read_bounded(stderr, MAX_CMD_STDERR_BYTES);

                let (write_res, stdout_res, stderr_res, status_res) =
                    tokio::join!(write_fut, stdout_fut, stderr_fut, child.wait());
                (write_res, stdout_res, stderr_res, status_res)
            };

            let (write_res, stdout_res, stderr_res, status_res) =
                match tokio::time::timeout(timeout, io_and_wait).await {
                    Ok(tuple) => tuple,
                    Err(_) => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err(format!(
                            "l3-cmd timed out after {}s",
                            timeout.as_secs().max(1)
                        ));
                    }
                };

            let status = status_res.map_err(|e| format!("waiting for l3-cmd failed: {e}"))?;
            let (stdout_bytes, stdout_truncated) =
                stdout_res.map_err(|e| format!("reading l3-cmd stdout failed: {e}"))?;
            let (stderr_bytes, _) =
                stderr_res.map_err(|e| format!("reading l3-cmd stderr failed: {e}"))?;

            if !status.success() {
                let stderr_text = String::from_utf8_lossy(&stderr_bytes);
                let snippet = truncate_snippet(&stderr_text, MAX_ERROR_SNIPPET_CHARS);
                return Err(if snippet.is_empty() {
                    format!("l3-cmd exited with {status}")
                } else {
                    format!("l3-cmd exited with {status}: {snippet}")
                });
            }
            if let Err(err) = write_res
                && err.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(format!("writing prompt to l3-cmd stdin failed: {err}"));
            }
            if stdout_truncated {
                return Err(format!(
                    "l3-cmd stdout exceeded limit of {MAX_CMD_STDOUT_BYTES} bytes"
                ));
            }
            let raw_output = String::from_utf8(stdout_bytes)
                .map_err(|e| format!("l3-cmd stdout is not valid UTF-8: {e}"))?;
            if raw_output.trim().is_empty() {
                return Err("l3-cmd returned empty stdout".into());
            }
            Ok(L3RunOutput {
                raw_output,
                model: Some(self.model_label.clone()),
            })
        })
    }
}

/// Adapter preserving the legacy `OneShotPort` path for `ut-hub`'s background loop.
struct OneShotL3Runner<'a> {
    port: &'a dyn OneShotPort,
    agent: AgentSpec,
}

impl L3Runner for OneShotL3Runner<'_> {
    fn backend_name(&self) -> &str {
        "one_shot"
    }

    fn model_hint(&self) -> Option<&str> {
        self.agent
            .model
            .as_deref()
            .or(Some(self.agent.agent.0.as_str()))
    }

    fn run<'a>(
        &'a self,
        pack: &'a L3Pack,
        timeout: Duration,
    ) -> BoxFut<'a, Result<L3RunOutput, String>> {
        Box::pin(async move {
            let reply = self
                .port
                .one_shot(self.agent.clone(), pack.prompt.clone(), timeout)
                .await?;
            Ok(L3RunOutput {
                raw_output: reply.output,
                model: self
                    .agent
                    .model
                    .clone()
                    .or_else(|| Some(self.agent.agent.0.clone())),
            })
        })
    }
}

/// Resolves the standalone L3 runner from CLI overrides, environment variables, and `$UT_HOME/secrets.env`.
pub fn resolve_standalone_runner(
    overrides: &L3BackendOverrides,
    secrets_path: Option<&Path>,
) -> Result<Box<dyn L3Runner>, String> {
    let secrets = match secrets_path {
        Some(path) => Secrets::load(path).map_err(|e| format!("loading secrets.env: {e}"))?,
        None => Secrets::default(),
    };
    resolve_standalone_runner_with(overrides, |key| std::env::var(key).ok(), &secrets)
}

fn resolve_standalone_runner_with<F>(
    overrides: &L3BackendOverrides,
    env_lookup: F,
    secrets: &Secrets,
) -> Result<Box<dyn L3Runner>, String>
where
    F: Fn(&str) -> Option<String>,
{
    let non_empty =
        |opt: Option<String>| opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let cli_cmd = non_empty(overrides.l3_cmd.clone());
    let cli_api_base = non_empty(overrides.api_base.clone());
    let cli_model = non_empty(overrides.model.clone());

    if cli_cmd.is_some() && (cli_api_base.is_some() || cli_model.is_some()) {
        return Err(
            "conflicting L3 backend options: cannot combine --l3-cmd with --l3-api-base/--l3-model"
                .into(),
        );
    }

    let lookup_plain = |keys: &[&str]| -> Option<String> {
        for key in keys {
            if let Some(val) = non_empty(env_lookup(key)) {
                return Some(val);
            }
            if let Some(sec) = secrets.get(key) {
                let v = sec.expose().trim();
                if !v.is_empty() {
                    return Some(v.to_owned());
                }
            }
        }
        None
    };

    let lookup_secret = |keys: &[&str]| -> Option<SecretString> {
        for key in keys {
            if let Some(val) = non_empty(env_lookup(key)) {
                return Some(SecretString::new(val));
            }
            if let Some(sec) = secrets.get(key)
                && !sec.expose().trim().is_empty()
            {
                return Some(sec.clone());
            }
        }
        None
    };

    // Priority:
    // 1. Explicit CLI --l3-cmd -> Mode B
    if let Some(cmd) = cli_cmd {
        return Ok(Box::new(CommandL3Runner::new(cmd)?));
    }

    // 2. Explicit CLI --l3-api-base / --l3-model -> Mode A
    let env_api_base = lookup_plain(&["UT_KB_L3_API_BASE", "OPENAI_BASE_URL"]);
    let env_model = lookup_plain(&["UT_KB_L3_MODEL", "OPENAI_MODEL"]);
    let env_api_key = lookup_secret(&["UT_KB_L3_API_KEY", "OPENAI_API_KEY"]);
    if cli_api_base.is_some() || cli_model.is_some() {
        let base = cli_api_base.or(env_api_base).ok_or_else(|| {
            "L3 HTTP backend requires --l3-api-base or UT_KB_L3_API_BASE (or OPENAI_BASE_URL)"
                .to_owned()
        })?;
        let model = cli_model.or(env_model).ok_or_else(|| {
            "L3 HTTP backend requires --l3-model or UT_KB_L3_MODEL (or OPENAI_MODEL)".to_owned()
        })?;
        return Ok(Box::new(OpenAiCompatRunner::new(
            &base,
            env_api_key,
            model,
            DEFAULT_L3_MAX_RETRIES,
            Duration::from_secs(1),
        )?));
    }

    // 3. Configured UT_KB_L3_CMD -> Mode B
    if let Some(cmd) = lookup_plain(&["UT_KB_L3_CMD"]) {
        return Ok(Box::new(CommandL3Runner::new(cmd)?));
    }

    // 4. Configured UT_KB_L3_API_BASE / OPENAI_BASE_URL -> Mode A
    if let Some(base) = env_api_base {
        let model = env_model.ok_or_else(|| {
            "L3 HTTP backend is configured via API base URL, but model is missing: set --l3-model or UT_KB_L3_MODEL (or OPENAI_MODEL)".to_owned()
        })?;
        return Ok(Box::new(OpenAiCompatRunner::new(
            &base,
            env_api_key,
            model,
            DEFAULT_L3_MAX_RETRIES,
            Duration::from_secs(1),
        )?));
    }

    Err(
        "no L3 backend configured: pass --l3-cmd <cmd> (or set UT_KB_L3_CMD) for command callback mode, \
         or configure UT_KB_L3_API_BASE + UT_KB_L3_MODEL (+ optional UT_KB_L3_API_KEY in env or secrets.env) \
         for OpenAI-compatible HTTP mode (use --dry-run to inspect packs without calling a model)"
            .into(),
    )
}

/// Runs standalone L3 extraction (or `--dry-run` planning) with strict WAL lock separation.
///
/// Phase 1 opens a short-lived `ReadPool` to build dirty packs, then drops it before Phase 2.
/// Phase 2 invokes `runner` completely outside any SQLite connection.
/// Phase 3 opens `Store` for a short atomic `apply_l3_extraction` transaction per succeeded pack.
pub async fn run_l3_standalone(
    kb_db: &Path,
    runner: Option<&dyn L3Runner>,
    opts: &L3RunOptions,
) -> Result<L3RunReport, String> {
    if !kb_db.is_file() {
        return Err(format!("KB database not found: {}", kb_db.display()));
    }
    if !opts.dry_run && runner.is_none() {
        return Err("L3 runner is required unless --dry-run is set".into());
    }

    // Phase 1: short read-only pack planning; ReadPool is dropped inside spawn_blocking.
    let kb_path = kb_db.to_path_buf();
    let pack_opts = opts.pack_opts.clone();
    let all_packs = tokio::task::spawn_blocking(move || {
        let pool = ReadPool::open(&kb_path)?;
        build_l3_packs(&pool, &pack_opts)
    })
    .await
    .map_err(|e| format!("l3 pack build join: {e}"))?
    .map_err(|e| format!("l3 pack build: {e}"))?;

    let packs_available = all_packs.len();
    let selected: Vec<L3Pack> = all_packs.into_iter().take(opts.max_packs).collect();

    let previews: Vec<L3PackPreview> = selected
        .iter()
        .map(|pack| L3PackPreview {
            pack_key: pack.pack_key.clone(),
            label: pack.label.clone(),
            domain: pack.domain.clone(),
            content_fp: pack.content_fp.clone(),
            artifacts: pack.artifacts.len(),
            prompt_chars: pack.prompt.chars().count(),
            est_tokens: usize::try_from(estimate_tokens(&pack.prompt).max(0)).unwrap_or(0),
        })
        .collect();

    let mut report = L3RunReport {
        kb_db: kb_db.display().to_string(),
        dry_run: opts.dry_run,
        backend: if opts.dry_run {
            "dry-run".into()
        } else {
            runner
                .map(L3Runner::backend_name)
                .unwrap_or("none")
                .to_owned()
        },
        model: if opts.dry_run {
            None
        } else {
            runner.and_then(|r| r.model_hint().map(str::to_owned))
        },
        packs_available,
        packs_planned: previews.len(),
        artifacts_planned: previews.iter().map(|p| p.artifacts).sum(),
        prompt_chars_planned: previews.iter().map(|p| p.prompt_chars).sum(),
        est_tokens_planned: previews.iter().map(|p| p.est_tokens).sum(),
        packs: previews,
        ..Default::default()
    };

    if opts.dry_run || selected.is_empty() {
        return Ok(report);
    }

    let runner = runner.expect("checked non-None above");
    for pack in selected {
        report.packs_attempted += 1;

        // Phase 2: lock-free external model / command invocation.
        let run_out = match runner.run(&pack, opts.timeout).await {
            Ok(out) => out,
            Err(err) => {
                report.errors.push(L3PackError {
                    pack_key: pack.pack_key.clone(),
                    stage: "invoke".into(),
                    error: err,
                });
                continue;
            }
        };

        let mut payload = match parse_l3_json(&run_out.raw_output) {
            Ok(p) => p,
            Err(err) => {
                report.errors.push(L3PackError {
                    pack_key: pack.pack_key.clone(),
                    stage: "parse".into(),
                    error: err.to_string(),
                });
                continue;
            }
        };
        payload.pack_key = pack.pack_key.clone();
        payload.content_fp = Some(pack.content_fp.clone());
        payload.artifact_count = Some(pack.artifacts.len() as u64);
        if payload
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            payload.model = run_out
                .model
                .clone()
                .or_else(|| runner.model_hint().map(str::to_owned));
        }

        // Phase 3: short atomic write transaction with strict evidence grounding.
        let kb_path = kb_db.to_path_buf();
        let applied: L3ApplyReport = match tokio::task::spawn_blocking(move || {
            let store = Store::open(&kb_path)?;
            apply_l3_extraction(&store, &payload)
        })
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                report.errors.push(L3PackError {
                    pack_key: pack.pack_key.clone(),
                    stage: "apply".into(),
                    error: err.to_string(),
                });
                continue;
            }
            Err(err) => {
                report.errors.push(L3PackError {
                    pack_key: pack.pack_key.clone(),
                    stage: "apply".into(),
                    error: format!("apply join error: {err}"),
                });
                continue;
            }
        };

        report.packs_succeeded += 1;
        report.entities_added += applied.entities_created;
        report.entities_updated += applied.entities_updated;
        report.relations_added += applied.relations_written;
        report.merges += applied.merges_applied;
        report.rejected_ungrounded += applied.rejected_ungrounded;
        report.rejected_invalid += applied.rejected_invalid;
        report.skipped_noise += applied.skipped_noise;
    }

    Ok(report)
}

pub fn parse_kb_l3_secs(raw: Option<&str>) -> Option<Duration> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(val) = trimmed else {
        return Some(Duration::from_secs(DEFAULT_KB_L3_SECS));
    };
    match val.parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(Duration::from_secs(secs)),
        Err(_) => {
            tracing::warn!(
                value = val,
                default_secs = DEFAULT_KB_L3_SECS,
                "UT_KB_L3_SECS is invalid; falling back to default"
            );
            Some(Duration::from_secs(DEFAULT_KB_L3_SECS))
        }
    }
}

fn resolve_l3_agent(roles: &RolesHandle) -> AgentSpec {
    let snapshot = roles.current();
    let role = snapshot.resolve(RoleName::Triage);
    let agent = match &role.agent {
        AgentChoice::Fixed(a) => a.clone(),
        AgentChoice::OtherThanProducer(o) => o
            .other_than_producer
            .first()
            .cloned()
            .unwrap_or_else(|| "agy".into()),
    };
    AgentSpec {
        agent,
        model: role.model.clone(),
        thinking: None,
    }
}

/// Runs one bounded L3 incremental extraction tick against `kb_db` using `port`.
pub async fn run_l3_tick(
    kb_db: &Path,
    port: &dyn OneShotPort,
    agent: &AgentSpec,
    max_packs: usize,
    timeout: Duration,
) -> Result<L3TickSummary, String> {
    if !kb_db.is_file() || max_packs == 0 {
        return Ok(L3TickSummary::default());
    }
    let runner = OneShotL3Runner {
        port,
        agent: agent.clone(),
    };
    let opts = L3RunOptions {
        pack_opts: PackBuildOptions::default(),
        max_packs,
        timeout,
        dry_run: false,
    };
    let report = run_l3_standalone(kb_db, Some(&runner), &opts).await?;
    for err in &report.errors {
        tracing::warn!(
            pack_key = %err.pack_key,
            stage = %err.stage,
            error = %err.error,
            "L3 background pack failed; will retry next tick"
        );
    }
    Ok(L3TickSummary {
        packs_attempted: report.packs_attempted,
        packs_succeeded: report.packs_succeeded,
        entities_created: report.entities_added,
        relations_written: report.relations_added,
        merges_applied: report.merges,
        rejected_ungrounded: report.rejected_ungrounded,
    })
}

/// Spawns the idle-aware background L3 ontology refresher.
pub fn spawn_kb_l3_loop(
    hub_store: HubStore,
    kb_db: PathBuf,
    port: Arc<dyn OneShotPort>,
    roles: RolesHandle,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if *shutdown.borrow() {
            return;
        }
        tokio::select! {
            () = tokio::time::sleep(KB_L3_INITIAL_DELAY) => {}
            _ = shutdown.changed() => return,
        }
        loop {
            if *shutdown.borrow() {
                break;
            }
            let busy = hub_store
                .read(|conn| {
                    let cnt: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running')",
                        [],
                        |r| r.get(0),
                    )?;
                    Ok::<_, crate::store::StoreError>(cnt > 0)
                })
                .await
                .unwrap_or(true);
            if !busy && kb_db.is_file() {
                let agent = resolve_l3_agent(&roles);
                match run_l3_tick(
                    &kb_db,
                    port.as_ref(),
                    &agent,
                    KB_L3_PACKS_PER_TICK,
                    KB_L3_CALL_TIMEOUT,
                )
                .await
                {
                    Ok(sum) if sum.packs_attempted > 0 => {
                        tracing::info!(
                            attempted = sum.packs_attempted,
                            succeeded = sum.packs_succeeded,
                            entities_created = sum.entities_created,
                            relations_written = sum.relations_written,
                            merges_applied = sum.merges_applied,
                            rejected_ungrounded = sum.rejected_ungrounded,
                            "background KB L3 ontology tick complete"
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "background KB L3 ontology tick failed");
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                _ = shutdown.changed() => break,
            }
        }
    })
}

fn normalize_chat_completions_url(api_base: &str) -> Result<String, String> {
    let trimmed = api_base.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("L3 API base URL cannot be empty".into());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| format!("invalid L3 API base URL `{trimmed}`: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "L3 API base URL must use http or https scheme (got `{}`)",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none() {
        return Err(format!("L3 API base URL `{trimmed}` is missing host"));
    }
    if trimmed.ends_with("/chat/completions") {
        Ok(trimmed.to_owned())
    } else if trimmed.ends_with("/v1") {
        Ok(format!("{trimmed}/chat/completions"))
    } else {
        Ok(format!("{trimmed}/v1/chat/completions"))
    }
}

fn parse_openai_chat_content(body: &str) -> Result<(String, Option<String>), String> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| format!("OpenAI-compatible response is not valid JSON: {e}"))?;
    let model = value
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let content_val = value
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .ok_or_else(|| {
            format!(
                "OpenAI-compatible response missing choices[0].message.content: {}",
                truncate_snippet(body, MAX_ERROR_SNIPPET_CHARS)
            )
        })?;

    let content = match content_val {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => {
            return Err(
                "OpenAI-compatible choices[0].message.content has unsupported JSON type".into(),
            );
        }
    };
    if content.trim().is_empty() {
        return Err("OpenAI-compatible response returned empty choices[0].message.content".into());
    }
    Ok((content, model))
}

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 429 | 500 | 502 | 503 | 504)
}

async fn sleep_backoff(base: Duration, attempt: u32, deadline: Instant) {
    let shift = attempt.min(4);
    let delay = base.saturating_mul(1u32 << shift);
    if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        tokio::time::sleep(delay.min(remaining)).await;
    }
}

fn shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(command);
        cmd
    }
}

async fn read_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if out.len() < limit {
            let take = (limit - out.len()).min(n);
            out.extend_from_slice(&buf[..take]);
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }
    Ok((out, truncated))
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut iter = collapsed.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::node::OneShotReply;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct FakeL3Port {
        response: String,
    }

    impl OneShotPort for FakeL3Port {
        fn one_shot(
            &self,
            _agent: AgentSpec,
            _prompt: String,
            _timeout: Duration,
        ) -> BoxFut<'_, Result<OneShotReply, String>> {
            let out = self.response.clone();
            Box::pin(async move {
                Ok(OneShotReply {
                    output: out,
                    node: ut_protocol::api::types::DeviceId::from("node-fake-1"),
                    native_tools_open: false,
                    cost_usd: None,
                })
            })
        }
    }

    fn seed_alpha_kb(dir: &TempDir) -> PathBuf {
        let kb_db = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&kb_db).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:alpha','project','work:alpha','Alpha Project','Pilot','[]','2026-12-01');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                       ('art:doc:1','feishu_doc','online','work:alpha','ent:proj:alpha','m','feishu://1','Alpha Risk Memo','Summary',1765000000,'public_work','canonical','sha-alpha');
                     INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       ('art:doc:1','work:alpha','ent:proj:alpha',0,'Risk','Annex 4 acceptance deadline is blocked by pending security audit sign-off from Legal.',30);",
                )?;
                Ok(())
            })
            .unwrap();
        kb_db
    }

    fn sample_alpha_l3_json() -> &'static str {
        r#"```json
{
  "pack_key": "pack:ent:proj:alpha",
  "entities": [
    {
      "id": "ent:deliverable:annex-4",
      "kind": "deliverable",
      "name": "Annex 4 Acceptance",
      "summary": "Acceptance milestone",
      "aliases": [],
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "Annex 4 acceptance deadline"
    },
    {
      "id": "ent:tension:security-audit-signoff",
      "kind": "tension",
      "name": "Pending Security Audit Sign-off",
      "summary": "Legal sign-off blocks acceptance",
      "aliases": [],
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "blocked by pending security audit sign-off from Legal"
    }
  ],
  "relations": [
    {
      "src": "ent:tension:security-audit-signoff",
      "dst": "ent:deliverable:annex-4",
      "rel": "blocks",
      "role": null,
      "status": "open",
      "note": "Legal sign-off required",
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "Annex 4 acceptance deadline is blocked by pending security audit sign-off"
    },
    {
      "src": "ent:tension:security-audit-signoff",
      "dst": "ent:proj:alpha",
      "rel": "affects",
      "role": null,
      "status": null,
      "note": "hallucinated quote must be rejected",
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "totally fabricated quote not present anywhere in source"
    }
  ],
  "merges": []
}
```"#
    }

    async fn spawn_mock_http_server(
        responses: Vec<(u16, String)>,
    ) -> (
        String,
        Arc<AtomicUsize>,
        Arc<tokio::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let recorded = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let hits_bg = Arc::clone(&hits);
        let rec_bg = Arc::clone(&recorded);
        let handle = tokio::spawn(async move {
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                while let Ok(n) = stream.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&chunk[..n]);
                    if expected_total.is_none()
                        && let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&req_buf[..pos]);
                        let content_len = headers
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                if k.eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        expected_total = Some(pos + 4 + content_len);
                    }
                    if let Some(total) = expected_total
                        && req_buf.len() >= total
                    {
                        break;
                    }
                }
                rec_bg
                    .lock()
                    .await
                    .push(String::from_utf8_lossy(&req_buf).into_owned());

                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    429 => "Too Many Requests",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let reply = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (format!("http://{addr}"), hits, recorded, handle)
    }

    #[tokio::test]
    async fn l3_tick_extracts_grounded_relations_and_skips_when_already_done() {
        let dir = TempDir::new().unwrap();
        let kb_db = seed_alpha_kb(&dir);

        let fake = FakeL3Port {
            response: sample_alpha_l3_json().into(),
        };
        let agent = AgentSpec {
            agent: "agy".into(),
            model: Some("test-model".into()),
            thinking: None,
        };
        let first = run_l3_tick(&kb_db, &fake, &agent, 2, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(first.packs_attempted, 1);
        assert_eq!(first.packs_succeeded, 1);
        assert_eq!(first.entities_created, 2);
        assert_eq!(first.relations_written, 1);
        assert_eq!(first.rejected_ungrounded, 1);

        // Second run skips the unchanged pack completely.
        let second = run_l3_tick(&kb_db, &fake, &agent, 2, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(second.packs_attempted, 0);
    }

    #[test]
    fn normalize_chat_completions_url_variants() {
        assert_eq!(
            normalize_chat_completions_url("http://127.0.0.1:4000").unwrap(),
            "http://127.0.0.1:4000/v1/chat/completions"
        );
        assert_eq!(
            normalize_chat_completions_url("https://api.openai.com/v1/").unwrap(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_chat_completions_url("https://gw.example.com/proxy/v1/chat/completions")
                .unwrap(),
            "https://gw.example.com/proxy/v1/chat/completions"
        );
        assert!(normalize_chat_completions_url("ftp://example.com").is_err());
        assert!(normalize_chat_completions_url("   ").is_err());
    }

    #[test]
    fn parse_openai_chat_content_supports_string_and_parts_and_rejects_empty() {
        let body = serde_json::json!({
            "model": "gemini-2.5-flash",
            "choices": [{
                "message": { "role": "assistant", "content": "{\"pack_key\":\"p\"}" }
            }]
        })
        .to_string();
        let (content, model) = parse_openai_chat_content(&body).unwrap();
        assert_eq!(content, "{\"pack_key\":\"p\"}");
        assert_eq!(model.as_deref(), Some("gemini-2.5-flash"));

        let parts_body = serde_json::json!({
            "choices": [{
                "message": {
                    "content": [
                        { "type": "text", "text": "{\"pack_key\":" },
                        { "type": "text", "text": "\"p2\"}" }
                    ]
                }
            }]
        })
        .to_string();
        let (parts_content, _) = parse_openai_chat_content(&parts_body).unwrap();
        assert!(parts_content.contains("\"p2\""));

        assert!(parse_openai_chat_content("{}").is_err());
        assert!(parse_openai_chat_content("not json").is_err());
    }

    #[tokio::test]
    async fn openai_compat_runner_retries_transient_503_and_applies_extraction() {
        let dir = TempDir::new().unwrap();
        let kb_db = seed_alpha_kb(&dir);

        let ok_body = serde_json::json!({
            "id": "chatcmpl-1",
            "model": "litellm/gemini-flash",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": sample_alpha_l3_json()
                }
            }]
        })
        .to_string();

        let (base_url, hits, recorded, server) = spawn_mock_http_server(vec![
            (503, r#"{"error":"upstream overloaded"}"#.into()),
            (200, ok_body),
        ])
        .await;

        let runner = OpenAiCompatRunner::new(
            &base_url,
            Some(SecretString::new("sk-test-secret-999")),
            "gemini-flash".into(),
            2,
            Duration::from_millis(10),
        )
        .unwrap();

        let report = run_l3_standalone(&kb_db, Some(&runner), &L3RunOptions::default())
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(report.backend, "openai_compat");
        assert_eq!(report.packs_planned, 1);
        assert_eq!(report.packs_succeeded, 1);
        assert_eq!(report.entities_added, 2);
        assert_eq!(report.relations_added, 1);
        assert_eq!(report.rejected_ungrounded, 1);
        assert!(report.errors.is_empty());

        let reqs = recorded.lock().await;
        assert!(reqs[0].starts_with("POST /v1/chat/completions HTTP/1.1"));
        assert!(
            reqs[0]
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-test-secret-999")
        );
    }

    #[tokio::test]
    async fn openai_compat_runner_fails_fast_on_401_and_redacts_api_key() {
        let dir = TempDir::new().unwrap();
        let kb_db = seed_alpha_kb(&dir);
        let secret = "sk-must-not-leak-123456";

        let (base_url, hits, _, server) = spawn_mock_http_server(vec![(
            401,
            format!(r#"{{"error":"invalid api key {secret}"}}"#),
        )])
        .await;

        let runner = OpenAiCompatRunner::new(
            &base_url,
            Some(SecretString::new(secret)),
            "gemini-flash".into(),
            2,
            Duration::from_millis(10),
        )
        .unwrap();

        let report = run_l3_standalone(&kb_db, Some(&runner), &L3RunOptions::default())
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(hits.load(Ordering::SeqCst), 1, "401 must not retry");
        assert_eq!(report.packs_succeeded, 0);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].stage, "invoke");
        assert!(report.errors[0].error.contains("401"));
        assert!(
            !report.errors[0].error.contains(secret),
            "API key leaked into error: {}",
            report.errors[0].error
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_runner_times_out_and_preserves_db_state() {
        let dir = TempDir::new().unwrap();
        let kb_db = seed_alpha_kb(&dir);

        let runner = CommandL3Runner::new("sleep 5".into()).unwrap();
        let opts = L3RunOptions {
            timeout: Duration::from_millis(150),
            ..Default::default()
        };
        let report = run_l3_standalone(&kb_db, Some(&runner), &opts)
            .await
            .unwrap();
        assert_eq!(report.packs_attempted, 1);
        assert_eq!(report.packs_succeeded, 0);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].error.contains("timed out"));

        // Ensure DB still has 0 completed runs and remains queryable.
        let pool = ReadPool::open(&kb_db).unwrap();
        let stats = ut_kb::ontology_stats(&pool).unwrap();
        assert_eq!(stats.l3_packs_completed, 0);
    }

    #[test]
    fn resolve_runner_respects_precedence_secrets_and_conflicts() {
        let secrets = Secrets::from_pairs(&[
            ("UT_KB_L3_API_BASE", "https://litellm.local/v1"),
            ("UT_KB_L3_API_KEY", "sk-from-secrets"),
            ("UT_KB_L3_MODEL", "gemini-2.5-flash"),
        ]);

        // Falls back to secrets.env HTTP config when no CLI/env provided.
        let runner =
            resolve_standalone_runner_with(&L3BackendOverrides::default(), |_| None, &secrets)
                .unwrap();
        assert_eq!(runner.backend_name(), "openai_compat");
        assert_eq!(runner.model_hint(), Some("gemini-2.5-flash"));

        // Env UT_KB_L3_CMD takes precedence over secrets HTTP config.
        let cmd_runner = resolve_standalone_runner_with(
            &L3BackendOverrides::default(),
            |k| (k == "UT_KB_L3_CMD").then(|| "cat".into()),
            &secrets,
        )
        .unwrap();
        assert_eq!(cmd_runner.backend_name(), "command");

        // Conflicting CLI flags are rejected.
        let err = resolve_standalone_runner_with(
            &L3BackendOverrides {
                l3_cmd: Some("cat".into()),
                api_base: Some("http://127.0.0.1:4000".into()),
                model: None,
            },
            |_| None,
            &Secrets::default(),
        )
        .err()
        .unwrap();
        assert!(err.contains("conflicting"));

        // Nothing configured yields clear actionable error.
        let missing = resolve_standalone_runner_with(
            &L3BackendOverrides::default(),
            |_| None,
            &Secrets::default(),
        )
        .err()
        .unwrap();
        assert!(missing.contains("UT_KB_L3_CMD") && missing.contains("UT_KB_L3_API_BASE"));
    }
}
