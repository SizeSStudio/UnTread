//! Integration tests for zero-restart hub operational settings hot-reload
//! (`Query::HubSettings`, `Command::HubSettingsUpdate`, `Command::JobToggle`,
//! `Command::JobRunNow`, `Command::RoleBindingUpdate`).

use std::fs;
use std::path::Path;

use tempfile::TempDir;
use ut_hub::boot::jobs;
use ut_hub::boot::runtime_settings::RuntimeSettingsHandle;
use ut_hub::boot::settings::Settings;
use ut_hub::config::roles::{RoleTable, RolesHandle};
use ut_hub::home::UtHome;
use ut_hub::lane::Lanes;
use ut_hub::sources::SourcesConfig;
use ut_hub::store::{Store, StoreError, StoreOptions};
use ut_hub::timers::{TimerClock, Timers};
use ut_protocol::api::ErrorCode;
use ut_protocol::api::project::{NodeKeyword, NodeSel};
use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::RoleName;
use ut_protocol::api::views::{
    GitSourcePatch, HubSettingsPatch, MailAccountPatch, PluginSourcePatch,
};

fn seed_home(root: &Path) -> (UtHome, Store, Lanes, RolesHandle, Timers, Settings) {
    let home = UtHome::new(root);
    fs::create_dir_all(home.config_dir()).unwrap();

    fs::write(
        home.config_dir().join("hub.yaml"),
        r#"
tz: Asia/Shanghai
feishu:
  domain: https://open.feishu.cn
  observe: true
  dm: false
  observer_interval_s: 120
  stream_replies: true
  ack_reaction:
    enabled: true
    emoji: OnIt
  cardkit:
    min_interval_ms: 450
triage:
  enabled: true
  interval_s: 60
  batch: 40
lark_cli:
  bin: /opt/custom/lark-cli
  home: /opt/custom/lark-home
"#,
    )
    .unwrap();

    fs::write(
        home.root().join("sources.yaml"),
        r#"
mail:
  enabled: false
  interval_secs: 300
  accounts:
    - id: work
      kind: lark_cli
      domain: work
      max_fetch: 30
      exclude_senders:
        - noreply@localhost
      lark_cli_bin: /opt/custom/lark-cli
git:
  enabled: false
  interval_secs: 600
  scan_local_projects: true
  lookback_days: 7
  github_repos:
    - demo-org/initial-repo
  gh_bin: /opt/custom/gh
plugins:
  - id: custom-poller
    enabled: true
    command: ["/usr/bin/env", "true"]
    domain: work
    interval_secs: 1800
    env:
      DEMO_SECRET_ENV: "must-never-leak-to-view"
"#,
    )
    .unwrap();

    fs::write(
        home.config_dir().join("jobs.yaml"),
        r#"
morning_brief:
  every: day
  at: "08:30"
  do: today_briefing
  enabled: true
night_check:
  every: week
  weekday: 1
  at: "09:00"
  do: patrol_summary
  enabled: false
"#,
    )
    .unwrap();

    fs::write(
        home.config_dir().join("roles.yaml"),
        r#"
version: 1
roles:
  main:
    agent: agy
  fallback:
    agent: claude-agent-acp
  patrol:
    agent: agy
  triage:
    agent: claude-agent-acp
  draft:
    agent: claude-agent-acp
  review:
    agent:
      other_than_producer: [agy, claude-agent-acp]
  lens_read:
    agent: claude-agent-acp
    node: hub
  dream:
    agent: claude-agent-acp
    node: hub
"#,
    )
    .unwrap();

    let store = Store::open(home.db(), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    let roles_yaml = fs::read_to_string(home.roles_yaml()).unwrap();
    let file = ut_hub::config::roles::parse_roles(&roles_yaml).unwrap();
    let table = RoleTable {
        file,
        snapshot_id: None,
    };
    let roles = RolesHandle::fixed(table);
    let settings = Settings::load(&home).unwrap();
    let timers = Timers::new(store.clone(), settings.timer_clock());

    (home, store, lanes, roles, timers, settings)
}

#[tokio::test]
async fn hub_settings_roundtrip_preserves_sensitive_fields_and_hot_reloads() {
    let dir = TempDir::new().unwrap();
    let (home, store, lanes, roles, timers, settings) = seed_home(dir.path());

    // Seed observer status, known chats (one human-readable, one raw internal ID), and job timers.
    let (jobs_map, _) = jobs::read_jobs(&home.config_dir().join("jobs.yaml"));
    let clock = TimerClock {
        tz: settings.timer_clock().tz,
        ..TimerClock::default()
    };
    store
        .write(move |tx| {
            jobs::sync_jobs_in_tx(tx, &jobs_map, &clock)?;
            tx.execute(
                "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, 1765000000000)",
                [
                    "feishu.observer.status",
                    r#"{"ok":true,"last_run_at":1765000000000,"last_ok_at":1765000000000,"fetched":12,"inserted":5,"enriched_chats":2,"uat_expired":false,"consecutive_failures":0,"error":null}"#,
                ],
            )?;
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_demo_harbor', '港湾交付群', 1765000000000)",
                [],
            )?;
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_demo_raw', 'oc_demo_raw', 1765000000000)",
                [],
            )?;
            tx.execute(
                "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, media_json, triage_status)
                 VALUES ('feishu', 'oc_demo_harbor', 'om_demo_1', 'ou_demo_alice', 'known', 1765000000000, 'hello', '{\"chat_type\":\"group\"}', 'done')",
                [],
            )?;
            tx.execute(
                "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text, media_json, triage_status)
                 VALUES ('feishu', 'oc_demo_raw', 'om_demo_2', 'ou_demo_alice', 'known', 1765000000001, 'hello', '{\"chat_type\":\"group\"}', 'done')",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let handle =
        RuntimeSettingsHandle::new(home.clone(), &settings, store.clone(), lanes, roles, true);
    handle.attach_timers(timers.clone());
    let mut rx = handle.subscribe();

    // 1. Query initial view: secrets/commands/internal IDs never appear.
    let initial = handle.view().await.unwrap();
    let initial_json = serde_json::to_string(&initial).unwrap();
    assert!(!initial_json.contains("must-never-leak-to-view"));
    assert!(!initial_json.contains("/usr/bin/env"));
    assert!(!initial_json.contains("/opt/custom/lark-cli"));
    assert!(!initial_json.contains("oc_demo_raw"));
    assert!(!initial_json.contains("oc_demo_harbor"));
    assert_eq!(initial.feishu.known_chats.len(), 1);
    assert_eq!(initial.feishu.known_chats[0].name, "港湾交付群");
    assert!(!initial.feishu.known_chats[0].muted);
    assert!(
        initial
            .feishu
            .observer_status
            .as_ref()
            .is_some_and(|s| s.ok && s.inserted == 5)
    );
    assert_eq!(initial.sources.plugins.len(), 1);
    assert_eq!(initial.sources.plugins[0].id, "custom-poller");
    assert_eq!(initial.jobs.len(), 2);

    let due_before: i64 = store
        .read(|c| {
            c.query_row(
                "SELECT due_at FROM timers WHERE id = 'job:morning_brief'",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();

    // 2. Apply hot-reload patch across hub.yaml + sources.yaml.
    let updated = handle
        .apply_patch(&HubSettingsPatch {
            tz: Some("Asia/Tokyo".to_owned()),
            feishu_observe: Some(true),
            feishu_dm: Some(true),
            feishu_mute_chats: Some(vec!["港湾交付群".to_owned()]),
            feishu_observer_interval_s: Some(90),
            feishu_stream_replies: Some(false),
            feishu_ack_reaction_enabled: Some(true),
            feishu_ack_emoji: Some("THUMBSUP".to_owned()),
            feishu_ack_done_emoji: Some("DONE".to_owned()),
            triage_enabled: Some(false),
            triage_interval_s: Some(120),
            triage_batch: Some(25),
            mail_enabled: Some(true),
            mail_interval_secs: Some(240),
            mail_accounts: vec![MailAccountPatch {
                id: "work".to_owned(),
                max_fetch: Some(45),
            }],
            git: Some(GitSourcePatch {
                enabled: Some(true),
                scan_local_projects: Some(false),
                interval_secs: Some(900),
                lookback_days: Some(14),
                github_repos: Some(vec!["demo-org/new-repo".to_owned()]),
                gitlab_repos: None,
            }),
            plugins: vec![PluginSourcePatch {
                id: "custom-poller".to_owned(),
                enabled: Some(false),
                interval_secs: Some(900),
            }],
        })
        .await
        .unwrap();

    // Watch channel immediately delivers updated runtime snapshot (zero restart).
    assert!(rx.has_changed().unwrap());
    let live = rx.borrow_and_update().clone();
    assert!(live.feishu_dm);
    assert!(live.feishu_mute_chats.contains("港湾交付群"));
    assert_eq!(live.feishu_observer_interval.as_secs(), 90);
    assert!(!live.feishu_stream_replies);
    assert_eq!(
        live.feishu_ack_reaction
            .as_ref()
            .map(|c| (c.working.as_str(), c.done.as_deref())),
        Some(("THUMBSUP", Some("DONE")))
    );
    assert!(!live.triage_enabled);
    assert_eq!(live.triage_interval.as_secs(), 120);
    assert_eq!(live.triage_batch, 25);
    assert_eq!(live.sources_revision, 1);

    // View reflects muted status on known_chats and updated settings.
    assert!(updated.feishu.known_chats[0].muted);
    assert_eq!(updated.feishu.ack_done_emoji.as_deref(), Some("DONE"));
    assert!(updated.sources.mail_enabled);
    assert_eq!(updated.sources.mail_accounts[0].max_fetch, 45);
    assert!(
        updated
            .sources
            .git
            .as_ref()
            .is_some_and(|g| g.enabled && !g.scan_local_projects)
    );
    assert!(!updated.sources.plugins[0].enabled);

    // Untouched sensitive/advanced fields in hub.yaml & sources.yaml MUST be preserved intact.
    let hub_raw = fs::read_to_string(home.config_dir().join("hub.yaml")).unwrap();
    assert!(hub_raw.contains("https://open.feishu.cn"));
    assert!(hub_raw.contains("/opt/custom/lark-cli"));
    assert!(hub_raw.contains("/opt/custom/lark-home"));
    assert!(hub_raw.contains("min_interval_ms: 450"));

    let reloaded_sources = SourcesConfig::load(home.root()).unwrap().unwrap();
    assert_eq!(
        reloaded_sources.mail.accounts[0].lark_cli_bin.as_deref(),
        Some("/opt/custom/lark-cli")
    );
    assert_eq!(
        reloaded_sources.mail.accounts[0].exclude_senders,
        vec!["noreply@localhost".to_owned()]
    );
    assert_eq!(
        reloaded_sources.git.gh_bin.as_deref(),
        Some("/opt/custom/gh")
    );
    assert_eq!(
        reloaded_sources.plugins[0].command,
        vec!["/usr/bin/env".to_owned(), "true".to_owned()]
    );
    assert_eq!(
        reloaded_sources.plugins[0]
            .env
            .get("DEMO_SECRET_ENV")
            .map(String::as_str),
        Some("must-never-leak-to-view")
    );

    // If UT_TZ isn't forcing a different timezone in the test environment, cron timer shifted!
    if !updated.tz_overridden_by_env {
        assert_eq!(updated.tz, "Asia/Tokyo");
        assert_eq!(timers.clock().zone_name(), "Asia/Tokyo");
        let due_after: i64 = store
            .read(|c| {
                c.query_row(
                    "SELECT due_at FROM timers WHERE id = 'job:morning_brief'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .await
            .unwrap();
        assert_ne!(
            due_before, due_after,
            "cron due_at must recompute on IANA timezone change"
        );
    }

    // 3. Clearing done_emoji via Some("") removes it cleanly without touching other fields.
    let cleared = handle
        .apply_patch(&HubSettingsPatch {
            feishu_ack_done_emoji: Some(String::new()),
            ..HubSettingsPatch::default()
        })
        .await
        .unwrap();
    assert_eq!(cleared.feishu.ack_done_emoji, None);
    assert_eq!(cleared.feishu.ack_emoji, "THUMBSUP");
}

#[tokio::test]
async fn hub_settings_security_boundaries_jobs_and_roles_hot_swap() {
    let dir = TempDir::new().unwrap();
    let (home, store, lanes, roles, timers, settings) = seed_home(dir.path());
    let handle = RuntimeSettingsHandle::new(
        home.clone(),
        &settings,
        store.clone(),
        lanes,
        roles.clone(),
        false,
    );
    handle.attach_timers(timers);

    // 1. Invalid inputs rejected before touching disk.
    let bad_tz = handle
        .apply_patch(&HubSettingsPatch {
            tz: Some("Mars/Olympus".to_owned()),
            ..HubSettingsPatch::default()
        })
        .await
        .unwrap_err();
    assert_eq!(bad_tz.code, ErrorCode::BadRequest);

    let bad_emoji = handle
        .apply_patch(&HubSettingsPatch {
            feishu_ack_emoji: Some("bad emoji!".to_owned()),
            ..HubSettingsPatch::default()
        })
        .await
        .unwrap_err();
    assert_eq!(bad_emoji.code, ErrorCode::BadRequest);

    let bad_slug = handle
        .apply_patch(&HubSettingsPatch {
            git: Some(GitSourcePatch {
                github_repos: Some(vec!["../escape/repo".to_owned()]),
                ..GitSourcePatch::default()
            }),
            ..HubSettingsPatch::default()
        })
        .await
        .unwrap_err();
    assert_eq!(bad_slug.code, ErrorCode::BadRequest);

    let ghost_plugin = handle
        .apply_patch(&HubSettingsPatch {
            plugins: vec![PluginSourcePatch {
                id: "nonexistent".to_owned(),
                enabled: Some(true),
                interval_secs: None,
            }],
            ..HubSettingsPatch::default()
        })
        .await
        .unwrap_err();
    assert_eq!(ghost_plugin.code, ErrorCode::NotFound);

    // 2. Job toggle syncs SQLite timers & JobRunNow posts an idempotent timer input.
    let paused = handle.toggle_job("morning_brief", false).await.unwrap();
    let job_row = paused
        .jobs
        .iter()
        .find(|j| j.name == "morning_brief")
        .unwrap();
    assert!(!job_row.enabled);
    assert!(job_row.next_run_at.is_none());

    let resumed = handle.toggle_job("morning_brief", true).await.unwrap();
    let job_row = resumed
        .jobs
        .iter()
        .find(|j| j.name == "morning_brief")
        .unwrap();
    assert!(job_row.enabled);
    assert!(job_row.next_run_at.is_some());

    handle
        .run_job_now("morning_brief", "op-test-1")
        .await
        .unwrap();
    // Replaying same client_op_id dedupes cleanly via source_msg_id.
    handle
        .run_job_now("morning_brief", "op-test-1")
        .await
        .unwrap();
    let queued_count: i64 = store
        .read(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM inputs WHERE source = 'timer' AND source_msg_id = 'job-now:morning_brief:op-test-1'",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert_eq!(queued_count, 1);

    // 3. RoleBindingUpdate enforces hub_only guardrail for self/-reading roles and hot-swaps live handle.
    let bad_lens = handle
        .update_role_binding(RoleName::LensRead, "claude-agent-acp", None, Some("any"))
        .await
        .unwrap_err();
    assert_eq!(bad_lens.code, ErrorCode::BadRequest);

    let bad_dream = handle
        .update_role_binding(RoleName::Dream, "claude-agent-acp", None, Some("seat"))
        .await
        .unwrap_err();
    assert_eq!(bad_dream.code, ErrorCode::BadRequest);

    let roles_view = handle
        .update_role_binding(
            RoleName::Main,
            "claude-agent-acp",
            Some("claude-opus-4-6"),
            Some("seat"),
        )
        .await
        .unwrap();
    let main_binding = roles_view.roles.get(&RoleName::Main).unwrap();
    assert_eq!(
        main_binding.agent,
        AgentChoice::Fixed("claude-agent-acp".into())
    );
    assert_eq!(main_binding.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(main_binding.node, Some(NodeSel::Keyword(NodeKeyword::Seat)));
    // Hot-swapped RolesHandle reflects the change immediately without waiting for file polling.
    assert_eq!(
        roles.current().resolve(RoleName::Main).model.as_deref(),
        Some("claude-opus-4-6")
    );

    // 4. Symlink config files are refused (never overwritten or followed).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // 4a. Cross-file atomicity: a patch with a valid hub.yaml edit + an unknown plugin id
        //     must fail BEFORE touching hub.yaml on disk.
        let hub_before = fs::read_to_string(home.config_dir().join("hub.yaml")).unwrap();
        let atomic_err = handle
            .apply_patch(&HubSettingsPatch {
                tz: Some("Europe/London".to_owned()),
                plugins: vec![PluginSourcePatch {
                    id: "ghost-plugin".to_owned(),
                    enabled: Some(false),
                    interval_secs: None,
                }],
                ..HubSettingsPatch::default()
            })
            .await
            .unwrap_err();
        assert_eq!(atomic_err.code, ErrorCode::NotFound);
        assert_eq!(
            fs::read_to_string(home.config_dir().join("hub.yaml")).unwrap(),
            hub_before,
            "hub.yaml must not be modified when sources.yaml validation fails"
        );

        // 4b. sources.yaml must always be written with 0600 permissions (never world-readable).
        let sources_path = home.root().join("sources.yaml");
        fs::set_permissions(&sources_path, fs::Permissions::from_mode(0o600)).unwrap();
        handle
            .apply_patch(&HubSettingsPatch {
                mail_enabled: Some(true),
                ..HubSettingsPatch::default()
            })
            .await
            .unwrap();
        let mode = fs::metadata(&sources_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "sources.yaml must keep 0600 permissions");

        // 4c. Leading '-' on repo slug or GitLab host is rejected (CLI flag injection guard).
        let dash_slug = handle
            .apply_patch(&HubSettingsPatch {
                git: Some(GitSourcePatch {
                    github_repos: Some(vec!["-flag/repo".to_owned()]),
                    ..GitSourcePatch::default()
                }),
                ..HubSettingsPatch::default()
            })
            .await
            .unwrap_err();
        assert_eq!(dash_slug.code, ErrorCode::BadRequest);

        // 4d. Unresolvable `oc_` mutes and existing resolved `oc_` mutes are preserved across UI edits.
        store
            .write(|tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_keep_1', '保留群', 1765000000000)",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        fs::write(
            home.config_dir().join("hub.yaml"),
            "tz: Asia/Shanghai\nfeishu:\n  mute_chats:\n    - oc_keep_1\n    - oc_hidden_no_name\n",
        )
        .unwrap();
        // Keep "保留群" and add "新静音群": both oc_keep_1 (rename-safe) and oc_hidden_no_name stay!
        let _ = handle
            .apply_patch(&HubSettingsPatch {
                feishu_mute_chats: Some(vec!["保留群".to_owned(), "新静音群".to_owned()]),
                ..HubSettingsPatch::default()
            })
            .await
            .unwrap();
        let after_keep = fs::read_to_string(home.config_dir().join("hub.yaml")).unwrap();
        assert!(after_keep.contains("oc_keep_1"));
        assert!(after_keep.contains("oc_hidden_no_name"));
        assert!(after_keep.contains("新静音群"));
        // Now explicitly unmute "保留群": oc_keep_1 is removed, oc_hidden_no_name STILL preserved!
        let _ = handle
            .apply_patch(&HubSettingsPatch {
                feishu_mute_chats: Some(vec!["新静音群".to_owned()]),
                ..HubSettingsPatch::default()
            })
            .await
            .unwrap();
        let after_unmute = fs::read_to_string(home.config_dir().join("hub.yaml")).unwrap();
        assert!(!after_unmute.contains("oc_keep_1"));
        assert!(after_unmute.contains("oc_hidden_no_name"));

        // 4d2. Comment-only hub.yaml and roles.yaml parse cleanly instead of failing deserialization.
        fs::write(
            home.config_dir().join("hub.yaml"),
            "# comment-only hub config\n",
        )
        .unwrap();
        let after_comment = handle
            .apply_patch(&HubSettingsPatch {
                triage_enabled: Some(true),
                ..HubSettingsPatch::default()
            })
            .await
            .unwrap();
        assert!(after_comment.triage.enabled);

        fs::write(
            home.config_dir().join("roles.yaml"),
            "# comment-only roles config\n",
        )
        .unwrap();
        let after_roles = handle
            .update_role_binding(RoleName::Title, "claude-agent-acp", None, Some("any"))
            .await
            .unwrap();
        assert!(after_roles.roles.contains_key(&RoleName::Title));

        // 4e. Symlink config files are refused (never overwritten or followed).
        let target = dir.path().join("outside.yaml");
        fs::write(&target, "untouched: true\n").unwrap();
        let hub_yaml = home.config_dir().join("hub.yaml");
        fs::remove_file(&hub_yaml).unwrap();
        std::os::unix::fs::symlink(&target, &hub_yaml).unwrap();
        let sym_err = handle
            .apply_patch(&HubSettingsPatch {
                triage_enabled: Some(false),
                ..HubSettingsPatch::default()
            })
            .await
            .unwrap_err();
        assert_eq!(sym_err.code, ErrorCode::Forbidden);
        assert_eq!(fs::read_to_string(&target).unwrap(), "untouched: true\n");
    }
}
