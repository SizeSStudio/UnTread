use std::sync::Arc;

use serde_json::{Value, json};
use ut_protocol::api::policy::Venue;
use ut_protocol::api::types::{OriginKind, SecretToken};
use ut_protocol::node::McpResult;

use super::*;
use crate::config::roles::{RoleTable, RolesHandle};
use crate::mcp::UntreadMcp;
use crate::mcp::tests::{TestFixture, node};
use crate::memory::repo::Crash;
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
            "---\nut_summary: steady weekly rhythm\n---\n# Rhythm\nFirst private line.\nFourth private line.\n",
            "seed rhythm",
        )
        .await
        .unwrap();
    // Round 2: a generic `summary:` (e.g. a machine-exported chart) is not a scoped summary.
    fx.memory
        .write_page(
            "self/chart.yaml",
            "summary: 1990 子时 紫微在命 DemoCity\nstars: []\n",
            "seed chart",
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
    assert_eq!(birth.result["title"], "self.yaml");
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
        "子时",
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
    assert_eq!(
        paths,
        [
            "self.yaml",
            "self/chart.yaml",
            "self/plain.md",
            "self/rhythm.md"
        ]
    );
    assert!(items[1]["summary"].is_null());
    assert_eq!(items[3]["summary"], "steady weekly rhythm");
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

    // Audit: full = profile + self_read (DM) + the owner-private hit of the DM memory_search (N9);
    // item = 3 group self_reads + job self_list;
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
    assert_eq!(count("full").await, 3);
    let searched: String = fx
        .base
        .store
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT target FROM self_access WHERE tool = 'memory_search'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(searched, "notes.md");
    assert_eq!(count("item").await, 4);
    assert_eq!(count("denied").await, 4);
}

fn head_of(fx: &MemFixture) -> String {
    gix::open(fx.memory.root())
        .unwrap()
        .head_id()
        .unwrap()
        .to_hex()
        .to_string()
}

/// Round 2 N6 (reproduced): writing over an existing directory used to swap the whole subtree for a
/// blob in `HEAD`, after which the hub could not start. Both shapes are refused before the commit.
#[tokio::test]
async fn writes_over_a_directory_or_under_a_file_are_refused_before_commit() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("projects/x/plan.md", "# Plan\n", "plan")
        .await
        .unwrap();
    fx.memory
        .write_page("work/a.md", "# A\n", "a")
        .await
        .unwrap();
    let head = head_of(&fx);

    let err = fx
        .memory
        .write_page("projects/x", "flattened", "oops")
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::PathIsDirectory(_)), "{err:?}");
    let err = fx
        .memory
        .write_page("work/a.md/b.md", "nested", "oops")
        .await
        .unwrap_err();
    assert!(
        matches!(err, MemoryError::ParentIsFile(ref p) if p == "work/a.md"),
        "{err:?}"
    );
    // A directory that exists only on disk counts too.
    std::fs::create_dir_all(fx.memory.root().join("work/scratch")).unwrap();
    std::fs::write(fx.memory.root().join("work/scratch/own.txt"), "mine").unwrap();
    let err = fx
        .memory
        .write_page("work/scratch", "x", "oops")
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::PathIsDirectory(_)), "{err:?}");

    assert_eq!(head_of(&fx), head);
    assert_eq!(
        std::fs::read_to_string(fx.memory.root().join("projects/x/plan.md")).unwrap(),
        "# Plan\n"
    );
    // The same repo still opens (the reported failure was a hub that could not start).
    let root = fx.memory.root().to_path_buf();
    let (store, secrets) = (fx.base.store.clone(), fx.base.secrets.clone());
    drop(fx.mcp);
    drop(fx.memory);
    let reopened = MemoryRepo::open(root, store, secrets).await.unwrap();
    assert_eq!(reopened.history(10).await.unwrap().len(), 2);
}

/// Round 2 N6/N10: a failure after the commit — here the caller's guard inside the indexing
/// transaction — puts `HEAD`, the file and `.git/index` back on the parent.
#[tokio::test]
async fn failed_guard_rolls_back_head_and_disk() {
    let fx = MemFixture::new();
    let first = fx
        .memory
        .write_page("work/a.md", "# A\nv1\n", "v1")
        .await
        .unwrap();

    let refuse: WriteGuard = Box::new(|_tx| Err("run ended".to_owned()));
    let err = fx
        .memory
        .write_page_guarded("work/a.md", "# A\nv2\n", "v2", Some(refuse))
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::Refused(_)), "{err:?}");
    let refuse: WriteGuard = Box::new(|_tx| Err("run ended".to_owned()));
    fx.memory
        .write_page_guarded("work/new.md", "# New\n", "new", Some(refuse))
        .await
        .unwrap_err();

    assert_eq!(head_of(&fx), first.commit_sha);
    assert_eq!(
        std::fs::read_to_string(fx.memory.root().join("work/a.md")).unwrap(),
        "# A\nv1\n"
    );
    assert!(!fx.memory.root().join("work/new.md").exists());
    assert_eq!(
        fx.indexed_head().await.as_deref(),
        Some(first.commit_sha.as_str())
    );
    let repo = gix::open(fx.memory.root()).unwrap();
    let index = repo.open_index().unwrap();
    assert_eq!(index.entries().len(), 1);
    assert!(!fx.memory.reconcile().await.unwrap());

    // First commit of an empty repo: rolling back leaves HEAD unborn again.
    let empty = MemFixture::new();
    let refuse: WriteGuard = Box::new(|_tx| Err("run ended".to_owned()));
    empty
        .memory
        .write_page_guarded("work/first.md", "# F\n", "f", Some(refuse))
        .await
        .unwrap_err();
    assert!(gix::open(empty.memory.root()).unwrap().head_id().is_err());
    assert!(!empty.memory.root().join("work/first.md").exists());
}

/// Round 2 N10: a memory write on behalf of a run that ended after `verify` lands nothing.
#[tokio::test]
async fn memory_write_of_a_run_that_ended_meanwhile_is_rolled_back() {
    let fx = MemFixture::new();
    let tok = fx.issue("r_live", OriginKind::Job, Venue::Workbench).await;
    let run = fx.base.tokens.verify(&tok, None).await.unwrap();
    fx.base
        .sql(
            "UPDATE runs SET status = 'done' WHERE id = 'r_live'",
            Vec::new(),
        )
        .await;
    let guard: WriteGuard =
        Box::new(move |tx| crate::mcp::token::ensure_run_live(tx, &run).map_err(|e| e.to_string()));
    let err = fx
        .memory
        .write_page_guarded("work/late.md", "late", "late", Some(guard))
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::Refused(_)), "{err:?}");
    assert!(gix::open(fx.memory.root()).unwrap().head_id().is_err());
    assert!(!fx.memory.root().join("work/late.md").exists());
}

/// Round 2 N6: at start, a `HEAD` file that cannot be put on disk (a directory is in the way) is a
/// warning, not a failed start.
#[tokio::test]
async fn reconcile_warns_instead_of_failing_on_unrestorable_files() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/x.md", "# X\n", "x")
        .await
        .unwrap();
    fx.memory
        .write_page("work/y.md", "# Y\n", "y")
        .await
        .unwrap();
    std::fs::remove_file(fx.memory.root().join("work/x.md")).unwrap();
    std::fs::create_dir_all(fx.memory.root().join("work/x.md")).unwrap();
    std::fs::remove_file(fx.memory.root().join("work/y.md")).unwrap();
    fx.base
        .sql(
            "UPDATE kv SET value_json = '\"stale\"' WHERE key = 'memory.head'",
            Vec::new(),
        )
        .await;
    assert!(fx.memory.reconcile().await.unwrap());
    assert!(fx.memory.root().join("work/x.md").is_dir());
    assert_eq!(
        std::fs::read_to_string(fx.memory.root().join("work/y.md")).unwrap(),
        "# Y\n"
    );
}

/// Round 2 N7 (reproduced): reconcile used to overwrite the owner's uncommitted edits with `HEAD`.
/// ※ Round 3: crash leftovers are settled from the write journal (tests below); without one, a
/// `kv` behind `HEAD` only rebuilds the index and an existing file is never overwritten — not even
/// one that holds an older committed version (that used to be guessed to be a crash leftover).
#[tokio::test]
async fn reconcile_without_a_journal_never_overwrites_files() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/a.md", "# A\nv1\n", "v1")
        .await
        .unwrap();
    fx.memory
        .write_page("work/b.md", "# B\nv1\n", "b1")
        .await
        .unwrap();
    let v2 = fx
        .memory
        .write_page("work/a.md", "# A\nv2\n", "v2")
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();

    // a.md holds an older committed version, b.md a hand edit; `kv` is behind `HEAD`.
    std::fs::write(root.join("work/a.md"), "# A\nv1\n").unwrap();
    std::fs::write(root.join("work/b.md"), "# B\nmy own edit\n").unwrap();
    let before_v2 = fx.memory.history(3).await.unwrap()[1].sha.clone();
    fx.base
        .sql(
            "UPDATE kv SET value_json = ?1 WHERE key = 'memory.head'",
            vec![serde_json::Value::String(before_v2).to_string().into()],
        )
        .await;

    assert!(fx.memory.reconcile().await.unwrap());
    assert_eq!(
        std::fs::read_to_string(root.join("work/a.md")).unwrap(),
        "# A\nv1\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("work/b.md")).unwrap(),
        "# B\nmy own edit\n"
    );
    // The `ut.db` index follows git.
    assert_eq!(
        fx.indexed_head().await.as_deref(),
        Some(v2.commit_sha.as_str())
    );
    assert_eq!(fx.memory.search("v2", &["work"], 5).await.unwrap().len(), 1);
}

#[tokio::test]
async fn expected_content_conflict_is_create_only_and_preserves_latest() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/cas.md", "one", "one")
        .await
        .unwrap();
    let err = fx
        .memory
        .write_with_base(
            "work/cas.md",
            "two",
            "two",
            crate::memory::repo::WriteBase::Match(None),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::Conflict(path) if path == "work/cas.md"));
    assert_eq!(
        fx.memory
            .read_page("work/cas.md")
            .await
            .unwrap()
            .unwrap()
            .content,
        "one"
    );
    fx.memory
        .write_long_term_rules("- old", None)
        .await
        .unwrap();
    let err = fx
        .memory
        .write_rules_if_unchanged("- two", None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::Conflict(path) if path == "rules.md"));
}

#[tokio::test]
async fn guarded_rules_decision_rolls_back_sql_and_git_together() {
    let fx = MemFixture::new();
    let (original, _) = fx
        .memory
        .write_rules_if_unchanged("- old", None, None)
        .await
        .unwrap();
    let rx = fx.memory.subscribe_rules();
    let stale = fx
        .memory
        .write_rules_if_unchanged(
            "- new",
            Some("- old"),
            Some(Box::new(|_| panic!("guard ran before raw baseline check"))),
        )
        .await;
    assert!(matches!(stale, Err(MemoryError::Conflict(_))));
    let decision = || -> WriteGuard {
        Box::new(|tx| {
            tx.execute(
                "INSERT INTO kv(key,value_json,updated_at) VALUES ('cas-test','1',0)",
                [],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
    };
    // Force failure after the guard returned Ok and Git already moved HEAD.
    fx.base.sql("CREATE TRIGGER fail_rules BEFORE UPDATE ON memory_docs WHEN NEW.path='rules.md' BEGIN SELECT RAISE(ABORT, 'injected'); END", vec![]).await;
    let saved = fx
        .memory
        .write_rules_if_unchanged("- new", Some("- old\n"), Some(decision()))
        .await;
    assert!(matches!(saved, Err(MemoryError::Store(_))));
    assert_eq!(head_of(&fx), original.commit_sha);
    assert_eq!(fx.indexed_head().await.unwrap(), original.commit_sha);
    assert_eq!(
        fx.memory
            .read_page("rules.md")
            .await
            .unwrap()
            .unwrap()
            .content,
        "- old\n"
    );
    assert!(!rx.has_changed().unwrap());
    assert_eq!(
        fx.base
            .count("SELECT count(*) FROM kv WHERE key='cas-test'")
            .await,
        0
    );
    fx.base.sql("DROP TRIGGER fail_rules", vec![]).await;
    let (write, _) = fx
        .memory
        .write_rules_if_unchanged("- new", Some("- old\n"), Some(decision()))
        .await
        .unwrap();
    assert_eq!(fx.indexed_head().await.unwrap(), write.commit_sha);
    assert!(rx.has_changed().unwrap());
    assert_eq!(
        fx.base
            .count("SELECT count(*) FROM kv WHERE key='cas-test'")
            .await,
        1
    );
}

#[tokio::test]
async fn memory_search_reports_revision_and_dirty_scope_without_disk_snippets() {
    let fx = MemFixture::new();
    let full = &["owner", "personal", "work"];
    let write = fx
        .memory
        .write_page("work/search.md", "# 项目说明\n旧排班方案\n", "search")
        .await
        .unwrap();
    let result = fx
        .memory
        .search_with_coverage("旧", full, 10)
        .await
        .unwrap();
    assert_eq!(result.hits[0].revision, write.commit_sha);
    assert_eq!(result.hits[0].content_hash, write.content_hash);
    assert_eq!(result.hits[0].snippet, "旧排班方案");
    assert_eq!(result.coverage.status, "complete");
    std::fs::write(
        fx.memory.root().join("work/search.md"),
        "# 改动\n旧记录已改成新版本",
    )
    .unwrap();
    let dirty = fx
        .memory
        .search_with_coverage("旧", full, 10)
        .await
        .unwrap();
    assert_eq!(dirty.coverage.status, "partial");
    assert!(dirty.hits[0].dirty);
    assert_eq!(dirty.hits[0].title, "项目说明");
    assert_eq!(dirty.hits[0].snippet, "旧排班方案");
    assert_eq!(dirty.hits[0].revision, write.commit_sha);
    let missing = fx
        .memory
        .search_with_coverage("新版本", full, 10)
        .await
        .unwrap();
    assert!(missing.hits.is_empty());
    assert_eq!(missing.coverage.status, "partial");
    assert_eq!(
        missing.coverage.reasons,
        ["working_tree_changed_since_index"]
    );
}

#[tokio::test]
async fn mcp_writes_require_the_entire_raw_base_even_for_sliced_reads() {
    let fx = MemFixture::new();
    let owner = fx
        .issue("cas_owner", OriginKind::Owner, Venue::Client)
        .await;
    for (write, read, path) in [
        ("memory_write", "memory_read", "work/cas.md"),
        ("self_write", "self_read", "self/cas.md"),
    ] {
        let created = fx
            .call(&owner, write, json!({"path":path,"content":"原文🍋\n"}))
            .await;
        assert!(created.ok, "{created:?}");
        let base = fx
            .call(&owner, read, json!({"path":path,"max_chars":1}))
            .await;
        assert_eq!(base.result["content_hash"], created.result["content_hash"]);
        let hash = base.result["content_hash"].as_str().unwrap();
        assert_eq!(hash.len(), 64);
        let write_one = json!({"path":path,"content":"一","expected_content_hash":hash});
        let write_two = json!({"path":path,"content":"二","expected_content_hash":hash});
        let (one, two) = tokio::join!(
            fx.call(&owner, write, write_one),
            fx.call(&owner, write, write_two)
        );
        assert_ne!(one.ok, two.ok, "{one:?} {two:?}");
        let legacy = fx
            .call(&owner, write, json!({"path":path,"content":"stale"}))
            .await;
        assert!(
            !legacy.ok
                && legacy.result["error"]
                    .as_str()
                    .unwrap()
                    .contains("conflict")
        );
        assert_eq!(
            fx.memory.read_page(path).await.unwrap().unwrap().content,
            if one.ok { "一" } else { "二" }
        );
    }
    let new_rules = fx.call(&owner, "rules_read", json!({})).await;
    assert!(new_rules.result["content_hash"].is_null());
    let original = fx
        .call(&owner, "rules_write", json!({"content":"- rule"}))
        .await;
    let read = fx.call(&owner, "rules_read", json!({})).await;
    assert_eq!(read.result["content_hash"], original.result["content_hash"]);
    assert_ne!(
        read.result["content_hash"],
        read.result["managed_rules"]["hash"]
    );
    std::fs::write(fx.memory.root().join("rules.md"), "- rule\r\n").unwrap();
    let mut args =
        json!({"content":"- changed","expected_content_hash":read.result["content_hash"]});
    assert!(!fx.call(&owner, "rules_write", args.clone()).await.ok);
    args["path"] = json!("rules.md");
    assert!(!fx.call(&owner, "memory_write", args.clone()).await.ok);
    let latest = fx.call(&owner, "rules_read", json!({})).await;
    args["expected_content_hash"] = latest.result["content_hash"].clone();
    assert!(fx.call(&owner, "memory_write", args).await.ok);
    assert!(
        !fx.call(&owner, "rules_write", json!({"content":"- legacy"}))
            .await
            .ok
    );
}

#[tokio::test]
async fn search_coverage_scopes_limits_and_late_unicode() {
    let fx = MemFixture::new();
    let owner = fx
        .issue("search_owner", OriginKind::Owner, Venue::Client)
        .await;
    let job = fx
        .issue("search_job", OriginKind::Job, Venue::Workbench)
        .await;
    fx.memory
        .write_page(
            "work/a.md",
            &format!("{}夜排班细则", "İ🍋旧".repeat(300)),
            "late",
        )
        .await
        .unwrap();
    fx.memory
        .write_page("self/private.md", "私有证据", "private")
        .await
        .unwrap();
    std::fs::write(fx.memory.root().join("self/private.md"), "未收录私有变化").unwrap();
    let result = fx
        .call(&job, "memory_search", json!({"query":"夜排班 细则"}))
        .await
        .result;
    assert_eq!(result["coverage"]["status"], "partial");
    assert_eq!(
        result["coverage"]["reasons"],
        json!(["scope_restricted", "snippet_truncated"])
    );
    assert!(
        result["hits"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("夜排班细则")
    );
    assert_eq!(result["hits"][0]["dirty"], false);
    assert!(!result.to_string().contains("private.md"));
    fx.memory
        .write_page("work/b.md", "夜排班", "second")
        .await
        .unwrap();
    let limited = fx
        .call(&owner, "memory_search", json!({"query":"夜排班","limit":1}))
        .await
        .result;
    assert_eq!(limited["hits"].as_array().unwrap().len(), 1);
    assert!(
        limited["coverage"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("result_limit"))
    );
    fx.memory
        .write_page("self/private.md", "私有证据", "restore")
        .await
        .unwrap();
    let none = fx
        .call(&owner, "memory_search", json!({"query":"没有这个词"}))
        .await
        .result;
    assert_eq!(none["coverage"]["status"], "not_found");
    assert_eq!(none["coverage"]["reasons"], json!(["no_match"]));
}

#[tokio::test]
async fn normalized_rules_limit_includes_persisted_newline() {
    let fx = MemFixture::new();
    let text = "x".repeat(MAX_RULES_BYTES - 1);
    let (write, managed) = fx
        .memory
        .write_long_term_rules(&format!("{text}  \r\n"), None)
        .await
        .unwrap();
    assert_eq!(write.bytes, MAX_RULES_BYTES);
    assert_eq!(managed, fx.memory.read_managed_rules().await.unwrap());
    assert!(matches!(
        fx.memory
            .write_long_term_rules(&"x".repeat(MAX_RULES_BYTES), None)
            .await,
        Err(MemoryError::Rules(RulesError::TooLarge { .. }))
    ));
    assert_eq!(head_of(&fx), write.commit_sha);
}

/// Round 2 N13: only `rules.md` itself goes through the rules channel; `rules/…` is an ordinary
/// (owner-visibility) path and never rewrites `rules.md`.
#[tokio::test]
async fn only_rules_md_takes_the_rules_channel() {
    let fx = MemFixture::new();
    let owner = fx
        .issue("r_rules_o", OriginKind::Owner, Venue::Client)
        .await;
    let job = fx
        .issue("r_rules_j", OriginKind::Job, Venue::Workbench)
        .await;
    let rw = fx
        .call(
            &owner,
            "untread.rules_write",
            json!({ "content": "- Be direct." }),
        )
        .await;
    assert!(rw.ok, "{rw:?}");

    let w = fx
        .call(
            &owner,
            "untread.memory_write",
            json!({ "path": "rules/draft.md", "content": "- something else" }),
        )
        .await;
    assert!(w.ok, "{w:?}");
    assert!(w.result.get("managed_rules").is_none());
    assert_eq!(w.result["path"], "rules/draft.md");
    assert_eq!(
        std::fs::read_to_string(fx.memory.root().join("rules.md")).unwrap(),
        "- Be direct.\n"
    );
    let denied = fx
        .call(
            &job,
            "untread.memory_write",
            json!({ "path": "rules/draft.md", "content": "x" }),
        )
        .await;
    assert!(!denied.ok, "{denied:?}");
}

/// Round 2 N1 (底线, reproduced on this branch): `self_profile` on an owner run in a personal thread
/// that belongs to a project returned the birth info. With hub-core's venue rule that run is on the
/// workbench: no profile, and `self_read` of the profile gives title and size only. The same holds
/// for another person's DM and a personal task lane; the owner's own DM still gets it.
#[tokio::test]
async fn self_profile_never_reaches_project_threads_other_dms_or_tasks() {
    let fx = MemFixture::new();
    fx.memory
        .write_page(
            "self.yaml",
            "birth:\n  year: 1987\n  city: FableTown\n",
            "seed profile",
        )
        .await
        .unwrap();
    fx.base
        .sql(
            "INSERT INTO projects(id, slug, name, root_path, created_at, updated_at)
             VALUES ('pj_n1m', 'n1m', 'N1M', '/n1m', 0, 0)",
            Vec::new(),
        )
        .await;
    for (i, (lane, kind, project)) in [
        ("th_n1m_proj", "general", true),
        ("feishu:dm:colleague", "feishu", false),
        ("task:t_n1m", "task", false),
    ]
    .into_iter()
    .enumerate()
    {
        let run = format!("r_n1m_{i}");
        fx.base
            .seed_run(lane, kind, "personal", &run, OriginKind::Owner, None)
            .await;
        if project {
            fx.base
                .sql(
                    "UPDATE lanes SET project_id = 'pj_n1m' WHERE id = ?1",
                    vec![lane.to_owned().into()],
                )
                .await;
        }
        let tok = fx.base.issue_on(lane, &run, OriginKind::Owner, None).await;
        let prof = fx.call(&tok, "untread.self_profile", json!({})).await;
        assert!(!prof.ok, "{lane}: {prof:?}");
        let read = fx
            .call(&tok, "untread.self_read", json!({ "path": "self.yaml" }))
            .await;
        // Results only: the call id is random and once contained "1987" (CI flake, 12-10).
        let text = format!("{} {}", prof.result, read.result);
        assert!(
            !text.contains("FableTown") && !text.contains("1987"),
            "{lane}: {text}"
        );
    }
    let own_dm = fx.issue("r_n1m_dm", OriginKind::Owner, Venue::Dm).await;
    let prof = fx.call(&own_dm, "untread.self_profile", json!({})).await;
    assert!(prof.ok, "{prof:?}");
    assert_eq!(prof.result["parsed"]["birth"]["city"], "FableTown");
}

/// Bytes of `rel` in commit `sha` (`None` if absent).
fn file_at(fx: &MemFixture, sha: &str, rel: &str) -> Option<String> {
    let repo = gix::open(fx.memory.root()).unwrap();
    let id = gix::ObjectId::from_hex(sha.as_bytes()).unwrap();
    let tree = repo.find_commit(id).unwrap().tree().unwrap();
    let entry = tree.lookup_entry_by_path(rel).unwrap()?;
    let blob = repo.find_object(entry.object_id()).unwrap();
    Some(String::from_utf8(blob.data.clone()).unwrap())
}

fn journal_exists(fx: &MemFixture) -> bool {
    fx.memory.root().join(".git/ut-write.journal").exists()
}

/// Drops every handle on the repo (releasing its lock) and opens it again the way the hub starts.
async fn restart(fx: MemFixture) -> (MemoryRepo, TestFixture) {
    let root = fx.memory.root().to_path_buf();
    let (store, secrets) = (fx.base.store.clone(), fx.base.secrets.clone());
    let MemFixture { base, memory, mcp } = fx;
    drop(mcp);
    drop(memory);
    (MemoryRepo::open(root, store, secrets).await.unwrap(), base)
}

/// ※ Round 3 new finding 6 (底线): outside `Full`, an owner-private document's title is its file
/// name — a `# ` heading can carry birth data. Only an explicit `ut_summary:` adds text. `Full` is
/// unchanged.
#[tokio::test]
async fn scoped_titles_are_file_names_never_body_lines() {
    let fx = MemFixture::new();
    fx.memory
        .write_page(
            "self/notes.md",
            "# 1990-01-01 08:00 生于 DemoCity\nprivate body\n",
            "seed notes",
        )
        .await
        .unwrap();
    fx.memory
        .write_page(
            "self/rhythm.md",
            "---\nut_summary: steady weekly rhythm\n---\n# Rhythm 1990\nbody\n",
            "seed rhythm",
        )
        .await
        .unwrap();

    for venue in [Venue::Group, Venue::Workbench] {
        let tok = fx
            .issue(&format!("r_t6_{venue:?}"), OriginKind::Owner, venue)
            .await;
        let list = fx.call(&tok, "untread.self_list", json!({})).await;
        assert!(list.ok, "{list:?}");
        let text = list.result.to_string();
        assert!(!text.contains("1990"), "{venue:?}: {text}");
        let items = list.result["items"].as_array().unwrap();
        let notes = items.iter().find(|i| i["path"] == "self/notes.md").unwrap();
        assert_eq!(notes["title"], json!("notes.md"));
        let rhythm = items
            .iter()
            .find(|i| i["path"] == "self/rhythm.md")
            .unwrap();
        assert_eq!(rhythm["title"], json!("rhythm.md"));
        assert_eq!(rhythm["summary"], json!("steady weekly rhythm"));

        let read = fx
            .call(&tok, "untread.self_read", json!({ "path": "notes.md" }))
            .await;
        assert!(read.ok, "{read:?}");
        assert_eq!(read.result["title"], json!("notes.md"));
        assert!(!read.result.to_string().contains("1990"), "{read:?}");
    }

    // `Full`: the heading as before.
    let tok = fx
        .issue("r_t6_full", OriginKind::Owner, Venue::Client)
        .await;
    let read = fx
        .call(&tok, "untread.self_read", json!({ "path": "notes.md" }))
        .await;
    assert_eq!(
        read.result["title"],
        json!("1990-01-01 08:00 生于 DemoCity")
    );
}

/// ※ Round 3 new finding 4 (reproduced): an agent write over a file the owner edited by hand used to
/// replace the edit with nothing in git to recover it from. The disk version is committed first.
#[tokio::test]
async fn agent_write_first_commits_the_owners_uncommitted_edit() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/a.md", "# A\nv1\n", "v1")
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();
    std::fs::write(root.join("work/a.md"), "# A\nmy hand edit\n").unwrap();
    std::fs::write(root.join("work/new.md"), "# New\nmine too\n").unwrap();

    let w = fx
        .memory
        .write_page("work/a.md", "# A\nagent v2\n", "agent v2")
        .await
        .unwrap();
    let w2 = fx
        .memory
        .write_page("work/new.md", "# New\nagent\n", "agent new")
        .await
        .unwrap();
    let hist = fx.memory.history(10).await.unwrap();
    let summaries: Vec<&str> = hist.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(
        summaries,
        [
            "agent new",
            "保存 owner 未提交的改动：work/new.md",
            "agent v2",
            "保存 owner 未提交的改动：work/a.md",
            "v1"
        ]
    );
    assert_eq!(
        file_at(&fx, &hist[3].sha, "work/a.md").as_deref(),
        Some("# A\nmy hand edit\n")
    );
    assert_eq!(
        file_at(&fx, &hist[1].sha, "work/new.md").as_deref(),
        Some("# New\nmine too\n")
    );
    assert_eq!(hist[2].sha, w.commit_sha);
    assert_eq!(hist[0].sha, w2.commit_sha);

    // A clean file gets no extra commit.
    fx.memory
        .write_page("work/a.md", "# A\nagent v3\n", "agent v3")
        .await
        .unwrap();
    assert_eq!(fx.memory.history(10).await.unwrap().len(), 6);

    // A refused write leaves the owner's edit where it was, uncommitted.
    std::fs::write(root.join("work/a.md"), "# A\nedit again\n").unwrap();
    let refuse: WriteGuard = Box::new(|_tx| Err("run ended".to_owned()));
    fx.memory
        .write_page_guarded("work/a.md", "x", "x", Some(refuse))
        .await
        .unwrap_err();
    assert_eq!(fx.memory.history(10).await.unwrap().len(), 6);
    assert_eq!(
        std::fs::read_to_string(root.join("work/a.md")).unwrap(),
        "# A\nedit again\n"
    );
}

/// ※ Round 3 new finding 5: the guard runs before anything is committed, in the same transaction.
#[tokio::test]
async fn guard_runs_before_the_commit() {
    let fx = MemFixture::new();
    let first = fx
        .memory
        .write_page("work/a.md", "# A\nv1\n", "v1")
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();
    let seen: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let seen_in_guard = Arc::clone(&seen);
    let guard: WriteGuard = Box::new(move |_tx| {
        let head = gix::open(&root)
            .unwrap()
            .head_id()
            .unwrap()
            .to_hex()
            .to_string();
        *seen_in_guard.lock().unwrap() = Some(head);
        Err("run ended".to_owned())
    });
    fx.memory
        .write_page_guarded("work/a.md", "# A\nv2\n", "v2", Some(guard))
        .await
        .unwrap_err();
    assert_eq!(
        seen.lock().unwrap().as_deref(),
        Some(first.commit_sha.as_str()),
        "the guard must see HEAD before any commit"
    );
    assert_eq!(head_of(&fx), first.commit_sha);
    assert!(!journal_exists(&fx));
}

/// ※ Round 3 new finding 5: a crash after `HEAD` moved but before `ut.db` indexed the write is
/// rolled back at start from the journal — a dead run's write does not land, and the owner's edit
/// it had saved first is back on disk.
#[tokio::test]
async fn crash_before_indexing_is_rolled_back_from_the_journal() {
    let fx = MemFixture::new();
    let v1 = fx
        .memory
        .write_page("work/a.md", "# A\nv1\n", "v1")
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();
    std::fs::write(root.join("work/a.md"), "# A\nhand\n").unwrap();
    fx.memory.crash_next_write(Crash::BeforeIndex);
    let err = fx
        .memory
        .write_page("work/a.md", "# A\nv2\n", "v2")
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::SimulatedCrash), "{err:?}");
    assert_ne!(head_of(&fx), v1.commit_sha, "the crash left HEAD moved");
    assert!(journal_exists(&fx));

    let (reopened, base) = restart(fx).await;
    let repo = gix::open(reopened.root()).unwrap();
    assert_eq!(repo.head_id().unwrap().to_hex().to_string(), v1.commit_sha);
    assert_eq!(
        std::fs::read_to_string(root.join("work/a.md")).unwrap(),
        "# A\nhand\n"
    );
    assert!(!root.join(".git/ut-write.journal").exists());
    assert!(
        reopened
            .search("v2", &["work"], 5)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(base.count("SELECT count(*) FROM memory_docs").await, 1);
}

/// ※ Round 3 new finding 5: a crash after `ut.db` indexed the write (journal not yet removed) is
/// rolled forward: the write stands.
#[tokio::test]
async fn crash_after_indexing_is_rolled_forward() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/a.md", "# A\nv1\n", "v1")
        .await
        .unwrap();
    fx.memory.crash_next_write(Crash::AfterIndex);
    let v2 = fx
        .memory
        .write_page("work/a.md", "# A\nv2\n", "v2")
        .await
        .unwrap();
    assert!(journal_exists(&fx));
    let root = fx.memory.root().to_path_buf();

    let (reopened, _base) = restart(fx).await;
    let repo = gix::open(reopened.root()).unwrap();
    assert_eq!(repo.head_id().unwrap().to_hex().to_string(), v2.commit_sha);
    assert_eq!(
        std::fs::read_to_string(root.join("work/a.md")).unwrap(),
        "# A\nv2\n"
    );
    assert!(!root.join(".git/ut-write.journal").exists());
    assert_eq!(reopened.search("v2", &["work"], 5).await.unwrap().len(), 1);
}

/// Round 3 #9 (reproduced): a `HEAD` blob that cannot be read, or a `.git/index` that cannot be
/// written, used to fail `open` — the hub would not start. Both are warnings now.
#[tokio::test]
async fn open_survives_unreadable_blobs_and_an_unwritable_git_index() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/x.md", "# X\nxray\n", "x")
        .await
        .unwrap();
    fx.memory
        .write_page("work/y.md", "# Y\nyankee\n", "y")
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();
    // Lose y.md's blob from the object store.
    let y_id = {
        let repo = gix::open(&root).unwrap();
        let tree = repo.head_commit().unwrap().tree().unwrap();
        tree.lookup_entry_by_path("work/y.md")
            .unwrap()
            .unwrap()
            .object_id()
            .to_hex()
            .to_string()
    };
    std::fs::remove_file(root.join(".git/objects").join(&y_id[..2]).join(&y_id[2..])).unwrap();
    // x.md is missing on disk (to be restored), and `.git/index` is locked by someone else.
    std::fs::remove_file(root.join("work/x.md")).unwrap();
    std::fs::write(root.join(".git/index.lock"), "").unwrap();
    fx.base
        .sql(
            "UPDATE kv SET value_json = '\"stale\"' WHERE key = 'memory.head'",
            Vec::new(),
        )
        .await;

    let (reopened, _base) = restart(fx).await;
    assert_eq!(
        std::fs::read_to_string(root.join("work/x.md")).unwrap(),
        "# X\nxray\n"
    );
    assert_eq!(
        reopened.search("xray", &["work"], 5).await.unwrap().len(),
        1
    );
    assert!(
        reopened
            .search("yankee", &["work"], 5)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Round 3 #10 (reproduced): a write used to rebuild `.git/index` from the tree, dropping what the
/// owner had staged for other paths. Only the written path's entry changes now.
#[tokio::test]
async fn write_keeps_what_the_owner_staged_elsewhere() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/a.md", "# A\nv1\n", "a")
        .await
        .unwrap();
    fx.memory
        .write_page("work/b.md", "# B\nv1\n", "b")
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();
    // The owner stages a new version of b.md (`git add`), without committing.
    let staged = {
        let repo = gix::open(&root).unwrap();
        let id = repo.write_blob(b"# B\nstaged\n").unwrap().detach();
        let mut index = repo.open_index().unwrap();
        let i = index.entry_index_by_path("work/b.md".into()).unwrap();
        index.entries_mut()[i].id = id;
        index.remove_tree();
        index
            .write(gix::index::write::Options::default(), Default::default())
            .unwrap();
        id
    };
    let w = fx
        .memory
        .write_page("work/a.md", "# A\nv2\n", "a2")
        .await
        .unwrap();
    let repo = gix::open(&root).unwrap();
    let index = repo.open_index().unwrap();
    let b = &index.entries()[index.entry_index_by_path("work/b.md".into()).unwrap()];
    assert_eq!(b.id, staged, "the owner's staged b.md is still staged");
    let a = &index.entries()[index.entry_index_by_path("work/a.md".into()).unwrap()];
    let tree = repo.head_commit().unwrap().tree().unwrap();
    assert_eq!(
        a.id,
        tree.lookup_entry_by_path("work/a.md")
            .unwrap()
            .unwrap()
            .object_id()
    );
    assert_eq!(repo.head_id().unwrap().to_hex().to_string(), w.commit_sha);
}

/// Round 3 #10: macOS stores names decomposed, so a composed and a decomposed spelling are one
/// file; the second is refused as a collision before anything is committed.
#[tokio::test]
async fn composed_and_decomposed_spellings_collide() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/café.md", "# C\n", "c")
        .await
        .unwrap();
    let head = head_of(&fx);
    let err = fx
        .memory
        .write_page("work/cafe\u{301}.md", "# D\n", "d")
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::CaseCollision(_)), "{err:?}");
    assert_eq!(head_of(&fx), head);
}

/// Round 4 #1 (reproduced): on a system account without `~/.gitconfig`, `gix` failed `move_head`
/// while writing the reflog. Runs in a child test process whose `HOME` is an empty `TempDir` (no
/// `unsafe` env mutation, never touches real `$HOME`).
#[tokio::test]
async fn write_succeeds_with_empty_home_and_no_global_gitconfig() {
    if std::env::var_os("UT_TEST_EMPTY_HOME_CHILD").is_none() {
        let empty_home = tempfile::TempDir::new().unwrap();
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "memory::tests::write_succeeds_with_empty_home_and_no_global_gitconfig",
                "--nocapture",
            ])
            .env("HOME", empty_home.path())
            .env("XDG_CONFIG_HOME", empty_home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("UT_TEST_EMPTY_HOME_CHILD", "1")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_COMMITTER_NAME")
            .env_remove("GIT_COMMITTER_EMAIL")
            .env_remove("GIT_AUTHOR_NAME")
            .env_remove("GIT_AUTHOR_EMAIL")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "empty-HOME child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(!home.join(".gitconfig").exists());

    // 1. Fresh repo initialized by `MemoryRepo::open_or_init`.
    let fx = MemFixture::new();
    let w = fx
        .memory
        .write_page("work/hello.md", "# Hello\nno global gitconfig\n", "init")
        .await
        .unwrap();
    assert_eq!(head_of(&fx), w.commit_sha);
    let cfg = std::fs::read_to_string(fx.memory.root().join(".git/config")).unwrap();
    assert!(
        cfg.contains("UnTread") && cfg.contains("ut@localhost"),
        "{cfg}"
    );

    // 2. Pre-existing repo (initialized without `[user]`) opened by `MemoryRepo::open`, plus
    //    rollback via `move_head`.
    let pre = tempfile::TempDir::new().unwrap();
    gix::init(pre.path()).unwrap();
    let pre_fx = TestFixture::new();
    let repo = MemoryRepo::open(pre.path(), pre_fx.store.clone(), pre_fx.secrets.clone())
        .await
        .unwrap();
    let w1 = repo
        .write_page("work/a.md", "# A\nv1\n", "v1")
        .await
        .unwrap();
    assert_eq!(
        gix::open(pre.path())
            .unwrap()
            .head_id()
            .unwrap()
            .to_hex()
            .to_string(),
        w1.commit_sha
    );
    let refuse: WriteGuard = Box::new(|_tx| Err("guard refused".to_owned()));
    let err = repo
        .write_page_guarded("work/a.md", "# A\nv2\n", "v2", Some(refuse))
        .await
        .unwrap_err();
    assert!(matches!(err, MemoryError::Refused(_)), "{err:?}");

    // 3. Existing custom local `[user]` is preserved.
    let custom = tempfile::TempDir::new().unwrap();
    gix::init(custom.path()).unwrap();
    let cfg_path = custom.path().join(".git/config");
    let mut raw = std::fs::read_to_string(&cfg_path).unwrap();
    raw.push_str("\n[user]\n\tname = Owner Custom\n\temail = owner@localhost\n");
    std::fs::write(&cfg_path, raw).unwrap();
    let custom_fx = TestFixture::new();
    let repo2 = MemoryRepo::open(
        custom.path(),
        custom_fx.store.clone(),
        custom_fx.secrets.clone(),
    )
    .await
    .unwrap();
    repo2.write_page("work/c.md", "# C\n", "c").await.unwrap();
    let cfg_after = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(
        cfg_after.contains("Owner Custom") && cfg_after.contains("owner@localhost"),
        "{cfg_after}"
    );
}

/// Round 4 #4 (reproduced): an owner manual `git commit` while the hub is running advances `HEAD`
/// past `kv['memory.head']`. The next hub write must not jump `kv['memory.head']` straight to the
/// new commit while leaving the owner's commit unindexed.
#[tokio::test]
async fn manual_git_commit_while_running_is_indexed_on_next_write() {
    let fx = MemFixture::new();
    fx.memory
        .write_page("work/old.md", "# Old\nobsolete_token\n", "seed old")
        .await
        .unwrap();
    let before_manual = fx
        .memory
        .write_page("work/a.md", "# A\nv1\n", "seed a")
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();

    // Owner manually commits: adds `work/hand.md`, updates `work/a.md`, deletes `work/old.md`.
    let manual_sha = {
        let repo = gix::open(&root).unwrap();
        let parent = repo.head_id().unwrap().detach();
        let base_tree = repo
            .find_commit(parent)
            .unwrap()
            .tree_id()
            .unwrap()
            .detach();
        let hand_blob = repo
            .write_blob(b"# Hand\nhand_written_keyword\n")
            .unwrap()
            .detach();
        let a_blob = repo
            .write_blob(b"# A\nowner_updated_keyword\n")
            .unwrap()
            .detach();
        let mut editor = repo.find_tree(base_tree).unwrap().edit().unwrap();
        editor
            .upsert("work/hand.md", gix::objs::tree::EntryKind::Blob, hand_blob)
            .unwrap();
        editor
            .upsert("work/a.md", gix::objs::tree::EntryKind::Blob, a_blob)
            .unwrap();
        editor.remove("work/old.md").unwrap();
        let new_tree = editor.write().unwrap().detach();
        let sig = gix::actor::Signature {
            name: "Owner".into(),
            email: "owner@localhost".into(),
            time: gix::date::Time::new(1_700_000_000, 0),
        };
        let mut buf = gix::date::parse::TimeBuf::default();
        let sig_ref = sig.to_ref(&mut buf);
        let commit_id = repo
            .new_commit_as(sig_ref, sig_ref, "owner manual commit", new_tree, [parent])
            .unwrap()
            .id;
        let head_name = repo.head_name().unwrap().unwrap();
        repo.reference(
            head_name,
            commit_id,
            gix::refs::transaction::PreviousValue::MustExistAndMatch(gix::refs::Target::Object(
                parent,
            )),
            "manual commit",
        )
        .unwrap();
        std::fs::write(root.join("work/hand.md"), "# Hand\nhand_written_keyword\n").unwrap();
        std::fs::write(root.join("work/a.md"), "# A\nowner_updated_keyword\n").unwrap();
        std::fs::remove_file(root.join("work/old.md")).unwrap();
        commit_id.to_hex().to_string()
    };
    assert_eq!(head_of(&fx), manual_sha);
    assert_eq!(
        fx.indexed_head().await.as_deref(),
        Some(before_manual.commit_sha.as_str())
    );

    // Hub writes another page while running: must index both the owner's manual commit and this write.
    let agent_write = fx
        .memory
        .write_page("work/agent.md", "# Agent\nagent_keyword\n", "agent write")
        .await
        .unwrap();
    assert_eq!(
        fx.indexed_head().await.as_deref(),
        Some(agent_write.commit_sha.as_str())
    );
    let hand_hits = fx
        .memory
        .search("hand_written_keyword", &["work"], 5)
        .await
        .unwrap();
    assert_eq!(hand_hits.len(), 1);
    assert_eq!(hand_hits[0].path, "work/hand.md");
    let a_hits = fx
        .memory
        .search("owner_updated_keyword", &["work"], 5)
        .await
        .unwrap();
    assert_eq!(a_hits.len(), 1);
    assert_eq!(a_hits[0].path, "work/a.md");
    let agent_hits = fx
        .memory
        .search("agent_keyword", &["work"], 5)
        .await
        .unwrap();
    assert_eq!(agent_hits.len(), 1);
    assert_eq!(agent_hits[0].path, "work/agent.md");
    assert!(
        fx.memory
            .search("obsolete_token", &["work"], 5)
            .await
            .unwrap()
            .is_empty(),
        "file deleted in owner's manual commit must leave the index"
    );
}

/// Follow-up (item 4): after a manual commit in `agent-home`, syncing `memory_docs` / `memory_fts`
/// uses an incremental tree diff (leaving unchanged paths' `commit_sha` untouched) and skips
/// binary and oversized blobs (also purging stale index rows if a text file turns binary/oversized).
#[tokio::test]
async fn incremental_tree_diff_after_manual_commit_skips_binary_and_oversized_blobs() {
    let fx = MemFixture::new();
    let keep = fx
        .memory
        .write_page(
            "work/unchanged.md",
            "# Keep\nunchanged_marker\n",
            "seed keep",
        )
        .await
        .unwrap();
    fx.memory
        .write_page(
            "work/becomes_bin.md",
            "# BinSoon\nold_text_marker\n",
            "seed bin",
        )
        .await
        .unwrap();
    fx.memory
        .write_page(
            "work/becomes_big.md",
            "# BigSoon\nold_big_marker\n",
            "seed big",
        )
        .await
        .unwrap();
    let root = fx.memory.root().to_path_buf();

    // Helper: create a manual git commit directly via gix.
    let commit_manual = |edits: Vec<(&str, Option<Vec<u8>>)>| {
        let repo = gix::open(&root).unwrap();
        let parent = repo.head_id().unwrap().detach();
        let base_tree = repo
            .find_commit(parent)
            .unwrap()
            .tree_id()
            .unwrap()
            .detach();
        let mut editor = repo.find_tree(base_tree).unwrap().edit().unwrap();
        for (path, data) in &edits {
            match data {
                Some(bytes) => {
                    let blob = repo.write_blob(bytes).unwrap().detach();
                    editor
                        .upsert(*path, gix::objs::tree::EntryKind::Blob, blob)
                        .unwrap();
                    let full = root.join(path);
                    if let Some(p) = full.parent() {
                        std::fs::create_dir_all(p).unwrap();
                    }
                    std::fs::write(full, bytes).unwrap();
                }
                None => {
                    editor.remove(*path).unwrap();
                    let _ = std::fs::remove_file(root.join(path));
                }
            }
        }
        let new_tree = editor.write().unwrap().detach();
        let sig = gix::actor::Signature {
            name: "Owner".into(),
            email: "owner@localhost".into(),
            time: gix::date::Time::new(1_700_000_001, 0),
        };
        let mut buf = gix::date::parse::TimeBuf::default();
        let sig_ref = sig.to_ref(&mut buf);
        let commit_id = repo
            .new_commit_as(sig_ref, sig_ref, "manual edit", new_tree, [parent])
            .unwrap()
            .id;
        let head_name = repo.head_name().unwrap().unwrap();
        repo.reference(
            head_name,
            commit_id,
            gix::refs::transaction::PreviousValue::MustExistAndMatch(gix::refs::Target::Object(
                parent,
            )),
            "manual commit",
        )
        .unwrap();
        commit_id.to_hex().to_string()
    };

    let oversized = vec![b'a'; super::repo::MAX_INDEX_BLOB_BYTES + 1];
    let binary = vec![0x89, b'P', b'N', b'G', 0x00, 0xff, b'x'];
    let _manual_sha = commit_manual(vec![
        (
            "work/added.md",
            Some(b"# Added\nmanual_added_token\n".to_vec()),
        ),
        ("work/photo.png", Some(binary.clone())),
        ("work/huge.md", Some(oversized.clone())),
        ("work/becomes_bin.md", Some(binary)),
        ("work/becomes_big.md", Some(oversized)),
    ]);

    // Hub write triggers incremental tree diff inside the write transaction.
    let agent = fx
        .memory
        .write_page("work/agent.md", "# Agent\nagent_next_token\n", "agent")
        .await
        .unwrap();

    let doc_sha = |path: &'static str| {
        let store = fx.base.store.clone();
        async move {
            store
                .read(move |c| {
                    use rusqlite::OptionalExtension;
                    Ok::<_, StoreError>(
                        c.query_row(
                            "SELECT commit_sha FROM memory_docs WHERE path = ?1",
                            [path],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?,
                    )
                })
                .await
                .unwrap()
        }
    };

    // Unchanged file kept its original `commit_sha` — proof it was not wiped and re-indexed.
    assert_eq!(
        doc_sha("work/unchanged.md").await.as_deref(),
        Some(keep.commit_sha.as_str())
    );
    // Added and agent-written text files are indexed under the new HEAD.
    assert_eq!(
        doc_sha("work/added.md").await.as_deref(),
        Some(agent.commit_sha.as_str())
    );
    assert_eq!(
        doc_sha("work/agent.md").await.as_deref(),
        Some(agent.commit_sha.as_str())
    );
    assert_eq!(
        fx.memory
            .search("manual_added_token", &["work"], 5)
            .await
            .unwrap()
            .len(),
        1
    );
    // Binary and oversized blobs are skipped, and paths that turned binary/oversized were purged.
    for skipped in [
        "work/photo.png",
        "work/huge.md",
        "work/becomes_bin.md",
        "work/becomes_big.md",
    ] {
        assert_eq!(
            doc_sha(skipped).await,
            None,
            "{skipped} must not be in memory_docs"
        );
    }
    assert!(
        fx.memory
            .search("old_text_marker", &["work"], 5)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        fx.memory
            .search("old_big_marker", &["work"], 5)
            .await
            .unwrap()
            .is_empty()
    );

    // Reconcile after another manual commit while stopped is also incremental and skips binary/huge.
    let manual2 = commit_manual(vec![
        (
            "work/after_stop.md",
            Some(b"# Stop\nafter_stop_token\n".to_vec()),
        ),
        ("work/added.md", None),
    ]);
    assert!(fx.memory.reconcile().await.unwrap());
    assert_eq!(fx.indexed_head().await.as_deref(), Some(manual2.as_str()));
    assert_eq!(
        doc_sha("work/unchanged.md").await.as_deref(),
        Some(keep.commit_sha.as_str()),
        "reconcile must also keep unchanged rows untouched"
    );
    assert_eq!(doc_sha("work/added.md").await, None);
    assert_eq!(
        doc_sha("work/after_stop.md").await.as_deref(),
        Some(manual2.as_str())
    );
}

/// Regression (round-2 L5): when `prev_indexed`'s top-level commit/tree is still readable but a
/// nested subtree object from `prev_indexed` is missing/corrupt, `plan_tree_sync` logs a warning
/// and falls back to a full rebuild from the new `HEAD` instead of failing every write/reconcile.
#[tokio::test]
async fn l5_plan_tree_sync_falls_back_to_full_rebuild_when_old_subtree_is_corrupt() {
    let fx = MemFixture::new();
    let root = fx.memory.root().to_path_buf();

    // 1. Create a file inside a nested directory so `prev_indexed` has a dedicated subtree object.
    let first = fx
        .memory
        .write_page(
            "work/sub/old.md",
            "# Old\nold_subtree_token\n",
            "seed nested",
        )
        .await
        .unwrap();
    let prev_sha = first.commit_sha.clone();

    // Locate the loose object file for `work/sub` in `prev_indexed`.
    let old_sub_tree_hex = {
        let out = std::process::Command::new("git")
            .args(["rev-parse", &format!("{prev_sha}:work/sub")])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };

    // 2. Make a manual commit that replaces `work/sub/old.md` with `work/sub/new.md` so the new
    // `HEAD` has a brand-new `work/sub` subtree oid (keeping `HEAD` healthy while `old_sub_tree_hex`
    // belongs only to `prev_indexed`).
    std::fs::remove_file(root.join("work/sub/old.md")).unwrap();
    std::fs::write(root.join("work/sub/new.md"), "# New\nnew_subtree_token\n").unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .env("GIT_AUTHOR_NAME", "Owner")
            .env("GIT_AUTHOR_EMAIL", "owner@localhost")
            .env("GIT_COMMITTER_NAME", "Owner")
            .env("GIT_COMMITTER_EMAIL", "owner@localhost")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["add", "-A"]);
    git(&["commit", "-m", "manual: replace work/sub file"]);

    // Delete `prev_indexed`'s `work/sub` loose tree object so `old_tree_id` is readable at top
    // level but `diff_tree_pair` fails when descending into `work/sub`.
    let loose_obj = root
        .join(".git/objects")
        .join(&old_sub_tree_hex[..2])
        .join(&old_sub_tree_hex[2..]);
    assert!(
        loose_obj.exists(),
        "expected loose subtree object at {}",
        loose_obj.display()
    );
    std::fs::remove_file(&loose_obj).unwrap();

    // 3. `write_page` detects the manual commit, fails the incremental diff on the missing old
    // subtree, falls back to a full rebuild, and succeeds with the new index intact.
    let next = fx
        .memory
        .write_page(
            "work/after_corrupt.md",
            "# After\nrecovered_after_corrupt\n",
            "write after corrupt subtree",
        )
        .await
        .unwrap();
    assert_eq!(
        fx.indexed_head().await.as_deref(),
        Some(next.commit_sha.as_str())
    );
    assert!(
        fx.memory
            .search("old_subtree_token", &["work"], 5)
            .await
            .unwrap()
            .is_empty(),
        "stale doc from deleted file must be gone after full rebuild fallback"
    );
    assert_eq!(
        fx.memory
            .search("new_subtree_token", &["work"], 5)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        fx.memory
            .search("recovered_after_corrupt", &["work"], 5)
            .await
            .unwrap()
            .len(),
        1
    );
}
