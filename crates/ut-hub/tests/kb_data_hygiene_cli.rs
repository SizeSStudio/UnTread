//! End-to-end CLI tests for Wave 4A data hygiene commands:
//! - `ut kb ontology --relink` (`--dry-run`, apply, idempotency, external `project-aliases.yaml`)
//! - `ut kb ontology --merge <src> --to <dst>` (`--dry-run`, apply, alias resolution)
//! - `ut kb override set|list|delete` (entity summary override & readback via `--entity`)

use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;
use ut_kb::Store;

fn ut_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ut")
}

fn seed_hygiene_home() -> TempDir {
    let dir = TempDir::new().unwrap();
    let cfg_dir = dir.path().join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("project-aliases.yaml"),
        r#"
version: 1
projects:
  - slug: port-pof
    name: Port POF Fleet
    aliases:
      - POF
      - FEL2WD
  - slug: harbor-south
    name: Harbor South Ops
    aliases:
      - Harbor South
    channels:
      - Harbor South Sync
"#,
    )
    .unwrap();

    let kb_db = dir.path().join("ut-kb.sqlite");
    let store = Store::create(&kb_db).unwrap();
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:proj:alpha-old','project','work:demo','Alpha Old','Old summary','[\"A-OLD\"]','2026-11-01'),
                   ('ent:proj:alpha-v2','project','work:demo','Alpha v2','Canonical v2','[]','2026-12-01'),
                   ('ent:person:pat-en','person','work:demo','Pat','Auto person','[]','2026-12-01'),
                   ('ent:person:pat-cn','person','work:demo','帕特','Auto person CN','[]','2026-12-01');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                   ('art:mail:pof','feishu_mail','external_source','work:main',NULL,'source:feishu_mail','mail://pof','Re: Analytics_POF daily report','POF report',1765000100,'standard','canonical','sha1'),
                   ('art:chat:hs','feishu_chat','external_source','work:main',NULL,'source:feishu_chat','chat://hs','[Harbor South Sync] Alice: ship ready','ship ready',1765000200,'standard','canonical','sha2'),
                   ('art:priv:1','feishu_mail','external_source','personal:mail',NULL,'source:feishu_mail','mail://priv','POF dinner','dinner',1765000300,'private_self','canonical','sha3'),
                   ('art:old:1','markdown','repo_doc','work:demo','ent:proj:alpha-old','repo:demo','file:///old.md','Old Doc','old',1765000400,'standard','canonical','sha4');
                 INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   ('art:mail:pof','work:main',NULL,0,'Mail','POF details',10),
                   ('art:chat:hs','work:main',NULL,0,'Chat','Harbor South details',10),
                   ('art:old:1','work:demo','ent:proj:alpha-old',0,'Old','alpha old doc',10);
                 INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES
                   ('src:art:mail:pof','feishu_mail','work:main',NULL,'2026-12-20','m','s','art:mail:pof','standard'),
                   ('src:art:chat:hs','feishu_chat','work:main',NULL,'2026-12-20','m','s','art:chat:hs','standard'),
                   ('ev:old:1','note','work:demo','ent:proj:alpha-old','2026-12-20','m','s','art:old:1','standard');",
            )?;
            Ok(())
        })
        .unwrap();
    dir
}

#[test]
fn ut_kb_relink_merge_and_override_cli_end_to_end() {
    let dir = seed_hygiene_home();
    let home = dir.path().to_str().unwrap();

    // 1. --relink --dry-run previews 2 matches without writing DB.
    let dry = Command::new(ut_bin())
        .args(["kb", "ontology", "--relink", "--dry-run", "--home", home, "--json"])
        .output()
        .unwrap();
    assert!(dry.status.success(), "stderr={}", String::from_utf8_lossy(&dry.stderr));
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["matched"], 2);
    assert_eq!(dry_json["updated_artifacts"], 0);
    assert_eq!(dry_json["skipped_private"], 1);

    // 2. --relink apply updates 2 artifacts + chunks + events; 2nd run is idempotent.
    let live = Command::new(ut_bin())
        .args(["kb", "ontology", "--relink", "--home", home, "--json"])
        .output()
        .unwrap();
    assert!(live.status.success(), "stderr={}", String::from_utf8_lossy(&live.stderr));
    let live_json: Value = serde_json::from_slice(&live.stdout).unwrap();
    assert_eq!(live_json["updated_artifacts"], 2);
    assert_eq!(live_json["updated_chunks"], 2);
    assert_eq!(live_json["updated_events"], 2);

    let second = Command::new(ut_bin())
        .args(["kb", "ontology", "--relink", "--home", home, "--json"])
        .output()
        .unwrap();
    assert!(second.status.success());
    let second_json: Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second_json["matched"], 0);
    assert_eq!(second_json["updated_artifacts"], 0);

    // 3. --merge <src> --to <dst> migrates alpha-old -> alpha-v2 and pat-en -> pat-cn.
    let m1 = Command::new(ut_bin())
        .args([
            "kb", "ontology", "--merge", "ent:proj:alpha-old", "--to", "ent:proj:alpha-v2",
            "--reason", "cli test merge", "--home", home, "--json",
        ])
        .output()
        .unwrap();
    assert!(m1.status.success(), "stderr={}", String::from_utf8_lossy(&m1.stderr));
    let m1_json: Value = serde_json::from_slice(&m1.stdout).unwrap();
    assert_eq!(m1_json["merged"], true);
    assert_eq!(m1_json["artifacts_updated"], 1);
    assert_eq!(m1_json["chunks_updated"], 1);
    assert_eq!(m1_json["events_updated"], 1);

    let m2 = Command::new(ut_bin())
        .args([
            "kb", "ontology", "--merge", "ent:person:pat-en", "--to", "ent:person:pat-cn",
            "--home", home, "--json",
        ])
        .output()
        .unwrap();
    assert!(m2.status.success(), "stderr={}", String::from_utf8_lossy(&m2.stderr));

    // 4. ut kb override set/list/delete persists and feeds entity card readback.
    let ov_set = Command::new(ut_bin())
        .args([
            "kb", "override", "set", "--key", "ent:person:pat-cn", "--kind", "entity",
            "--verdict", "override", "--note", "European Delivery Lead", "--home", home, "--json",
        ])
        .output()
        .unwrap();
    assert!(ov_set.status.success(), "stderr={}", String::from_utf8_lossy(&ov_set.stderr));
    let ov_json: Value = serde_json::from_slice(&ov_set.stdout).unwrap();
    assert_eq!(ov_json["target_key"], "entity:ent:person:pat-cn");

    let ov_list = Command::new(ut_bin())
        .args(["kb", "override", "list", "--kind", "entity", "--home", home, "--json"])
        .output()
        .unwrap();
    assert!(ov_list.status.success());
    let list_json: Value = serde_json::from_slice(&ov_list.stdout).unwrap();
    assert_eq!(list_json.as_array().unwrap().len(), 1);

    // Reading via merged alias `ent:person:pat-en` resolves to `pat-cn` with overridden summary!
    let card = Command::new(ut_bin())
        .args(["kb", "ontology", "--entity", "ent:person:pat-en", "--home", home, "--json"])
        .output()
        .unwrap();
    assert!(card.status.success());
    let card_json: Value = serde_json::from_slice(&card.stdout).unwrap();
    assert_eq!(card_json["entity"]["id"], "ent:person:pat-cn");
    assert_eq!(card_json["entity"]["summary"], "European Delivery Lead");

    let ov_del = Command::new(ut_bin())
        .args(["kb", "override", "delete", "--key", "ent:person:pat-cn", "--home", home, "--json"])
        .output()
        .unwrap();
    assert!(ov_del.status.success());
    let del_json: Value = serde_json::from_slice(&ov_del.stdout).unwrap();
    assert_eq!(del_json["deleted"], true);
}
