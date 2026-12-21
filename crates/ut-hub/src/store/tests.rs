use rusqlite::params;
use tempfile::TempDir;

use super::*;

fn open(dir: &TempDir) -> Store {
    Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap()
}

fn insert_lane(tx: &WriteTx<'_>, id: &str) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT INTO lanes(id, kind, domain, role, created_at) VALUES (?1, 'general', 'work', 'main', ?2)",
        params![id, tx.now()],
    )
}

#[test]
fn creates_schema_and_reopens() {
    let dir = TempDir::new().unwrap();
    {
        let store = open(&dir);
        let (version, tables): (u32, i64) = store
            .read_blocking(|c| {
                Ok::<_, StoreError>((
                    schema::user_version(c)?,
                    c.query_row(
                        "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name IN ('lanes','runs','outbox','seat','timers','memory_fts','messages_fts')",
                        [],
                        |r| r.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(tables, 7);
        store
            .write_blocking(|tx| insert_lane(tx, "th_a").map_err(StoreError::from))
            .unwrap();
    }
    // Reopen: no re-migration, data kept, seq restored from disk.
    let store = open(&dir);
    assert_eq!(store.current_seq(), 1);
    let n: i64 = store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row("SELECT count(*) FROM lanes", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn refuses_newer_schema() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("ut.db");
    drop(Store::open(&path, StoreOptions::default()).unwrap());
    let c = Connection::open(&path).unwrap();
    c.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1))
        .unwrap();
    drop(c);
    let err = Store::open(&path, StoreOptions::default()).unwrap_err();
    assert!(matches!(err, StoreError::SchemaTooNew { .. }), "{err}");
}

#[test]
fn err_and_panic_roll_back_and_writer_survives() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let r: Result<(), StoreError> = store.write_blocking(|tx| {
        insert_lane(tx, "th_rolled")?;
        Err(StoreError::Closed)
    });
    assert!(r.is_err());
    let r: Result<(), StoreError> = store.write_blocking(|tx| {
        insert_lane(tx, "th_panicked")?;
        panic!("boom");
    });
    assert!(matches!(r, Err(StoreError::Panicked)));
    store
        .write_blocking(|tx| insert_lane(tx, "th_ok").map_err(StoreError::from))
        .unwrap();
    let ids: Vec<String> = store
        .read_blocking(|c| {
            let mut s = c.prepare("SELECT id FROM lanes")?;
            let v = s.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            Ok::<_, StoreError>(v)
        })
        .unwrap();
    assert_eq!(ids, vec!["th_ok".to_owned()]);
    // Rolled-back trigger rows are gone too: seq only counts the committed lane.
    assert_eq!(store.current_seq(), 1);
}

#[test]
fn readers_are_query_only() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let err = store
        .read_blocking(|c| {
            c.execute(
                "INSERT INTO kv(key, value_json, updated_at) VALUES ('x','1',0)",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap_err();
    assert!(
        err.to_string().contains("readonly")
            || err.to_string().contains("read-only")
            || err.to_string().contains("query_only"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_serialize_and_publish_seq() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let mut seq_rx = store.subscribe_seq();
    let mut handles = Vec::new();
    for i in 0..64 {
        let s = store.clone();
        handles.push(tokio::spawn(async move {
            s.write(move |tx| insert_lane(tx, &format!("th_{i}")).map_err(StoreError::from))
                .await
        }));
    }
    for h in handles {
        h.await.unwrap().unwrap();
    }
    assert_eq!(store.current_seq(), 64);
    assert!(seq_rx.has_changed().unwrap());
    assert_eq!(*seq_rx.borrow_and_update(), 64);

    // Explicit emit for trigger-less entities.
    let seq = store
        .write(|tx| {
            tx.emit(EntityKind::Project, "pj_x", ChangeOp::Upsert)
                .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert_eq!(seq, 65);
    let row: (String, String, String) = store
        .read(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT entity, ref, op FROM change_log WHERE seq = ?1",
                [seq],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(row, ("project".into(), "pj_x".into(), "upsert".into()));
}

#[test]
fn one_active_run_per_lane_is_enforced_by_the_db() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let insert_run = |id: &'static str, status: &'static str| {
        store.write_blocking(move |tx| {
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
                 VALUES (?1, 'th_a', 1, 'owner', 'owner@desktop', 'main', '{\"agent\":\"agy\"}', ?2, ?3)",
                params![id, status, tx.now()],
            )
            .map_err(StoreError::from)
        })
    };
    insert_run("r_1", "running").unwrap();
    assert!(insert_run("r_2", "starting").is_err());
    insert_run("r_3", "done").unwrap();
}

#[test]
fn baseline_checks_hold() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    // Owner identity cannot skip confirmation (底线 1).
    let r = store.write_blocking(|tx| {
        tx.execute(
            "INSERT INTO outbox(id, origin_lane, origin_kind, origin_label, channel, target_ref, target_display,
               identity, confirm_required, body, content_hash, status, idem_key, created_at, updated_at)
             VALUES ('ob_1','th_a','owner','owner@desktop','feishu_chat','x','群','owner',0,'hi','h','queued_unsent','k1',0,0)",
            [],
        )
        .map_err(StoreError::from)
    });
    assert!(r.is_err());
    // A plaintext invite never lands in client_ops (底线 2).
    let r = store.write_blocking(|tx| {
        tx.execute(
            "INSERT INTO client_ops(device_id, client_op_id, request_hash, result_json, seq, ts)
             VALUES ('d','c','h','{\"kind\":\"invite\",\"link\":\"x\"}',1,0)",
            [],
        )
        .map_err(StoreError::from)
    });
    assert!(r.is_err());
}

fn seed_messages(store: &Store) {
    store
        .write_blocking(|tx| {
            let rows = [
                (1, "明天排班表要发到群里", 100),
                (2, "港口排班助手项目周会改到周四", 200),
                (3, "折扣 50%_off 只到周五", 300),
                (4, "Release notes for Harbor", 400),
            ];
            for (n, text, ts) in rows {
                tx.execute(
                    "INSERT INTO messages(surface, chat_ref, msg_ref, sender_ref, sender_kind, ts, text)
                     VALUES ('feishu', 'c', ?1, 's', 'known', ?2, ?3)",
                    params![format!("m{n}"), ts, text],
                )?;
            }
            Ok::<_, StoreError>(())
        })
        .unwrap();
}

#[test]
fn fts_long_short_and_mixed_queries() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    seed_messages(&store);
    let q = |text: &'static str| {
        store
            .read_blocking(move |c| Ok::<_, StoreError>(fts::search_messages(c, text, None, 10)?))
            .unwrap()
    };
    // 2 chars: trigram alone finds nothing; LIKE fallback finds both, newest first.
    assert_eq!(q("排班"), vec![2, 1]);
    // 3+ chars: FTS.
    assert_eq!(q("排班助手"), vec![2]);
    // Mixed: FTS AND LIKE.
    assert_eq!(q("排班表 群"), vec![1]);
    // Case-insensitive on both paths.
    assert_eq!(q("harbor"), vec![4]);
    // LIKE wildcards in user input are literal.
    assert_eq!(q("%_"), vec![3]);
    assert_eq!(q("_x"), Vec::<i64>::new());
    // FTS syntax in user input is literal, not an operator.
    // (as an operator `AND` would match message 4; as a quoted phrase "and" appears nowhere).
    assert_eq!(q("harbor AND release"), Vec::<i64>::new());
    assert_eq!(q("harbor release"), vec![4]);
    assert_eq!(q(""), Vec::<i64>::new());
}

#[test]
fn fts_follows_message_edits_and_deletes() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    seed_messages(&store);
    store
        .write_blocking(|tx| {
            tx.execute("UPDATE messages SET text = '周会取消' WHERE id = 2", [])?;
            tx.execute("DELETE FROM messages WHERE id = 1", [])?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
    let hits = store
        .read_blocking(|c| Ok::<_, StoreError>(fts::search_messages(c, "排班助手", None, 10)?))
        .unwrap();
    assert!(hits.is_empty());
    let hits = store
        .read_blocking(|c| Ok::<_, StoreError>(fts::search_messages(c, "周会取消", None, 10)?))
        .unwrap();
    assert_eq!(hits, vec![2]);
}

#[test]
fn memory_search_respects_visibility() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    store
        .write_blocking(|tx| {
            for (path, vis, title, body) in [
                ("work/roster.md", "work", "排班", "港口排班的规则"),
                ("self/profile.md", "owner", "我", "排班偏好：不排夜班"),
            ] {
                tx.execute(
                    "INSERT INTO memory_docs(path, visibility, title, commit_sha, bytes, updated_at) VALUES (?1, ?2, ?3, 'c', 1, 0)",
                    params![path, vis, title],
                )?;
                tx.execute(
                    "INSERT INTO memory_fts(path, title, body) VALUES (?1, ?2, ?3)",
                    params![path, title, body],
                )?;
            }
            Ok::<_, StoreError>(())
        })
        .unwrap();
    let search = |q: &'static str, vis: &'static [&'static str]| {
        let mut v = store
            .read_blocking(move |c| Ok::<_, StoreError>(fts::search_memory(c, q, vis, 10)?))
            .unwrap();
        v.sort();
        v
    };
    assert_eq!(search("排班", &["work"]), vec!["work/roster.md"]);
    assert_eq!(
        search("排班", &["work", "owner"]),
        vec!["self/profile.md", "work/roster.md"]
    );
    assert_eq!(
        search("不排夜班", &["work", "personal"]),
        Vec::<String>::new()
    );
    assert_eq!(search("不排夜班", &["owner"]), vec!["self/profile.md"]);
    assert_eq!(search("排班", &[]), Vec::<String>::new());
}

#[test]
fn version_one_database_gets_appended_migrations() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("ut.db");
    {
        let c = Connection::open(&path).unwrap();
        c.execute_batch(schema::migrations()[0]).unwrap();
        assert_eq!(schema::user_version(&c).unwrap(), 1);
        c.execute_batch(
            "INSERT INTO lanes(id, kind, domain, role, created_at) VALUES ('task:t1','task','work','main',1);
             INSERT INTO tasks(id, lane, goal, status, created_at) VALUES ('t1','task:t1','old','done',1);",
        ).unwrap();
    }
    const { assert!(SCHEMA_VERSION >= 17) };
    let store = Store::open(&path, StoreOptions::default()).unwrap();
    store.read_blocking(|c| {
        let preserved: bool = c.query_row(
            "SELECT l.parent_lane IS NULL AND l.parent_run IS NULL AND l.relationship = 'none'
               AND t.parent_task IS NULL AND t.status = 'done' AND t.goal = 'old'
             FROM lanes l JOIN tasks t ON t.lane = l.id WHERE t.id = 't1'",
            [], |r| r.get(0),
        )?;
        assert!(preserved);
        let indexes: u32 = c.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'index' AND name IN ('lanes_parent','tasks_parent')",
            [], |r| r.get(0),
        )?;
        assert_eq!(indexes, 2);
        Ok::<_, StoreError>(())
    }).unwrap();
    let (version, index, failures): (u32, i64, i64) = store
        .read_blocking(|c| {
            Ok::<_, StoreError>((
                schema::user_version(c)?,
                c.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE type = 'index' AND name = 'inputs_received'",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT count(*) FROM pragma_table_info('timers') WHERE name IN ('failures', 'retry_at')",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .unwrap();
    assert_eq!((version, index, failures), (SCHEMA_VERSION, 1, 2));
}

/// v7 → v8: a lane written before the migration keeps everything, reads with no context / commands,
/// and a later context write shows up on the thread and in `change_log`.
#[test]
fn v7_to_v8_adds_lane_context_columns_without_touching_rows() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("ut.db");
    {
        let c = Connection::open(&path).unwrap();
        for sql in &schema::migrations()[..7] {
            c.execute_batch(sql).unwrap();
        }
        assert_eq!(schema::user_version(&c).unwrap(), 7);
        c.execute(
            "INSERT INTO lanes(id, kind, domain, title, role, created_at)
             VALUES ('th_old', 'general', 'work', 'Old thread', 'main', 100)",
            [],
        )
        .unwrap();
    }
    const { assert!(SCHEMA_VERSION >= 8) };
    let store = Store::open(&path, StoreOptions::default()).unwrap();
    let before: (u32, Option<String>, Option<i64>, Option<i64>, Option<String>) = store
        .read_blocking(|c| {
            let (title, used, size, cmds): (
                Option<String>,
                Option<i64>,
                Option<i64>,
                Option<String>,
            ) = c.query_row(
                "SELECT title, context_used, context_size, available_commands_json FROM lanes WHERE id = 'th_old'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            Ok::<_, StoreError>((schema::user_version(c)?, title, used, size, cmds))
        })
        .unwrap();
    assert_eq!(before.0, SCHEMA_VERSION);
    assert_eq!(before.1.as_deref(), Some("Old thread"));
    assert_eq!((before.2, before.3), (None, None));
    assert!(before.4.is_none());

    let seq_before = store.current_seq();
    store
        .write_blocking(|tx| {
            tx.execute(
                "UPDATE lanes SET context_used = 1200, context_size = 200000,
                                  available_commands_json = '[\"compact\",\"review\"]'
                 WHERE id = 'th_old'",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
    let (used, size, cmds, emitted): (Option<i64>, Option<i64>, Option<String>, i64) = store
        .read_blocking(move |c| {
            let (used, size, cmds): (Option<i64>, Option<i64>, Option<String>) = c.query_row(
                "SELECT context_used, context_size, available_commands_json FROM lanes WHERE id = 'th_old'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let emitted: i64 = c.query_row(
                "SELECT count(*) FROM change_log WHERE entity = 'thread' AND ref = 'th_old' AND seq > ?1",
                [seq_before],
                |r| r.get(0),
            )?;
            Ok::<_, StoreError>((used, size, cmds, emitted))
        })
        .unwrap();
    assert_eq!(used, Some(1200));
    assert_eq!(size, Some(200000));
    assert_eq!(cmds.as_deref(), Some("[\"compact\",\"review\"]"));
    assert_eq!(
        emitted, 1,
        "a context change is a thread change for subscribers"
    );
}

#[test]
fn v5_to_v6_migration_is_lossless_and_adds_projects_group_name() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("ut.db");
    {
        let c = Connection::open(&path).unwrap();
        let sections = schema::migrations();
        for sql in &sections[..5] {
            c.execute_batch(sql).unwrap();
        }
        assert_eq!(schema::user_version(&c).unwrap(), 5);
        c.execute(
            "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
             VALUES ('pj_old', 'old-proj', 'Old Project', '/tmp/old', '{\"version\":1,\"name\":\"Old Project\",\"group\":\"YAML组\"}', 'main', 100, 100)",
            [],
        )
        .unwrap();
    }
    const { assert!(SCHEMA_VERSION >= 7) };
    let store = Store::open(&path, StoreOptions::default()).unwrap();
    let (version, name, group_col): (u32, String, Option<String>) = store
        .read_blocking(|c| {
            let (name, group_col): (String, Option<String>) = c.query_row(
                "SELECT name, group_name FROM projects WHERE id = 'pj_old'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok::<_, StoreError>((schema::user_version(c)?, name, group_col))
        })
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(name, "Old Project");
    assert_eq!(group_col, None);

    store
        .write_blocking(|tx| {
            tx.execute(
                "UPDATE projects SET group_name = '自定义组', updated_at = 200 WHERE id = 'pj_old'",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
    let updated_group: Option<String> = store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT group_name FROM projects WHERE id = 'pj_old'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(updated_group.as_deref(), Some("自定义组"));
}

/// sha256 of each landed migration section (trailing whitespace trimmed, so appending the next marker
/// after a blank line or not does not count as an edit). Landed sections never change: to alter the
/// schema, append `-- @migration <n>` at the end of `schema.sql` and add its hash here.
const FROZEN_SECTIONS: [&str; 22] = [
    "6d1a88a9bcf011c1e48b65ab59eec6d479cb1763dd28962b527a4f6385d99049",
    "e24a91eb9be873c88232bb3a8533c73cffdff4d6e165b3e77791a1bc269ca3ad",
    // 3: outbox status/lock/fixed-column triggers + outbox.retries (#364, round 3).
    "2e9926e34751a44000cce81f8dfb2efda91c7290b43dc17088ff226f98c756c6",
    // 4: messages.parent_ref / root_ref / mention_refs + events.reviewed_ref (#367, round 3).
    "903a82651467193017b89a9d31883140b33dbf4a6779e2ab7c9e48e8c6b7adaa",
    // 5: reviews.changed_json + runs.native_tools_open (#369, D22/D23).
    "a8e11bd7b081f2886c87153cd4c78a4cfaaafd33fe2cbde5d1b13a04622d81c6",
    // 6: projects.group_name (v0.30 S1 project grouping).
    "6aa6151aed5c0e0cff5c97cab1e9c3a2e32115301acf1123d462547e314d2580",
    // 7: project definitions, project event timeline, and structured briefings.
    "f20ab19468f90451865a65125a9920cc29ba6ad8f0d59c9bcfd0a2f7945424f5",
    // 8: lanes.context_used / context_size / available_commands_json (Wave 5).
    "84904e700bea1d2b19381a18288eff80c3772810d6c83c05d2ee9c326045f7d8",
    // 9: project_events.dismissed_at (dismiss unassigned misc events).
    "86eda5a6fa2710c3e9e1740fda19201077aa343b4daf244dea17cf25832dea83",
    // 10: project_events.source_path and source_url (lossless source archive links).
    "7b891c8ec7e5f181a447e99f2af11f4a9e5397c2fd5fcfc916454c9ef303f7b0",
    // 11: events.due_at / silent_consent / thread_ref / meta_json (mail deadline lifecycle).
    "0179f3ed1996419d734dd817f3ac1696eff071bfee74eefe20464007f07b9961",
    // 12: Wave 2 soul tables (dismissals, push_queue, dream_runs, learned_items, approvals snooze).
    "9cd4690f7b2be0301ea1aeb22321854e13b1c2e9752a1636c80d628ec19dc2ae",
    // 13: Wave 3 five-rings life depth tables (readings, crosschecks, outlooks, life_revisits, personal_reviews, self_items, noticings, life_notes, body_entries + freeze triggers).
    "b3f4643cb93c47af7969ea6d4588312c4c2fe6d3dc756fc82011f17aa25631fa",
    // 14: owner correction references and rule decisions.
    "8186e4225a8d5561abfff6aa7c346de0b4d03a43633bd188757fbc48b7f97b4e",
    // 15: allow editing outbox feishu_card and mentions via OutboxEdit while keeping target/identity/reply_to/confirm fixed.
    "18de6e35a8a31467fbb8288bbe215153b0bd970c744d1e7e52e6c735f5a3733a",
    // 16: projects.pinned (keep pinned projects at top of sidebar and visible under active-only filter).
    "30bd05f972db7f026f09dbe59ae7184b96735703b8688ec94a731ed7c818dec7",
    // 17: explicit delegate parent lineage and derived child-task status fields.
    "66594fd3e42c81dab56da6a284a7131217e0116e4c5d1c3f025596e471dfaae0",
    // 18: synchronize delegate states and task events.
    "775e22fa606bb3749ad16aa7a6ea3dc9d9a4d18d4149bd98dca053a3b6a2d58c",
    // 19: Wave C durable prompt queue order/pause and non-destructive rewind markers.
    "74318822536c6b917ec8d116d859f558af09dcff9e24bd20f9b7761fa5ce97aa",
    // 20: Wave D resolved_cwd on lane_sessions for native CLI escape hatch & attach.
    "4f81262d2025fef6e387daf2e5e0d2e75cbde03feb13c2a980b0f76632e1b4a6",
    // 21: ACP session configuration application/rejection provenance.
    "4ba1cf3ad2b7aafacec7abbaaeaf73dfedd1c3881e0cd73e5c84e7681cfd4157",
    // 22: ACP waiting-answer class and durable delivery retry state.
    "29d1e216774a76fd962f42b38dc1ef1c9b23565232d48652ad29e453d81e3ee3",
];

fn section_hash(sql: &str) -> String {
    use sha2::Digest;
    // CRLF checkouts (Windows autocrlf) must hash the same as the LF bytes that landed.
    let lf = sql.replace("\r\n", "\n");
    hex::encode(sha2::Sha256::digest(lf.trim_end().as_bytes()))
}

/// Regression (#361 round 2, 3): an edited landed section would silently diverge from databases that
/// already ran it.
#[test]
fn landed_migration_sections_are_frozen() {
    let sections = schema::parse(include_str!("../../../../docs/tech/v030/schema.sql")).unwrap();
    assert_eq!(sections.len(), SCHEMA_VERSION as usize);
    assert!(
        sections.len() >= FROZEN_SECTIONS.len(),
        "a landed migration section was removed"
    );
    for (m, want) in sections.iter().zip(FROZEN_SECTIONS) {
        assert_eq!(
            section_hash(m.sql),
            want,
            "migration {} changed after it landed; append a new section instead",
            m.version
        );
    }
    assert_eq!(
        sections.len(),
        FROZEN_SECTIONS.len(),
        "new migration section: add its hash to FROZEN_SECTIONS"
    );
}

/// Regression (#361 round 2, 3): sections were applied by position and the number in the marker was
/// never read, so a duplicate or out-of-place number, or a typo'd marker, went unnoticed.
#[test]
fn migration_markers_must_match_their_position() {
    let ok = "PRAGMA user_version = 1;\nCREATE TABLE a(x);\n\n-- @migration 2：add b\nPRAGMA user_version = 2;\nCREATE TABLE b(x);\n";
    let parsed = schema::parse(ok).unwrap();
    assert_eq!(parsed.iter().map(|m| m.version).collect::<Vec<_>>(), [1, 2]);
    let bad = [
        (
            "duplicate number",
            "PRAGMA user_version = 1;\n-- @migration 2\nPRAGMA user_version = 2;\n-- @migration 2\nPRAGMA user_version = 3;\n",
        ),
        (
            "number ahead of position",
            "PRAGMA user_version = 1;\n-- @migration 3\nPRAGMA user_version = 3;\n",
        ),
        (
            "pragma disagrees with marker",
            "PRAGMA user_version = 1;\n-- @migration 2\nPRAGMA user_version = 3;\n",
        ),
        (
            "missing pragma",
            "PRAGMA user_version = 1;\n-- @migration 2\nCREATE TABLE b(x);\n",
        ),
        (
            "two pragmas",
            "PRAGMA user_version = 1;\n-- @migration 2\nPRAGMA user_version = 2;\nPRAGMA user_version = 2;\n",
        ),
        (
            "no space",
            "PRAGMA user_version = 1;\n--@migration 2\nPRAGMA user_version = 2;\n",
        ),
        (
            "not a number",
            "PRAGMA user_version = 1;\n-- @migration two\nPRAGMA user_version = 2;\n",
        ),
        (
            "trailing junk",
            "PRAGMA user_version = 1;\n-- @migration 2x\nPRAGMA user_version = 2;\n",
        ),
        (
            "leading zero",
            "PRAGMA user_version = 1;\n-- @migration 02\nPRAGMA user_version = 2;\n",
        ),
        (
            "indented marker",
            "PRAGMA user_version = 1;\n  -- @migration 2\nPRAGMA user_version = 2;\n",
        ),
    ];
    for (why, sql) in bad {
        assert!(schema::parse(sql).is_err(), "{why} accepted");
    }
}

/// Regression (#361 round 2, 3): `user_version` was read before the IMMEDIATE transaction, so two
/// processes opening a fresh file could both run section 1 (the second fails on "table already exists").
#[test]
fn concurrent_opens_run_each_migration_once() {
    for _ in 0..8 {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("ut.db");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (path, barrier) = (path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    Store::open(&path, StoreOptions::default()).map(|_| ())
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap().unwrap();
        }
        let c = Connection::open(&path).unwrap();
        assert_eq!(schema::user_version(&c).unwrap(), SCHEMA_VERSION);
    }
}

#[cfg(unix)]
#[test]
fn db_and_wal_files_are_0600_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("ut.db");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    {
        let store = open(&dir);
        store
            .write_blocking(|tx| Ok::<_, StoreError>(insert_lane(tx, "lane:a")?))
            .unwrap();
        for p in [
            db.clone(),
            dir.path().join("ut.db-wal"),
            dir.path().join("ut.db-shm"),
        ] {
            assert_eq!(mode(&p), 0o600, "{}", p.display());
        }
    }
    // A database left 0644 by an older start is tightened.
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
    let _store = open(&dir);
    assert_eq!(mode(&db), 0o600);
}
