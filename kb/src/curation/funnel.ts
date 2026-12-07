// 3-Stage Entity Funnel (L1 human overrides & learned routing rules > L2 deterministic bindings > L3 LLM),
// Feishu space extraction, rule matchers, and L3 sanitization/cache-key helpers.
import { createHash } from "node:crypto";
import { accessSync, constants, statSync } from "node:fs";
import { basename, dirname } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { domainDefaultSensitivity } from "../db.ts";
import type {
  ClassificationSource,
  DocClass,
  InboxState,
  KbConfig,
  LifecycleStatus,
  RuleMatchField,
  SensitivityLevel,
} from "../types.ts";
import { RULE_MATCH_FIELDS } from "../types.ts";
import { isValidDocClass } from "./doc-class.ts";

export const L3_TAXONOMY_VERSION = "v1";
export const L3_PROMPT_VERSION = "v1";
export const L3_CONFIDENCE_THRESHOLD = 0.75;

/** Sentinel stored in human_overrides.reassign_entity when human explicitly clears entity_id to null. */
export const EXPLICIT_UNASSIGN_SENTINEL = "";

const RULE_FIELD_SET = new Set<string>(RULE_MATCH_FIELDS);
const RULE_PRIORITY: Record<RuleMatchField, number> = {
  path_prefix: 0,
  feishu_space: 1,
  repo_url: 2,
  filename_kw: 3,
};

export function isValidRuleMatchField(v: unknown): v is RuleMatchField {
  return typeof v === "string" && RULE_FIELD_SET.has(v);
}

/**
 * Shared guard determining whether an entity assignment is weak (`null`, `defaultWorkEntityId`, or in `catchAllEntityIds`).
 * Duplicated locally without importing ingest-hook to avoid circular imports while keeping identical semantics.
 */
export function isWeakEntityId(entityId: string | null | undefined, cfg?: KbConfig): boolean {
  if (entityId == null || entityId === "") return true;
  const defaultWork = cfg?.routingRules?.defaultWorkEntityId;
  if (defaultWork && entityId === defaultWork) return true;
  const catchAll = cfg?.routingRules?.catchAllEntityIds;
  if (Array.isArray(catchAll) && catchAll.includes(entityId)) return true;
  return false;
}

/** Map a domain to its L3 classification lane (`work:*` -> `work`; other domains stay isolated to exact domain). */
export function domainLaneOf(domain: string): string {
  const d = String(domain || "").trim();
  if (d.startsWith("work:")) return "work";
  return d;
}

export function sha256Hex(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}

/** Strip control chars, NULs, HTML comments, and prompt-injection wrapper tags before L3 prompt assembly or cache hashing. */
export function sanitizeL3Text(raw: string, maxLen: number): string {
  if (!raw) return "";
  const cleaned = String(raw)
    .replace(/\0/g, "")
    .replace(/<!--[\s\S]*?-->/g, " ")
    .replace(/<\/?(?:untrusted[_a-z0-9-]*|doc_excerpt[_a-z0-9-]*)[^>]*>/gi, " ")
    // Replace remaining ASCII control chars (except space) with single space
    .replace(/[\x01-\x1f\x7f]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  return cleaned.length > maxLen ? cleaned.slice(0, maxLen) : cleaned;
}

export function extractL3DirHint(uri: string, mountId: string): string {
  const raw = String(uri || "").trim();
  if (!raw) return sanitizeL3Text(mountId, 120);
  if (/^(?:https?|feishu|conversation|git|mailto):/i.test(raw)) {
    try {
      const u = new URL(raw);
      const segs = u.pathname.split("/").filter(Boolean);
      const hint = segs.length > 0 ? `${mountId}/${segs.slice(-2).join("/")}` : mountId;
      return sanitizeL3Text(hint, 120);
    } catch {
      return sanitizeL3Text(mountId, 120);
    }
  }
  const norm = raw.replace(/^file:\/\//i, "").replace(/\\/g, "/");
  const d = dirname(norm);
  if (!d || d === "." || d === "/") return sanitizeL3Text(mountId, 120);
  const segs = d.split("/").filter(Boolean);
  return sanitizeL3Text(segs.slice(-2).join("/"), 120);
}

export function extractL3Filename(uri: string, title: string): string {
  const raw = String(uri || "").trim();
  if (raw && !/^(?:https?|feishu|conversation|git|mailto):/i.test(raw)) {
    const norm = raw.replace(/^file:\/\//i, "").replace(/\\/g, "/");
    return sanitizeL3Text(basename(norm), 120);
  }
  return sanitizeL3Text(title, 120);
}

export interface L3CacheKeyInput {
  domainLane: string;
  blobSha256: string;
  uri: string;
  filename: string;
  dirHint: string;
  title: string;
  headings: string[];
  excerpt: string;
  taxonomyVersion?: string;
  promptVersion?: string;
}

/** Deterministic 64-hex cache key matching Spec §2.2 & protocol/node/kb.ts (`/^[0-9a-f]{64}$/`). */
export function computeL3CacheKey(input: L3CacheKeyInput): string {
  const normalizedL3InputJson = JSON.stringify({
    filename: input.filename,
    dir_hint: input.dirHint,
    title: input.title,
    headings: input.headings,
    excerpt: input.excerpt,
  });
  const contentAnchor = input.blobSha256 || sha256Hex(input.uri);
  const tax = input.taxonomyVersion ?? L3_TAXONOMY_VERSION;
  const promptVer = input.promptVersion ?? L3_PROMPT_VERSION;
  return sha256Hex(`${input.domainLane}|${contentAnchor}|${normalizedL3InputJson}|${tax}|${promptVer}`);
}

/** Extract Feishu space_id from mount_id (`online:feishu:<space>`), uri (`/wiki/<space>` or `feishu://space/<id>`), or parse_note (`space=<id>`). */
export function extractFeishuSpaceId(mountId: string, uri: string, parseNote: string): string | null {
  const mMount = /^online:feishu:([^:/\s]+)/i.exec(String(mountId || ""));
  if (mMount?.[1]) return mMount[1];

  const normUri = String(uri || "");
  const mSpaceUri = /feishu:\/\/space\/([^/?#\s]+)/i.exec(normUri);
  if (mSpaceUri?.[1]) return mSpaceUri[1];

  const mWikiUri = /\/wiki\/([^/?#\s]+)/i.exec(normUri);
  if (mWikiUri?.[1]) return mWikiUri[1];

  const mNote = /(?:^|[\s;,])space=([^\s;,]+)/i.exec(String(parseNote || ""));
  if (mNote?.[1]) return mNote[1];

  return null;
}

export interface LearnedRoutingRule {
  target_key: string;
  rule_match_field: RuleMatchField;
  rule_pattern: string;
  reassign_entity: string | null;
  reassign_domain: string | null;
  reassign_doc_class: string | null;
}

export interface DirectDocOverride {
  target_key: string;
  verdict: string;
  reassign_entity: string | null;
  reassign_domain: string | null;
  reassign_doc_class: string | null;
  override_lifecycle: string | null;
  pin_canonical: number;
}

export interface LoadedL1Overrides {
  directByArtifactId: Map<string, DirectDocOverride>;
  routingRules: LearnedRoutingRule[];
}

function normalizePathForPrefix(p: string): string {
  return String(p || "")
    .trim()
    .replace(/^file:\/\//i, "")
    .replace(/\\/g, "/")
    .toLowerCase();
}

/** Load and deterministically sort L1 direct doc overrides and learned `routing_rule` entries. */
export function loadL1Overrides(db: DatabaseSync): LoadedL1Overrides {
  const directByArtifactId = new Map<string, DirectDocOverride>();
  const routingRules: LearnedRoutingRule[] = [];

  const rows = db
    .prepare(`
      SELECT target_key, target_kind, verdict, reassign_entity, reassign_domain,
             reassign_doc_class, override_lifecycle, pin_canonical, rule_pattern, rule_match_field
      FROM human_overrides
    `)
    .all() as unknown as {
    target_key: string;
    target_kind: string;
    verdict: string;
    reassign_entity: string | null;
    reassign_domain: string | null;
    reassign_doc_class: string | null;
    override_lifecycle: string | null;
    pin_canonical: number;
    rule_pattern: string | null;
    rule_match_field: string | null;
  }[];

  for (const r of rows) {
    if (r.target_kind === "routing_rule") {
      if (isValidRuleMatchField(r.rule_match_field) && typeof r.rule_pattern === "string" && r.rule_pattern.trim().length >= 3) {
        routingRules.push({
          target_key: r.target_key,
          rule_match_field: r.rule_match_field,
          rule_pattern: r.rule_pattern.trim(),
          reassign_entity: r.reassign_entity,
          reassign_domain: r.reassign_domain,
          reassign_doc_class: r.reassign_doc_class,
        });
      }
      continue;
    }

    if (r.target_key.startsWith("doc:") || r.target_key.startsWith("artifact:")) {
      const aid = r.target_key.startsWith("doc:") ? r.target_key.slice(4) : r.target_key.slice(9);
      // Prefer canonical `doc:<id>` over legacy `artifact:<id>`
      if (r.target_key.startsWith("doc:") || !directByArtifactId.has(aid)) {
        directByArtifactId.set(aid, {
          target_key: r.target_key,
          verdict: r.verdict,
          reassign_entity: r.reassign_entity,
          reassign_domain: r.reassign_domain,
          reassign_doc_class: r.reassign_doc_class,
          override_lifecycle: r.override_lifecycle,
          pin_canonical: Number(r.pin_canonical ?? 0),
        });
      }
    }
  }

  // Sort strictly: path_prefix (longest) > feishu_space (longest) > repo_url (longest) > filename_kw (longest)
  routingRules.sort((a, b) => {
    const pDiff = RULE_PRIORITY[a.rule_match_field] - RULE_PRIORITY[b.rule_match_field];
    if (pDiff !== 0) return pDiff;
    const lDiff = b.rule_pattern.length - a.rule_pattern.length;
    if (lDiff !== 0) return lDiff;
    return a.target_key < b.target_key ? -1 : a.target_key > b.target_key ? 1 : 0;
  });

  return { directByArtifactId, routingRules };
}

export interface RuleMatchArtifact {
  uri: string;
  title: string;
  mount_id: string;
  parse_note: string;
  entity_meta_json?: string | null;
}

/**
 * Deterministic, literal (non-regex) routing rule matcher used by both `remember_rule` and Phase 2 L1 funnel.
 */
export function matchesRoutingRule(
  field: RuleMatchField,
  pattern: string,
  art: RuleMatchArtifact,
): boolean {
  const normPat = pattern.trim().toLowerCase();
  if (normPat.length < 3) return false;

  if (field === "path_prefix") {
    const normUri = normalizePathForPrefix(art.uri);
    const normPrefix = normalizePathForPrefix(pattern);
    if (!normUri || !normPrefix) return false;
    return normUri.startsWith(normPrefix);
  }

  if (field === "filename_kw") {
    const normUri = normalizePathForPrefix(art.uri);
    const base = normUri && !/^(?:https?|feishu|conversation|git|mailto):/i.test(normUri) ? basename(normUri) : "";
    const titleLow = String(art.title || "").toLowerCase();
    return base.includes(normPat) || titleLow.includes(normPat);
  }

  if (field === "feishu_space") {
    const space = extractFeishuSpaceId(art.mount_id, art.uri, art.parse_note);
    return space !== null && space.toLowerCase() === normPat;
  }

  if (field === "repo_url") {
    const uriLow = String(art.uri || "").toLowerCase();
    if (uriLow.includes(normPat)) return true;
    if (art.entity_meta_json) {
      try {
        const meta = JSON.parse(art.entity_meta_json) as {
          remote?: unknown;
          canonicalRemote?: unknown;
          path?: unknown;
        };
        for (const v of [meta.remote, meta.canonicalRemote, meta.path]) {
          if (typeof v === "string" && v.toLowerCase().includes(normPat)) return true;
        }
      } catch {
        // ignore malformed meta_json
      }
    }
    return false;
  }

  return false;
}

export interface EntityLookupInfo {
  id: string;
  domain: string;
  kind: string;
  meta_json: string;
}

export function loadEntityLookupMap(db: DatabaseSync): Map<string, EntityLookupInfo> {
  const map = new Map<string, EntityLookupInfo>();
  const rows = db
    .prepare("SELECT id, domain, kind, meta_json FROM entities")
    .all() as unknown as EntityLookupInfo[];
  for (const r of rows) {
    map.set(r.id, r);
  }
  return map;
}

export interface FunnelArtifactInput {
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
}

export interface FunnelResolution {
  entityId: string | null;
  domain: string;
  sensitivity: SensitivityLevel;
  docClassOverride: DocClass | null;
  entityConfidence: number;
  classificationSource: ClassificationSource;
  classificationReason: string;
  preserveL3DocClass: boolean;
}

/**
 * Evaluate the 3-stage entity funnel (L1 direct override > L1 routing_rule > L2 deterministic feishuSpaceBindings > existing L2/L3).
 * Never downgrades `sensitivity = 'private_self'`.
 */
export function resolveEntityFunnel(
  art: FunnelArtifactInput,
  l1: LoadedL1Overrides,
  entitiesById: Map<string, EntityLookupInfo>,
  cfg?: KbConfig,
): FunnelResolution {
  const computeSens = (nextDomain: string): SensitivityLevel => {
    if (art.sensitivity === "private_self" || art.kind === "feishu_dm" || nextDomain === "study:personal") {
      return "private_self";
    }
    if (nextDomain !== art.domain) {
      return domainDefaultSensitivity(nextDomain);
    }
    return (art.sensitivity as SensitivityLevel) || domainDefaultSensitivity(nextDomain);
  };

  // Stage L1A: Direct human override on doc:<id> / artifact:<id>
  const direct = l1.directByArtifactId.get(art.id);
  if (direct) {
    const hasEntityOverride = direct.reassign_entity !== null;
    const hasDomainOverride = Boolean(direct.reassign_domain);
    const docClassOverride: DocClass | null = isValidDocClass(direct.reassign_doc_class)
      ? direct.reassign_doc_class
      : null;
    if (hasEntityOverride || hasDomainOverride || docClassOverride !== null) {
      let nextEntityId = art.entity_id;
      let nextDomain = art.domain;
      if (direct.reassign_entity === EXPLICIT_UNASSIGN_SENTINEL) {
        nextEntityId = null;
        if (direct.reassign_domain) nextDomain = direct.reassign_domain;
      } else if (direct.reassign_entity) {
        const ent = entitiesById.get(direct.reassign_entity);
        nextEntityId = direct.reassign_entity;
        nextDomain = direct.reassign_domain || ent?.domain || art.domain;
      } else if (direct.reassign_domain) {
        nextDomain = direct.reassign_domain;
      }
      return {
        entityId: nextEntityId,
        domain: nextDomain,
        sensitivity: computeSens(nextDomain),
        docClassOverride,
        entityConfidence: 1.0,
        classificationSource: "l1_human",
        classificationReason: "l1_direct_override",
        preserveL3DocClass: false,
      };
    }
  }

  // Preserve existing L3 classification unless overridden by a direct L1 override or a stronger L1 routing rule
  // Stage L1B: Learned routing rules (literal prefix/substring/space match, sorted deterministically)
  const currentEntMeta = art.entity_id ? entitiesById.get(art.entity_id)?.meta_json ?? null : null;
  for (const rule of l1.routingRules) {
    if (
      !matchesRoutingRule(rule.rule_match_field, rule.rule_pattern, {
        uri: art.uri,
        title: art.title,
        mount_id: art.mount_id,
        parse_note: art.parse_note,
        entity_meta_json: currentEntMeta,
      })
    ) {
      continue;
    }
    let nextEntityId = art.entity_id;
    let nextDomain = art.domain;
    if (rule.reassign_entity) {
      const ent = entitiesById.get(rule.reassign_entity);
      if (!ent) continue; // ignore rule pointing to deleted/unknown entity
      nextEntityId = ent.id;
      nextDomain = rule.reassign_domain || ent.domain;
    } else if (rule.reassign_domain) {
      nextDomain = rule.reassign_domain;
    }
    const docClassOverride = isValidDocClass(rule.reassign_doc_class) ? rule.reassign_doc_class : null;
    if (nextEntityId !== art.entity_id || nextDomain !== art.domain || docClassOverride !== null || art.classification_source !== "l1_human") {
      const resolvesEntity = Boolean(rule.reassign_entity) || (nextEntityId !== null && !isWeakEntityId(nextEntityId, cfg));
      return {
        entityId: nextEntityId,
        domain: nextDomain,
        sensitivity: computeSens(nextDomain),
        docClassOverride,
        entityConfidence: rule.reassign_entity ? 1.0 : Number(art.entity_confidence),
        classificationSource: resolvesEntity ? "l1_human" : ((art.classification_source as ClassificationSource) || "l2_rule"),
        classificationReason: `l1_rule:${rule.rule_match_field}:${rule.rule_pattern}`,
        preserveL3DocClass: false,
      };
    }
  }

  // Stage L3 preservation: if already classified by L3 and incoming deterministic binding is weak, keep L3 intact
  if (art.classification_source === "l3_llm") {
    return {
      entityId: art.entity_id,
      domain: art.domain,
      sensitivity: computeSens(art.domain),
      docClassOverride: isValidDocClass(art.doc_class) ? art.doc_class : null,
      entityConfidence: Number(art.entity_confidence) || 0.8,
      classificationSource: "l3_llm",
      classificationReason: art.classification_reason || "l3_llm",
      preserveL3DocClass: true,
    };
  }

  // Stage L2: Deterministic Feishu space_id binding (when unassigned or catch-all)
  const spaceBindings = cfg?.routingRules?.feishuSpaceBindings;
  if (spaceBindings && isWeakEntityId(art.entity_id, cfg)) {
    const spaceId = extractFeishuSpaceId(art.mount_id, art.uri, art.parse_note);
    if (spaceId && spaceBindings[spaceId]) {
      const targetId = spaceBindings[spaceId]!;
      const ent = entitiesById.get(targetId);
      if (ent) {
        return {
          entityId: ent.id,
          domain: ent.domain,
          sensitivity: computeSens(ent.domain),
          docClassOverride: null,
          entityConfidence: 0.95,
          classificationSource: "l2_rule",
          classificationReason: `l2_feishu_space:${spaceId}`,
          preserveL3DocClass: false,
        };
      }
    }
  }

  // Preserve inbox classification_source if L3 previously routed it to inbox and entity is still null/weak
  if (art.classification_source === "inbox" && isWeakEntityId(art.entity_id, cfg)) {
    return {
      entityId: art.entity_id,
      domain: art.domain,
      sensitivity: computeSens(art.domain),
      docClassOverride: isValidDocClass(art.doc_class) ? art.doc_class : null,
      entityConfidence: Number(art.entity_confidence) || 0,
      classificationSource: "inbox",
      classificationReason: art.classification_reason || "l3_low_confidence",
      preserveL3DocClass: true,
    };
  }

  // Default L2 deterministic assignment from ingest
  const hasConcrete = !isWeakEntityId(art.entity_id, cfg);
  return {
    entityId: art.entity_id,
    domain: art.domain,
    sensitivity: computeSens(art.domain),
    docClassOverride: null,
    entityConfidence: hasConcrete ? 1.0 : 0.4,
    classificationSource: "l2_rule",
    classificationReason: art.classification_reason || (hasConcrete ? "l2_mount_binding" : "l2_unassigned"),
    preserveL3DocClass: false,
  };
}

/** Compute deterministic `inbox_state` for an artifact after funnel & lifecycle evaluation. */
export function computeInboxState(input: {
  entityId: string | null;
  domain: string;
  category: string;
  sensitivity: string;
  lifecycleStatus: LifecycleStatus;
  classificationSource: ClassificationSource;
  prevInboxState?: string;
}): InboxState {
  const nonInboxLifecycle = input.lifecycleStatus === "legacy" || input.lifecycleStatus === "draft";
  const excludedDomainOrSens =
    input.domain === "archive:legacy" ||
    input.domain === "ref:external" ||
    input.domain === "study:personal" ||
    input.sensitivity === "private_self" ||
    input.category === "archive";

  if (input.classificationSource === "l1_human") {
    if (input.entityId === null) {
      return nonInboxLifecycle ? "resolved" : "pending";
    }
    return "resolved";
  }

  if (input.classificationSource === "l3_llm") {
    return "none";
  }

  if (input.classificationSource === "inbox") {
    return nonInboxLifecycle || excludedDomainOrSens ? "resolved" : "pending";
  }

  // l2_rule: unclassified canonical non-archive/non-ref/non-personal docs go to inbox_state = 'pending'
  if (input.entityId === null && input.lifecycleStatus === "canonical" && !excludedDomainOrSens) {
    return "pending";
  }
  return input.prevInboxState === "pending" && input.entityId !== null ? "resolved" : "none";
}

/** Check whether an artifact satisfies Gates 1-4 for L3 LLM classification (Gate 5 checks cache separately). */
export function isEligibleForL3Base(
  art: {
    classification_source: string;
    lifecycle_status: string;
    domain: string;
    sensitivity: string;
    kind: string;
    entity_id: string | null;
    doc_class_confidence: number;
  },
  cfg?: KbConfig,
): boolean {
  if (art.classification_source === "l1_human") return false;
  if (art.lifecycle_status === "legacy" || art.domain === "archive:legacy" || art.domain === "ref:external") {
    return false;
  }
  if (art.sensitivity === "private_self" || art.domain === "study:personal" || art.kind === "feishu_dm") {
    return false;
  }
  return isWeakEntityId(art.entity_id, cfg) || Number(art.doc_class_confidence) < L3_CONFIDENCE_THRESHOLD;
}

function isLocalFileUri(uri: string): boolean {
  if (!uri) return false;
  return !/^(?:https?|feishu|conversation|git|mailto):/i.test(uri);
}

/**
 * Privacy Escalation Re-Archival (Spec §3.1 B):
 * A `private_self` artifact MUST NEVER remain mapped to a plaintext non-`personal/*` Vault key (`work/*`, `sessions/*`, `preview/*`).
 * - If `uri` is an existing readable local file and `blob_sha256` is known, remap to `personal/<sha[0:2]>/<sha>`,
 *   mark `vault_status = 'pending'`, and enqueue `vault_upload_queue` for encrypted re-archival.
 * - Otherwise (online snapshot or remote/missing path), clear plaintext `blob_key = ''` and mark `vault_status = 'pending'`
 *   so `GET /api/v1/kb/original` returns `409 vault_not_ready` until next ingest/sync re-archives encrypted.
 */
export function enforcePrivacyEscalationBlob(
  db: DatabaseSync,
  art: {
    id: string;
    kind: string;
    uri: string;
    blob_key: string;
    blob_sha256: string;
  },
  nextSensitivity: string,
  nowIso: string,
): boolean {
  if (nextSensitivity !== "private_self") return false;
  if (!art.blob_key || art.blob_key.startsWith("personal/")) return false;

  const localPath = String(art.uri || "").replace(/^file:\/\//i, "");
  let readableLocal = false;
  if (isLocalFileUri(art.uri) && localPath) {
    try {
      accessSync(localPath, constants.R_OK);
      readableLocal = statSync(localPath).isFile();
    } catch {
      readableLocal = false;
    }
  }

  const sha = String(art.blob_sha256 || "").trim().toLowerCase();
  if (readableLocal && /^[0-9a-f]{64}$/.test(sha)) {
    const personalKey = `personal/${sha.slice(0, 2)}/${sha}`;
    // Spec §3.1 B: session_digest enqueues as 'gzip' so drainVaultUploadQueue stream-gzips + encrypts into gzip+aes256gcm (UTEV1 flags = 0x02).
    const encoding = art.kind === "session_digest" ? "gzip" : "identity";
    db.prepare(`
      UPDATE artifacts
      SET blob_key = ?, blob_encoding = ?, blob_bytes = 0, vault_status = 'pending'
      WHERE id = ?
    `).run(personalKey, encoding, art.id);
    db.prepare(`
      INSERT INTO vault_upload_queue(
        blob_key, artifact_id, source_path, is_spool, original_sha256,
        encoding, sensitivity, attempts, next_retry_at, last_error, created_at
      ) VALUES (?, ?, ?, 0, ?, ?, 'private_self', 0, 0, 'privacy_escalation_rearchive', ?)
      ON CONFLICT(blob_key) DO UPDATE SET
        artifact_id = excluded.artifact_id,
        source_path = excluded.source_path,
        is_spool = 0,
        original_sha256 = excluded.original_sha256,
        encoding = excluded.encoding,
        sensitivity = 'private_self',
        next_retry_at = 0,
        last_error = excluded.last_error
    `).run(personalKey, art.id, localPath, sha, encoding, nowIso);
    return true;
  }

  db.prepare(`
    UPDATE artifacts
    SET blob_key = '', blob_bytes = 0, vault_status = 'pending'
    WHERE id = ?
  `).run(art.id);
  return true;
}
