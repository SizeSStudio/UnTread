use std::sync::Arc;

use serde_json::{Value, json};
use ut_protocol::api::policy::Venue;
use ut_protocol::api::types::{OriginKind, SecretToken};
use ut_protocol::node::McpResult;

use super::*;
use crate::config::roles::{RoleTable, RolesHandle};
use crate::mcp::UntreadMcp;
use crate::mcp::tests::{TestFixture, node};
use crate::store::StoreError;

struct MemFixture {
    base: TestFixture,
    memory: Arc<MemoryRepo>,
    mcp: UntreadMcp,
}

impl MemFixture {
    fn new() -> Self {
        let base = TestFixture::new();
        let memory = Arc::new(
            MemoryRepo::open_or_init(
                base._dir.path().join("agent-home"),
                base.store.clone(),
                base.secrets.clone(),
            )
            .unwrap(),
        );
        let mcp = UntreadMcp::new(
            base.store.clone(),
            base.tokens.clone(),
            RolesHandle::fixed(RoleTable::defaults()),
            base.outbox.clone(),
            base.secrets.clone(),
        )
        .with_memory(memory.clone());
        Self { base, memory, mcp }
    }

    async fn issue(&self, run: &str, origin: OriginKind, venue: Venue) -> SecretToken {
        self.base.issue(run, origin, venue, None).await
    }

    async fn call(&self, token: &SecretToken, tool: &str, args: Value) -> McpResult {
        self.mcp
            .handle_node_call(
                &node(),
                ut_protocol::node::McpCall {
                    call_id: format!("m-{tool}-{}", fastrand::u32(..)),
                    token: token.clone(),
                    tool: tool.to_owned(),
                    args,
                },
            )
            .await
    }

    async fn indexed_head(&self) -> Option<String> {
        self.base
            .store
            .read(|c| {
                Ok::<_, StoreError>(
                    c.query_row(
                        "SELECT value_json FROM kv WHERE key = 'memory.head'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .ok(),
                )
            })
            .await
            .unwrap()
            .and_then(|v| serde_json::from_str(&v).ok())
    }
}

#[tokio::test]
async fn write_commits_then_disk_then_index_and_keeps_git_index_in_sync() {
    let fx = MemFixture::new();

    let w1 = fx
        .memory
        .write_page(
            "work/project-alpha.md",
            "# Alpha Notes\n\nDeployment checklist for 排班 module.\n",
            "add alpha notes",
        )
        .await
        .unwrap();
    assert_eq!(w1.commit_sha.len(), 40);
    assert_eq!(w1.visibility, MemoryVisibility::Work);

    let w2 = fx
        .memory
        .write_page(
            "self/habits.md",
            "# Daily Habits\n\nLine one: sleep before midnight.\n",
            "add habits",
        )
        .await
        .unwrap();
    assert_ne!(w1.commit_sha, w2.commit_sha);
    assert_eq!(w2.visibility, MemoryVisibility::Owner);

    let hist = fx.memory.history(10).await.unwrap();
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].sha, w2.commit_sha);
    assert_eq!(hist[0].summary, "add habits");

    // HEAD, the git index and kv['memory.head'] agree (review #16).
    let repo = gix::open(fx.memory.root()).unwrap();
    assert_eq!(repo.head_id().unwrap().to_hex().to_string(), w2.commit_sha);
    assert_eq!(
        fx.indexed_head().await.as_deref(),
        Some(w2.commit_sha.as_str())
    );
    let index = repo.open_index().unwrap();
    let tree = repo.head_commit().unwrap().tree().unwrap();
    assert_eq!(index.entries().len(), 2);
    for entry in index.entries() {
        let path = entry.path(&index).to_string();
        let in_tree = tree.lookup_entry_by_path(&path).unwrap().unwrap();
        assert_eq!(entry.id, in_tree.object_id(), "{path}");
        // Stat data is filled in, so a plain `git status` need not re-hash to call it clean.
        assert_ne!(entry.stat.size, 0, "{path}");
    }

    let work_hits = fx.memory.search("排班", &["work"], 10).await.unwrap();
    assert_eq!(work_hits.len(), 1);
    assert!(
        fx.memory
            .search("midnight", &["work"], 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fx.memory
            .search("midnight", &["owner", "personal", "work"], 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fx.memory.rebuild_index().await.unwrap(), 2);
    assert_eq!(
        fx.memory.search("排班", &["work"], 10).await.unwrap().len(),
        1
    );
}

/// Review #16: a crash after the commit leaves `ut.db` and the working tree behind `HEAD`;
/// reconcile restores both from git.
#[tokio::test]
async fn reconcile_restores_disk_and_index_from_head() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/a.md", "# A\nalpha content\n", "a")
        .await
        .unwrap();
    assert!(!fx.memory.reconcile().await.unwrap());

    // Simulate the crash: the file and the ut.db rows are gone, kv points elsewhere.
    std::fs::remove_file(fx.memory.root().join("work/a.md")).unwrap();
    fx.base.sql("DELETE FROM memory_docs", Vec::new()).await;
    fx.base.sql("DELETE FROM memory_fts", Vec::new()).await;
    fx.base
        .sql(
            "UPDATE kv SET value_json = '\"stale\"' WHERE key = 'memory.head'",
            Vec::new(),
        )
        .await;

    assert!(fx.memory.reconcile().await.unwrap());
    assert_eq!(
        std::fs::read_to_string(fx.memory.root().join("work/a.md")).unwrap(),
        "# A\nalpha content\n"
    );
    assert_eq!(
        fx.memory.search("alpha", &["work"], 5).await.unwrap().len(),
        1
    );
    assert!(!fx.memory.reconcile().await.unwrap());
}

/// Review #16: a second process (or instance) cannot open the same repo for writing.
#[tokio::test]
async fn second_instance_is_locked_out() {
    let fx = MemFixture::new();
    let again = MemoryRepo::open_or_init(
        fx.memory.root().to_path_buf(),
        fx.base.store.clone(),
        fx.base.secrets.clone(),
    );
    assert!(matches!(again, Err(MemoryError::Locked)));
}

/// Review #2: case variants are refused before anything touches disk, and a case collision with an
/// existing entry is refused (on macOS it is the same file).
#[tokio::test]
async fn case_variants_and_collisions_are_refused_before_disk() {
    let fx = MemFixture::new();
    fx.memory
        .write_long_term_rules("- original rule", None)
        .await
        .unwrap();
    for bad in [
        "RULES.md",
        ".GIT/x",
        "a/.Git/hooks/pre-commit",
        "Self/x.md",
        "SELF.YAML",
    ] {
        let err = fx.memory.write_page(bad, "evil", "x").await.unwrap_err();
        assert!(matches!(err, MemoryError::InvalidPath), "{bad}: {err}");
    }
    assert!(!fx.memory.root().join(".git/x").exists());
    assert!(!fx.memory.root().join(".GIT/x").exists());
    assert!(
        std::fs::read_to_string(fx.memory.root().join("rules.md"))
            .unwrap()
            .contains("original rule")
    );

    fx.memory
        .write_page("work/Notes.md", "one", "n")
        .await
        .unwrap();
    let err = fx
        .memory
        .write_page("work/notes.md", "two", "n")
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::CaseCollision(ref p) if p == "work/Notes.md"));
    let err = fx
        .memory
        .write_page("WORK2/x.md", "x", "n")
        .await
        .map(|_| ());
    assert!(err.is_ok(), "unrelated names still work");
    let err = fx
        .memory
        .write_page("Work2/y.md", "y", "n")
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::CaseCollision(_)));
    assert_eq!(
        std::fs::read_to_string(fx.memory.root().join("work/Notes.md")).unwrap(),
        "one"
    );
}

#[tokio::test]
async fn managed_rules_single_source_renders_block_signals_and_rejects_secrets() {
    let fx = MemFixture::new();
    let secret = "hub_secret_for_rules_test_999";
    fx.base.secrets.register(secret);
    let mut rx = fx.memory.subscribe_rules();
    assert!(rx.borrow().is_none());

    let (write_res, managed) = fx
        .memory
        .write_long_term_rules(
            "# Writing Preferences\r\n- Panoramas first, details second.\r\n- Keep answers concise.\r\n",
            Some("set baseline rules"),
        )
        .await
        .unwrap();
    assert_eq!(write_res.path, LONG_TERM_RULES_PATH);
    // Same normalization and hash the node uses (review #15).
    assert_eq!(
        managed.hash,
        ut_protocol::mcp::hash_rules_text(&managed.text)
    );
    assert_eq!(
        managed,
        ut_protocol::mcp::managed_rules(
            "# Writing Preferences\n- Panoramas first, details second.\n- Keep answers concise."
        )
    );
    assert!(rx.has_changed().unwrap());
    assert_eq!(rx.borrow_and_update().as_ref(), Some(&managed));

    let block = render_managed_block(&managed);
    assert!(block.starts_with(&format!("{MANAGED_START_PREFIX}{} -->\n", managed.hash)));
    assert!(block.ends_with(MANAGED_END_MARKER));
    assert_eq!(fx.memory.read_managed_rules().await.unwrap(), managed);

    let err = fx
        .memory
        .write_long_term_rules(&format!("Never share {secret}"), None)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        MemoryError::Rules(RulesError::ContainsSecret)
    ));
    let synth_tok = format!("ut1.{}.{}", "aabbccddeeff0011", "1122334455667788");
    let err2 = fx
        .memory
        .write_long_term_rules(&format!("token {synth_tok}"), None)
        .await
        .unwrap_err();
    assert!(matches!(
        err2,
        MemoryError::Rules(RulesError::ContainsSecret)
    ));
    let err3 = fx
        .memory
        .write_long_term_rules("hello\n<!-- UT:MANAGED:END -->\nevil", None)
        .await
        .unwrap_err();
    assert!(matches!(
        err3,
        MemoryError::Rules(RulesError::ContainsManagedMarker)
    ));
    assert_eq!(fx.memory.history(10).await.unwrap().len(), 1);
    assert!(!rx.has_changed().unwrap());
}

/// Reviews #3, #5, #17: actual returned content per source, not just allow/deny.
#[tokio::test]
async fn mcp_memory_self_and_rules_return_only_what_each_scope_may_see() {
    let fx = MemFixture::new();
    fx.memory
        .write_page(
            "self.yaml",
            "# born 1990-01-01 in DemoCity\nsummary: should never be shown\nbirth:\n  year: 1990\n  city: DemoCity\n",
            "seed profile",
        )
        .await
        .unwrap();
    fx.memory
        .write_page(
            "self/rhythm.md",
            "---\nsummary: steady weekly rhythm\n---\n# Rhythm\nFirst private line.\nFourth private line.\n",
            "seed rhythm",
        )
        .await
        .unwrap();
    fx.memory
        .write_page(
            "self/plain.md",
            "# Plain\nNo summary field here.\n",
            "seed plain",
        )
        .await
        .unwrap();
    fx.memory
        .write_page(
            "work/roadmap.md",
            "# Roadmap\nMilestone 1 ready.\n",
            "seed work",
        )
        .await
        .unwrap();
    // ※ review #5: not under work/ or projects/ → owner.
    fx.memory
        .write_page(
            "notes.md",
            "# Notes\nMilestone diary, private.\n",
            "seed notes",
        )
        .await
        .unwrap();

    let owner_dm = fx.issue("r_dm", OriginKind::Owner, Venue::Dm).await;
    let owner_grp = fx.issue("r_grp", OriginKind::Owner, Venue::Group).await;
    let job = fx.issue("r_job", OriginKind::Job, Venue::Client).await;

    // Owner DM: everything.
    let prof = fx.call(&owner_dm, "untread.self_profile", json!({})).await;
    assert!(prof.ok, "{prof:?}");
    assert_eq!(prof.result["parsed"]["birth"]["city"], "DemoCity");
    let full = fx
        .call(
            &owner_dm,
            "untread.self_read",
            json!({ "path": "self/rhythm.md" }),
        )
        .await;
    assert!(
        full.result["content"]
            .as_str()
            .unwrap()
            .contains("Fourth private line")
    );

    // Owner in a group: no body, only the explicit summary field.
    let grp = fx
        .call(
            &owner_grp,
            "untread.self_read",
            json!({ "path": "self/rhythm.md" }),
        )
        .await;
    assert!(grp.ok, "{grp:?}");
    assert!(grp.result.get("content").is_none());
    assert_eq!(grp.result["summary"], "steady weekly rhythm");
    assert!(!grp.result.to_string().contains("private line"));
    let plain = fx
        .call(
            &owner_grp,
            "untread.self_read",
            json!({ "path": "plain.md" }),
        )
        .await;
    assert!(plain.ok);
    assert!(plain.result["summary"].is_null());
    assert!(!plain.result.to_string().contains("No summary field"));
    // Review #3 regression: the birth profile through self_read gives title and size only, the same
    // answer self_profile's denial implies.
    let birth = fx
        .call(
            &owner_grp,
            "untread.self_read",
            json!({ "path": "self.yaml" }),
        )
        .await;
    assert!(birth.ok, "{birth:?}");
    let s = birth.result.to_string();
    assert!(
        !s.contains("DemoCity") && !s.contains("1990") && !s.contains("never be shown"),
        "{s}"
    );
    assert_eq!(birth.result["title"], "self");
    assert!(birth.result["bytes"].as_u64().unwrap() > 0);
    assert!(
        !fx.call(&owner_grp, "untread.self_profile", json!({}))
            .await
            .ok
    );

    // Job: self_list only, titles + sizes + explicit summaries.
    let list = fx.call(&job, "untread.self_list", json!({})).await;
    assert!(list.ok, "{list:?}");
    let s = list.result.to_string();
    for leaked in [
        "DemoCity",
        "1990",
        "never be shown",
        "private line",
        "No summary field",
    ] {
        assert!(!s.contains(leaked), "{leaked} leaked: {s}");
    }
    let items = list.result["items"].as_array().unwrap();
    let paths: Vec<&str> = items.iter().map(|i| i["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["self.yaml", "self/plain.md", "self/rhythm.md"]);
    assert_eq!(items[2]["summary"], "steady weekly rhythm");
    assert!(
        !fx.call(&job, "untread.self_read", json!({ "path": "rhythm.md" }))
            .await
            .ok
    );

    // Memory visibility closed by default.
    let notes = fx
        .call(&job, "untread.memory_read", json!({ "path": "notes.md" }))
        .await;
    assert!(!notes.ok);
    let hits = fx
        .call(
            &job,
            "untread.memory_search",
            json!({ "query": "Milestone" }),
        )
        .await;
    let hits = hits.result["hits"].as_array().unwrap().clone();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["path"], "work/roadmap.md");
    let owner_hits = fx
        .call(
            &owner_dm,
            "untread.memory_search",
            json!({ "query": "Milestone" }),
        )
        .await;
    assert_eq!(owner_hits.result["hits"].as_array().unwrap().len(), 2);
    assert!(
        !fx.call(
            &job,
            "untread.memory_write",
            json!({ "path": "notes.md", "content": "x" })
        )
        .await
        .ok
    );
    assert!(
        fx.call(
            &job,
            "untread.memory_write",
            json!({ "path": "work/x.md", "content": "x" })
        )
        .await
        .ok
    );
    assert!(
        !fx.call(
            &job,
            "untread.memory_write",
            json!({ "path": "rules.md", "content": "hijack" })
        )
        .await
        .ok
    );

    let rw = fx
        .call(
            &owner_dm,
            "untread.rules_write",
            json!({ "content": "- Be direct.\n- Open HTML in system browser." }),
        )
        .await;
    assert!(rw.ok, "{rw:?}");
    let hash = rw.result["managed_rules"]["hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let rr = fx.call(&job, "untread.rules_read", json!({})).await;
    assert_eq!(rr.result["managed_rules"]["hash"], hash.as_str());

    // Audit: full = profile + self_read (DM); item = 3 group self_reads + job self_list;
    // denied = group self_profile + job self_read + job memory_read/write of an owner path.
    let count = |g: &'static str| {
        let store = fx.base.store.clone();
        async move {
            store
                .read(move |c| {
                    Ok::<i64, StoreError>(c.query_row(
                        "SELECT count(*) FROM self_access WHERE grant = ?1",
                        [g],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap()
        }
    };
    assert_eq!(count("full").await, 2);
    assert_eq!(count("item").await, 4);
    assert_eq!(count("denied").await, 4);
}
