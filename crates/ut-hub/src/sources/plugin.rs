//! Generic read-only source plugins: a command that prints one JSON object per line.
//!
//! The child gets `PATH`/`HOME`/`LANG`, the plugin's own `env`, and `UT_HOME`, `UT_SOURCE_ID`,
//! `UT_SOURCE_CURSOR` (the last `cursor` it printed). Nothing else from the hub. A line:
//!
//! ```json
//! {"id":"T-1","title":"Crane 3 inspection","kind":"ticket","summary":"…","body":"…","url":"https://…",
//!  "ts":"2026-12-01T08:00:00Z","project_hint":"PRJ-9001","category":"progress",
//!  "emit_project_event":true,"cursor":"opaque"}
//! ```
//!
//! Only `id` and `title` are required. A run that exits non-zero or times out writes nothing and keeps
//! the old cursor; malformed lines are skipped and counted. Items land as `plugin:<plugin id>:<id>`.

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use ut_kb::model::Sensitivity;

use super::exec::{CmdError, CmdSpec, run as run_cmd};
use super::kb_writer::SourceItem;
use super::{
    ExternalPluginConfig, SourceStatus, SourcesContext, SyncLine, clean_error_with,
    plugin_cursor_key, plugin_status_key,
};
use crate::kb::timeline::parse_ts;
use crate::redact::Redactor;

pub const MAX_ITEMS: usize = 500;
pub const MAX_STDOUT: usize = 8 * 1024 * 1024;
const MAX_ID_CHARS: usize = 256;
const MAX_CURSOR_CHARS: usize = 4096;

#[derive(Debug, Deserialize)]
struct Line {
    id: Value,
    title: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    ts: Option<Value>,
    #[serde(default)]
    project_hint: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    emit_project_event: Option<bool>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    sensitivity: Option<String>,
    #[serde(default)]
    is_private: Option<bool>,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    chat_type: Option<String>,
    #[serde(default)]
    sender_id: Option<String>,
    #[serde(default)]
    sender_name: Option<String>,
    #[serde(default)]
    message_id: Option<String>,
    #[serde(default)]
    sink_text: Option<String>,
    #[serde(default)]
    emit_sink_event: Option<bool>,
    /// Optional structured staffing snapshot payload (processed only when `kind == "staffing_snapshot"`
    /// in `work` domain; fail-closed on invalid schema).
    #[serde(default)]
    staffing_payload: Option<Value>,
}

fn parse_sensitivity(raw: Option<&str>) -> Option<Sensitivity> {
    let s = raw?.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    match s.as_str() {
        "private_self" => Some(Sensitivity::PrivateSelf),
        "standard" => Some(Sensitivity::Standard),
        "public_work" => Some(Sensitivity::PublicWork),
        // Fail closed on unrecognized non-empty sensitivity labels.
        _ => Some(Sensitivity::PrivateSelf),
    }
}

fn line_requests_personal_isolation(is_private: Option<bool>, domain: Option<&str>) -> bool {
    if is_private == Some(true) {
        return true;
    }
    domain.is_some_and(|d| {
        let low = d.trim().to_ascii_lowercase();
        low == "personal" || low.starts_with("personal:") || low == "study:personal"
    })
}

fn is_wechat_private_or_dm(
    kind: &str,
    chat_type: Option<&str>,
    sensitivity: Option<Sensitivity>,
) -> bool {
    let kind_low = kind.trim().to_ascii_lowercase();
    if kind_low == "wechat_dm" {
        return true;
    }
    if !kind_low.starts_with("wechat") {
        return false;
    }
    if sensitivity == Some(Sensitivity::PrivateSelf) {
        return true;
    }
    chat_type.is_some_and(|t| {
        matches!(
            t.trim().to_ascii_lowercase().as_str(),
            "p2p" | "dm" | "private"
        )
    })
}

fn non_empty_trimmed(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// What a plugin's stdout said.
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    pub items: Vec<SourceItem>,
    pub staffing_snapshots: Vec<Value>,
    pub cursor: Option<String>,
    pub skipped: u64,
    /// 1-based numbers of the first few malformed lines (never their content).
    pub bad_lines: Vec<usize>,
    /// More than [`MAX_ITEMS`] items: the rest were dropped.
    pub capped: bool,
}

fn kind_ok(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 40
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Parses NDJSON from plugin `plugin_id`; `domain` comes from the config, never from a line.
pub fn parse_output(plugin: &ExternalPluginConfig, stdout: &str) -> Parsed {
    let mut out = Parsed::default();
    for (n, raw) in stdout.lines().enumerate() {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let line = match serde_json::from_str::<Line>(raw) {
            Ok(l) => l,
            Err(_) => {
                out.skipped += 1;
                if out.bad_lines.len() < 5 {
                    out.bad_lines.push(n + 1);
                }
                continue;
            }
        };
        let id = match &line.id {
            Value::String(s) => s.trim().to_owned(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if id.is_empty() || id.chars().count() > MAX_ID_CHARS || line.title.trim().is_empty() {
            out.skipped += 1;
            if out.bad_lines.len() < 5 {
                out.bad_lines.push(n + 1);
            }
            continue;
        }
        if let Some(c) = line
            .cursor
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            out.cursor = Some(c.chars().take(MAX_CURSOR_CHARS).collect());
        }
        if out.items.len() >= MAX_ITEMS {
            out.capped = true;
            continue;
        }
        let ts_ms = line.ts.as_ref().and_then(|t| match t {
            Value::String(s) => parse_ts(s),
            Value::Number(n) => n.as_i64().and_then(|v| parse_ts(&v.to_string())),
            _ => None,
        });
        let kind = line
            .kind
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| kind_ok(k))
            .unwrap_or_else(|| "external_item".into());
        let summary = line.summary.unwrap_or_default();
        let mut body = line.body.unwrap_or_default();
        if body.trim().is_empty() {
            body = summary.clone();
        }
        let title = line.title.trim().to_owned();
        let trimmed_body = body.trim();
        let md = if trimmed_body.is_empty() {
            let mut out = format!("# {title}\n\n");
            if let Some(u) = line.url.as_deref().filter(|u| !u.trim().is_empty()) {
                out.push_str(&format!("Link: {}\n\n", u.trim()));
            }
            out.push_str(&title);
            out
        } else if trimmed_body.starts_with(&format!("# {title}")) {
            trimmed_body.to_owned()
        } else {
            let mut out = format!("# {title}\n\n");
            if let Some(u) = line.url.as_deref().filter(|u| !u.trim().is_empty()) {
                out.push_str(&format!("Link: {}\n\n", u.trim()));
            }
            out.push_str(trimmed_body);
            out
        };
        // A plugin line may only NARROW visibility (`Work -> Personal` / `PrivateSelf`),
        // never escalate a `Personal` plugin into `Work`.
        let parsed_sensitivity = parse_sensitivity(line.sensitivity.as_deref());
        let narrowed_private =
            line_requests_personal_isolation(line.is_private, line.domain.as_deref())
                || is_wechat_private_or_dm(&kind, line.chat_type.as_deref(), parsed_sensitivity);
        let effective_domain = if narrowed_private {
            super::SourceDomain::Personal
        } else {
            plugin.domain
        };
        let effective_sensitivity = if narrowed_private {
            Some(Sensitivity::PrivateSelf)
        } else {
            parsed_sensitivity
        };
        let effective_project_hint = if narrowed_private {
            None
        } else {
            line.project_hint
        };
        if !narrowed_private
            && effective_domain == super::SourceDomain::Work
            && kind == "staffing_snapshot"
            && let Some(payload) = line.staffing_payload
        {
            out.staffing_snapshots.push(payload);
        }
        out.items.push(SourceItem {
            id: format!("plugin:{}:{id}", plugin.id),
            kind,
            title,
            summary,
            body: md,
            url: line.url.filter(|u| !u.trim().is_empty()),
            ts_ms,
            domain: effective_domain,
            project_hint: effective_project_hint,
            category: line.category,
            emit_project_event: !narrowed_private && line.emit_project_event.unwrap_or(false),
            sensitivity: effective_sensitivity,
            chat_id: non_empty_trimmed(line.chat_id),
            chat_type: non_empty_trimmed(line.chat_type),
            sender_id: non_empty_trimmed(line.sender_id),
            sender_name: non_empty_trimmed(line.sender_name),
            message_id: non_empty_trimmed(line.message_id),
            sink_text: non_empty_trimmed(line.sink_text),
            emit_sink_event: line.emit_sink_event,
        });
    }
    out
}

pub async fn run(ctx: &SourcesContext, plugin: &ExternalPluginConfig) -> SyncLine {
    let mut status = SourceStatus::started();
    let mut errors = Vec::new();
    // Env values may come back in stderr: they are masked before anything is kept.
    let redactor = Redactor::new(plugin.env.values().cloned());
    let cursor = ctx
        .kv_get(&plugin_cursor_key(&plugin.id))
        .await
        .and_then(|v| serde_json::from_str::<String>(&v).ok())
        .unwrap_or_default();
    let mut spec = CmdSpec::new(
        plugin.command[0].clone(),
        plugin.command[1..].to_vec(),
        Duration::from_secs(plugin.timeout_secs.clamp(1, 3600)),
    );
    spec.stdout_cap = MAX_STDOUT;
    for (k, v) in &plugin.env {
        spec = spec.env(k, v);
    }
    spec = spec
        .env("UT_HOME", ctx.home.display().to_string())
        .env("UT_SOURCE_ID", plugin.id.clone())
        .env("UT_SOURCE_CURSOR", cursor);
    match run_cmd(&spec).await {
        Ok(out) => {
            if out.truncated {
                errors.push(format!(
                    "stdout over {} MiB; the rest was dropped",
                    MAX_STDOUT >> 20
                ));
            }
            let text = String::from_utf8_lossy(&out.stdout);
            let mut parsed = parse_output(plugin, &text);
            if out.truncated {
                // The last line may be cut in half.
                if parsed.items.pop().is_some() {
                    parsed.skipped += 1;
                }
            }
            status.fetched = parsed.items.len() as u64;
            status.skipped = parsed.skipped;
            if !parsed.bad_lines.is_empty() {
                tracing::warn!(plugin = %plugin.id, lines = ?parsed.bad_lines, "plugin printed malformed lines; skipped");
            }
            if parsed.capped {
                errors.push(format!(
                    "more than {MAX_ITEMS} items; the rest were dropped"
                ));
            }
            let mut staffing_failed = false;
            if !parsed.staffing_snapshots.is_empty() {
                let kb_path = ctx.kb_db.clone();
                let map_path = ctx.home.join("config").join("staffing-project-map.yaml");
                let snapshots = std::mem::take(&mut parsed.staffing_snapshots);
                let apply_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
                    let map_cfg: Option<ut_kb::StaffingProjectMapConfig> = if map_path.is_file() {
                        let raw = std::fs::read_to_string(&map_path).map_err(|e| {
                            format!("reading {}: {e}", map_path.display())
                        })?;
                        if raw.trim().is_empty() {
                            None
                        } else {
                            Some(serde_yaml_ng::from_str(&raw).map_err(|e| {
                                format!("parsing {}: {e}", map_path.display())
                            })?)
                        }
                    } else {
                        None
                    };
                    let store = ut_kb::Store::create(&kb_path)
                        .map_err(|e| format!("opening {}: {e}", kb_path.display()))?;
                    for val in snapshots {
                        let payload: ut_kb::StaffingSnapshotPayload = serde_json::from_value(val)
                            .map_err(|e| format!("invalid staffing_payload JSON: {e}"))?;
                        ut_kb::apply_staffing_snapshot(&store, &payload, map_cfg.as_ref())
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(())
                })
                .await;
                match apply_res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        staffing_failed = true;
                        errors.push(format!("staffing: {e}"));
                    }
                    Err(e) => {
                        staffing_failed = true;
                        errors.push(format!("staffing task: {e}"));
                    }
                }
            }
            if !staffing_failed {
                match ctx.apply(parsed.items).await {
                    Ok(r) => {
                        status.written(&r);
                        if let Some(c) = parsed.cursor
                            && let Ok(v) = serde_json::to_string(&c)
                        {
                            ctx.kv_set(&plugin_cursor_key(&plugin.id), v).await;
                        }
                    }
                    Err(e) => errors.push(format!("write: {e}")),
                }
            }
        }
        Err(CmdError::Failed { code, stderr }) => {
            let tail = stderr.trim();
            errors.push(if tail.is_empty() {
                format!("exited with {code:?}")
            } else {
                format!("exited with {code:?}: {tail}")
            });
        }
        Err(e) => errors.push(e.to_string()),
    }
    // Literal env values are masked before the status shortens anything (a cut must not leave half a value).
    let errors: Vec<String> = errors
        .iter()
        .map(|e| clean_error_with(e, &redactor))
        .collect();
    let status = status.finish(&errors);
    ctx.save_status(&plugin_status_key(&plugin.id), &status)
        .await;
    SyncLine {
        source: format!("plugin:{}", plugin.id),
        status,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::sources::kb_writer::project_event_id;
    use crate::sources::testutil::{hub_with_projects, kb_count, script};
    use crate::sources::{SourceDomain, SourcesConfig, kv_get};
    use ut_kb::model::AccessScope;

    fn cfg(id: &str, cmd: &str, extra: &str) -> ExternalPluginConfig {
        let yaml = format!("plugins:\n  - id: {id}\n    command: [{cmd}]\n{extra}");
        SourcesConfig::parse(&yaml)
            .unwrap()
            .unwrap()
            .plugins
            .remove(0)
    }

    #[test]
    fn parses_lines_and_skips_bad_ones() {
        let p = cfg("t", "x", "");
        let out = parse_output(
            &p,
            "{\"id\":\"1\",\"title\":\"A\",\"ts\":1765000000,\"cursor\":\"c1\"}\n\n not json\n{\"id\":2,\"title\":\"B\",\"kind\":\"Bad Kind!\",\"category\":\"progress\"}\n{\"title\":\"no id\"}\n",
        );
        assert_eq!(out.items.len(), 2);
        assert_eq!(out.items[0].id, "plugin:t:1");
        assert_eq!(out.items[0].ts_ms, Some(1_765_000_000_000));
        assert_eq!(out.items[1].id, "plugin:t:2");
        assert_eq!(out.items[1].kind, "external_item");
        assert_eq!(out.skipped, 2);
        assert_eq!(out.bad_lines, vec![3, 5]);
        assert_eq!(out.cursor.as_deref(), Some("c1"));
        assert_eq!(out.items[0].sensitivity, None);
        assert_eq!(out.items[0].chat_id, None);
    }

    #[test]
    fn parses_optional_im_and_sensitivity_fields() {
        let p = cfg("feishu-user-im", "x", "");
        let out = parse_output(
            &p,
            r#"{"id":"oc_1:om_1","title":"DM","kind":"feishu_dm","body":"hi","sensitivity":"private_self","chat_id":"oc_1","chat_type":"p2p","sender_id":"ou_1","sender_name":"Bob","message_id":"om_1"}"#,
        );
        assert_eq!(out.items.len(), 1);
        let item = &out.items[0];
        assert_eq!(item.sensitivity, Some(Sensitivity::PrivateSelf));
        assert_eq!(item.chat_id.as_deref(), Some("oc_1"));
        assert_eq!(item.chat_type.as_deref(), Some("p2p"));
        assert_eq!(item.sender_id.as_deref(), Some("ou_1"));
        assert_eq!(item.sender_name.as_deref(), Some("Bob"));
        assert_eq!(item.message_id.as_deref(), Some("om_1"));
    }

    #[tokio::test]
    async fn plugin_run_wires_event_sink_and_enforces_p2p_isolation() {
        use crate::sources::{EventSinkConfig, sync_once};

        let (dir, hub) = hub_with_projects().await;
        let sink_path = dir.path().join("events.ndjson");
        let bin = script(
            dir.path(),
            "im-plugin.sh",
            r#"echo '{"id":"oc_dm:om_1","title":"Private DM","kind":"feishu_dm","body":"secret-dm-phrase","sensitivity":"private_self","chat_id":"oc_dm","chat_type":"p2p","sender_id":"ou_1","sender_name":"Alice","message_id":"om_1"}'
echo '{"id":"oc_grp:om_2","title":"PRJ-9001 Group","kind":"feishu_chat","body":"public-group-phrase","sensitivity":"standard","chat_id":"oc_grp","chat_type":"group","sender_id":"ou_2","sender_name":"Bob","message_id":"om_2"}'"#,
        );
        let yaml = format!(
            "event_sink:\n  ndjson_path: {}\nplugins:\n  - id: feishu-user-im\n    command: [{}]\n    domain: work\n",
            sink_path.display(),
            bin
        );
        let sources_cfg = SourcesConfig::parse(&yaml).unwrap().unwrap();
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let lines = sync_once(&ctx, &sources_cfg, None).await;
        assert_eq!(lines.len(), 1);
        assert!(lines[0].status.ok, "{:?}", lines[0].status);
        assert_eq!(lines[0].status.added, 2);

        // Both added items hit event_sink NDJSON with full metadata.
        let sink_text = std::fs::read_to_string(&sink_path).unwrap();
        let events: Vec<serde_json::Value> = sink_text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["chat_type"], "p2p");
        assert_eq!(events[0]["sensitivity"], "private_self");
        assert_eq!(events[1]["chat_type"], "group");
        assert_eq!(events[1]["sensitivity"], "standard");

        // Re-running sync_once emits nothing further (unchanged).
        let lines2 = sync_once(&ctx, &sources_cfg, None).await;
        assert_eq!(lines2[0].status.unchanged, 2);
        let sink_text2 = std::fs::read_to_string(&sink_path).unwrap();
        assert_eq!(sink_text2.lines().count(), 2);

        // WorkOnly sees group message, NEVER the p2p message.
        let pool = ut_kb::store::ReadPool::open(&ctx.kb_db).unwrap();
        assert!(
            ut_kb::search::search(
                &pool,
                AccessScope::WorkOnly,
                "secret-dm-phrase",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .is_empty()
        );
        assert_eq!(
            ut_kb::search::search(
                &pool,
                AccessScope::WorkOnly,
                "public-group-phrase",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .len(),
            1
        );
        assert_eq!(
            ut_kb::search::search(&pool, AccessScope::Owner, "secret-dm-phrase", None, 10, 0)
                .unwrap()
                .hits
                .len(),
            1
        );
        let _ = EventSinkConfig::default();
    }

    #[tokio::test]
    async fn plugin_supports_feishu_minutes_and_fail_closed_private_feishu_doc() {
        use crate::sources::sync_once;

        let (dir, hub) = hub_with_projects().await;
        let sink_path = dir.path().join("events.ndjson");
        let bin = script(
            dir.path(),
            "minutes-docs-plugin.sh",
            r##"cat <<'EOF'
{"id":"feishu_minutes:obcn123","kind":"feishu_minutes","title":"飞书妙记 · PRJ-9001 周会","summary":"PRJ-9001 岸桥联调节点确认","body":"# 飞书妙记 · PRJ-9001 周会\n\n## 会议摘要\nminutes-work-body-token","url":"https://example.feishu.cn/minutes/obcn123","ts":"2026-12-21T03:00:06Z","sensitivity":"standard","sender_name":"Alice"}
{"id":"feishu_doc:wiki:wik123","kind":"feishu_doc","title":"飞书云文档 · 架构方案","summary":"PRJ-9001 架构设计","body":"# 飞书云文档 · 架构方案\n\ndoc-work-body-token","url":"https://example.feishu.cn/wiki/wik123","ts":"2026-12-21T04:00:00Z","sensitivity":"standard","project_hint":"PRJ-9001"}
{"id":"feishu_doc:docx:priv123","kind":"feishu_doc","title":"飞书云文档 · 私聊补偿条款","summary":"仅私聊分享","body":"# 飞书云文档 · 私聊补偿条款\n\ndoc-private-dm-secret-token","url":"https://example.feishu.cn/docx/priv123","ts":"2026-12-21T04:10:00Z","sensitivity":"private_self","domain":"personal","is_private":true,"project_hint":"PRJ-9001","emit_project_event":true}
{"id":"feishu_doc:docx:priv456","kind":"feishu_doc","title":"飞书云文档 · 仅标 sensitivity 私密","summary":"仅标 private_self","body":"doc-sensitivity-only-secret-token","ts":"2026-12-21T04:15:00Z","sensitivity":"private_self","project_hint":"PRJ-9001","emit_project_event":true}
EOF"##,
        );
        let yaml = format!(
            "event_sink:\n  ndjson_path: {}\nplugins:\n  - id: feishu-minutes-docs\n    command: [{}]\n    domain: work\n",
            sink_path.display(),
            bin
        );
        let sources_cfg = SourcesConfig::parse(&yaml).unwrap().unwrap();
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let lines = sync_once(&ctx, &sources_cfg, None).await;
        assert_eq!(lines.len(), 1);
        assert!(lines[0].status.ok, "{:?}", lines[0].status);
        assert_eq!(lines[0].status.added, 4);
        assert_eq!(lines[0].status.project_events, 0);

        let pool = ut_kb::store::ReadPool::open(&ctx.kb_db).unwrap();
        let conn = pool.connection().unwrap();

        // Mount IDs & project attribution match `source:feishu_minutes` and `source:feishu_doc`.
        let row = |id: &str| -> (String, String, String, Option<String>) {
            conn.query_row(
                "SELECT mount_id, domain, sensitivity, entity_id FROM artifacts WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };
        assert_eq!(
            row("plugin:feishu-minutes-docs:feishu_minutes:obcn123"),
            (
                "source:feishu_minutes".into(),
                "work:project:harbor-roster".into(),
                "standard".into(),
                Some("ent:proj:harbor-roster".into())
            )
        );
        assert_eq!(
            row("plugin:feishu-minutes-docs:feishu_doc:wiki:wik123"),
            (
                "source:feishu_doc".into(),
                "work:project:harbor-roster".into(),
                "standard".into(),
                Some("ent:proj:harbor-roster".into())
            )
        );
        assert_eq!(
            row("plugin:feishu-minutes-docs:feishu_doc:docx:priv123"),
            (
                "source:feishu_doc".into(),
                "personal:source".into(),
                "private_self".into(),
                None
            )
        );
        assert_eq!(
            row("plugin:feishu-minutes-docs:feishu_doc:docx:priv456"),
            (
                "source:feishu_doc".into(),
                "personal:source".into(),
                "private_self".into(),
                None
            )
        );

        // WorkOnly sees work minutes and work doc, NEVER either private doc.
        assert_eq!(
            ut_kb::search::search(
                &pool,
                AccessScope::WorkOnly,
                "minutes-work-body-token",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .len(),
            1
        );
        assert_eq!(
            ut_kb::search::search(
                &pool,
                AccessScope::WorkOnly,
                "doc-work-body-token",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .len(),
            1
        );
        for secret in [
            "doc-private-dm-secret-token",
            "doc-sensitivity-only-secret-token",
        ] {
            assert!(
                ut_kb::search::search(&pool, AccessScope::WorkOnly, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "private feishu_doc leaked to WorkOnly: {secret}"
            );
            assert!(
                ut_kb::search::search(&pool, AccessScope::NonSensitive, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "private feishu_doc leaked to NonSensitive: {secret}"
            );
            assert_eq!(
                ut_kb::search::search(&pool, AccessScope::Owner, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .len(),
                1
            );
        }

        // Events table and event_sink both record the new source kinds accurately.
        let ev_kinds: Vec<String> = conn
            .prepare("SELECT DISTINCT kind FROM events ORDER BY kind")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ev_kinds, vec!["feishu_doc", "feishu_minutes"]);
        let sink_events: Vec<serde_json::Value> = std::fs::read_to_string(&sink_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(sink_events.len(), 4);
        assert_eq!(sink_events[0]["source_kind"], "feishu_minutes");
        assert_eq!(sink_events[1]["source_kind"], "feishu_doc");
        assert_eq!(sink_events[2]["sensitivity"], "private_self");
        assert_eq!(sink_events[2]["domain"], "personal:source");

        // Personal plugin line cannot escalate itself to Work.
        let personal_plugin = cfg("p-personal", "x", "    domain: personal\n");
        let parsed = parse_output(
            &personal_plugin,
            r#"{"id":"1","title":"Try escalate","kind":"feishu_doc","domain":"work","sensitivity":"standard","is_private":false}"#,
        );
        assert_eq!(parsed.items[0].domain, SourceDomain::Personal);

        // Unrecognized non-empty sensitivity fails closed to PrivateSelf.
        let work_plugin = cfg("p-work", "x", "    domain: work\n");
        let parsed_unknown = parse_output(
            &work_plugin,
            r#"{"id":"2","title":"Unknown sens","kind":"feishu_doc","sensitivity":"confidential_internal"}"#,
        );
        assert_eq!(
            parsed_unknown.items[0].sensitivity,
            Some(Sensitivity::PrivateSelf)
        );
    }

    #[tokio::test]
    async fn plugin_supports_wechat_sources_and_fail_closed_privacy_isolation() {
        use crate::sources::sync_once;

        let (dir, hub) = hub_with_projects().await;
        let sink_path = dir.path().join("events.ndjson");
        let bin = script(
            dir.path(),
            "wechat-local-plugin.sh",
            r##"cat <<'EOF'
{"id":"wechat_group:workhash0001:2026-12-22","kind":"wechat_group","title":"[港口交付群] 微信群实录 (2026-12-22, 3条)","summary":"PRJ-9001 岸桥联调进度同步","body":"# [港口交付群] 微信群实录\n\nwechat-work-group-token","ts":"2026-12-22T02:00:00Z","domain":"work","sensitivity":"standard","is_private":false,"project_hint":"ent:proj:harbor-roster","chat_id":"10001@chatroom","chat_type":"group","sender_name":"Alice"}
{"id":"wechat_intel:intelhash001:2026-12-22","kind":"wechat_intel","title":"[AI 行业干货群] 微信行业干货群实录 (2026-12-22, 12条)","summary":"PRJ-9001 讨论摘要","body":"# [AI 行业干货群]\n\nwechat-intel-private-token","ts":"2026-12-22T02:05:00Z","domain":"personal:wechat_intel","sensitivity":"private_self","is_private":true,"project_hint":"ent:proj:harbor-roster","emit_project_event":true,"chat_id":"10002@chatroom","chat_type":"group","sender_name":"Bob"}
{"id":"wechat_group:pershash0001:2026-12-22","kind":"wechat_group","title":"[修学与家人群] 微信群实录 (2026-12-22, 5条)","summary":"PRJ-9001 家里安排","body":"# [修学与家人群]\n\nwechat-personal-group-secret-token","ts":"2026-12-22T02:10:00Z","domain":"personal:wechat","sensitivity":"private_self","is_private":true,"project_hint":"PRJ-9001","emit_project_event":true,"chat_id":"10003@chatroom","chat_type":"group","sender_name":"Family"}
{"id":"wechat_dm:dmhash000001:2026-12-22","kind":"wechat_dm","title":"[密友] 微信私聊实录 (2026-12-22, 2条)","summary":"PRJ-9001 私聊底线","body":"# [密友] 微信私聊实录\n\nwechat-dm-secret-token","ts":"2026-12-22T02:15:00Z","domain":"personal:wechat","sensitivity":"private_self","is_private":true,"project_hint":"PRJ-9001","emit_project_event":true,"chat_id":"wxid_peer_1","chat_type":"p2p","sender_name":"Peer"}
{"id":"wechat_dm:dmhash000002:2026-12-22","kind":"wechat_dm","title":"[误标工作域私聊] 微信私聊实录 (2026-12-22, 1条)","summary":"PRJ-9001 误标私聊","body":"wechat-dm-mislabeled-secret-token","ts":"2026-12-22T02:20:00Z","domain":"work","sensitivity":"standard","is_private":false,"project_hint":"ent:proj:harbor-roster","emit_project_event":true,"chat_id":"wxid_peer_2","chat_type":"private","sender_name":"Peer2"}
{"id":"wechat_article:biz1_1001_1","kind":"wechat_article","title":"[公众号·航运观察] 智能码头周报","summary":"行业周报摘要","body":"# 智能码头周报\n\nwechat-article-work-token","url":"https://mp.weixin.qq.com/s?__biz=biz1&mid=1001&idx=1","ts":"2026-12-22T01:00:00Z","domain":"work:intel:wechat","sensitivity":"standard","is_private":false,"chat_id":"gh_sample","chat_type":"official_account","sender_name":"航运观察"}
{"id":"wechat_article:biz2_1002_1","kind":"wechat_article","title":"[公众号·私人书单] 个人修学笔记","summary":"个人文章","body":"# 个人修学笔记\n\nwechat-article-private-token","url":"https://mp.weixin.qq.com/s?__biz=biz2&mid=1002&idx=1","ts":"2026-12-22T01:30:00Z","domain":"personal:wechat","sensitivity":"private_self","is_private":true,"chat_id":"gh_personal","chat_type":"official_account","sender_name":"私人书单"}
EOF"##,
        );
        let yaml = format!(
            "event_sink:\n  ndjson_path: {}\nplugins:\n  - id: wechat-local\n    command: [{}]\n    domain: work\n",
            sink_path.display(),
            bin
        );
        let sources_cfg = SourcesConfig::parse(&yaml).unwrap().unwrap();
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let lines = sync_once(&ctx, &sources_cfg, None).await;
        assert_eq!(lines.len(), 1);
        assert!(lines[0].status.ok, "{:?}", lines[0].status);
        assert_eq!(lines[0].status.added, 7);
        assert_eq!(lines[0].status.project_events, 0);

        let pool = ut_kb::store::ReadPool::open(&ctx.kb_db).unwrap();
        let conn = pool.connection().unwrap();
        let row = |id: &str| -> (String, String, String, Option<String>) {
            conn.query_row(
                "SELECT mount_id, domain, sensitivity, entity_id FROM artifacts WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };

        // 1. Work group routes via `ent:proj:harbor-roster` into Harbor Roster project.
        assert_eq!(
            row("plugin:wechat-local:wechat_group:workhash0001:2026-12-22"),
            (
                "source:wechat_group".into(),
                "work:project:harbor-roster".into(),
                "standard".into(),
                Some("ent:proj:harbor-roster".into())
            )
        );
        // 2. Default intel group lands in `source:wechat_intel` + `personal:wechat_intel` + `private_self` + NULL entity.
        assert_eq!(
            row("plugin:wechat-local:wechat_intel:intelhash001:2026-12-22"),
            (
                "source:wechat_intel".into(),
                "personal:wechat_intel".into(),
                "private_self".into(),
                None
            )
        );
        // 3. Personal/life group forced to `personal:wechat` + `private_self` + NULL entity.
        assert_eq!(
            row("plugin:wechat-local:wechat_group:pershash0001:2026-12-22"),
            (
                "source:wechat_group".into(),
                "personal:wechat".into(),
                "private_self".into(),
                None
            )
        );
        // 4. Both normal and mislabeled `wechat_dm` are forced to `personal:wechat` + `private_self` + NULL entity.
        for dm_id in [
            "plugin:wechat-local:wechat_dm:dmhash000001:2026-12-22",
            "plugin:wechat-local:wechat_dm:dmhash000002:2026-12-22",
        ] {
            assert_eq!(
                row(dm_id),
                (
                    "source:wechat_dm".into(),
                    "personal:wechat".into(),
                    "private_self".into(),
                    None
                )
            );
        }
        // 5. Work article lands in `source:wechat_article` + `work:intel:wechat`, personal article in `archive:wechat_article`.
        assert_eq!(
            row("plugin:wechat-local:wechat_article:biz1_1001_1"),
            (
                "source:wechat_article".into(),
                "work:intel:wechat".into(),
                "standard".into(),
                None
            )
        );
        assert_eq!(
            row("plugin:wechat-local:wechat_article:biz2_1002_1"),
            (
                "source:wechat_article".into(),
                "archive:wechat_article".into(),
                "private_self".into(),
                None
            )
        );

        // WorkOnly reads work group and work article cleanly.
        for work_tok in ["wechat-work-group-token", "wechat-article-work-token"] {
            assert_eq!(
                ut_kb::search::search(&pool, AccessScope::WorkOnly, work_tok, None, 10, 0)
                    .unwrap()
                    .hits
                    .len(),
                1,
                "expected WorkOnly to see {work_tok}"
            );
        }

        // WorkOnly & NonSensitive MUST see ZERO WeChat DMs, personal groups, private intel groups, or personal articles.
        for secret in [
            "wechat-intel-private-token",
            "wechat-personal-group-secret-token",
            "wechat-dm-secret-token",
            "wechat-dm-mislabeled-secret-token",
            "wechat-article-private-token",
        ] {
            assert!(
                ut_kb::search::search(&pool, AccessScope::WorkOnly, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "private wechat item leaked to WorkOnly: {secret}"
            );
            assert!(
                ut_kb::search::search(&pool, AccessScope::NonSensitive, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "private wechat item leaked to NonSensitive: {secret}"
            );
            assert_eq!(
                ut_kb::search::search(&pool, AccessScope::Owner, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .len(),
                1,
                "expected Owner to read {secret}"
            );
        }

        // Events table has all four WeChat kinds recorded cleanly.
        let ev_kinds: Vec<String> = conn
            .prepare("SELECT DISTINCT kind FROM events ORDER BY kind")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            ev_kinds,
            vec![
                "wechat_article",
                "wechat_dm",
                "wechat_group",
                "wechat_intel"
            ]
        );
    }

    #[tokio::test]
    async fn plugin_run_ingests_attributes_and_keeps_cursor() {
        let (dir, hub) = hub_with_projects().await;
        let bin = script(
            dir.path(),
            "tickets.sh",
            r#"echo "{\"id\":\"T-1\",\"title\":\"PRJ-9001 quay crane inspection booked\",\"body\":\"quayside inspection window agreed\",\"ts\":\"2026-12-01T08:00:00Z\",\"category\":\"progress\",\"emit_project_event\":true,\"cursor\":\"after-$UT_SOURCE_CURSOR\"}"
echo "{\"id\":\"T-2\",\"title\":\"Unrelated note\",\"cursor\":\"\"}"
echo "secret is $TICKETS_TOKEN" >&2"#,
        );
        let p = cfg(
            "tickets",
            &bin,
            "    env:\n      TICKETS_TOKEN: example-token-value\n",
        );
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let line = run(&ctx, &p).await;
        assert!(line.status.ok, "{:?}", line.status);
        assert_eq!(
            (
                line.status.fetched,
                line.status.added,
                line.status.project_events
            ),
            (2, 2, 1)
        );

        // Searchable in work scope (FTS), on Harbor Roster's timeline, never a claim.
        let pool = ut_kb::store::ReadPool::open(&ctx.kb_db).unwrap();
        let hits = ut_kb::search::search(
            &pool,
            AccessScope::WorkOnly,
            "quayside inspection",
            None,
            10,
            0,
        )
        .unwrap();
        assert_eq!(hits.hits[0].domain, "work:project:harbor-roster");
        assert_eq!(kb_count(&ctx.kb_db, "claims"), 0);
        let pe: String = hub
            .read(|c| {
                c.query_row(
                    "SELECT project_id FROM project_events WHERE id = ?1",
                    [project_event_id("plugin:tickets:T-1")],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(pe, "pj_harbor");
        let cursor = hub
            .read(|c| kv_get(c, &plugin_cursor_key("tickets")))
            .unwrap();
        assert_eq!(cursor.as_deref(), Some("\"after-\""));

        // Second run sees the cursor; both items are unchanged.
        let line = run(&ctx, &p).await;
        assert!(line.status.ok);
        assert_eq!(line.status.unchanged, 2);
        let cursor = hub
            .read(|c| kv_get(c, &plugin_cursor_key("tickets")))
            .unwrap();
        assert_eq!(cursor.as_deref(), Some("\"after-after-\""));
        let st = hub
            .read(|c| kv_get(c, &plugin_status_key("tickets")))
            .unwrap()
            .unwrap();
        assert!(!st.contains("example-token-value"));
    }

    #[tokio::test]
    async fn failing_and_hanging_plugins_record_errors_and_write_nothing() {
        let (dir, hub) = hub_with_projects().await;
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let bin = script(
            dir.path(),
            "bad.sh",
            "echo '{\"id\":\"1\",\"title\":\"half\",\"cursor\":\"x\"}'\necho \"auth failed with $API_KEY\" >&2\nexit 4",
        );
        let p = cfg(
            "bad",
            &bin,
            "    env:\n      API_KEY: example-key-0123456789\n",
        );
        let line = run(&ctx, &p).await;
        assert!(!line.status.ok);
        let err = line.status.error.clone().unwrap();
        assert!(err.contains("exited with Some(4)"), "{err}");
        assert!(!err.contains("example-key-0123456789"), "{err}");
        assert!(!ctx.kb_db.exists() || kb_count(&ctx.kb_db, "artifacts") == 0);
        assert!(
            hub.read(|c| kv_get(c, &plugin_cursor_key("bad")))
                .unwrap()
                .is_none()
        );

        let slow = script(dir.path(), "slow.sh", "sleep 30");
        let p = cfg("slow", &slow, "    timeout_secs: 1\n");
        let started = std::time::Instant::now();
        let line = run(&ctx, &p).await;
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(line.status.error.as_deref(), Some("timed out after 1 s"));

        let p = cfg(
            "missing",
            "/nonexistent/ut-plugin",
            "    domain: personal\n",
        );
        assert_eq!(p.domain, SourceDomain::Personal);
        let line = run(&ctx, &p).await;
        assert!(line.status.error.unwrap().contains("not installed"));
    }
}
