//! Integration tests for Issue #464:
//! - `ut-project.yaml` `views` schema & security validation (path traversal & loopback-only URL SSRF guards)
//! - Deterministic script Outbox ingress via `UT_OUTBOX_DRAFTS_FILE` in `AutomationRunner`

use std::fs;
use std::sync::Arc;

use rusqlite::params;
use tempfile::TempDir;
use ut_hub::boot::automations::AutomationRunner;
use ut_hub::config::project::parse_project;
use ut_hub::outbox::Outbox;
use ut_hub::store::{Store, StoreOptions};
use ut_protocol::api::types::ProjectId;

#[test]
fn project_views_validation_enforces_path_and_loopback_boundaries() {
    let valid_yaml = r#"
version: 1
name: 年度规划协作台
sources:
  - kind: gitlab
    id: gl
    host: gitlab.example.com
    project: plan/ops
actions:
  - id: rebuild
    title: 重建静态站
    run: { command: "echo ok" }
automations:
  - id: start_ops
    title: 启动本地运维台
    every: 30m
    command: "echo up"
views:
  - id: overview
    title: 总览看板
    kind: html_file
    path: site/index.html
    refresh_action: rebuild
  - id: ops_console
    title: 本地运维台
    kind: loopback_app
    url: http://127.0.0.1:18765
    health_path: /api/health
    start_action: start_ops
outbound:
  - as: owner
    id: gl_review
    channel: { kind: gitlab_comment, source: gl }
"#;
    let parsed = parse_project(valid_yaml).expect("valid views yaml must parse");
    assert_eq!(parsed.file.views.len(), 2);

    // Path traversal, absolute paths, non-HTML extensions must be refused.
    for bad_path in [
        "../secret.html",
        "/etc/passwd.html",
        "site\\index.html",
        "site/data.json",
        "site/oc_0123456789abcdef.html",
    ] {
        let yaml = format!(
            "version: 1\nname: Demo\nviews:\n  - {{ id: v1, title: 视图, kind: html_file, path: \"{bad_path}\" }}\n"
        );
        assert!(
            parse_project(&yaml).is_err(),
            "html_file path `{bad_path}` must be rejected"
        );
    }

    // Non-loopback hosts, https/file schemes, credentials, and bad health_path must be refused.
    for bad_url in [
        "http://example.com:8080",
        "https://127.0.0.1:8080",
        "file:///etc/passwd",
        "http://user:pass@127.0.0.1:8080",
        "http://0.0.0.0:8080",
        "http://169.254.169.254/latest",
    ] {
        let yaml = format!(
            "version: 1\nname: Demo\nviews:\n  - {{ id: v1, title: 本地台, kind: loopback_app, url: \"{bad_url}\" }}\n"
        );
        assert!(
            parse_project(&yaml).is_err(),
            "loopback_app url `{bad_url}` must be rejected"
        );
    }

    // Unknown refresh_action / start_action must be refused.
    let bad_action_ref = r#"
version: 1
name: Demo
views:
  - id: v1
    title: 看板
    kind: html_file
    path: site/index.html
    refresh_action: nonexistent_action
"#;
    assert!(parse_project(bad_action_ref).is_err());

    // Malicious health_path containing backslash, query, fragment, or traversal must be refused.
    for bad_hp in ["/\\evil.com/x", "/api?token=1", "/api#frag", "/../secret"] {
        let yaml = format!(
            "version: 1\nname: Demo\nviews:\n  - {{ id: v1, title: 本地台, kind: loopback_app, url: \"http://127.0.0.1:8080\", health_path: {hp} }}\n",
            hp = serde_json::to_string(bad_hp).unwrap()
        );
        assert!(
            parse_project(&yaml).is_err(),
            "health_path `{bad_hp}` must be rejected"
        );
    }
}

#[tokio::test]
async fn script_automation_ingests_and_deduplicates_outbox_drafts() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let proj_root = dir.path().join("proj");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&proj_root).unwrap();

    let script = r#"cat <<'EOF' > "$UT_OUTBOX_DRAFTS_FILE"
{"outbound_id":"gl_review","body":"第一版 MR 详审意见","reply_to":"mr!2","idem_key":"mr2-check-1"}
{"outbound_id":"undeclared_channel","body":"应被拒绝"}
EOF
echo "generated drafts""#;

    let yaml = format!(
        r#"
version: 1
name: 规划协作仓
sources:
  - kind: gitlab
    id: gl
    host: gitlab.example.com
    project: plan/ops
automations:
  - id: check_mr
    title: 校验并生成草稿
    every: 30m
    command: {script_json}
outbound:
  - as: owner
    id: gl_review
    channel: {{ kind: gitlab_comment, source: gl }}
"#,
        script_json = serde_json::to_string(script).unwrap()
    );
    let parsed = parse_project(&yaml).unwrap();
    let cfg_json = serde_json::to_string(&parsed.file).unwrap();

    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    store
        .write({
            let root = proj_root.to_string_lossy().into_owned();
            let cfg = cfg_json.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
                     VALUES ('pj_plan', 'plan', '规划协作仓', ?1, ?2, 'main', 1765000000000, 1765000000000)",
                    params![root, cfg],
                )?;
                Ok(())
            }
        })
        .await
        .unwrap();

    let outbox = Outbox::new(store.clone());
    let runner = Arc::new(AutomationRunner::new(store.clone(), home.clone()).with_outbox(outbox));

    // Run twice: first ingests 1 valid draft and rejects the undeclared one; second deduplicates.
    runner
        .clone()
        .execute(ProjectId("pj_plan".into()), "check_mr".into())
        .await;
    runner
        .clone()
        .execute(ProjectId("pj_plan".into()), "check_mr".into())
        .await;

    let (count, channel, identity, confirm_required, status, has_approval): (
        i64,
        String,
        String,
        i64,
        String,
        bool,
    ) = store
        .read(|c| -> Result<_, ut_hub::store::StoreError> {
            let count: i64 = c.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))?;
            let row = c.query_row(
                "SELECT channel, identity, confirm_required, status, approval_id IS NOT NULL FROM outbox LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            Ok((count, row.0, row.1, row.2, row.3, row.4))
        })
        .await
        .unwrap();
    assert_eq!(count, 1, "identical idem_key must deduplicate across runs");
    assert_eq!(channel, "gitlab_comment");
    assert_eq!(identity, "owner");
    assert_eq!(confirm_required, 1, "owner draft must require approval");
    assert_eq!(status, "queued_unsent");
    assert!(has_approval);
}

#[tokio::test]
async fn script_drafts_refuse_stale_bot_confirmation_and_uncredentialed_git_auto_send() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let proj_root = dir.path().join("proj");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&proj_root).unwrap();

    let script = r#"cat <<'EOF' > "$UT_OUTBOX_DRAFTS_FILE"
{"outbound_id":"bot_chat","body":"定时汇报","idem_key":"chat-1"}
{"outbound_id":"bot_gl","body":"自动评论","reply_to":"mr!9","idem_key":"gl-1"}
EOF"#;

    let yaml = format!(
        r#"
version: 1
name: 安全边界测试仓
sources:
  - kind: gitlab
    id: gl
    host: gitlab-internal
    project: team/app
automations:
  - id: emit_bot
    title: 生成机器人草稿
    every: 30m
    command: {script_json}
outbound:
  - as: bot
    id: bot_chat
    confirm: false
    channel: {{ kind: feishu_chat, chat: 研发群 }}
  - as: bot
    id: bot_gl
    confirm: false
    channel: {{ kind: gitlab_comment, source: gl }}
"#,
        script_json = serde_json::to_string(script).unwrap()
    );
    let parsed = parse_project(&yaml).unwrap();
    let cfg_json = serde_json::to_string(&parsed.file).unwrap();

    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    store
        .write({
            let root = proj_root.to_string_lossy().into_owned();
            let cfg = cfg_json.clone();
            move |tx| -> Result<(), ut_hub::store::StoreError> {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
                     VALUES ('pj_sec', 'sec', '安全边界测试仓', ?1, ?2, 'main', 1765000000000, 1765000000000)",
                    params![root, cfg],
                )?;
                tx.execute(
                    "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                     VALUES ('pj_sec', 'chat', '研发群', 'oc_fake_sec_chat_01', 1765000000000)",
                    [],
                )?;
                // Seed a STALE confirmation hash (from before a retarget): must NOT allow auto-send!
                tx.execute(
                    "INSERT INTO kv(key, value_json, updated_at)
                     VALUES ('outbound_confirmed:pj_sec:bot_chat', '{\"spec_hash\":\"stale_hash_from_old_target\"}', 1765000000000)",
                    [],
                )?;
                // Even if a stale or forged confirmation existed for `bot_gl`, missing bot git
                // credentials MUST still require owner approval.
                tx.execute(
                    "INSERT INTO kv(key, value_json, updated_at)
                     VALUES ('outbound_confirmed:pj_sec:bot_gl', '{\"spec_hash\":\"stale\"}', 1765000000000)",
                    [],
                )?;
                Ok(())
            }
        })
        .await
        .unwrap();

    let outbox = Outbox::new(store.clone());
    let runner = Arc::new(AutomationRunner::new(store.clone(), home.clone()).with_outbox(outbox));
    runner
        .execute(ProjectId("pj_sec".into()), "emit_bot".into())
        .await;

    let rows: Vec<(String, String, i64, bool)> = store
        .read(|c| -> Result<_, ut_hub::store::StoreError> {
            let mut stmt = c.prepare(
                "SELECT outbound_id, target_ref, confirm_required, approval_id IS NOT NULL
                 FROM outbox ORDER BY outbound_id",
            )?;
            let mapped =
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(mapped.collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "both drafts must be queued behind approvals: {rows:?}"
    );
    assert_eq!(rows[0].0, "bot_chat");
    assert_eq!(rows[0].2, 1, "stale spec_hash MUST require approval");
    assert!(rows[0].3);
    assert_eq!(rows[1].0, "bot_gl");
    assert_eq!(
        rows[1].1, "gitlab-internal/team/app",
        "dotless self-hosted GitLab host must be preserved"
    );
    assert_eq!(
        rows[1].2, 1,
        "uncredentialed bot git comment MUST require approval"
    );
    assert!(rows[1].3);
}
