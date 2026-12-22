//! External `$UT_HOME/config/macro-relations.yaml` loader and transactional applier.
//!
//! Keeps instance-specific org hierarchy, curated person profiles, and macro project
//! relationships out of git while letting `ut kb ontology --macro` apply them idempotently.

use std::path::{Path, PathBuf};

use ut_kb::{MacroApplyReport, MacroRelationsConfig, Store, apply_macro_relations};

pub const MACRO_RELATIONS_REL_PATH: &str = "config/macro-relations.yaml";

/// Resolves the macro-relations YAML path from an explicit override or `<home>/config/macro-relations.yaml`.
pub fn resolve_macro_relations_path(home: &Path, explicit: Option<&Path>) -> PathBuf {
    match explicit {
        Some(p) => p.to_path_buf(),
        None => home.join(MACRO_RELATIONS_REL_PATH),
    }
}

/// Loads `macro-relations.yaml` if present. Returns `Ok(None)` when the file does not exist.
pub fn load_macro_relations_yaml(path: &Path) -> Result<Option<MacroRelationsConfig>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("reading macro-relations config {}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(Some(MacroRelationsConfig::default()));
    }
    let cfg = serde_yaml_ng::from_str::<MacroRelationsConfig>(&raw)
        .map_err(|e| format!("parsing macro-relations config {}: {e}", path.display()))?;
    Ok(Some(cfg))
}

/// Loads (if present) and idempotently applies `macro-relations.yaml` against `kb_db`.
/// Missing config is a safe no-op returning `config_found = false`.
pub fn apply_macro_relations_file(
    kb_db: &Path,
    config_path: &Path,
) -> Result<MacroApplyReport, String> {
    let Some(cfg) = load_macro_relations_yaml(config_path)? else {
        return Ok(MacroApplyReport {
            config_path: config_path.display().to_string(),
            config_found: false,
            ..Default::default()
        });
    };
    let store = Store::open(kb_db).map_err(|e| format!("opening {}: {e}", kb_db.display()))?;
    apply_macro_relations(&store, &cfg, &config_path.display().to_string())
        .map_err(|e| format!("applying {}: {e}", config_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_kb::{AccessScope, RelationKindFilter, RelationListFilter, entity_card, graph_view, list_relations, materialize_skeleton};

    #[test]
    fn missing_macro_file_is_safe_noop() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let _store = Store::create(&db_path).unwrap();
        let missing = dir.path().join("config/macro-relations.yaml");
        let rep = apply_macro_relations_file(&db_path, &missing).unwrap();
        assert!(!rep.config_found);
        assert_eq!(rep.relations_upserted, 0);
        assert_eq!(rep.merges_applied, 0);
    }

    #[test]
    fn macro_yaml_applies_idempotently_and_survives_l2_build_and_isolates_work_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:person:owner','person','work:main','Owner','Owner','[\"Owner\"]','2026-12-01'),
                       ('ent:person:alice','person','work:main','Alice','协作者（来源：online:feishu）','[\"Alice\"]','2026-12-01'),
                       ('ent:person:alice-en','person','work:main','Alice Chen','协作者（本体骨架抽取）','[\"Alice Chen\"]','2026-12-01'),
                       ('ent:proj:alpha','project','work:project:alpha','Alpha','Alpha delivery','[]','2026-12-01'),
                       ('ent:proj:core','project','work:project:core','Core','Platform core','[]','2026-12-01');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle) VALUES
                       ('art:mail:1','feishu_mail','external_source','work:project:alpha','ent:proj:alpha','source:feishu_mail','mail://1','Alpha sync','s',1765000000,'standard','canonical');
                     INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       ('art:mail:1','work:project:alpha','ent:proj:alpha',0,'Alpha sync','发件人: Alice Chen\n收件人: Owner\n讨论 Alpha 需求反哺 Core 底座。',20);",
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let cfg_path = dir.path().join("config/macro-relations.yaml");
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(
            &cfg_path,
            r#"
version: 1
entity_merges:
  - alias_id: ent:person:alice-en
    canonical_id: ent:person:alice
    reason: "Bilingual alias"
people_profiles:
  - id: ent:person:alice
    name: Alice Chen
    summary: "VP of Delivery · Harbor Operations"
    aliases:
      - "Alice"
      - "陈亚历"
  - id: ent:person:kin-one
    name: Kin One
    summary: "Family contact"
    circle: life
    visibility: private_self
relations:
  - src: ent:person:alice
    rel: manages
    dst: ent:person:owner
    weight: 1.0
    visibility: standard
    note: "Direct reporting line"
    evidence_artifact: art:mail:1
    evidence_quote: "Alpha sync"
  - src: ent:person:owner
    rel: interacts_with
    dst: ent:person:alice
    weight: 3.5
    visibility: standard
    note: "Curated high-frequency sync"
  - src: ent:proj:alpha
    rel: feeds_into
    dst: ent:proj:core
    weight: 0.9
    visibility: standard
    note: "Field requirements feed into platform"
  - src: ent:person:owner
    rel: family_of
    dst: ent:person:kin-one
    weight: 1.0
    visibility: private_self
    note: "Personal family link"
"#,
        )
        .unwrap();

        let rep1 = apply_macro_relations_file(&db_path, &cfg_path).unwrap();
        assert!(rep1.config_found);
        assert_eq!(rep1.merges_applied, 1);
        assert_eq!(rep1.profiles_updated, 1);
        assert_eq!(rep1.profiles_created, 1);
        assert_eq!(rep1.relations_upserted, 4);

        // Re-applying is strictly idempotent.
        let rep2 = apply_macro_relations_file(&db_path, &cfg_path).unwrap();
        assert_eq!(rep2.merges_applied, 0);
        assert_eq!(rep2.merges_skipped, 1);
        assert_eq!(rep2.relations_upserted, 4);

        // Running L2 `--build` must NOT downgrade curated relations, clobber curated summary,
        // or resurrect merged alias `ent:person:alice-en`.
        let store = Store::open(&db_path).unwrap();
        materialize_skeleton(&store).unwrap();
        let pool = store.read_pool().unwrap();

        let card = entity_card(&pool, AccessScope::WorkOnly, "ent:person:alice", 20, true)
            .unwrap()
            .unwrap();
        assert_eq!(card.entity.summary, "VP of Delivery · Harbor Operations");

        let conn = pool.connection().unwrap();
        let resurrected: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM entities WHERE id='ent:person:alice-en'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(resurrected, 0);

        // Curated interacts_with was not downgraded to observed by L2 build.
        let curated_list = list_relations(
            &pool,
            &RelationListFilter {
                kind: RelationKindFilter::PersonPerson,
                confidence: Some(ut_kb::RelationConfidence::Curated),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            curated_list
                .iter()
                .any(|r| r.rel == "manages" && r.confidence == "curated")
        );
        assert!(
            curated_list
                .iter()
                .any(|r| r.rel == "interacts_with" && r.confidence == "curated")
        );

        // WorkOnly graph_view & entity_card must have ZERO family_of or private_self leaks.
        let owner_work = entity_card(&pool, AccessScope::WorkOnly, "ent:person:owner", 50, true)
            .unwrap()
            .unwrap();
        assert!(
            owner_work
                .outgoing
                .iter()
                .chain(owner_work.incoming.iter())
                .all(|e| e.rel != "family_of" && e.peer_id != "ent:person:kin-one")
        );
        let graph_work = graph_view(
            &pool,
            AccessScope::WorkOnly,
            &ut_kb::GraphQuery::new("ent:person:owner"),
        )
        .unwrap();
        assert!(graph_work.edges.iter().all(|e| e.rel != "family_of"));
        assert!(graph_work.nodes.iter().all(|n| n.id != "ent:person:kin-one"));

        // Owner scope CAN see family_of and kin-one.
        let owner_full = entity_card(&pool, AccessScope::Owner, "ent:person:owner", 50, true)
            .unwrap()
            .unwrap();
        assert!(
            owner_full
                .outgoing
                .iter()
                .any(|e| e.rel == "family_of" && e.peer_id == "ent:person:kin-one")
        );
    }
}
