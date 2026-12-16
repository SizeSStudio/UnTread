//! One-shot light role calls (12 §2.3, §3.1, D22).
//!
//! Light roles (`triage`, `draft`, `commit_check`, `lens_read`, `dream`, `title`) run one prompt
//! against a single agent in an empty temporary directory with zero MCP servers and only the
//! explicitly supplied data blobs.
//! - `claude-agent-acp` (default): genuinely disables native tools, MCP, and `settingSources: []`.
//! - `agy` / `pi` / `generic` (D22): cannot disable native tools over ACP, so they run with native
//!   tools active (not refused), emit a structured audit line, and set `native_tools_unrestricted = true`.

use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;
use ut_protocol::api::types::BlobRef;
use ut_protocol::node::{CommandOutcome, OneShot};

use crate::acp::AcpError;
use crate::acp::patch::{AgentPatch, WidestMode};
use crate::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use crate::redact::Redactor;

/// Default timeout for a one-shot light role call.
pub const DEFAULT_ONESHOT_TIMEOUT: Duration = Duration::from_secs(120);

/// Result of a single one-shot execution.
#[derive(Debug, Clone)]
pub struct OneShotResult {
    pub call_id: String,
    pub output: String,
    pub cost_usd: Option<f64>,
    pub permission_attempts: usize,
    /// D22: `true` when the agent ran with native tools enabled (`agy` / `pi` / `generic`).
    pub native_tools_unrestricted: bool,
}

impl OneShotResult {
    pub fn into_outcome(self) -> CommandOutcome {
        CommandOutcome::OneShot {
            call_id: self.call_id,
            output: self.output,
            cost_usd: self.cost_usd,
            native_tools_unrestricted: self.native_tools_unrestricted,
        }
    }
}

/// Run a single light-role call in an empty temporary `cwd` with zero MCP servers (D22).
///
/// - `claude-agent-acp`: genuinely disables native tools (`tools: []`, `strictMcpConfig: true`,
///   `settingSources: []`, `mode=default`, `PermissionPolicy::Reject`); mode-switch failure is fatal.
/// - `agy` / `pi` / `generic`: runs with native tools active per D22, emits an audit log line,
///   and returns `native_tools_unrestricted = true`.
pub async fn run_oneshot(
    patch: &AgentPatch,
    req: &OneShot,
    data_blobs: &[(BlobRef, Vec<u8>)],
    timeout: Duration,
    redactor: &Redactor,
) -> Result<OneShotResult, AcpError> {
    let prepared = patch.for_one_shot();
    let unrestricted = prepared.native_tools_unrestricted;
    let oneshot_patch = prepared.patch;
    let mode_spec = oneshot_patch.one_shot_mode();
    if !unrestricted && mode_spec == WidestMode::None {
        return Err(AcpError::new(
            None,
            format!(
                "agent {} does not expose a strict permission mode for one-shot roles",
                oneshot_patch.kind.canonical_id()
            ),
            None,
        ));
    }

    if unrestricted {
        tracing::info!(
            target: "ut_node::audit",
            agent = oneshot_patch.kind.canonical_id(),
            role = ?req.role,
            call_id = %req.call_id,
            native_tools_unrestricted = true,
            "audit=oneshot_unrestricted_tools agent={} role={:?} call_id={} native_tools_unrestricted=true",
            oneshot_patch.kind.canonical_id(),
            req.role,
            req.call_id
        );
    }

    let empty_dir = TempDir::new()
        .map_err(|e| AcpError::transport(format!("create empty oneshot dir: {e}")))?;

    let mut lane = Lane::connect(oneshot_patch, empty_dir.path()).await?;

    let persona = build_oneshot_persona(req.output_schema.as_ref(), unrestricted);
    let spec = SessionSpec {
        cwd: empty_dir.path().to_path_buf(),
        // Light roles never receive MCP tools (README「ut-project.yaml 要点」).
        mcp_servers: vec![],
        persona: Some(persona),
    };
    let setup = async {
        lane.new_session(&spec).await?;
        if !unrestricted {
            lane.apply_mode_spec(&mode_spec).await?;
        } else if mode_spec != WidestMode::None {
            let _ = lane.apply_mode_spec(&mode_spec).await;
        }
        if let Some(model) = req.agent.model.as_deref() {
            lane.apply_model(Some(model)).await?;
        }
        lane.apply_thinking(req.agent.thinking.as_deref()).await?;
        Ok::<(), AcpError>(())
    }
    .await;
    if let Err(err) = setup {
        lane.shutdown().await;
        drop(empty_dir);
        return Err(err);
    }

    let full_prompt = assemble_oneshot_prompt(&req.prompt, data_blobs, req.output_schema.as_ref());
    let policy = SharedPermissionPolicy::new(if unrestricted {
        PermissionPolicy::AutoAllowAlways
    } else {
        PermissionPolicy::Reject
    });
    let outcome = lane
        .prompt_streamed(
            vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                agent_client_protocol::v1::schema::TextContent::new(full_prompt),
            )],
            &policy,
            timeout,
            None,
            redactor,
        )
        .await;

    lane.shutdown().await;
    // Drop TempDir explicitly after child exit.
    drop(empty_dir);

    if let Some(err) = outcome.error {
        return Err(err);
    }

    let cost_usd = outcome.usage.as_ref().and_then(|u| {
        u.pointer("/cost/amount")
            .or_else(|| u.get("costUsd"))
            .and_then(Value::as_f64)
    });

    let raw_output = redactor.redact(outcome.text.trim());
    let output = if req.output_schema.is_some() {
        extract_valid_json(&raw_output)?
    } else {
        raw_output
    };

    Ok(OneShotResult {
        call_id: req.call_id.clone(),
        output,
        cost_usd,
        permission_attempts: outcome.permissions.len(),
        native_tools_unrestricted: unrestricted,
    })
}

fn build_oneshot_persona(output_schema: Option<&Value>, unrestricted: bool) -> String {
    let mut s = if unrestricted {
        String::from(
            "You are running a one-shot UnTread light task. \
             Do NOT invoke tools, read local files, run shell commands, or fetch network URLs. \
             Answer strictly using the data provided in the user prompt.",
        )
    } else {
        String::from(
            "You are running a one-shot UnTread light task. \
             Native tools, shell execution, filesystem reads/writes, and network fetches are DISABLED. \
             Answer strictly using the data provided in the user prompt.",
        )
    };
    if output_schema.is_some() {
        s.push_str(
            " Return ONLY valid JSON matching the requested JSON Schema with no extra prose.",
        );
    }
    s
}

fn assemble_oneshot_prompt(
    prompt: &str,
    data_blobs: &[(BlobRef, Vec<u8>)],
    output_schema: Option<&Value>,
) -> String {
    let mut out = String::new();
    out.push_str(prompt);
    if !data_blobs.is_empty() {
        out.push_str("\n\n--- PROVIDED DATA ---\n");
        for (blob_ref, bytes) in data_blobs {
            out.push_str(&format!("\n[blob: {blob_ref}]\n"));
            match std::str::from_utf8(bytes) {
                Ok(text) => out.push_str(text),
                Err(_) => out.push_str(&format!("<binary data: {} bytes>", bytes.len())),
            }
            out.push('\n');
        }
    }
    if let Some(schema) = output_schema {
        out.push_str("\n\n--- REQUIRED JSON SCHEMA ---\n");
        out.push_str(&schema.to_string());
    }
    out
}

/// Extract and validate JSON output (handling optional ```json fenced blocks).
fn extract_valid_json(raw: &str) -> Result<String, AcpError> {
    let trimmed = raw.trim();
    let candidate = if let Some(inner) = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.strip_suffix("```"))
    {
        inner.trim()
    } else {
        trimmed
    };
    let parsed: Value = serde_json::from_str(candidate).map_err(|e| {
        AcpError::new(
            None,
            format!("one-shot output did not match JSON schema requirement: {e}"),
            None,
        )
    })?;
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extract_valid_json_strips_fences_and_rejects_prose() {
        assert_eq!(
            extract_valid_json("```json\n{\"action\":\"ignore\"}\n```").unwrap(),
            "{\"action\":\"ignore\"}"
        );
        assert_eq!(
            extract_valid_json("{\"ok\":true}").unwrap(),
            "{\"ok\":true}"
        );
        assert!(extract_valid_json("not json").is_err());
    }

    #[test]
    fn assemble_prompt_includes_only_explicit_data_and_schema() {
        let p = assemble_oneshot_prompt(
            "classify this",
            &[(BlobRef("blob:abc".into()), b"hello world".to_vec())],
            Some(&json!({"type": "object"})),
        );
        assert!(p.contains("classify this"));
        assert!(p.contains("[blob: blob:abc]"));
        assert!(p.contains("hello world"));
        assert!(p.contains("REQUIRED JSON SCHEMA"));
    }
}
