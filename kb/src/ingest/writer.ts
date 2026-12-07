// DB writers shared by every source: entities, people, the pending-file queue, artifact_versions, and full artifact (re)indexing.
import { basename, extname } from "node:path";
import { extractClaimsAndViewsFromDoc } from "../claims.ts";
import { isCatchAllOrNull } from "../curation/ingest-hook.ts";
import { domainDefaultSensitivity } from "../db.ts";
import { cjkTokenize, estimateTokens } from "../tokenize.ts";
import type {
  ArtifactKind,
  ClassificationSource,
  DocCategory,
  DocClass,
  EntityKind,
  InboxState,
  LifecycleSource,
  LifecycleStatus,
  SensitivityLevel,
} from "../types.ts";
import { MAX_ORIGINAL_BYTES, type ArchivedBlobMeta, type BlobEncoding } from "../vault/types.ts";
import type { IngestContext } from "./context.ts";
import type { PendingFile, Route } from "./types.ts";
import { CN_PAREN_NAME_RE, EN_PAREN_NAME_RE, isNonPersonName, NON_CLAIM_KINDS, sha256Short } from "./util.ts";

export const ARTIFACT_VERSION_RETENTION_LIMIT = 20;

export function isLocalFileUri(uri: string): boolean {
  if (!uri) return false;
  return !/^(?:https?|feishu|conversation|git|mailto):/i.test(uri);
}

export function registerEntity(
  ctx: IngestContext,
  id: string,
  kind: EntityKind,
  domain: string,
  name: string,
  summary: string,
  aliases: string[],
  meta: Record<string, unknown> = {},
  source = "auto",
): void {
  const { upsertEntity, delStaleDomainEdges, insertEdge } = ctx.st;
  const cid = ctx.canonicalEntity(id);
  if (cid !== id) return;
  upsertEntity.run(id, kind, domain, name, summary, JSON.stringify(aliases), JSON.stringify(meta), source, ctx.nowIso);
  delStaleDomainEdges.run(id, `dom:${domain}`);
  insertEdge.run(`dom:${domain}`, id, "contains", 1.0);
}

// Register Person helper (user-owned Git commits & real collaborators; bots filtered, owner canonicalized)
export function recordPerson(
  ctx: IngestContext,
  rawName: string,
  domain: string,
  sourceTag: string,
  relatedId?: string,
  rawEmail = "",
): void {
  const { peopleSeen, canonicalEntity } = ctx;
  const { isOwnerIdentity, ownerEntityId, ownerDisplayName, ownerDomain, ownerAliases } = ctx.routing;
  const { insertEdge } = ctx.st;
  const clean = rawName.trim().replace(/\s+/g, " ");
  if (isNonPersonName(clean)) return;
  if (isOwnerIdentity(clean, rawEmail)) {
    const pid = canonicalEntity(ownerEntityId);
    if (pid === ownerEntityId) {
      const rec = peopleSeen.get(pid) ?? {
        name: ownerDisplayName,
        domain: ownerDomain,
        aliases: new Set<string>(ownerAliases),
        sources: new Set<string>(),
        isOwner: true,
      };
      rec.aliases.add(clean);
      rec.sources.add(sourceTag);
      peopleSeen.set(pid, rec);
    }
    if (relatedId) insertEdge.run(pid, relatedId, "collaborates_on", 1.0);
    return;
  }
  const cnParen = CN_PAREN_NAME_RE.exec(clean);
  const enParen = !cnParen ? EN_PAREN_NAME_RE.exec(clean) : null;
  const slugBase = cnParen?.[1] ?? enParen?.[1] ?? clean;
  const slug = slugBase.toLowerCase().replace(/[^a-z0-9\u4e00-\u9fff]+/g, "-").replace(/^-|-$/g, "");
  if (!slug) return;
  const pid = canonicalEntity(`ent:person:${slug}`);
  if (pid === `ent:person:${slug}`) {
    const rec = peopleSeen.get(pid) ?? {
      name: clean,
      domain,
      aliases: new Set<string>(),
      sources: new Set<string>(),
    };
    if (
      (cnParen?.[1] && rec.name === cnParen[1]) ||
      (enParen?.[1] && rec.name.toLowerCase() === enParen[1].toLowerCase())
    ) {
      rec.name = clean;
    }
    rec.aliases.add(clean);
    if (cnParen?.[1]) rec.aliases.add(cnParen[1]);
    if (enParen?.[1] && enParen[2]) {
      rec.aliases.add(enParen[1]);
      rec.aliases.add(enParen[2]);
    }
    rec.sources.add(sourceTag);
    peopleSeen.set(pid, rec);
  }
  if (relatedId) insertEdge.run(pid, relatedId, "collaborates_on", 1.0);
}

export function seedEntities(ctx: IngestContext): void {
  // Seed entities from user config (zero hardcoded company/personal entities!)
  for (const se of ctx.cfg.seedEntities ?? []) {
    registerEntity(ctx, se.id, se.kind, se.domain, se.name, se.summary, se.aliases ?? [se.name], {}, "seed");
  }
}

export function enqueueFile(ctx: IngestContext, f: PendingFile): void {
  if (ctx.seenUris.has(f.uri) || f.bytes <= 0) return;
  const vaultEnabled = Boolean(ctx.blobStore || ctx.cfg.vault);
  const maxVaultBytes = ctx.cfg.vault?.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;
  if (vaultEnabled && f.bytes > maxVaultBytes) {
    ctx.seenUris.add(f.uri);
    ctx.pendingFiles.push({ ...f, skipVaultReason: f.skipVaultReason ?? "exceeds_500mb_vault_cap" });
    return;
  }
  const effectiveMax = vaultEnabled ? Math.max(ctx.cfg.maxFileBytes, maxVaultBytes) : ctx.cfg.maxFileBytes;
  if (f.bytes > effectiveMax) return;
  ctx.seenUris.add(f.uri);
  ctx.pendingFiles.push(f);
}

export function applyHumanOverride(ctx: IngestContext, aid: string, domain: string, entityId: string | null): Route {
  const ov = ctx.overrides.get(`doc:${aid}`) || ctx.overrides.get(`artifact:${aid}`);
  if (ov?.reassign_entity) {
    const ent = ctx.st.getEntityDomain.get(ov.reassign_entity) as unknown as { domain: string } | undefined;
    return { domain: ov.reassign_domain || ent?.domain || domain, entityId: String(ov.reassign_entity) };
  }
  return { domain: ov?.reassign_domain || domain, entityId };
}

export interface ArtifactVersionInput {
  artifactId: string;
  blobKey: string;
  blobSha256: string;
  blobEncoding: BlobEncoding;
  blobBytes: number;
  originalBytes: number;
  mtime: number;
  title: string;
  parseNote?: string;
}

/**
 * Revert-safe `artifact_versions` upsert (`shaA -> shaB -> shaA`) plus 20-row unpinned SQLite retention prune.
 * Never deletes `pinned = 1` rows or content-addressed blobs in Vault.
 */
export function recordArtifactVersion(ctx: IngestContext, v: ArtifactVersionInput): number {
  if (!v.blobSha256 || !v.blobKey) return 0;
  const { getLatestArtifactVersion, upsertArtifactVersion, pruneArtifactVersions } = ctx.st;
  const latest = getLatestArtifactVersion.get(v.artifactId, v.artifactId) as unknown as
    | { max_no: number | null; latest_sha: string | null }
    | undefined;
  const maxNo = Number(latest?.max_no ?? 0);
  const versionNo = latest?.latest_sha === v.blobSha256 && maxNo > 0 ? maxNo : maxNo + 1;
  upsertArtifactVersion.run(
    v.artifactId,
    versionNo,
    v.blobKey,
    v.blobSha256,
    v.blobEncoding,
    v.blobBytes,
    v.originalBytes,
    v.mtime,
    v.title,
    v.parseNote ?? "",
    ctx.nowIso,
  );
  pruneArtifactVersions.run(v.artifactId, v.artifactId);
  return versionNo;
}

/** Enqueue Phase 1 transient Vault upload retries inside Phase 2's atomic transaction. */
export function flushPendingVaultUploads(ctx: IngestContext): number {
  let count = 0;
  for (const item of ctx.vaultPhase1.pendingUploads) {
    ctx.st.enqueueVaultUpload.run(
      item.blobKey,
      item.artifactId,
      item.sourcePath,
      item.isSpool,
      item.originalSha256,
      item.encoding,
      item.sensitivity,
      item.lastError ?? "",
      ctx.nowIso,
    );
    count++;
  }
  return count;
}

export interface ArtifactInput {
  id: string;
  kind: ArtifactKind;
  category: DocCategory;
  domain: string;
  entityId: string | null;
  mountId: string;
  uri: string;
  title: string;
  summary: string;
  mtime: number;
  bytes: number;
  text: string;
  headings: string[];
  links?: string[];
  parseStatus?: "ok" | "partial" | "error";
  parseNote?: string;
  sensitivity?: SensitivityLevel;
  docClass?: DocClass;
  docClassConfidence?: number;
  entityConfidence?: number;
  classificationSource?: ClassificationSource;
  classificationReason?: string;
  inboxState?: InboxState;
  docFamilyId?: string;
  versionRank?: string;
  versionLabel?: string;
  lifecycleStatus?: LifecycleStatus;
  lifecycleSource?: LifecycleSource;
  supersededBy?: string | null;
  blob?: ArchivedBlobMeta;
  originNode?: string;
}

export function upsertArtifactFull(ctx: IngestContext, o: ArtifactInput): void {
  const { existingById, shaOwner, titleIndexForLinks, pendingLinks, runId, nowIso, n } = ctx;
  const {
    getChunkIds,
    delFtsByRowid,
    delChunksByArt,
    delUnlockedClaimsByArt,
    delViewsByArt,
    insertArtifact,
    insertEdge,
    upsertClaim,
    upsertView,
    insertChunk,
    insertFts,
    enqueueVaultUpload,
  } = ctx.st;

  const directOv = ctx.overrides.get(`doc:${o.id}`) || ctx.overrides.get(`artifact:${o.id}`);
  const hasL1Override = Boolean(
    directOv && (directOv.reassign_entity || directOv.reassign_domain || directOv.reassign_doc_class),
  );
  const resolved = applyHumanOverride(ctx, o.id, o.domain, o.entityId);
  const prev = existingById.get(o.id);

  const contentSha = o.text.length >= 80 ? sha256Short(o.text.slice(0, 8000)) : "";
  const incomingBlob = o.blob ?? ctx.vaultPhase1.byArtifactId.get(o.id);
  const incomingBlobSha = incomingBlob?.blobSha256 ?? "";

  // Rev 3 R2-P1-2: Preserve L3 upgrades on weak incoming (null or catch-all entity) when content & blob hash match.
  const incomingIsWeak =
    !hasL1Override &&
    o.classificationSource !== "l1_human" &&
    o.classificationSource !== "l3_llm" &&
    isCatchAllOrNull(resolved.entityId, ctx.cfg);
  const sameContentForL3 = Boolean(
    prev &&
      prev.content_sha256 === contentSha &&
      (incomingBlobSha === "" || prev.blob_sha256 === incomingBlobSha),
  );
  const preserveL3 = Boolean(prev && prev.classification_source === "l3_llm" && incomingIsWeak && sameContentForL3);

  const effectiveDomain = preserveL3 && prev ? prev.domain : resolved.domain;
  const effectiveEntityId = preserveL3 && prev ? prev.entity_id : resolved.entityId;
  const effectiveDocClass = preserveL3 && prev
    ? prev.doc_class
    : (directOv?.reassign_doc_class || o.docClass || "research_ref");
  const effectiveDocClassConf = preserveL3 && prev
    ? prev.doc_class_confidence
    : (o.docClassConfidence ?? 1.0);
  const effectiveEntityConf = preserveL3 && prev
    ? prev.entity_confidence
    : (o.entityConfidence ?? 1.0);
  const effectiveClassSource: ClassificationSource = preserveL3
    ? "l3_llm"
    : hasL1Override
      ? "l1_human"
      : (o.classificationSource ?? "l2_rule");
  const effectiveClassReason = preserveL3 && prev
    ? prev.classification_reason
    : (o.classificationReason ?? "");
  const effectiveInboxState = preserveL3 && prev
    ? prev.inbox_state
    : (o.inboxState ?? "none");

  // Never downgrade an already-private_self artifact, feishu_dm, or study:personal source via entity reassignment.
  const sensitivity: SensitivityLevel =
    o.kind === "feishu_dm" ||
    o.domain === "study:personal" ||
    effectiveDomain === "study:personal" ||
    prev?.sensitivity === "private_self" ||
    o.sensitivity === "private_self"
      ? "private_self"
      : (o.sensitivity ?? domainDefaultSensitivity(effectiveDomain));

  // Privacy escalation guard: a private_self row MUST NEVER remain mapped to any non-personal plaintext vault key (work/*, sessions/*, preview/*).
  let blobKey = incomingBlob?.blobKey ?? "";
  let blobSha256 = incomingBlob?.blobSha256 ?? "";
  let blobEncoding: BlobEncoding = incomingBlob?.blobEncoding ?? "identity";
  let blobBytes = incomingBlob?.blobBytes ?? 0;
  let originalBytes = incomingBlob?.originalBytes ?? 0;
  let blobMime = incomingBlob?.blobMime ?? "";
  let vaultStatus = incomingBlob?.vaultStatus ?? "none";
  let forceVaultUpdate = 0;

  const candidateKey = blobKey || prev?.blob_key || "";
  if (sensitivity === "private_self" && candidateKey !== "" && !candidateKey.startsWith("personal/")) {
    const sha = blobSha256 || prev?.blob_sha256 || "";
    forceVaultUpdate = 1;
    if (sha && isLocalFileUri(o.uri)) {
      blobKey = `personal/${sha.slice(0, 2)}/${sha}`;
      blobSha256 = sha;
      blobEncoding = o.kind === "session_digest" ? "gzip" : "identity";
      blobBytes = 0;
      originalBytes = originalBytes || prev?.original_bytes || o.bytes;
      blobMime = blobMime || prev?.blob_mime || "";
      vaultStatus = "pending";
      enqueueVaultUpload.run(
        blobKey,
        o.id,
        o.uri,
        0,
        sha,
        blobEncoding,
        "private_self",
        "privacy_escalation_rearchive",
        nowIso,
      );
    } else {
      blobKey = "";
      blobSha256 = sha;
      blobEncoding = "identity";
      blobBytes = 0;
      originalBytes = originalBytes || prev?.original_bytes || o.bytes;
      blobMime = blobMime || prev?.blob_mime || "";
      vaultStatus = "pending";
    }
  } else if (incomingBlob && incomingBlob.blobKey === "" && incomingBlob.vaultStatus !== "none") {
    forceVaultUpdate = 1;
  }

  let duplicateOf: string | null = null;
  if (contentSha) {
    const owner = shaOwner.get(contentSha);
    if (owner && owner !== o.id) {
      duplicateOf = owner;
      n.duplicatesDetected++;
    } else {
      shaOwner.set(contentSha, o.id);
    }
  }

  if (prev && !ctx.chunksCleared) {
    const oldCids = getChunkIds.all(o.id) as unknown as { cid: number }[];
    for (const r of oldCids) delFtsByRowid.run(r.cid);
    delChunksByArt.run(o.id);
    delUnlockedClaimsByArt.run(o.id);
    delViewsByArt.run(o.id);
  }
  n.incrementalUpdated++;

  const hasExplicitLifecycle = o.lifecycleStatus !== undefined ? 1 : 0;
  insertArtifact.run({
    id: o.id,
    kind: o.kind,
    category: o.category,
    domain: effectiveDomain,
    entity_id: effectiveEntityId,
    mount_id: o.mountId,
    uri: o.uri,
    title: o.title,
    summary: o.summary,
    mtime: o.mtime,
    bytes: o.bytes,
    parsed_chars: o.text.length,
    headings_json: JSON.stringify(o.headings.slice(0, 50)),
    parse_status: o.parseStatus ?? "ok",
    parse_note: o.parseNote ?? "",
    content_sha256: contentSha,
    duplicate_of: duplicateOf,
    last_seen_run: runId,
    sensitivity,
    doc_class: effectiveDocClass,
    doc_class_confidence: effectiveDocClassConf,
    entity_confidence: effectiveEntityConf,
    classification_source: effectiveClassSource,
    classification_reason: effectiveClassReason,
    inbox_state: effectiveInboxState,
    doc_family_id: o.docFamilyId ?? "",
    version_rank: o.versionRank ?? "{}",
    version_label: o.versionLabel ?? "",
    lifecycle_status: o.lifecycleStatus ?? "canonical",
    lifecycle_source: o.lifecycleSource ?? "auto",
    superseded_by: o.supersededBy ?? null,
    blob_key: blobKey,
    blob_sha256: blobSha256,
    blob_encoding: blobEncoding,
    blob_bytes: blobBytes,
    original_bytes: originalBytes,
    blob_mime: blobMime,
    vault_status: vaultStatus,
    origin_node: o.originNode ?? ctx.originNode,
    incoming_is_weak: incomingIsWeak ? 1 : 0,
    has_explicit_lifecycle: hasExplicitLifecycle,
    force_vault_update: forceVaultUpdate,
  });

  ctx.touchedArtifactIds.add(o.id);

  // Record revert-safe in-place version history when a valid Vault blob is stored.
  if (blobKey !== "" && blobSha256 !== "" && vaultStatus === "stored") {
    recordArtifactVersion(ctx, {
      artifactId: o.id,
      blobKey,
      blobSha256,
      blobEncoding,
      blobBytes,
      originalBytes,
      mtime: o.mtime,
      title: o.title,
      parseNote: o.parseNote ?? "",
    });
  }

  if (effectiveEntityId) insertEdge.run(effectiveEntityId, o.id, "has_artifact", 1.0);
  if (duplicateOf) insertEdge.run(o.id, duplicateOf, "duplicate_of", 0.5);
  titleIndexForLinks.set(o.title.toLowerCase(), o.id);
  const stem = basename(o.uri, extname(o.uri)).toLowerCase();
  if (stem && !titleIndexForLinks.has(stem)) titleIndexForLinks.set(stem, o.id);
  if (o.links) for (const l of o.links) pendingLinks.push({ srcArt: o.id, target: l });

  // Extract structured Claims & quarantined Views (never from duplicates, chat/DM/mail, ref:external, or archive:legacy)
  if (
    !duplicateOf &&
    !NON_CLAIM_KINDS.has(o.kind) &&
    effectiveDomain !== "ref:external" &&
    effectiveDomain !== "archive:legacy" &&
    o.category !== "archive"
  ) {
    const extracted = extractClaimsAndViewsFromDoc({
      artifactId: o.id,
      kind: o.kind,
      domain: effectiveDomain,
      entityId: effectiveEntityId,
      title: o.title,
      uri: o.uri,
      mtime: o.mtime,
      category: o.category,
      text: o.text,
    });
    for (const c of extracted.claims) {
      const claimSens = sensitivity === "private_self" ? "private_self" : domainDefaultSensitivity(c.domain);
      upsertClaim.run(
        c.claimKey,
        c.domain,
        c.entityId,
        c.topic,
        c.text,
        c.status,
        c.supersededBy,
        c.sourceArtifact,
        c.docDate,
        c.confidence,
        nowIso,
        claimSens,
      );
    }
    for (const v of extracted.views) {
      upsertView.run(v.viewKey, effectiveDomain, effectiveEntityId, v.observer, v.topic, v.text, o.id, sensitivity);
    }
  }

  const capChars = o.category === "archive" ? 12_000 : 60_000;
  const cappedText = o.text.length > capChars ? o.text.slice(0, capChars) : o.text;
  const sections = cappedText
    .split(/(?=^#{1,3}\s)/m)
    .map((s) => s.trim())
    .filter(Boolean);
  let ord = 0;
  const list = sections.length ? sections : cappedText.trim() ? [cappedText.trim()] : [];
  for (const sec of list) {
    const nl = sec.indexOf("\n");
    const heading = sec.startsWith("#") && nl > 0 ? sec.slice(0, nl).replace(/^#+\s*/, "").trim() : o.title;
    for (let start = 0; start < sec.length; start += 1800) {
      const piece = sec.slice(start, start + 2000);
      const res = insertChunk.run(o.id, effectiveDomain, effectiveEntityId, ord++, heading, piece, estimateTokens(piece));
      const cid = Number(res.lastInsertRowid);
      insertFts.run(cid, cjkTokenize(`${o.title} ${heading}`), cjkTokenize(piece));
    }
  }
}
