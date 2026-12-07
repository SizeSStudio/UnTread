// Zero-dependency Node writer for Hub-validated L3 batch LLM classification results (`/node/v1/kb/apply-l3`).
// Enforces DB entity existence & same-domain-lane validation, optimistic hash + non-L1 guards,
// 0.75 confidence threshold routing (<0.75 -> inbox_state='pending'), cache writeback, family re-election, and dirty_entities.
import type { DatabaseSync } from "node:sqlite";
import { domainDefaultSensitivity } from "../db.ts";
import { getKbDocSummaryById } from "../query.ts";
import type { DocClass, KbConfig, KbDocSummaryRow, SensitivityLevel } from "../types.ts";
import { isValidDocClass } from "./doc-class.ts";
import { computeFamilyMeta } from "./family.ts";
import { domainLaneOf, isWeakEntityId, L3_CONFIDENCE_THRESHOLD } from "./funnel.ts";
import { recomputeFamily } from "./lifecycle.ts";
import { syncArtifactEntityEdges, syncDocRelations, touchDirtyEntity } from "./relations.ts";

export interface ApplyL3Item {
  artifact_id: string;
  expected_content_sha256: string;
  expected_blob_sha256: string;
  cache_key: string;
  taxonomy_version: string;
  model: string;
  entity_id: string | null;
  doc_class: DocClass;
  confidence: number;
  reason: string;
}

export interface ApplyL3Result {
  ok: true;
  applied: number;
  skipped_stale: number;
  updated_docs: KbDocSummaryRow[];
}

interface TargetArtifactRow {
  id: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  mount_id: string;
  uri: string;
  title: string;
  sensitivity: string;
  content_sha256: string;
  blob_sha256: string;
  doc_class: string;
  classification_source: string;
  lifecycle_status: string;
  doc_family_id: string;
}

interface EntityRow {
  id: string;
  kind: string;
  domain: string;
}

const FORBIDDEN_L3_DOMAINS = new Set(["study:personal", "archive:legacy", "ref:external"]);

/**
 * Apply Hub-validated L3 batch results inside a Node write transaction.
 * Pure TypeScript with zero external dependencies.
 */
export function applyL3Results(
  db: DatabaseSync,
  items: readonly ApplyL3Item[],
  cfg?: KbConfig,
): ApplyL3Result {
  if (items.length === 0) {
    return { ok: true, applied: 0, skipped_stale: 0, updated_docs: [] };
  }

  const ownTx = !db.isTransaction;
  if (ownTx) db.exec("BEGIN IMMEDIATE;");
  try {
    const nowIso = new Date().toISOString();
    const selArt = db.prepare(`
      SELECT id, kind, category, domain, entity_id, mount_id, uri, title, sensitivity,
             content_sha256, blob_sha256, doc_class, classification_source,
             lifecycle_status, doc_family_id
      FROM artifacts
      WHERE id = ?
    `);
    const selEnt = db.prepare("SELECT id, kind, domain FROM entities WHERE id = ?");
    const upsertCache = db.prepare(`
      INSERT OR REPLACE INTO doc_classification_cache(
        cache_key, content_sha256, taxonomy_version, model,
        entity_id, doc_class, confidence, reason, raw_json, created_at
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
          version_label = ?
      WHERE id = ?
        AND classification_source != 'l1_human'
        AND content_sha256 = ?
        AND blob_sha256 = ?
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

    let applied = 0;
    let skippedStale = 0;
    const updatedIds: string[] = [];
    const affectedFamilies = new Set<string>();
    const dirtyTouches = new Map<string, { domain: string; reason: string }>();

    for (const item of items) {
      const art = selArt.get(item.artifact_id) as unknown as TargetArtifactRow | undefined;

      // Optimistic + privacy/lifecycle safety guards
      if (
        !art ||
        art.classification_source === "l1_human" ||
        art.content_sha256 !== item.expected_content_sha256 ||
        art.blob_sha256 !== item.expected_blob_sha256 ||
        art.sensitivity === "private_self" ||
        art.kind === "feishu_dm" ||
        art.lifecycle_status === "legacy" ||
        FORBIDDEN_L3_DOMAINS.has(art.domain)
      ) {
        skippedStale++;
        continue;
      }

      const docLane = domainLaneOf(art.domain);
      const nextDocClass: DocClass = isValidDocClass(item.doc_class)
        ? item.doc_class
        : isValidDocClass(art.doc_class)
          ? art.doc_class
          : "research_ref";
      let validatedConf = Number.isFinite(item.confidence)
        ? Math.max(0, Math.min(1, Number(item.confidence)))
        : 0;
      let validatedReason = String(item.reason || "").slice(0, 160);
      let validatedEntityId: string | null = item.entity_id ?? null;
      let validatedEntityDomain: string | null = null;

      // Hallucination & same-lane guard: entity_id MUST exist in entities and belong to the same domain lane
      if (validatedEntityId !== null) {
        const ent = selEnt.get(validatedEntityId) as unknown as EntityRow | undefined;
        const validEnt =
          Boolean(ent) &&
          ent!.kind !== "person" &&
          ent!.kind !== "domain" &&
          !FORBIDDEN_L3_DOMAINS.has(ent!.domain) &&
          domainLaneOf(ent!.domain) === docLane;
        if (!validEnt) {
          validatedEntityId = null;
          validatedConf = 0;
          validatedReason = "rejected_unknown_entity";
        } else {
          validatedEntityDomain = ent!.domain;
        }
      }

      // Always persist validated outcome to doc_classification_cache
      upsertCache.run(
        item.cache_key,
        art.content_sha256,
        String(item.taxonomy_version || "v1").slice(0, 32),
        String(item.model || "").slice(0, 120),
        validatedEntityId,
        nextDocClass,
        validatedConf,
        validatedReason,
        JSON.stringify({
          entity_id: validatedEntityId,
          doc_class: nextDocClass,
          confidence: validatedConf,
          reason: validatedReason,
        }),
        nowIso,
      );

      const wasWeak = isWeakEntityId(art.entity_id, cfg);
      const accepted = validatedConf >= L3_CONFIDENCE_THRESHOLD && validatedEntityId !== null && validatedEntityDomain !== null;

      let nextEntityId: string | null;
      let nextDomain: string;
      let nextClassSource: "l3_llm" | "inbox";
      let nextInboxState: "none" | "pending";

      if (accepted) {
        nextEntityId = validatedEntityId;
        nextDomain = validatedEntityDomain!;
        nextClassSource = "l3_llm";
        nextInboxState = "none";
      } else {
        // Confidence < 0.75 or null/rejected entity: clear catch-all/null to null, keep concrete entity if already bound,
        // store editable doc_class hint, and route to inbox_state = 'pending' without polluting formal projects.
        nextEntityId = wasWeak ? null : art.entity_id;
        nextDomain = art.domain;
        nextClassSource = "inbox";
        nextInboxState = "pending";
      }

      // Never downgrade sensitivity
      const nextSens: SensitivityLevel =
        art.sensitivity === "private_self" || art.kind === "feishu_dm" || nextDomain === "study:personal"
          ? "private_self"
          : nextDomain !== art.domain
            ? domainDefaultSensitivity(nextDomain)
            : ((art.sensitivity as SensitivityLevel) || domainDefaultSensitivity(nextDomain));

      const fam = computeFamilyMeta(
        {
          id: art.id,
          kind: art.kind,
          category: art.category,
          domain: nextDomain,
          entityId: nextEntityId,
          mountId: art.mount_id,
          sensitivity: nextSens,
          uri: art.uri,
          title: art.title,
        },
        cfg,
      );

      const res = updArt.run(
        nextEntityId,
        nextDomain,
        nextSens,
        nextDocClass,
        validatedConf,
        validatedConf,
        nextClassSource,
        validatedReason,
        nextInboxState,
        fam.docFamilyId,
        fam.versionRankJson,
        fam.versionLabel,
        art.id,
        item.expected_content_sha256,
        item.expected_blob_sha256,
      );

      if (Number(res.changes ?? 0) === 0) {
        skippedStale++;
        continue;
      }

      if (nextEntityId !== art.entity_id || nextDomain !== art.domain) {
        updChunks.run(nextEntityId, nextDomain, art.id);
        updClaims.run(nextEntityId, nextDomain, nextSens, art.id);
        updViews.run(nextEntityId, nextDomain, nextSens, art.id);
        updEvents.run(nextEntityId, nextDomain, nextSens, art.id);
      }
      if (nextEntityId !== art.entity_id) {
        syncArtifactEntityEdges(db, art.id, nextEntityId, nowIso);
      }

      if (art.doc_family_id) affectedFamilies.add(art.doc_family_id);
      if (fam.docFamilyId) affectedFamilies.add(fam.docFamilyId);

      if (accepted && nextEntityId) {
        dirtyTouches.set(nextEntityId, { domain: nextDomain, reason: "l3_classified" });
      }
      if (art.entity_id && art.entity_id !== nextEntityId) {
        dirtyTouches.set(art.entity_id, { domain: art.domain, reason: "l3_reclassified_out" });
      }

      applied++;
      updatedIds.push(art.id);
    }

    for (const famId of affectedFamilies) {
      recomputeFamily(db, famId, cfg);
    }
    if (affectedFamilies.size > 0) {
      syncDocRelations(db, {
        affectedFamilyIds: affectedFamilies,
        cfg,
        nowIso,
        includeGraphEdges: false,
      });
    }
    for (const [eid, info] of dirtyTouches.entries()) {
      touchDirtyEntity(db, eid, info.domain, info.reason, nowIso);
    }

    const updatedDocs: KbDocSummaryRow[] = [];
    for (const id of updatedIds) {
      const s = getKbDocSummaryById(db, id, "owner");
      if (s) updatedDocs.push(s);
    }

    if (ownTx && db.isTransaction) db.exec("COMMIT;");
    return {
      ok: true,
      applied,
      skipped_stale: skippedStale,
      updated_docs: updatedDocs,
    };
  } catch (err) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw err;
  }
}
