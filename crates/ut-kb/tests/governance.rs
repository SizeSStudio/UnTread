use std::fs;
use tempfile::TempDir;
use ut_kb::{
    AccessScope::WorkOnly, IngestMount, IngestRecord, Lifecycle, Store, ingest_mount,
    ingest_record, search::*,
};

#[test]
fn rescan_repairs_collisions_without_rewriting_chunks_and_obeys_human_choice() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("docs");
    for dir in ["a", "b"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for (path, body) in [
        ("合同.md", "海港合同"),
        ("排期.md", "季度排期"),
        ("a/README.md", "第一子项"),
        ("b/README.md", "第二子项"),
        ("计划-draft.md", "版本 1\n蓝色计划"),
        ("计划-final.md", "版本 2\n绿色计划"),
    ] {
        fs::write(root.join(path), body).unwrap();
    }
    let mount = IngestMount::new("demo", &root);
    let db = Store::create(tmp.path().join("index")).unwrap();
    ingest_mount(&db, &mount).unwrap();
    db.transaction(|c| {
        c.execute_batch("UPDATE artifacts SET doc_family_id='family:demo:', lifecycle='superseded';
            INSERT INTO human_overrides(target_key,target_kind,verdict,pin_canonical) SELECT 'doc:'||id,'artifact','keep',1 FROM artifacts WHERE title='计划-draft';")?;
        Ok(())
    }).unwrap();
    let again = ingest_mount(&db, &mount).unwrap();
    assert_eq!((again.unchanged, again.chunks_written), (6, 0));
    let pool = db.read_pool().unwrap();
    let current = || {
        browse(&pool, WorkOnly, None, None, None, None, 20)
            .unwrap()
            .into_iter()
            .map(|d| d.title)
            .collect::<Vec<_>>()
    };
    assert_eq!(current().len(), 5);
    for term in ["海港合同", "季度排期", "第一子项", "第二子项", "蓝色"] {
        assert!(
            !search(&pool, WorkOnly, term, None, 10, 0)
                .unwrap()
                .hits
                .is_empty(),
            "{term}"
        );
    }
    assert!(!current().contains(&"计划-final".into()));
    fs::remove_file(root.join("计划-draft.md")).unwrap();
    assert_eq!(ingest_mount(&db, &mount).unwrap().retired, 1);
    assert!(current().contains(&"计划-final".into()));
    assert!(!current().contains(&"计划-draft".into()));
    db.transaction(|c| {
        c.execute_batch("INSERT INTO human_overrides(target_key,target_kind,verdict,override_lifecycle) SELECT 'artifact:'||id,'artifact','keep','draft' FROM artifacts WHERE title='合同';")?;
        Ok(())
    }).unwrap();
    fs::write(root.join("合同.md"), "合同变更").unwrap();
    for _ in 0..2 {
        ingest_mount(&db, &mount).unwrap();
        assert!(!current().contains(&"合同".into()));
    }
    assert_eq!(
        browse(
            &pool,
            WorkOnly,
            None,
            None,
            None,
            Some(Lifecycle::Draft),
            10
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn competing_pins_use_decision_time_and_history_tracks_the_effective_successor() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("docs");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("计划-draft.md"), "版本 1\n蓝色计划").unwrap();
    fs::write(root.join("计划-final.md"), "版本 2\n绿色计划").unwrap();
    let mount = IngestMount::new("demo", root);
    let db = Store::create(tmp.path().join("index")).unwrap();
    let pool = db.read_pool().unwrap();
    ingest_mount(&db, &mount).unwrap();
    let winner = || {
        browse(&pool, WorkOnly, None, None, None, None, 10)
            .unwrap()
            .remove(0)
    };
    let old = winner();
    assert_eq!(old.title, "计划-final");
    let older = ("计划-final", "2026-01-01");
    let newer = ("计划-draft", "2026-01-02");
    for order in [[older, newer], [newer, older]] {
        db.transaction(|c| {
            c.execute("DELETE FROM human_overrides",[])?;
            for (title,at) in order {
                c.execute("INSERT INTO human_overrides(target_key,target_kind,verdict,pin_canonical,updated_at) SELECT 'doc:'||id,'artifact','keep',1,? FROM artifacts WHERE title=?",[at,title])?;
            }
            Ok(())
        }).unwrap();
        for _ in 0..2 {
            let current = winner();
            assert_eq!(current.title, "计划-draft");
            assert!(current.superseded_by.is_none());
            let (meta, body) =
                read_chunk_version(&pool, WorkOnly, &old.id, None, Some(&old.version))
                    .unwrap()
                    .unwrap();
            assert!(meta.historical && meta.lifecycle == "superseded");
            assert_eq!(meta.superseded_by, Some(current.id));
            assert!(body[0].2.contains("绿色"));
            assert!(
                read_chunk(&pool, WorkOnly, &old.id, None)
                    .unwrap()
                    .is_empty()
            );
            ingest_mount(&db, &mount).unwrap();
        }
    }
}

#[test]
fn schema_upgrade_reindexes_old_tokens_and_binds_evidence_only_once() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("index");
    let db = Store::create(&path).unwrap();
    let mut record =
        IngestRecord::new("demo", "1", "计划", "早期 末尾").as_event("note", "2026-01-01");
    ingest_record(&db, &record).unwrap();
    db.transaction(|c| {
        c.execute_batch("DROP TRIGGER bind_events_version; DROP TRIGGER bind_claims_version;
          ALTER TABLE events DROP COLUMN source_version; ALTER TABLE claims DROP COLUMN source_version;
          INSERT INTO claims(domain,topic,text,source_artifact) SELECT domain,'topic','旧结论',id FROM artifacts;
          INSERT INTO chunks_fts(chunks_fts) VALUES('delete-all');
          INSERT INTO chunks_fts(rowid,heading_tok,body_tok) SELECT id,'','早期' FROM chunks;
          UPDATE meta SET value='1' WHERE key='schema_version';")?;
        Ok(())
    }).unwrap();
    drop(db);
    let db = Store::open(&path).unwrap();
    let pool = db.read_pool().unwrap();
    assert_eq!(
        search(&pool, WorkOnly, "末尾", None, 1, 0)
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(overview(&pool, WorkOnly).unwrap().claims, 1);
    record.body = "新证据".into();
    ingest_record(&db, &record).unwrap();
    drop(db);
    let db = Store::open(&path).unwrap();
    let info = overview(&pool, WorkOnly).unwrap();
    assert_eq!((info.claims, info.events), (0, 1));
    db.transaction(|c| {
        c.execute("UPDATE meta SET value='99' WHERE key='schema_version'", [])?;
        Ok(())
    })
    .unwrap();
    assert!(Store::open(&path).is_err());
}

#[test]
fn token_budget_is_cumulative_and_index_has_no_term_cutoff() {
    let tmp = TempDir::new().unwrap();
    let db = Store::create(tmp.path().join("index")).unwrap();
    let pool = db.read_pool().unwrap();
    let text = (0..70).map(|i| format!("abc{i} ")).collect::<String>() + "末尾";
    for id in ["1", "2"] {
        ingest_record(&db, &IngestRecord::new("rec", id, id, &text)).unwrap();
    }
    let find = |budget, limit| search(&pool, WorkOnly, "末尾", None, limit, budget).unwrap();
    let full = find(0, 2);
    assert_eq!(full.hits.len(), 2);
    assert_eq!(full.completeness.status, "complete");
    let one = find(full.hits[0].est_tokens, 2);
    assert_eq!(one.hits.len(), 1);
    assert_eq!(one.completeness.status, "partial");
    assert_eq!(find(1, 2).completeness.status, "partial");
    assert_eq!(find(0, 1).completeness.status, "partial");
}

#[test]
fn evidence_tracks_the_actual_source_revision_and_noise_is_hidden_even_by_id() {
    let tmp = TempDir::new().unwrap();
    let db = Store::create(tmp.path().join("index")).unwrap();
    let pool = db.read_pool().unwrap();
    let mut r = IngestRecord::new("rec", "1", "计划", "蓝色计划").as_event("note", "2026-01-01");
    ingest_record(&db, &r).unwrap();
    db.transaction(|c| {
        c.execute_batch("INSERT INTO entities(id,kind,domain,name) VALUES('e','project','work:local','示例');
            UPDATE artifacts SET entity_id='e';
            INSERT INTO claims(domain,entity_id,topic,text,source_artifact) SELECT domain,'e','方案','旧结论',id FROM artifacts;
            INSERT INTO events(domain,entity_id,kind,ts,summary,artifact_id) SELECT domain,'e','decision','2026-01-01','旧事件',id FROM artifacts;")?;
        Ok(())
    }).unwrap();
    let bundle = || evidence_bundle(&pool, WorkOnly, "e", 8).unwrap();
    let old = search(&pool, WorkOnly, "蓝色", None, 1, 0)
        .unwrap()
        .hits
        .remove(0);
    assert!(bundle().to_string().contains("旧结论"));
    assert!(bundle().to_string().contains("旧事件"));
    r.body = "绿色计划".into();
    r.title = "新标题".into();
    ingest_record(&db, &r).unwrap();
    assert!(!bundle().to_string().contains("旧结论"));
    assert!(!bundle().to_string().contains("旧事件"));
    assert!(claims(&pool, WorkOnly, None, None, 20).unwrap().is_empty());
    let id = old.artifact_id;
    db.transaction(|c| {
        c.execute("INSERT INTO human_overrides(target_key,target_kind,verdict) VALUES('doc:'||?,'artifact','noise')",[&id])?;
        Ok(())
    }).unwrap();
    for _ in 0..2 {
        assert!(outline(&pool, WorkOnly, &id).unwrap().is_none());
        assert!(read_chunk(&pool, WorkOnly, &id, None).unwrap().is_empty());
        assert!(
            search(&pool, WorkOnly, "绿色", None, 1, 0)
                .unwrap()
                .hits
                .is_empty()
        );
        assert_eq!(overview(&pool, WorkOnly).unwrap().events, 0);
        assert_eq!(bundle()["docs"].as_array().unwrap().len(), 0);
        ingest_record(&db, &r).unwrap();
    }
}
