// Curation Phase 2 ingest hook facade + shared weak-entity helper (`isCatchAllOrNull`).
// Runs synchronously inside ingest's single BEGIN IMMEDIATE transaction with zero network/S3 I/O.
import type { IngestContext } from "../ingest/context.ts";
import type { DocClass, KbConfig, LifecycleStatus } from "../types.ts";
import { classifyDocClassL2, isValidDocClass } from "./doc-class.ts";
import { computeFamilyMeta } from "./family.ts";
import {
  computeInboxState,
  enforcePrivacyEscalationBlob,
  loadEntityLookupMap,
  loadL1Overrides,
  resolveEntityFunnel,
} from "./funnel.ts";
import { detectLifecycleBase, recomputeFamily } from "./lifecycle.ts";
import { migrateCurationV1 } from "./migrate.ts";
import { syncArtifactEntityEdges, syncDocRelations, touchDirtyEntity } from "./relations.ts";

export { migrateCurationV1 };

/**
 * Shared guard determining whether an incoming deterministic entity assignment is weak (`null`,
 * `defaultWorkEntityId`, or listed in `catchAllEntityIds`) and therefore must NEVER overwrite
 * an existing `classification_source = 'l3_llm'` upgrade on unchanged content.
 */
export function isCatchAllOrNull(entityId: string | null | undefined, cfg: KbConfig): boolean {
  if (entityId == null || entityId === "") return true;
  const defaultWork = cfg.routingRules?.defaultWorkEntityId;
  if (defaultWork && entityId === defaultWork) return true;
  const catchAll = cfg.routingRules?.catchAllEntityIds;
  if (Array.isArray(catchAll) && catchAll.includes(entityId)) return true;
  return false;
}

export interface CurationPhase2Result {
  migrated: boolean;
  classifiedCount: number;
  familiesUpdated: number;
  relationsWritten: number;
  dirtyEntitiesTouched: number;
}

interface Phase2ArtifactRow {
  id: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  mount_id: string;
  uri: string;
  title: string;
  parse_note: string;
  sensitivity: string;
  doc_class: string;
  doc_class_confidence: number;
  entity_confidence: number;
  classification_source: string;
  classification_reason: string;
  inbox_state: string;
  doc_family_id: string;
  lifecycle_status: string;
  lifecycle_source: string;
  superseded_by: string | null;
  blob_key: string;
  blob_sha256: string;
}

/**
 * Phase 2 synchronous hook inside ingest's BEGIN IMMEDIATE tx:
 * 1. Idempotent one-time `migrateCurationV1` on legacy databases.
 * 2. L1 > L2 funnel, 8-class `doc_class`, `doc_family_id`, base lifecycle & `inbox_state` for touched/unfamilied rows.
 * 3. 2-stage transitive canonical election on every affected family (including families with pruned members).
 * 4. `doc_relations` sync + `dirty_entities` tracking.
 */
export function runCurationPhase2(ctx: IngestContext): CurationPhase2Result {
  const { db, cfg, nowIso, touchedArtifactIds, prunedArtifactIds, existingById } = ctx;

  // 1. Run one-time idempotent migration if this DB has not been migrated yet
  const mig = migrateCurationV1(db, cfg);

  // Collect all artifacts requiring classification/family evaluation in this run:
  // - newly upserted/touched artifacts
  // - any remaining artifact missing a doc_family_id (e.g. inserted without family metadata)
  // - any artifact whose L1 rule or override might apply if newly touched
  const targetIds = new Set<string>(touchedArtifactIds);
  const missingFamRows = db
    .prepare("SELECT id FROM artifacts WHERE doc_family_id = ''")
    .all() as unknown as { id: string }[];
  for (const r of missingFamRows) targetIds.add(r.id);

  // Track families & entities affected by pruned artifacts so deleted canonicals trigger re-election
  const affectedFamilies = new Set<string>();
  const dirtyEntityTouches = new Map<string, { domain: string; reason: string }>();

  for (const pid of prunedArtifactIds) {
    const prev = existingById.get(pid);
    if (!prev) continue;
    if (prev.doc_family_id) affectedFamilies.add(prev.doc_family_id);
    if (prev.entity_id && prev.lifecycle_status === "canonical") {
      dirtyEntityTouches.set(prev.entity_id, { domain: prev.domain, reason: "artifact_pruned" });
    }
  }

  let classifiedCount = 0;
  if (targetIds.size > 0) {
    const l1 = loadL1Overrides(db);
    const entitiesById = loadEntityLookupMap(db);
    const selArt = db.prepare(`
      SELECT id, kind, category, domain, entity_id, mount_id, uri, title, parse_note, sensitivity,
             doc_class, doc_class_confidence, entity_confidence,
             classification_source, classification_reason, inbox_state,
             doc_family_id, lifecycle_status, lifecycle_source, superseded_by,
             blob_key, blob_sha256
      FROM artifacts
      WHERE id = ?
    `);
    const updArt = db.prepare(`
      UPDATE artifacts
      SET entity_id = ?,
          domain = ?,
          sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END,
          doc_class = ?,
          doc_class_confidence = ?,
          entity_confidence = ?,
          classification_source = ?,
          classification_reason = ?,
          inbox_state = ?,
          doc_family_id = ?,
          version_rank = ?,
          version_label = ?,
          lifecycle_status = ?,
          lifecycle_source = ?,
          superseded_by = ?
      WHERE id = ?
    `);
    const updChunks = db.prepare("UPDATE chunks SET entity_id = ?, domain = ? WHERE artifact_id = ?");
    const updClaims = db.prepare(`
      UPDATE claims
      SET entity_id = ?, domain = ?,
          sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END
      WHERE source_artifact = ?
    `);
    const updViews = db.prepare(`
      UPDATE views
      SET entity_id = ?, domain = ?,
          sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END
      WHERE source_artifact = ?
    `);
    const updEvents = db.prepare(`
      UPDATE events
      SET entity_id = ?, domain = ?,
          sensitivity = CASE WHEN sensitivity = 'private_self' OR kind = 'feishu_dm' THEN 'private_self' ELSE ? END
      WHERE artifact_id = ?
    `);

    for (const aid of targetIds) {
      const row = selArt.get(aid) as unknown as Phase2ArtifactRow | undefined;
      if (!row) continue;

      const prevSnap = existingById.get(aid);
      const oldFamilyId = row.doc_family_id || prevSnap?.doc_family_id || "";
      const funnel = resolveEntityFunnel(row, l1, entitiesById, cfg);

      const fam = computeFamilyMeta(
        {
          id: row.id,
          kind: row.kind,
          category: row.category,
          domain: funnel.domain,
          entityId: funnel.entityId,
          mountId: row.mount_id,
          sensitivity: funnel.sensitivity,
          uri: row.uri,
          title: row.title,
        },
        cfg,
      );

      const directOv = l1.directByArtifactId.get(row.id);
      const baseLife = detectLifecycleBase({
        kind: row.kind,
        category: row.category,
        domain: funnel.domain,
        uri: row.uri,
        title: row.title,
        parseNote: row.parse_note,
        existingLifecycleStatus: row.lifecycle_status,
        tokens: fam.tokens,
        override: directOv ?? null,
      });

      const preliminaryLifecycle: LifecycleStatus =
        baseLife.state === "active_candidate" ? "canonical" : baseLife.state;

      let docClass: DocClass;
      let docClassConf: number;
      if (funnel.docClassOverride) {
        docClass = funnel.docClassOverride;
        docClassConf = funnel.preserveL3DocClass ? Number(row.doc_class_confidence) || 0.8 : 1.0;
      } else {
        const cls = classifyDocClassL2({
          kind: row.kind,
          category: row.category,
          domain: funnel.domain,
          uri: row.uri,
          title: row.title,
          lifecycleStatus: preliminaryLifecycle,
        });
        docClass = cls.docClass;
        docClassConf = cls.confidence;
      }

      const inboxState = computeInboxState({
        entityId: funnel.entityId,
        domain: funnel.domain,
        category: row.category,
        sensitivity: funnel.sensitivity,
        lifecycleStatus: preliminaryLifecycle,
        classificationSource: funnel.classificationSource,
        prevInboxState: row.inbox_state,
      });

      updArt.run(
        funnel.entityId,
        funnel.domain,
        funnel.sensitivity,
        isValidDocClass(docClass) ? docClass : "research_ref",
        docClassConf,
        funnel.entityConfidence,
        funnel.classificationSource,
        funnel.classificationReason,
        inboxState,
        fam.docFamilyId,
        fam.versionRankJson,
        fam.versionLabel,
        preliminaryLifecycle,
        baseLife.source,
        preliminaryLifecycle === "superseded" ? row.superseded_by : null,
        row.id,
      );

      if (funnel.entityId !== row.entity_id || funnel.domain !== row.domain || funnel.sensitivity !== row.sensitivity) {
        updChunks.run(funnel.entityId, funnel.domain, row.id);
        updClaims.run(funnel.entityId, funnel.domain, funnel.sensitivity, row.id);
        updViews.run(funnel.entityId, funnel.domain, funnel.sensitivity, row.id);
        updEvents.run(funnel.entityId, funnel.domain, funnel.sensitivity, row.id);
      }
      if (funnel.entityId !== row.entity_id) {
        syncArtifactEntityEdges(db, row.id, funnel.entityId, nowIso);
      }

      enforcePrivacyEscalationBlob(db, row, funnel.sensitivity, nowIso);

      if (oldFamilyId) affectedFamilies.add(oldFamilyId);
      if (fam.docFamilyId) affectedFamilies.add(fam.docFamilyId);

      if (prevSnap?.entity_id && prevSnap.entity_id !== funnel.entityId) {
        dirtyEntityTouches.set(prevSnap.entity_id, { domain: prevSnap.domain, reason: "artifact_reassigned_out" });
      }
      if (funnel.entityId && preliminaryLifecycle === "canonical") {
        dirtyEntityTouches.set(funnel.entityId, { domain: funnel.domain, reason: "artifact_ingested" });
      }
      classifiedCount++;
    }
  }

  // 3. Run 2-stage transitive canonical election on every affected family
  const updSupersededInbox = db.prepare(`
    UPDATE artifacts
    SET inbox_state = 'none'
    WHERE id = ? AND inbox_state = 'pending' AND classification_source = 'l2_rule' AND lifecycle_status != 'canonical'
  `);
  const selEntityDomain = db.prepare("SELECT entity_id, domain FROM artifacts WHERE id = ?");

  let familiesUpdated = 0;
  for (const famId of affectedFamilies) {
    const res = recomputeFamily(db, famId, cfg);
    if (res.changedIds.length > 0) {
      familiesUpdated++;
      for (const cid of res.changedIds) {
        updSupersededInbox.run(cid);
        const info = selEntityDomain.get(cid) as { entity_id: string | null; domain: string } | undefined;
        if (info?.entity_id) {
          dirtyEntityTouches.set(info.entity_id, { domain: info.domain, reason: "family_lifecycle_changed" });
        }
      }
    }
  }

  // 4. Sync doc_relations (family, superseded_by, cross-format exports, graph edges)
  const relationsWritten =
    affectedFamilies.size > 0 || prunedArtifactIds.size > 0 || touchedArtifactIds.size > 0
      ? syncDocRelations(db, {
          affectedFamilyIds: affectedFamilies,
          prunedArtifactIds,
          cfg,
          nowIso,
          includeGraphEdges: true,
        })
      : 0;

  // 5. Touch dirty_entities for incremental Layer 1 Wiki compilation
  let dirtyEntitiesTouched = 0;
  for (const [eid, info] of dirtyEntityTouches.entries()) {
    if (touchDirtyEntity(db, eid, info.domain, info.reason, nowIso)) {
      dirtyEntitiesTouched++;
    }
  }

  return {
    migrated: mig.migrated,
    classifiedCount: classifiedCount + mig.updated,
    familiesUpdated,
    relationsWritten,
    dirtyEntitiesTouched,
  };
}
