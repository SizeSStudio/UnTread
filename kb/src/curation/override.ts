// Human L1 doc-meta override & rule-learning writer (`/node/v1/kb/apply-meta`).
// Handles entity/doc_class/lifecycle/pin_canonical transitions, privacy escalation (`work/*`/`sessions/*` -> `personal/*`),
// `remember_rule` deterministic inbox sweep, family re-election, `doc_relations`, and `dirty_entities`.
import type { DatabaseSync } from "node:sqlite";
import { domainDefaultSensitivity } from "../db.ts";
import { sha256Short } from "../ingest/util.ts";
import { getKbDocSummaryById } from "../query.ts";
import type {
  ClassificationSource,
  DocClass,
  InboxState,
  KbConfig,
  KbDocSummaryRow,
  LifecycleStatus,
  RuleMatchField,
  SensitivityLevel,
} from "../types.ts";
import { isValidDocClass } from "./doc-class.ts";
import { computeFamilyMeta } from "./family.ts";
import {
  enforcePrivacyEscalationBlob,
  EXPLICIT_UNASSIGN_SENTINEL,
  isValidRuleMatchField,
  isWeakEntityId,
  matchesRoutingRule,
} from "./funnel.ts";
import { isValidLifecycleStatus, recomputeFamily } from "./lifecycle.ts";
import { syncArtifactEntityEdges, syncDocRelations, touchDirtyEntity } from "./relations.ts";

export interface ApplyDocMetaRule {
  match_field: RuleMatchField;
  pattern: string;
}

export interface ApplyDocMetaInput {
  artifact_id: string;
  entity_id?: string | null;
  doc_class?: DocClass;
  lifecycle_status?: LifecycleStatus;
  pin_canonical?: boolean;
  note?: string;
  remember_rule?: ApplyDocMetaRule;
}

export interface ApplyDocMetaResult {
  ok: true;
  doc: KbDocSummaryRow;
  affected_docs: KbDocSummaryRow[];
  rule_applied_count: number;
  wiki_queued: boolean;
}

export type DocMetaErrorCode =
  | "not_found"
  | "conflicting_meta"
  | "unknown_entity"
  | "invalid_rule"
  | "not_implemented";

export class DocMetaError extends Error {
  readonly code: DocMetaErrorCode;
  readonly status: number;
  constructor(code: DocMetaErrorCode, message: string, status?: number) {
    super(message);
    this.name = "DocMetaError";
    this.code = code;
    this.status =
      status ??
      (code === "not_found"
        ? 404
        : code === "invalid_rule"
          ? 400
          : code === "not_implemented"
            ? 501
            : 409);
  }
}

const TRIVIAL_RULE_PATTERNS = new Set(["/", ".", "..", "*", "\\", "./", "../", "///"]);

interface ArtifactRow {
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

interface ExistingOverrideRow {
  target_key: string;
  verdict: string;
  reassign_entity: string | null;
  reassign_domain: string | null;
  reassign_doc_class: string | null;
  override_lifecycle: string | null;
  pin_canonical: number;
  note: string;
}

function validateRememberRule(rule: ApplyDocMetaRule): { field: RuleMatchField; pattern: string } {
  if (!rule || !isValidRuleMatchField(rule.match_field)) {
    throw new DocMetaError("invalid_rule", `Invalid rule match_field: ${String(rule?.match_field)}`, 400);
  }
  const trimmed = String(rule.pattern ?? "").trim();
  if (trimmed.length < 3 || trimmed.length > 160 || TRIVIAL_RULE_PATTERNS.has(trimmed)) {
    throw new DocMetaError("invalid_rule", "Rule pattern must be 3..160 non-trivial characters", 400);
  }
  return { field: rule.match_field, pattern: trimmed };
}

/**
 * Apply an L1 human metadata override, recompute affected families & `dirty_entities`,
 * enforce `work/*`/`sessions/*` -> `personal/*` privacy escalation re-archival, and optionally learn a routing rule.
 */
export function applyDocMetaOverride(
  db: DatabaseSync,
  input: ApplyDocMetaInput,
  cfg?: KbConfig,
): ApplyDocMetaResult {
  const aid = String(input.artifact_id || "").trim();
  if (!aid) {
    throw new DocMetaError("not_found", "Missing artifact_id", 404);
  }

  // Validate conflicting pin_canonical + non-canonical lifecycle_status -> 409
  if (
    input.pin_canonical === true &&
    input.lifecycle_status !== undefined &&
    input.lifecycle_status !== "canonical"
  ) {
    throw new DocMetaError(
      "conflicting_meta",
      `Cannot pin_canonical together with lifecycle_status="${input.lifecycle_status}"`,
      409,
    );
  }

  if (input.doc_class !== undefined && !isValidDocClass(input.doc_class)) {
    throw new DocMetaError("conflicting_meta", `Invalid doc_class: ${String(input.doc_class)}`, 400);
  }
  if (input.lifecycle_status !== undefined && !isValidLifecycleStatus(input.lifecycle_status)) {
    throw new DocMetaError("conflicting_meta", `Invalid lifecycle_status: ${String(input.lifecycle_status)}`, 400);
  }

  const validatedRule = input.remember_rule ? validateRememberRule(input.remember_rule) : null;

  const ownTx = !db.isTransaction;
  if (ownTx) db.exec("BEGIN IMMEDIATE;");
  try {
    const art = db
      .prepare(`
        SELECT id, kind, category, domain, entity_id, mount_id, uri, title, parse_note, sensitivity,
               doc_class, doc_class_confidence, entity_confidence,
               classification_source, classification_reason, inbox_state,
               doc_family_id, lifecycle_status, lifecycle_source, superseded_by,
               blob_key, blob_sha256
        FROM artifacts
        WHERE id = ?
      `)
      .get(aid) as unknown as ArtifactRow | undefined;

    if (!art) {
      throw new DocMetaError("not_found", `Artifact not found: ${aid}`, 404);
    }

    let targetEntity: { id: string; domain: string } | null = null;
    if (typeof input.entity_id === "string") {
      const ent = db
        .prepare("SELECT id, domain FROM entities WHERE id = ?")
        .get(input.entity_id) as unknown as { id: string; domain: string } | undefined;
      if (!ent) {
        throw new DocMetaError("unknown_entity", `Unknown entity_id: ${input.entity_id}`, 409);
      }
      targetEntity = ent;
    }

    const nowIso = new Date().toISOString();
    const prevOv = (db
      .prepare(`
        SELECT target_key, verdict, reassign_entity, reassign_domain, reassign_doc_class,
               override_lifecycle, pin_canonical, note
        FROM human_overrides
        WHERE target_key IN (?, ?)
        ORDER BY CASE WHEN target_key LIKE 'doc:%' THEN 0 ELSE 1 END
        LIMIT 1
      `)
      .get(`doc:${aid}`, `artifact:${aid}`) as unknown as ExistingOverrideRow | undefined) ?? null;

    const oldFamilyId = art.doc_family_id;
    const oldEntityId = art.entity_id;
    const oldDomain = art.domain;

    // 1. Entity & domain transition
    let nextEntityId = art.entity_id;
    let nextDomain = art.domain;
    let ovReassignEntity: string | null = prevOv?.reassign_entity ?? null;
    let ovReassignDomain: string | null = prevOv?.reassign_domain ?? null;

    if (input.entity_id === null) {
      nextEntityId = null;
      ovReassignEntity = EXPLICIT_UNASSIGN_SENTINEL;
    } else if (targetEntity) {
      nextEntityId = targetEntity.id;
      nextDomain = targetEntity.domain;
      ovReassignEntity = targetEntity.id;
      ovReassignDomain = targetEntity.domain;
    }

    // 2. Sensitivity escalation invariant (NEVER downgrades private_self or feishu_dm)
    const nextSensitivity: SensitivityLevel =
      art.sensitivity === "private_self" || art.kind === "feishu_dm" || nextDomain === "study:personal"
        ? "private_self"
        : targetEntity
          ? domainDefaultSensitivity(nextDomain)
          : ((art.sensitivity as SensitivityLevel) || domainDefaultSensitivity(nextDomain));

    // 3. doc_class transition
    const nextDocClass: DocClass =
      input.doc_class !== undefined
        ? input.doc_class
        : isValidDocClass(art.doc_class)
          ? art.doc_class
          : "research_ref";
    const nextDocClassConf = input.doc_class !== undefined ? 1.0 : Number(art.doc_class_confidence);
    const ovDocClass = input.doc_class !== undefined ? input.doc_class : (prevOv?.reassign_doc_class ?? null);

    // Validate remember_rule target BEFORE any writes (reject no-op rule with neither entity_id nor doc_class)
    const ruleEntityId = validatedRule
      ? (typeof input.entity_id === "string" ? targetEntity!.id : nextEntityId)
      : null;
    const ruleDocClass = validatedRule ? (input.doc_class ?? null) : null;
    if (validatedRule && ruleEntityId === null && ruleDocClass === null) {
      throw new DocMetaError(
        "invalid_rule",
        "remember_rule requires a concrete entity_id or doc_class target",
        400,
      );
    }

    // 4. Recompute doc_family_id (entity/domain/sensitivity change moves artifact into its new scope family)
    const famMeta = computeFamilyMeta(
      {
        id: art.id,
        kind: art.kind,
        category: art.category,
        domain: nextDomain,
        entityId: nextEntityId,
        mountId: art.mount_id,
        sensitivity: nextSensitivity,
        uri: art.uri,
        title: art.title,
      },
      cfg,
    );
    const nextFamilyId = famMeta.docFamilyId;

    // 5. pin_canonical & lifecycle_status transition
    let ovPin = prevOv ? Number(prevOv.pin_canonical ?? 0) : 0;
    let ovLifecycle: string | null = prevOv?.override_lifecycle ?? null;

    if (input.pin_canonical === true) {
      ovPin = 1;
      ovLifecycle = "canonical";
      // Clear pin_canonical (and conflicting human canonical lock) on family siblings so previous winner demotes cleanly
      const siblings = db
        .prepare("SELECT id FROM artifacts WHERE doc_family_id = ? AND id != ?")
        .all(nextFamilyId, aid) as unknown as { id: string }[];
      if (siblings.length > 0) {
        const clearSib = db.prepare(`
          UPDATE human_overrides
          SET pin_canonical = 0,
              override_lifecycle = CASE WHEN override_lifecycle = 'canonical' THEN NULL ELSE override_lifecycle END,
              updated_at = ?
          WHERE target_key IN (?, ?)
        `);
        for (const s of siblings) {
          clearSib.run(nowIso, `doc:${s.id}`, `artifact:${s.id}`);
        }
      }
    } else if (input.pin_canonical === false) {
      ovPin = 0;
      if (input.lifecycle_status !== undefined) {
        ovLifecycle = input.lifecycle_status;
      } else if (ovLifecycle === "canonical" || Number(prevOv?.pin_canonical ?? 0) === 1) {
        // Clear explicit canonical lock so 2-stage auto election runs fresh
        ovLifecycle = null;
      }
    } else if (input.lifecycle_status !== undefined) {
      ovLifecycle = input.lifecycle_status;
      if (input.lifecycle_status !== "canonical") {
        ovPin = 0;
      }
    }

    // When human explicitly promotes this artifact to canonical (without pin_canonical=true),
    // clear non-pinned sibling human canonical locks so the family preserves single-canonical invariance.
    if (ovPin === 0 && input.lifecycle_status === "canonical") {
      const siblings = db
        .prepare("SELECT id FROM artifacts WHERE doc_family_id = ? AND id != ?")
        .all(nextFamilyId, aid) as unknown as { id: string }[];
      if (siblings.length > 0) {
        const clearNonPinnedSib = db.prepare(`
          UPDATE human_overrides
          SET override_lifecycle = NULL,
              updated_at = ?
          WHERE target_key IN (?, ?)
            AND pin_canonical = 0
            AND override_lifecycle = 'canonical'
        `);
        for (const s of siblings) {
          clearNonPinnedSib.run(nowIso, `doc:${s.id}`, `artifact:${s.id}`);
        }
      }
    }

    // 6. Classification source & inbox_state
    const touchedClassification =
      input.entity_id !== undefined || input.doc_class !== undefined;
    const nextClassSource = touchedClassification ? "l1_human" : art.classification_source;
    const nextEntityConf = input.entity_id !== undefined ? 1.0 : Number(art.entity_confidence);
    const nextClassReason = touchedClassification
      ? input.note
        ? `l1_human:${input.note.slice(0, 80)}`
        : "l1_direct_override"
      : art.classification_reason;

    const effectiveLifecycleHint: LifecycleStatus =
      ovPin === 1
        ? "canonical"
        : isValidLifecycleStatus(ovLifecycle)
          ? ovLifecycle
          : isValidLifecycleStatus(art.lifecycle_status)
            ? art.lifecycle_status
            : "canonical";

    let nextInboxState: InboxState = (art.inbox_state as InboxState) || "none";
    if (input.entity_id === null) {
      nextInboxState =
        effectiveLifecycleHint === "legacy" || effectiveLifecycleHint === "draft" ? "resolved" : "pending";
    } else if (targetEntity) {
      nextInboxState = "resolved";
    } else if (effectiveLifecycleHint === "legacy" || effectiveLifecycleHint === "draft") {
      if (nextInboxState === "pending") nextInboxState = "resolved";
    }

    // 7. Upsert canonical `doc:<id>` override row (and clean legacy `artifact:<id>` duplicate if any)
    const nextNote = input.note !== undefined ? input.note : (prevOv?.note ?? "");
    const verdict = input.entity_id === null ? "unassigned" : (prevOv?.verdict || "meta_override");
    db.prepare(`
      INSERT INTO human_overrides(
        target_key, target_kind, verdict, reassign_entity, reassign_domain, claim_status,
        note, updated_at, reassign_doc_class, override_lifecycle, pin_canonical, rule_pattern, rule_match_field
      ) VALUES (?, 'artifact', ?, ?, ?, NULL, ?, ?, ?, ?, ?, NULL, NULL)
      ON CONFLICT(target_key) DO UPDATE SET
        target_kind = 'artifact',
        verdict = excluded.verdict,
        reassign_entity = excluded.reassign_entity,
        reassign_domain = excluded.reassign_domain,
        note = excluded.note,
        updated_at = excluded.updated_at,
        reassign_doc_class = excluded.reassign_doc_class,
        override_lifecycle = excluded.override_lifecycle,
        pin_canonical = excluded.pin_canonical
    `).run(
      `doc:${aid}`,
      verdict,
      ovReassignEntity,
      ovReassignDomain,
      nextNote,
      nowIso,
      ovDocClass,
      ovLifecycle,
      ovPin,
    );
    db.prepare("DELETE FROM human_overrides WHERE target_key = ?").run(`artifact:${aid}`);

    // 8. Persist artifact & derived tables
    db.prepare(`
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
    `).run(
      nextEntityId,
      nextDomain,
      nextSensitivity,
      nextDocClass,
      nextDocClassConf,
      nextEntityConf,
      nextClassSource,
      nextClassReason,
      nextInboxState,
      nextFamilyId,
      famMeta.versionRankJson,
      famMeta.versionLabel,
      aid,
    );

    if (nextEntityId !== oldEntityId || nextDomain !== oldDomain || nextSensitivity !== art.sensitivity) {
      db.prepare("UPDATE chunks SET entity_id = ?, domain = ? WHERE artifact_id = ?").run(nextEntityId, nextDomain, aid);
      db.prepare(`
        UPDATE claims
        SET entity_id = ?, domain = ?,
            sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END
        WHERE source_artifact = ?
      `).run(nextEntityId, nextDomain, nextSensitivity, aid);
      db.prepare(`
        UPDATE views
        SET entity_id = ?, domain = ?,
            sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END
        WHERE source_artifact = ?
      `).run(nextEntityId, nextDomain, nextSensitivity, aid);
      db.prepare(`
        UPDATE events
        SET entity_id = ?, domain = ?,
            sensitivity = CASE WHEN sensitivity = 'private_self' OR kind = 'feishu_dm' THEN 'private_self' ELSE ? END
        WHERE artifact_id = ?
      `).run(nextEntityId, nextDomain, nextSensitivity, aid);
    }
    if (nextEntityId !== oldEntityId) {
      syncArtifactEntityEdges(db, aid, nextEntityId, nowIso);
    }

    // Privacy escalation re-archival: never keep plaintext work/* or sessions/* key on private_self
    enforcePrivacyEscalationBlob(db, art, nextSensitivity, nowIso);

    // 9. Recompute affected families (both old & new if family changed)
    const affectedFamilies = new Set<string>();
    if (oldFamilyId) affectedFamilies.add(oldFamilyId);
    if (nextFamilyId) affectedFamilies.add(nextFamilyId);

    const affectedIdSet = new Set<string>();
    const dirtyTouches = new Map<string, { domain: string; reason: string }>();

    if (oldEntityId) dirtyTouches.set(oldEntityId, { domain: oldDomain, reason: "doc_meta_override" });
    if (nextEntityId) dirtyTouches.set(nextEntityId, { domain: nextDomain, reason: "doc_meta_override" });

    // 10. Optional `remember_rule`: persist routing rule & immediately sweep pending non-L1 inbox docs
    let ruleAppliedCount = 0;
    if (validatedRule) {
      const normPat = validatedRule.pattern.toLowerCase();
      const ruleKey = `rule:${sha256Short(`${validatedRule.field}:${normPat}`)}`;
      const ruleDomain = ruleEntityId ? nextDomain : null;

      db.prepare(`
        INSERT OR REPLACE INTO human_overrides(
          target_key, target_kind, verdict, reassign_entity, reassign_domain, claim_status,
          note, updated_at, reassign_doc_class, override_lifecycle, pin_canonical, rule_pattern, rule_match_field
        ) VALUES (?, 'routing_rule', 'rule', ?, ?, NULL, ?, ?, ?, NULL, 0, ?, ?)
      `).run(
        ruleKey,
        ruleEntityId,
        ruleDomain,
        nextNote,
        nowIso,
        ruleDocClass,
        validatedRule.pattern,
        validatedRule.field,
      );

      // Scan pending non-L1 artifacts in the same transaction
      const pendingRows = db
        .prepare(`
          SELECT a.id, a.kind, a.category, a.domain, a.entity_id, a.mount_id, a.uri, a.title,
                 a.parse_note, a.sensitivity, a.doc_class, a.doc_family_id, a.blob_key, a.blob_sha256,
                 a.classification_source, a.entity_confidence,
                 e.meta_json AS entity_meta_json
          FROM artifacts a
          LEFT JOIN entities e ON e.id = a.entity_id
          WHERE a.inbox_state = 'pending'
            AND a.classification_source != 'l1_human'
            AND a.id != ?
        `)
        .all(aid) as unknown as (Pick<
        ArtifactRow,
        | "id"
        | "kind"
        | "category"
        | "domain"
        | "entity_id"
        | "mount_id"
        | "uri"
        | "title"
        | "parse_note"
        | "sensitivity"
        | "doc_class"
        | "doc_family_id"
        | "blob_key"
        | "blob_sha256"
        | "classification_source"
        | "entity_confidence"
      > & { entity_meta_json: string | null })[];

      const updPendingArt = db.prepare(`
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
      `);
      const updPendingChunks = db.prepare("UPDATE chunks SET entity_id = ?, domain = ? WHERE artifact_id = ?");
      const updPendingClaims = db.prepare(`
        UPDATE claims SET entity_id = ?, domain = ?,
          sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END
        WHERE source_artifact = ?
      `);
      const updPendingViews = db.prepare(`
        UPDATE views SET entity_id = ?, domain = ?,
          sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END
        WHERE source_artifact = ?
      `);
      const updPendingEvents = db.prepare(`
        UPDATE events SET entity_id = ?, domain = ?,
          sensitivity = CASE WHEN sensitivity = 'private_self' OR kind = 'feishu_dm' THEN 'private_self' ELSE ? END
        WHERE artifact_id = ?
      `);

      for (const p of pendingRows) {
        if (!matchesRoutingRule(validatedRule.field, validatedRule.pattern, p)) continue;

        const pNextEntity = ruleEntityId ?? p.entity_id;
        const pNextDomain = ruleDomain ?? p.domain;
        const pNextSens: SensitivityLevel =
          p.sensitivity === "private_self" || p.kind === "feishu_dm" || pNextDomain === "study:personal"
            ? "private_self"
            : ruleDomain
              ? domainDefaultSensitivity(pNextDomain)
              : ((p.sensitivity as SensitivityLevel) || domainDefaultSensitivity(pNextDomain));
        const pNextDocClass = ruleDocClass ?? (isValidDocClass(p.doc_class) ? p.doc_class : "research_ref");
        const pNextDocClassConf = ruleDocClass ? 1.0 : 0.85;
        const pHasConcreteEntity =
          ruleEntityId !== null || (pNextEntity !== null && !isWeakEntityId(pNextEntity, cfg));
        const pNextInbox: InboxState = pHasConcreteEntity ? "resolved" : "pending";
        const pNextClassSource: ClassificationSource = pHasConcreteEntity
          ? "l1_human"
          : ((p.classification_source as ClassificationSource) || "l2_rule");
        const pNextEntityConf = ruleEntityId !== null ? 1.0 : Number(p.entity_confidence ?? 0);

        const pFam = computeFamilyMeta(
          {
            id: p.id,
            kind: p.kind,
            category: p.category,
            domain: pNextDomain,
            entityId: pNextEntity,
            mountId: p.mount_id,
            sensitivity: pNextSens,
            uri: p.uri,
            title: p.title,
          },
          cfg,
        );

        updPendingArt.run(
          pNextEntity,
          pNextDomain,
          pNextSens,
          pNextDocClass,
          pNextDocClassConf,
          pNextEntityConf,
          pNextClassSource,
          `l1_rule:${validatedRule.field}:${validatedRule.pattern}`,
          pNextInbox,
          pFam.docFamilyId,
          pFam.versionRankJson,
          pFam.versionLabel,
          p.id,
        );
        updPendingChunks.run(pNextEntity, pNextDomain, p.id);
        updPendingClaims.run(pNextEntity, pNextDomain, pNextSens, p.id);
        updPendingViews.run(pNextEntity, pNextDomain, pNextSens, p.id);
        updPendingEvents.run(pNextEntity, pNextDomain, pNextSens, p.id);
        if (pNextEntity !== p.entity_id) {
          syncArtifactEntityEdges(db, p.id, pNextEntity, nowIso);
        }

        enforcePrivacyEscalationBlob(db, p, pNextSens, nowIso);

        if (p.doc_family_id) affectedFamilies.add(p.doc_family_id);
        affectedFamilies.add(pFam.docFamilyId);
        if (pNextEntity) dirtyTouches.set(pNextEntity, { domain: pNextDomain, reason: "l1_rule_sweep" });
        affectedIdSet.add(p.id);
        ruleAppliedCount++;
      }
    }

    // Recompute lifecycle election across all affected families
    for (const famId of affectedFamilies) {
      const res = recomputeFamily(db, famId, cfg);
      for (const cid of res.changedIds) {
        if (cid !== aid) affectedIdSet.add(cid);
      }
    }

    // Re-sync inbox_state for target after family election when explicitly unassigned
    if (input.entity_id === null) {
      const postTarget = db
        .prepare("SELECT lifecycle_status FROM artifacts WHERE id = ?")
        .get(aid) as { lifecycle_status: string } | undefined;
      const postInbox: InboxState =
        postTarget?.lifecycle_status === "legacy" || postTarget?.lifecycle_status === "draft"
          ? "resolved"
          : "pending";
      db.prepare("UPDATE artifacts SET inbox_state = ? WHERE id = ?").run(postInbox, aid);
    }

    // Sync doc_relations for affected families & cross-format exports
    syncDocRelations(db, {
      affectedFamilyIds: affectedFamilies,
      cfg,
      nowIso,
      includeGraphEdges: false,
    });

    // Touch dirty_entities
    let dirtyCount = 0;
    for (const [eid, info] of dirtyTouches.entries()) {
      if (touchDirtyEntity(db, eid, info.domain, info.reason, nowIso)) dirtyCount++;
    }

    // Record human audit event respecting sensitivity boundary
    const evDomain = nextSensitivity === "private_self" ? nextDomain : nextDomain.startsWith("work:") ? nextDomain : nextDomain;
    db.prepare(`
      INSERT OR IGNORE INTO events(event_key, kind, domain, entity_id, ts, agent, summary, artifact_id, decision_cues, sensitivity)
      VALUES (?, 'decision', ?, ?, ?, 'human', ?, ?, 1, ?)
    `).run(
      `doc_meta:${aid}:${nowIso}`,
      evDomain,
      nextEntityId,
      nowIso.slice(0, 16).replace("T", " "),
      `文档元数据覆盖 ${art.title.slice(0, 60)}${nextNote ? ` (${nextNote.slice(0, 60)})` : ""}`,
      aid,
      nextSensitivity,
    );

    const docSummary = getKbDocSummaryById(db, aid, "owner");
    if (!docSummary) {
      throw new DocMetaError("not_found", `Artifact vanished during override: ${aid}`, 404);
    }
    const affectedDocs: KbDocSummaryRow[] = [];
    for (const otherId of affectedIdSet) {
      const s = getKbDocSummaryById(db, otherId, "owner");
      if (s) affectedDocs.push(s);
    }

    if (ownTx && db.isTransaction) db.exec("COMMIT;");
    return {
      ok: true,
      doc: docSummary,
      affected_docs: affectedDocs,
      rule_applied_count: ruleAppliedCount,
      wiki_queued: dirtyCount > 0,
    };
  } catch (err) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw err;
  }
}
