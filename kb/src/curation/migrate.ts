// One-time idempotent Wave 1 curation migration (`migrateCurationV1`), guarded by `meta.key = 'curation_v1_migrated'`.
// Safe on existing ~3,825-row databases: preserves L1 overrides, L3 upgrades, and private_self sensitivity;
// marks all `category = 'archive'` rows `legacy`, assigns `doc_class`, computes `doc_family_id`, runs 2-stage
// canonical election, marks unclassified canonical docs `inbox_state = 'pending'`, and materializes `doc_relations`.
import type { DatabaseSync } from "node:sqlite";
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
import { detectLifecycleBase, recomputeAllFamilies } from "./lifecycle.ts";
import { rebuildAllDocRelations, syncArtifactEntityEdges } from "./relations.ts";

export const CURATION_V1_META_KEY = "curation_v1_migrated";

function isQueryOnlyDb(db: DatabaseSync): boolean {
  try {
    const row = db.prepare("PRAGMA query_only").get() as { query_only?: number } | undefined;
    return Number(row?.query_only ?? 0) === 1;
  } catch {
    return false;
  }
}

interface MigrateArtifactRow {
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
  lifecycle_status: string;
  lifecycle_source: string;
  superseded_by: string | null;
  blob_key: string;
  blob_sha256: string;
}

/**
 * Idempotent one-time curation migration for pre-Wave-1 databases.
 * Skipped automatically on read-only / `PRAGMA query_only = ON` handles or when already migrated.
 */
export function migrateCurationV1(
  db: DatabaseSync,
  cfg?: KbConfig,
): { migrated: boolean; updated: number } {
  if (isQueryOnlyDb(db)) return { migrated: false, updated: 0 };

  const flag = db
    .prepare("SELECT val FROM meta WHERE key = ?")
    .get(CURATION_V1_META_KEY) as { val?: string } | undefined;
  if (flag?.val === "1") return { migrated: false, updated: 0 };

  const ownTx = !db.isTransaction;
  if (ownTx) db.exec("BEGIN IMMEDIATE;");
  try {
    // Re-check inside write transaction so concurrent callers never duplicate work
    const flagInTx = db
      .prepare("SELECT val FROM meta WHERE key = ?")
      .get(CURATION_V1_META_KEY) as { val?: string } | undefined;
    if (flagInTx?.val === "1") {
      if (ownTx && db.isTransaction) db.exec("COMMIT;");
      return { migrated: false, updated: 0 };
    }

    const nowIso = new Date().toISOString();
    const l1 = loadL1Overrides(db);
    const entitiesById = loadEntityLookupMap(db);
    const rows = db
      .prepare(`
        SELECT id, kind, category, domain, entity_id, mount_id, uri, title, parse_note, sensitivity,
               doc_class, doc_class_confidence, entity_confidence,
               classification_source, classification_reason, inbox_state,
               lifecycle_status, lifecycle_source, superseded_by,
               blob_key, blob_sha256
        FROM artifacts
      `)
      .all() as unknown as MigrateArtifactRow[];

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

    let updated = 0;
    for (const row of rows) {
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

      if (funnel.entityId !== row.entity_id || funnel.domain !== row.domain) {
        updChunks.run(funnel.entityId, funnel.domain, row.id);
      }
      if (funnel.entityId !== row.entity_id) {
        syncArtifactEntityEdges(db, row.id, funnel.entityId, nowIso);
      }
      enforcePrivacyEscalationBlob(db, row, funnel.sensitivity, nowIso);
      updated++;
    }

    // Run 2-stage transitive canonical election across all families
    recomputeAllFamilies(db, cfg);

    // Refresh inbox_state for rows demoted to superseded (only canonical unassigned docs should stay pending)
    db.exec(`
      UPDATE artifacts
      SET inbox_state = 'none'
      WHERE inbox_state = 'pending'
        AND classification_source = 'l2_rule'
        AND lifecycle_status != 'canonical';
    `);

    // Materialize doc_relations across all families, cross-format exports, people, repos, and wikilinks
    rebuildAllDocRelations(db, cfg);

    db.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES (?, '1')").run(CURATION_V1_META_KEY);

    if (ownTx && db.isTransaction) db.exec("COMMIT;");
    return { migrated: true, updated };
  } catch (err) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw err;
  }
}
