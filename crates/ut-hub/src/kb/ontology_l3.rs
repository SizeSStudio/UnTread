//! Background L3 semantic ontology refresher routed through `NodeHub::one_shot`.
//!
//! Never touches API keys or runs a model loop directly (12 §0 D5): each dirty context pack is
//! dispatched as a fresh one-shot call through `OneShotPort` and validated strictly by
//! `ut_kb::apply_l3_extraction` before anything touches SQLite.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use ut_kb::{
    L3ApplyReport, PackBuildOptions, ReadPool, Store, apply_l3_extraction, build_l3_packs,
    parse_l3_json,
};
use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::{AgentSpec, RoleName};

use crate::boot::triage::OneShotPort;
use crate::config::roles::RolesHandle;
use crate::store::Store as HubStore;

pub const DEFAULT_KB_L3_SECS: u64 = 900;
const KB_L3_INITIAL_DELAY: Duration = Duration::from_secs(90);
const KB_L3_CALL_TIMEOUT: Duration = Duration::from_secs(180);
const KB_L3_PACKS_PER_TICK: usize = 2;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct L3TickSummary {
    pub packs_attempted: usize,
    pub packs_succeeded: usize,
    pub entities_created: u64,
    pub relations_written: u64,
    pub merges_applied: u64,
    pub rejected_ungrounded: u64,
}

pub fn parse_kb_l3_secs(raw: Option<&str>) -> Option<Duration> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(val) = trimmed else {
        return Some(Duration::from_secs(DEFAULT_KB_L3_SECS));
    };
    match val.parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(Duration::from_secs(secs)),
        Err(_) => {
            tracing::warn!(
                value = val,
                default_secs = DEFAULT_KB_L3_SECS,
                "UT_KB_L3_SECS is invalid; falling back to default"
            );
            Some(Duration::from_secs(DEFAULT_KB_L3_SECS))
        }
    }
}

fn resolve_l3_agent(roles: &RolesHandle) -> AgentSpec {
    let snapshot = roles.current();
    let role = snapshot.resolve(RoleName::Triage);
    let agent = match &role.agent {
        AgentChoice::Fixed(a) => a.clone(),
        AgentChoice::OtherThanProducer(o) => o
            .other_than_producer
            .first()
            .cloned()
            .unwrap_or_else(|| "agy".into()),
    };
    AgentSpec {
        agent,
        model: role.model.clone(),
        thinking: None,
    }
}

/// Runs one bounded L3 incremental extraction tick against `kb_db` using `port`.
pub async fn run_l3_tick(
    kb_db: &std::path::Path,
    port: &dyn OneShotPort,
    agent: &AgentSpec,
    max_packs: usize,
    timeout: Duration,
) -> Result<L3TickSummary, String> {
    if !kb_db.is_file() || max_packs == 0 {
        return Ok(L3TickSummary::default());
    }
    let kb_path = kb_db.to_path_buf();
    let packs = tokio::task::spawn_blocking(move || {
        let pool = ReadPool::open(&kb_path)?;
        build_l3_packs(&pool, &PackBuildOptions::default())
    })
    .await
    .map_err(|e| format!("l3 pack build join: {e}"))?
    .map_err(|e| format!("l3 pack build: {e}"))?;

    let mut summary = L3TickSummary::default();
    for pack in packs.into_iter().take(max_packs) {
        summary.packs_attempted += 1;
        let reply = match port
            .one_shot(agent.clone(), pack.prompt.clone(), timeout)
            .await
        {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(pack_key = %pack.pack_key, error = %err, "L3 one_shot failed; will retry next tick");
                continue;
            }
        };
        let mut payload = match parse_l3_json(&reply.output) {
            Ok(p) => p,
            Err(err) => {
                tracing::warn!(pack_key = %pack.pack_key, error = %err, "L3 JSON parse failed; skipping pack");
                continue;
            }
        };
        payload.pack_key = pack.pack_key.clone();
        payload.content_fp = Some(pack.content_fp.clone());
        payload.artifact_count = Some(pack.artifacts.len() as u64);
        if payload.model.is_none() {
            payload.model = agent.model.clone().or_else(|| Some(agent.agent.0.clone()));
        }

        let kb_path = kb_db.to_path_buf();
        let applied: L3ApplyReport = match tokio::task::spawn_blocking(move || {
            let store = Store::open(&kb_path)?;
            apply_l3_extraction(&store, &payload)
        })
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                tracing::warn!(pack_key = %pack.pack_key, error = %err, "L3 apply failed");
                continue;
            }
            Err(err) => {
                tracing::warn!(pack_key = %pack.pack_key, error = %err, "L3 apply join failed");
                continue;
            }
        };
        summary.packs_succeeded += 1;
        summary.entities_created += applied.entities_created;
        summary.relations_written += applied.relations_written;
        summary.merges_applied += applied.merges_applied;
        summary.rejected_ungrounded += applied.rejected_ungrounded;
    }
    Ok(summary)
}

/// Spawns the idle-aware background L3 ontology refresher.
pub fn spawn_kb_l3_loop(
    hub_store: HubStore,
    kb_db: PathBuf,
    port: Arc<dyn OneShotPort>,
    roles: RolesHandle,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if *shutdown.borrow() {
            return;
        }
        tokio::select! {
            () = tokio::time::sleep(KB_L3_INITIAL_DELAY) => {}
            _ = shutdown.changed() => return,
        }
        loop {
            if *shutdown.borrow() {
                break;
            }
            let busy = hub_store
                .read(|conn| {
                    let cnt: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running')",
                        [],
                        |r| r.get(0),
                    )?;
                    Ok::<_, crate::store::StoreError>(cnt > 0)
                })
                .await
                .unwrap_or(true);
            if !busy && kb_db.is_file() {
                let agent = resolve_l3_agent(&roles);
                match run_l3_tick(
                    &kb_db,
                    port.as_ref(),
                    &agent,
                    KB_L3_PACKS_PER_TICK,
                    KB_L3_CALL_TIMEOUT,
                )
                .await
                {
                    Ok(sum) if sum.packs_attempted > 0 => {
                        tracing::info!(
                            attempted = sum.packs_attempted,
                            succeeded = sum.packs_succeeded,
                            entities_created = sum.entities_created,
                            relations_written = sum.relations_written,
                            merges_applied = sum.merges_applied,
                            rejected_ungrounded = sum.rejected_ungrounded,
                            "background KB L3 ontology tick complete"
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "background KB L3 ontology tick failed");
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                _ = shutdown.changed() => break,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feishu::openapi::BoxFut;
    use crate::node::OneShotReply;
    use tempfile::TempDir;

    struct FakeL3Port {
        response: String,
    }

    impl OneShotPort for FakeL3Port {
        fn one_shot(
            &self,
            _agent: AgentSpec,
            _prompt: String,
            _timeout: Duration,
        ) -> BoxFut<'_, Result<OneShotReply, String>> {
            let out = self.response.clone();
            Box::pin(async move {
                Ok(OneShotReply {
                    output: out,
                    node: ut_protocol::api::types::DeviceId::from("node-fake-1"),
                    native_tools_open: false,
                    cost_usd: None,
                })
            })
        }
    }

    #[tokio::test]
    async fn l3_tick_extracts_grounded_relations_and_skips_when_already_done() {
        let dir = TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&kb_db).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:alpha','project','work:alpha','Alpha Project','Pilot','[]','2026-12-01');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                       ('art:doc:1','feishu_doc','online','work:alpha','ent:proj:alpha','m','feishu://1','Alpha Risk Memo','Summary',1765000000,'public_work','canonical','sha-alpha');
                     INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       ('art:doc:1','work:alpha','ent:proj:alpha',0,'Risk','Annex 4 acceptance deadline is blocked by pending security audit sign-off from Legal.',30);",
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let fake = FakeL3Port {
            response: r#"```json
{
  "pack_key": "pack:ent:proj:alpha",
  "entities": [
    {
      "id": "ent:deliverable:annex-4",
      "kind": "deliverable",
      "name": "Annex 4 Acceptance",
      "summary": "Acceptance milestone",
      "aliases": [],
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "Annex 4 acceptance deadline"
    },
    {
      "id": "ent:tension:security-audit-signoff",
      "kind": "tension",
      "name": "Pending Security Audit Sign-off",
      "summary": "Legal sign-off blocks acceptance",
      "aliases": [],
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "blocked by pending security audit sign-off from Legal"
    }
  ],
  "relations": [
    {
      "src": "ent:tension:security-audit-signoff",
      "dst": "ent:deliverable:annex-4",
      "rel": "blocks",
      "role": null,
      "status": "open",
      "note": "Legal sign-off required",
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "Annex 4 acceptance deadline is blocked by pending security audit sign-off"
    },
    {
      "src": "ent:tension:security-audit-signoff",
      "dst": "ent:proj:alpha",
      "rel": "affects",
      "role": null,
      "status": null,
      "note": "hallucinated quote must be rejected",
      "evidence_artifact": "art:doc:1",
      "evidence_quote": "totally fabricated quote not present anywhere in source"
    }
  ],
  "merges": []
}
```"#
                .into(),
        };
        let agent = AgentSpec {
            agent: "agy".into(),
            model: Some("test-model".into()),
            thinking: None,
        };
        let first = run_l3_tick(&kb_db, &fake, &agent, 2, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(first.packs_attempted, 1);
        assert_eq!(first.packs_succeeded, 1);
        assert_eq!(first.entities_created, 2);
        assert_eq!(first.relations_written, 1);
        assert_eq!(first.rejected_ungrounded, 1);

        // Second run skips the unchanged pack completely.
        let second = run_l3_tick(&kb_db, &fake, &agent, 2, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(second.packs_attempted, 0);
    }
}
