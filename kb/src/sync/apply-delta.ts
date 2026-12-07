// Wave 3 VPS local-node Vault blob commit (`/node/v1/kb/commit-blob`) & atomic edge delta apply (`/node/v1/kb/apply-delta`).
// Zero runtime dependencies — Node >= 24 built-ins & kb/src/* only (never imported by hub/).
import { randomBytes } from "node:crypto";
import { closeSync, lstatSync, mkdirSync, openSync, readSync, realpathSync } from "node:fs";
import { unlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve, sep } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { classifyDocClassL2, isValidDocClass } from "../curation/doc-class.ts";
import { computeFamilyMeta } from "../curation/family.ts";
import {
  computeInboxState,
  enforcePrivacyEscalationBlob,
  isWeakEntityId,
  loadEntityLookupMap,
  loadL1Overrides,
  resolveEntityFunnel,
} from "../curation/funnel.ts";
import { detectLifecycleBase, recomputeFamily } from "../curation/lifecycle.ts";
import { syncArtifactEntityEdges, syncDocRelations, touchDirtyEntity } from "../curation/relations.ts";
import { domainDefaultSensitivity } from "../db.ts";
import { getKbDocSummaryById } from "../query.ts";
import { cjkTokenize } from "../tokenize.ts";
import type {
  DocClass,
  KbConfig,
  KbDocSummaryRow,
  LifecycleStatus,
  SensitivityLevel,
} from "../types.ts";
import {
  encryptFileToUtev1,
  parseUtev1HeaderPrefix,
  requirePersonalKek,
  UTEV1_FLAG_GZIP,
  UTEV1_FLAG_RAW,
  UTEV1_MAGIC,
  VaultEnvelopeError,
} from "../vault/envelope.ts";
import { streamSha256File } from "../vault/queue.ts";
import { expandHomeLocal } from "../vault/read.ts";
import { getBlobStoreRuntimeMeta } from "../vault/store.ts";
import {
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  UTEV1_HEADER_BYTES,
  VAULT_KEY_RE,
  VaultKeyMissingError,
  type BlobEncoding,
  type BlobStore,
  type BlobStoreFactoryOpts,
  type PayloadEncoding,
  type ReadOnlyBlobStore,
  type VaultConfig,
} from "../vault/types.ts";

export const STAGING_ID_RE = /^[0-9a-f]{12}-[0-9a-f]{64}$/;
export const SHA256_HEX_RE = /^[0-9a-f]{64}$/;
export const VERIFY_BLOBS_CONCURRENCY = 16;
export const MAX_NOTIFY_DOCS = 200;

export const DELTA_ONLINE_KINDS = new Set<string>([
  "feishu_doc",
  "feishu_wiki",
  "feishu_chat",
  "feishu_dm",
  "feishu_mail",
  "git_pr",
  "git_mr",
  "git_issue",
  "sdlc_item",
  "jira_issue",
]);

export type CommitBlobErrorCode =
  | "invalid_request"
  | "not_found"
  | "sha_mismatch"
  | "payload_too_large"
  | "vault_unavailable";

export class CommitBlobError extends Error {
  readonly code: CommitBlobErrorCode;
  readonly status: number;
  constructor(code: CommitBlobErrorCode, message: string, status: number) {
    super(message);
    this.name = "CommitBlobError";
    this.code = code;
    this.status = status;
  }
}

export type ApplyDeltaErrorCode =
  | "invalid_request"
  | "online_source_forbidden"
  | "vault_unavailable";

export class ApplyDeltaError extends Error {
  readonly code: ApplyDeltaErrorCode;
  readonly status: number;
  constructor(code: ApplyDeltaErrorCode, message: string, status: number) {
    super(message);
    this.name = "ApplyDeltaError";
    this.code = code;
    this.status = status;
  }
}

export interface CommitStagedBlobInput {
  stagingDir: string;
  staging_id: string;
  vault_key: string;
  transfer_sha256: string;
  original_sha256: string;
  payload_bytes: number;
  payload_encoding: PayloadEncoding;
  blobStore: BlobStore;
  vaultCfg?: VaultConfig;
  getSecret?: (name: string) => string | undefined;
  spoolDir?: string;
}

export interface CommitStagedBlobResult {
  ok: true;
  vault_key: string;
  stored_bytes: number;
  blob_encoding: BlobEncoding;
  skipped_duplicate: boolean;
}

export interface DeltaChunkInput {
  ord: number;
  heading: string;
  raw_text: string;
  est_tokens: number;
}

export interface DeltaUpsertItem {
  artifact_id: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  mount_id: string;
  uri: string;
  title: string;
  summary: string;
  mtime: number;
  bytes: number;
  headings: string[];
  parse_status: "ok" | "partial" | "error";
  parse_note: string;
  content_sha256: string;
  sensitivity: string;
  blob_key: string;
  blob_sha256: string;
  original_bytes: number;
  payload_bytes: number;
  payload_encoding: PayloadEncoding;
  blob_mime: string;
  chunks: DeltaChunkInput[];
  links?: string[];
}

export interface DeltaDeleteItem {
  artifact_id: string;
  mount_id: string;
}

export interface ApplyDeltaInput {
  batch_id: string;
  origin_node: string;
  upserts: DeltaUpsertItem[];
  deletes: DeltaDeleteItem[];
}

export interface VerifiedBlobInfo {
  blobEncoding: BlobEncoding;
  storedBytes: number;
}

export type VerifyDeltaBlobsResult =
  | { ok: true; verified: Map<string, VerifiedBlobInfo> }
  | { ok: false; missing_blobs: string[] };

export interface ApplyDeltaTxResult {
  ok: true;
  duplicate: boolean;
  applied: number;
  deleted: number;
  skipped_conflicts: string[];
  updated_docs: KbDocSummaryRow[];
}

/** Verify that a Vault key's embedded 64-hex hash matches the declared original_sha256. */
export function vaultKeyMatchesOriginalSha(vaultKey: string, originalSha256: string): boolean {
  const sha = originalSha256.toLowerCase();
  if (!SHA256_HEX_RE.test(sha)) return false;
  const p2 = sha.slice(0, 2);
  return (
    vaultKey === `work/${p2}/${sha}` ||
    vaultKey === `personal/${p2}/${sha}` ||
    vaultKey === `sessions/${p2}/${sha}.jsonl.gz` ||
    vaultKey === `preview/${sha}.pdf`
  );
}

/** True when a delta item references an online-only source owned exclusively by the VPS authority node. */
export function isForbiddenOnlineDeltaUpsert(item: Pick<DeltaUpsertItem, "mount_id" | "category" | "artifact_id" | "kind">): boolean {
  return (
    item.mount_id.startsWith("online:") ||
    item.category === "online_source" ||
    item.artifact_id.startsWith("art:online:") ||
    DELTA_ONLINE_KINDS.has(item.kind)
  );
}

export function isForbiddenOnlineDeltaDelete(item: Pick<DeltaDeleteItem, "mount_id" | "artifact_id">): boolean {
  return item.mount_id.startsWith("online:") || item.artifact_id.startsWith("art:online:");
}

function resolveSpoolDir(input: CommitStagedBlobInput): string {
  const runtimeMeta = getBlobStoreRuntimeMeta(input.blobStore);
  const raw =
    input.spoolDir ||
    input.vaultCfg?.spoolDir ||
    runtimeMeta?.cfg.spoolDir ||
    join(tmpdir(), "ut-vault-spool");
  const dir = expandHomeLocal(raw);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  return dir;
}

function isStrictlyInsideDir(child: string, parent: string): boolean {
  const p = parent.endsWith(sep) ? parent.slice(0, -1) : parent;
  return child.startsWith(`${p}${sep}`);
}

function isPreEncryptedUtev1File(filePath: string, sizeBytes: number): boolean {
  if (sizeBytes < UTEV1_HEADER_BYTES) return false;
  let fd: number | null = null;
  try {
    fd = openSync(filePath, "r");
    const hdr = Buffer.allocUnsafe(UTEV1_HEADER_BYTES);
    let offset = 0;
    while (offset < UTEV1_HEADER_BYTES) {
      const n = readSync(fd, hdr, offset, UTEV1_HEADER_BYTES - offset, offset);
      if (n === 0) break;
      offset += n;
    }
    if (offset < UTEV1_HEADER_BYTES || !hdr.subarray(0, UTEV1_MAGIC.length).equals(UTEV1_MAGIC)) {
      return false;
    }
    const prefix = parseUtev1HeaderPrefix(hdr);
    return expectedUtev1Size(prefix.payloadBytes) === sizeBytes;
  } catch {
    return false;
  } finally {
    if (fd !== null) {
      try { closeSync(fd); } catch { /* ignore */ }
    }
  }
}

/**
 * Commit a staged upload from `$UT_HOME/kb-incoming/.tmp-<staging_id>` into the VPS authoritative Vault store.
 * - Validates `staging_id` strictly via regex (no path traversal) and verifies a regular non-symlink file.
 * - Stream-verifies `transfer_sha256` & `payload_bytes`.
 * - For `personal/*`, encrypts with `UTEV1` (`flags = 0x02` for gzip, `0x01` for identity) using VPS-local KEK.
 * - Streams into `BlobStore.putFile`; NEVER unlinks the staging file (Hub owns cleanup in `finally`).
 */
export async function commitStagedBlob(input: CommitStagedBlobInput): Promise<CommitStagedBlobResult> {
  if (!STAGING_ID_RE.test(input.staging_id)) {
    throw new CommitBlobError("invalid_request", "Invalid staging_id format", 400);
  }
  if (!VAULT_KEY_RE.test(input.vault_key)) {
    throw new CommitBlobError("invalid_request", "Invalid vault_key format", 400);
  }
  if (!SHA256_HEX_RE.test(input.transfer_sha256) || !SHA256_HEX_RE.test(input.original_sha256)) {
    throw new CommitBlobError("invalid_request", "Invalid SHA-256 hex", 400);
  }
  if (!vaultKeyMatchesOriginalSha(input.vault_key, input.original_sha256)) {
    throw new CommitBlobError("invalid_request", "vault_key does not match original_sha256", 400);
  }
  if (input.payload_encoding !== "identity" && input.payload_encoding !== "gzip") {
    throw new CommitBlobError("invalid_request", "Invalid payload_encoding", 400);
  }
  if (input.payload_encoding === "identity" && input.transfer_sha256 !== input.original_sha256) {
    throw new CommitBlobError("invalid_request", "identity payload transfer_sha256 must match original_sha256", 400);
  }
  const maxBytes = input.vaultCfg?.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;
  if (!Number.isSafeInteger(input.payload_bytes) || input.payload_bytes < 0) {
    throw new CommitBlobError("invalid_request", "Invalid payload_bytes", 400);
  }
  if (input.payload_bytes > maxBytes) {
    throw new CommitBlobError("payload_too_large", `payload_bytes exceeds max ${maxBytes}`, 413);
  }

  const baseDir = resolve(input.stagingDir);
  const stagingPath = resolve(baseDir, `.tmp-${input.staging_id}`);
  if (!isStrictlyInsideDir(stagingPath, baseDir) || dirname(stagingPath) !== baseDir) {
    throw new CommitBlobError("invalid_request", "Staging path escapes kb-incoming directory", 400);
  }

  let st;
  try {
    st = lstatSync(stagingPath);
  } catch (err) {
    if ((err as NodeJS.ErrnoException)?.code === "ENOENT") {
      throw new CommitBlobError("not_found", "Staged upload file not found", 404);
    }
    throw err;
  }
  if (st.isSymbolicLink() || !st.isFile()) {
    throw new CommitBlobError("invalid_request", "Staged upload must be a regular non-symlink file", 400);
  }
  try {
    const canonBase = realpathSync(baseDir);
    const canonFile = realpathSync(stagingPath);
    if (!isStrictlyInsideDir(canonFile, canonBase)) {
      throw new CommitBlobError("invalid_request", "Resolved staging path escapes kb-incoming directory", 400);
    }
  } catch (err) {
    if (err instanceof CommitBlobError) throw err;
    throw new CommitBlobError("invalid_request", "Failed to verify canonical staging path", 400);
  }

  if (st.size !== input.payload_bytes) {
    throw new CommitBlobError(
      "sha_mismatch",
      `Staged file size mismatch (got ${st.size}, expected ${input.payload_bytes})`,
      422,
    );
  }

  const verifiedHash = await streamSha256File(stagingPath);
  if (verifiedHash.sha256 !== input.transfer_sha256 || verifiedHash.bytes !== input.payload_bytes) {
    throw new CommitBlobError("sha_mismatch", "Staged file SHA-256 verification failed", 422);
  }

  const runtimeMeta = getBlobStoreRuntimeMeta(input.blobStore);
  const vaultCfg = input.vaultCfg ?? runtimeMeta?.cfg;
  const factoryOpts: BlobStoreFactoryOpts | undefined = input.getSecret
    ? { getSecret: input.getSecret }
    : runtimeMeta?.opts;

  if (input.vault_key.startsWith("personal/")) {
    if (isPreEncryptedUtev1File(stagingPath, input.payload_bytes)) {
      throw new CommitBlobError(
        "invalid_request",
        "personal/* staged upload is already a UTEV1 envelope; refusing to double-encrypt",
        400,
      );
    }
    const flags = input.payload_encoding === "gzip" ? UTEV1_FLAG_GZIP : UTEV1_FLAG_RAW;
    const blobEncoding: BlobEncoding = input.payload_encoding === "gzip" ? "gzip+aes256gcm" : "aes256gcm";
    const expectedStoredBytes = expectedUtev1Size(input.payload_bytes);

    let kek: Buffer;
    try {
      kek = requirePersonalKek(vaultCfg, factoryOpts);
    } catch (err) {
      if (err instanceof VaultKeyMissingError) {
        throw new CommitBlobError("vault_unavailable", err.message, 503);
      }
      throw err;
    }

    // Dedupe check: skip re-encrypting & re-uploading if valid UTEV1 object already exists with matching header & size.
    const existing = await input.blobStore.head(input.vault_key);
    let corruptExisting = false;
    if (existing.exists && existing.bytes === expectedStoredBytes) {
      if (input.blobStore.readUtev1Meta) {
        try {
          const meta = await input.blobStore.readUtev1Meta(input.vault_key);
          if (meta.flags === flags && meta.payloadBytes === input.payload_bytes) {
            return {
              ok: true,
              vault_key: input.vault_key,
              stored_bytes: existing.bytes,
              blob_encoding: blobEncoding,
              skipped_duplicate: true,
            };
          }
          corruptExisting = true;
        } catch {
          corruptExisting = true;
        }
      } else {
        return {
          ok: true,
          vault_key: input.vault_key,
          stored_bytes: existing.bytes,
          blob_encoding: blobEncoding,
          skipped_duplicate: true,
        };
      }
    }

    const spoolDir = resolveSpoolDir(input);
    const encTmp = join(spoolDir, `commit-${randomBytes(8).toString("hex")}.enc.tmp`);
    try {
      await encryptFileToUtev1(stagingPath, encTmp, {
        blobKey: input.vault_key,
        kek,
        flags,
        payloadBytes: input.payload_bytes,
      });
      const putRes = await input.blobStore.putFile(input.vault_key, encTmp, {
        contentType: "application/octet-stream",
        expectedBytes: corruptExisting ? -1 : expectedStoredBytes,
      });
      return {
        ok: true,
        vault_key: input.vault_key,
        stored_bytes: putRes.storedBytes,
        blob_encoding: blobEncoding,
        skipped_duplicate: putRes.skippedDuplicate,
      };
    } finally {
      try { await unlink(encTmp); } catch { /* ignore */ }
    }
  }

  // Non-personal (work/*, sessions/*, preview/*)
  const blobEncoding: BlobEncoding = input.payload_encoding === "gzip" ? "gzip" : "identity";
  const contentType = input.payload_encoding === "gzip" ? "application/gzip" : "application/octet-stream";
  const putRes = await input.blobStore.putFile(input.vault_key, stagingPath, {
    contentType,
    expectedBytes: input.payload_bytes,
  });
  return {
    ok: true,
    vault_key: input.vault_key,
    stored_bytes: putRes.storedBytes,
    blob_encoding: blobEncoding,
    skipped_duplicate: putRes.skippedDuplicate,
  };
}

/** Quick read-only idempotency probe for `kb_delta_log` before any Vault I/O or write lock. */
export function isDeltaBatchApplied(db: DatabaseSync, batchId: string): boolean {
  const row = db.prepare("SELECT 1 AS ok FROM kb_delta_log WHERE batch_id = ?").get(batchId) as
    | { ok?: number }
    | undefined;
  return Number(row?.ok ?? 0) === 1;
}

/** Run async mapper over items with bounded concurrency, preserving order. */
async function mapBounded<T, R>(items: readonly T[], concurrency: number, fn: (item: T) => Promise<R>): Promise<R[]> {
  const out = new Array<R>(items.length);
  let idx = 0;
  const workers = Math.min(Math.max(1, concurrency), items.length);
  await Promise.all(
    Array.from({ length: workers }, async () => {
      while (true) {
        const i = idx++;
        if (i >= items.length) break;
        out[i] = await fn(items[i]!);
      }
    }),
  );
  return out;
}

/**
 * Step 2 of `/node/v1/kb/apply-delta` (Rev 3 §4.2):
 * Verify `head(blob_key)` (and UTEV1 header for `personal/*`) for EVERY non-empty `blob_key` in `upserts`
 * strictly BEFORE acquiring the SQLite write lock or `BEGIN IMMEDIATE`.
 * If ANY blob is missing or mismatched, returns `{ ok: false, missing_blobs }` so the caller aborts with 409
 * without logging `batch_id`.
 */
export async function verifyDeltaBlobsBeforeTx(
  upserts: readonly DeltaUpsertItem[],
  blobStore: ReadOnlyBlobStore | BlobStore | null,
): Promise<VerifyDeltaBlobsResult> {
  const itemsToVerify: {
    blobKey: string;
    payloadBytes: number;
    payloadEncoding: PayloadEncoding;
  }[] = [];
  const seenKeys = new Set<string>();

  for (const item of upserts) {
    if (!item.blob_key) continue;
    if (!VAULT_KEY_RE.test(item.blob_key)) {
      throw new ApplyDeltaError("invalid_request", `Invalid blob_key: ${item.blob_key}`, 400);
    }
    if (!vaultKeyMatchesOriginalSha(item.blob_key, item.blob_sha256)) {
      throw new ApplyDeltaError(
        "invalid_request",
        `blob_key does not match blob_sha256 for artifact ${item.artifact_id}`,
        400,
      );
    }
    const dedupeKey = `${item.blob_key}|${item.payload_bytes}|${item.payload_encoding}`;
    if (seenKeys.has(dedupeKey)) continue;
    seenKeys.add(dedupeKey);
    itemsToVerify.push({
      blobKey: item.blob_key,
      payloadBytes: item.payload_bytes,
      payloadEncoding: item.payload_encoding,
    });
  }

  const verified = new Map<string, VerifiedBlobInfo>();
  if (itemsToVerify.length === 0) {
    return { ok: true, verified };
  }
  if (!blobStore) {
    throw new ApplyDeltaError("vault_unavailable", "Vault store is not configured on VPS node", 503);
  }

  const results = await mapBounded(itemsToVerify, VERIFY_BLOBS_CONCURRENCY, async (entry) => {
    const head = await blobStore.head(entry.blobKey);
    if (!head.exists) {
      return { ok: false as const, blobKey: entry.blobKey };
    }
    if (entry.blobKey.startsWith("personal/")) {
      const expectedBytes = expectedUtev1Size(entry.payloadBytes);
      if (head.bytes !== expectedBytes) {
        return { ok: false as const, blobKey: entry.blobKey };
      }
      const expectedFlag = entry.payloadEncoding === "gzip" ? UTEV1_FLAG_GZIP : UTEV1_FLAG_RAW;
      if (blobStore.readUtev1Meta) {
        try {
          const meta = await blobStore.readUtev1Meta(entry.blobKey);
          if (meta.flags !== expectedFlag || meta.payloadBytes !== entry.payloadBytes) {
            return { ok: false as const, blobKey: entry.blobKey };
          }
          const blobEncoding: BlobEncoding =
            meta.flags === UTEV1_FLAG_GZIP ? "gzip+aes256gcm" : "aes256gcm";
          return {
            ok: true as const,
            blobKey: entry.blobKey,
            info: { blobEncoding, storedBytes: head.bytes },
          };
        } catch (err) {
          if (err instanceof VaultKeyMissingError) {
            throw new ApplyDeltaError("vault_unavailable", err.message, 503);
          }
          if (err instanceof VaultEnvelopeError) {
            return { ok: false as const, blobKey: entry.blobKey };
          }
          return { ok: false as const, blobKey: entry.blobKey };
        }
      }
      const blobEncoding: BlobEncoding =
        entry.payloadEncoding === "gzip" ? "gzip+aes256gcm" : "aes256gcm";
      return {
        ok: true as const,
        blobKey: entry.blobKey,
        info: { blobEncoding, storedBytes: head.bytes },
      };
    }

    // Non-personal (work/*, sessions/*, preview/*)
    if (head.bytes !== entry.payloadBytes) {
      return { ok: false as const, blobKey: entry.blobKey };
    }
    const blobEncoding: BlobEncoding = entry.payloadEncoding === "gzip" ? "gzip" : "identity";
    return {
      ok: true as const,
      blobKey: entry.blobKey,
      info: { blobEncoding, storedBytes: head.bytes },
    };
  });

  const missingSet = new Set<string>();
  const missingBlobs: string[] = [];
  for (const r of results) {
    if (!r.ok) {
      if (!missingSet.has(r.blobKey)) {
        missingSet.add(r.blobKey);
        missingBlobs.push(r.blobKey);
      }
    } else {
      verified.set(r.blobKey, r.info);
    }
  }

  if (missingBlobs.length > 0) {
    return { ok: false, missing_blobs: missingBlobs };
  }
  return { ok: true, verified };
}

interface ExistingDeltaRow {
  id: string;
  origin_node: string;
  entity_id: string | null;
  domain: string;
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
  blob_encoding: string;
  blob_bytes: number;
  original_bytes: number;
  blob_mime: string;
  vault_status: string;
  content_sha256: string;
}

function recordVersionInTx(
  db: DatabaseSync,
  params: {
    artifactId: string;
    blobKey: string;
    blobSha256: string;
    blobEncoding: BlobEncoding;
    blobBytes: number;
    originalBytes: number;
    mtime: number;
    title: string;
    parseNote: string;
    nowIso: string;
  },
): void {
  const latest = db
    .prepare(`
      SELECT
        (SELECT MAX(version_no) FROM artifact_versions WHERE artifact_id = ?) AS max_no,
        (SELECT blob_sha256 FROM artifact_versions WHERE artifact_id = ? ORDER BY version_no DESC, id DESC LIMIT 1) AS latest_sha
    `)
    .get(params.artifactId, params.artifactId) as
    | { max_no: number | null; latest_sha: string | null }
    | undefined;
  const maxNo = Number(latest?.max_no ?? 0);
  const versionNo = latest?.latest_sha === params.blobSha256 && maxNo > 0 ? maxNo : maxNo + 1;

  db.prepare(`
    INSERT INTO artifact_versions(
      artifact_id, version_no, blob_key, blob_sha256, blob_encoding,
      blob_bytes, original_bytes, mtime, title, parse_note, pinned, created_at
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)
    ON CONFLICT(artifact_id, blob_sha256) DO UPDATE SET
      version_no = excluded.version_no,
      blob_key = excluded.blob_key,
      blob_encoding = excluded.blob_encoding,
      blob_bytes = excluded.blob_bytes,
      original_bytes = excluded.original_bytes,
      mtime = excluded.mtime,
      title = excluded.title,
      parse_note = excluded.parse_note
  `).run(
    params.artifactId,
    versionNo,
    params.blobKey,
    params.blobSha256,
    params.blobEncoding,
    params.blobBytes,
    params.originalBytes,
    params.mtime,
    params.title,
    params.parseNote,
    params.nowIso,
  );

  db.prepare(`
    DELETE FROM artifact_versions
    WHERE artifact_id = ?
      AND pinned = 0
      AND id NOT IN (
        SELECT id FROM artifact_versions
        WHERE artifact_id = ? AND pinned = 0
        ORDER BY version_no DESC, id DESC
        LIMIT 20
      )
  `).run(params.artifactId, params.artifactId);
}

/**
 * Step 3 of `/node/v1/kb/apply-delta` (Rev 3 §4.2):
 * Runs synchronously inside a single `BEGIN IMMEDIATE ... COMMIT` transaction (caller holds `withDbWriteLock`):
 * - Idempotency double-check on `kb_delta_log`
 * - Cross-`origin_node` isolation (`skipped_conflicts` on mismatch for both upserts and deletes)
 * - Preserves L1 `human_overrides` (`entity_id`, `domain`, `doc_class`, `lifecycle_status`, `pin_canonical`)
 * - Updates chunks + FTS5, mtime, VPS authoritative `blob_*`, and `artifact_versions`
 * - Scoped deletes `WHERE id = ? AND origin_node = ?`
 * - Recomputes affected `doc_family_id`s + `doc_relations` + `dirty_entities`
 * - Logs `batch_id` in `kb_delta_log` and returns up to 200 updated `KbDocSummaryRow`s for `/node/v1/kb/notify`.
 */
export function applyDeltaInTx(
  db: DatabaseSync,
  req: ApplyDeltaInput,
  verifiedBlobs: ReadonlyMap<string, VerifiedBlobInfo>,
  cfg?: KbConfig,
): ApplyDeltaTxResult {
  const callerOriginNode = req.origin_node.trim();
  if (!callerOriginNode) {
    throw new ApplyDeltaError("invalid_request", "Missing authoritative origin_node", 400);
  }
  // Defense-in-depth online source rejection (Hub also enforces 403 online_source_forbidden).
  for (const item of req.upserts) {
    if (isForbiddenOnlineDeltaUpsert(item)) {
      throw new ApplyDeltaError("online_source_forbidden", "Online sources cannot be pushed by edge nodes", 403);
    }
  }
  for (const del of req.deletes) {
    if (isForbiddenOnlineDeltaDelete(del)) {
      throw new ApplyDeltaError("online_source_forbidden", "Online sources cannot be deleted by edge nodes", 403);
    }
  }

  const nowIso = new Date().toISOString();
  const ownTx = !db.isTransaction;
  if (ownTx) db.exec("BEGIN IMMEDIATE;");

  try {
    // 1. Idempotency double-check inside exclusive transaction
    if (isDeltaBatchApplied(db, req.batch_id)) {
      if (ownTx && db.isTransaction) db.exec("COMMIT;");
      return {
        ok: true,
        duplicate: true,
        applied: 0,
        deleted: 0,
        skipped_conflicts: [],
        updated_docs: [],
      };
    }

    const l1 = loadL1Overrides(db);
    const entitiesById = loadEntityLookupMap(db);

    const selExisting = db.prepare(`
      SELECT id, origin_node, entity_id, domain, sensitivity,
             doc_class, doc_class_confidence, entity_confidence,
             classification_source, classification_reason, inbox_state,
             doc_family_id, lifecycle_status, lifecycle_source, superseded_by,
             blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes,
             blob_mime, vault_status, content_sha256
      FROM artifacts
      WHERE id = ?
    `);
    const upsertArtifact = db.prepare(`
      INSERT INTO artifacts(
        id, kind, category, domain, entity_id, mount_id, uri, title, summary,
        mtime, bytes, parsed_chars, headings_json, parse_status, parse_note,
        content_sha256, duplicate_of, last_seen_run, sensitivity,
        doc_class, doc_class_confidence, entity_confidence,
        classification_source, classification_reason, inbox_state,
        doc_family_id, version_rank, version_label,
        lifecycle_status, lifecycle_source, superseded_by,
        blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes,
        blob_mime, vault_status, origin_node
      ) VALUES (
        ?, ?, ?, ?, ?, ?, ?, ?, ?,
        ?, ?, ?, ?, ?, ?,
        ?, NULL, ?, ?,
        ?, ?, ?,
        ?, ?, ?,
        ?, ?, ?,
        ?, ?, ?,
        ?, ?, ?, ?, ?,
        ?, ?, ?
      )
      ON CONFLICT(id) DO UPDATE SET
        kind = excluded.kind,
        category = excluded.category,
        domain = excluded.domain,
        entity_id = excluded.entity_id,
        mount_id = excluded.mount_id,
        uri = excluded.uri,
        title = excluded.title,
        summary = excluded.summary,
        mtime = excluded.mtime,
        bytes = excluded.bytes,
        parsed_chars = excluded.parsed_chars,
        headings_json = excluded.headings_json,
        parse_status = excluded.parse_status,
        parse_note = excluded.parse_note,
        content_sha256 = excluded.content_sha256,
        last_seen_run = excluded.last_seen_run,
        sensitivity = CASE WHEN artifacts.sensitivity = 'private_self' THEN 'private_self' ELSE excluded.sensitivity END,
        doc_class = excluded.doc_class,
        doc_class_confidence = excluded.doc_class_confidence,
        entity_confidence = excluded.entity_confidence,
        classification_source = excluded.classification_source,
        classification_reason = excluded.classification_reason,
        inbox_state = excluded.inbox_state,
        doc_family_id = excluded.doc_family_id,
        version_rank = excluded.version_rank,
        version_label = excluded.version_label,
        lifecycle_status = excluded.lifecycle_status,
        lifecycle_source = excluded.lifecycle_source,
        superseded_by = excluded.superseded_by,
        blob_key = excluded.blob_key,
        blob_sha256 = excluded.blob_sha256,
        blob_encoding = excluded.blob_encoding,
        blob_bytes = excluded.blob_bytes,
        original_bytes = excluded.original_bytes,
        blob_mime = excluded.blob_mime,
        vault_status = excluded.vault_status,
        origin_node = excluded.origin_node
    `);
    const getChunkIds = db.prepare("SELECT cid FROM chunks WHERE artifact_id = ?");
    // FTS5 contentless_delete=1 shadow rows (`chunks_fts_data`) use 64-bit segment IDs > Number.MAX_SAFE_INTEGER;
    // enable BigInts so Node >= 26 node:sqlite does not throw ERR_OUT_OF_RANGE on lastInsertRowid.
    const delFtsByRowid = db.prepare("DELETE FROM chunks_fts WHERE rowid = ?");
    delFtsByRowid.setReadBigInts(true);
    const delVecByCid = db.prepare("DELETE FROM chunk_vectors WHERE cid = ?");
    const delChunksByArt = db.prepare("DELETE FROM chunks WHERE artifact_id = ?");
    const insertChunk = db.prepare(`
      INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens)
      VALUES (?, ?, ?, ?, ?, ?, ?)
    `);
    const insertFts = db.prepare(`
      INSERT INTO chunks_fts(rowid, heading_tok, body_tok)
      VALUES (?, ?, ?)
    `);
    insertFts.setReadBigInts(true);
    const delArtifactScoped = db.prepare("DELETE FROM artifacts WHERE id = ? AND origin_node = ?");
    const delEdgesByArt = db.prepare("DELETE FROM graph_edges WHERE src = ? OR dst = ?");
    const delDocRelsByArt = db.prepare("DELETE FROM doc_relations WHERE src_id = ? OR dst_id = ?");
    const delVaultQByArt = db.prepare("DELETE FROM vault_upload_queue WHERE artifact_id = ?");
    const delUnlockedClaims = db.prepare("DELETE FROM claims WHERE source_artifact = ? AND human_locked = 0");
    const delViewsByArt = db.prepare("DELETE FROM views WHERE source_artifact = ?");
    const updSupersededInbox = db.prepare(`
      UPDATE artifacts
      SET inbox_state = 'none'
      WHERE id = ? AND inbox_state = 'pending' AND classification_source = 'l2_rule' AND lifecycle_status != 'canonical'
    `);
    const selEntityDomain = db.prepare("SELECT entity_id, domain FROM artifacts WHERE id = ?");

    const skippedConflicts: string[] = [];
    const affectedFamilies = new Set<string>();
    const prunedArtifactIds = new Set<string>();
    const changedArtifactIds = new Set<string>();
    const dirtyTouches = new Map<string, { domain: string; reason: string }>();

    let applied = 0;
    let deleted = 0;

    // 2. Apply upserts with origin_node isolation + L1 override preservation + authoritative VPS blob fields
    for (const item of req.upserts) {
      const existing = selExisting.get(item.artifact_id) as unknown as ExistingDeltaRow | undefined;
      if (existing && existing.origin_node !== callerOriginNode) {
        skippedConflicts.push(item.artifact_id);
        continue;
      }

      const baseSensitivity: SensitivityLevel =
        existing?.sensitivity === "private_self" ||
        item.sensitivity === "private_self" ||
        item.kind === "feishu_dm" ||
        item.domain === "study:personal"
          ? "private_self"
          : ((item.sensitivity as SensitivityLevel) || domainDefaultSensitivity(item.domain));

      // Preserve existing L3 classification if content & blob hashes match and incoming entity is weak
      const incomingIsWeak = isWeakEntityId(item.entity_id, cfg);
      const sameContentForL3 = Boolean(
        existing &&
          existing.classification_source === "l3_llm" &&
          incomingIsWeak &&
          existing.content_sha256 === item.content_sha256 &&
          (item.blob_sha256 === "" || existing.blob_sha256 === item.blob_sha256),
      );

      const funnelInput = {
        id: item.artifact_id,
        kind: item.kind,
        category: item.category,
        domain: sameContentForL3 && existing ? existing.domain : item.domain,
        entity_id: sameContentForL3 && existing ? existing.entity_id : item.entity_id,
        mount_id: item.mount_id,
        uri: item.uri,
        title: item.title,
        parse_note: item.parse_note,
        sensitivity: baseSensitivity,
        doc_class: sameContentForL3 && existing ? existing.doc_class : "research_ref",
        doc_class_confidence: sameContentForL3 && existing ? Number(existing.doc_class_confidence) : 1.0,
        entity_confidence: sameContentForL3 && existing ? Number(existing.entity_confidence) : 1.0,
        classification_source: sameContentForL3 && existing ? existing.classification_source : "l2_rule",
        classification_reason: sameContentForL3 && existing ? existing.classification_reason : "",
        inbox_state: existing?.inbox_state ?? "none",
        lifecycle_status: existing?.lifecycle_status ?? "canonical",
      };

      const funnel = resolveEntityFunnel(funnelInput, l1, entitiesById, cfg);
      const directOv = l1.directByArtifactId.get(item.artifact_id);

      const fam = computeFamilyMeta(
        {
          id: item.artifact_id,
          kind: item.kind,
          category: item.category,
          domain: funnel.domain,
          entityId: funnel.entityId,
          mountId: item.mount_id,
          sensitivity: funnel.sensitivity,
          uri: item.uri,
          title: item.title,
        },
        cfg,
      );

      const baseLife = detectLifecycleBase({
        kind: item.kind,
        category: item.category,
        domain: funnel.domain,
        uri: item.uri,
        title: item.title,
        parseNote: item.parse_note,
        existingLifecycleStatus: existing?.lifecycle_status,
        tokens: fam.tokens,
        override: directOv ?? null,
      });

      const preliminaryLifecycle: LifecycleStatus =
        baseLife.state === "active_candidate" ? "canonical" : baseLife.state;

      let docClass: DocClass;
      let docClassConf: number;
      if (funnel.docClassOverride) {
        docClass = funnel.docClassOverride;
        docClassConf = funnel.preserveL3DocClass ? Number(existing?.doc_class_confidence ?? 0.8) : 1.0;
      } else {
        const cls = classifyDocClassL2({
          kind: item.kind,
          category: item.category,
          domain: funnel.domain,
          uri: item.uri,
          title: item.title,
          lifecycleStatus: preliminaryLifecycle,
        });
        docClass = cls.docClass;
        docClassConf = cls.confidence;
      }

      const inboxState = computeInboxState({
        entityId: funnel.entityId,
        domain: funnel.domain,
        category: item.category,
        sensitivity: funnel.sensitivity,
        lifecycleStatus: preliminaryLifecycle,
        classificationSource: funnel.classificationSource,
        prevInboxState: existing?.inbox_state,
      });

      // Authoritative VPS blob fields (NEVER blindly trust edge blob_encoding / blob_bytes)
      let blobKey = "";
      let blobSha256 = "";
      let blobEncoding: BlobEncoding = "identity";
      let blobBytes = 0;
      let originalBytes = item.original_bytes;
      let blobMime = item.blob_mime;
      let vaultStatus: "none" | "pending" | "stored" | "failed" = "none";

      if (item.blob_key !== "") {
        if (!vaultKeyMatchesOriginalSha(item.blob_key, item.blob_sha256)) {
          throw new ApplyDeltaError(
            "invalid_request",
            `blob_key does not match blob_sha256 for artifact ${item.artifact_id}`,
            400,
          );
        }
        const vInfo = verifiedBlobs.get(item.blob_key);
        if (!vInfo) {
          throw new ApplyDeltaError("vault_unavailable", `Unverified blob_key reached tx: ${item.blob_key}`, 503);
        }
        blobKey = item.blob_key;
        blobSha256 = item.blob_sha256.toLowerCase();
        blobEncoding = vInfo.blobEncoding;
        blobBytes = vInfo.storedBytes;
        vaultStatus = "stored";
      } else if (existing && existing.blob_key !== "") {
        blobKey = existing.blob_key;
        blobSha256 = existing.blob_sha256;
        blobEncoding = existing.blob_encoding as BlobEncoding;
        blobBytes = Number(existing.blob_bytes);
        originalBytes = Number(existing.original_bytes) || item.original_bytes;
        blobMime = existing.blob_mime || item.blob_mime;
        vaultStatus = existing.vault_status as "none" | "pending" | "stored" | "failed";
      }

      const parsedChars = item.chunks.reduce((sum, c) => sum + c.raw_text.length, 0);

      upsertArtifact.run(
        item.artifact_id,
        item.kind,
        item.category,
        funnel.domain,
        funnel.entityId,
        item.mount_id,
        item.uri,
        item.title,
        item.summary,
        item.mtime,
        item.bytes,
        parsedChars,
        JSON.stringify(item.headings.slice(0, 50)),
        item.parse_status,
        item.parse_note,
        item.content_sha256,
        `delta:${req.batch_id}`,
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
        preliminaryLifecycle === "superseded" ? (existing?.superseded_by ?? null) : null,
        blobKey,
        blobSha256,
        blobEncoding,
        blobBytes,
        originalBytes,
        blobMime,
        vaultStatus,
        callerOriginNode,
      );

      // Privacy escalation guard: if L1 override escalated to private_self while edge sent plaintext work/*, clear plaintext key!
      const escalated = enforcePrivacyEscalationBlob(
        db,
        {
          id: item.artifact_id,
          kind: item.kind,
          uri: item.uri,
          blob_key: blobKey,
          blob_sha256: blobSha256,
        },
        funnel.sensitivity,
        nowIso,
      );

      // Replace chunks + FTS5 index atomically
      const oldCids = getChunkIds.all(item.artifact_id) as unknown as { cid: number }[];
      for (const c of oldCids) {
        delFtsByRowid.run(c.cid);
        delVecByCid.run(c.cid);
      }
      delChunksByArt.run(item.artifact_id);
      for (const ch of item.chunks) {
        const res = insertChunk.run(
          item.artifact_id,
          funnel.domain,
          funnel.entityId,
          ch.ord,
          ch.heading,
          ch.raw_text,
          ch.est_tokens,
        );
        const cid = Number(res.lastInsertRowid);
        insertFts.run(cid, cjkTokenize(`${item.title} ${ch.heading}`), cjkTokenize(ch.raw_text));
      }

      // Update entity graph edges
      syncArtifactEntityEdges(db, item.artifact_id, funnel.entityId, nowIso);
      if (item.links && item.links.length > 0) {
        const findByTitle = db.prepare("SELECT id FROM artifacts WHERE LOWER(title) = ? LIMIT 1");
        const insLink = db.prepare("INSERT OR REPLACE INTO graph_edges(src, dst, rel, weight) VALUES (?, ?, 'links_to', 1.0)");
        for (const rawTarget of item.links) {
          const clean = String(rawTarget || "").replace(/\.md$/i, "").trim().toLowerCase();
          if (!clean) continue;
          const dst = findByTitle.get(clean) as { id?: string } | undefined;
          if (dst?.id && dst.id !== item.artifact_id) {
            insLink.run(item.artifact_id, dst.id);
          }
        }
      }

      // Record revert-safe in-place version history (only for stored non-escalated blobs)
      if (!escalated && vaultStatus === "stored" && blobKey !== "" && blobSha256 !== "") {
        recordVersionInTx(db, {
          artifactId: item.artifact_id,
          blobKey,
          blobSha256,
          blobEncoding,
          blobBytes,
          originalBytes,
          mtime: item.mtime,
          title: item.title,
          parseNote: item.parse_note,
          nowIso,
        });
      }

      if (existing?.doc_family_id) affectedFamilies.add(existing.doc_family_id);
      if (fam.docFamilyId) affectedFamilies.add(fam.docFamilyId);
      if (existing?.entity_id && existing.entity_id !== funnel.entityId) {
        dirtyTouches.set(existing.entity_id, { domain: existing.domain, reason: "delta_reassigned_out" });
      }
      if (funnel.entityId && preliminaryLifecycle === "canonical") {
        dirtyTouches.set(funnel.entityId, { domain: funnel.domain, reason: "delta_upserted" });
      }

      changedArtifactIds.add(item.artifact_id);
      applied++;
    }

    // 3. Apply scoped deletes (`WHERE id = ? AND origin_node = ?`)
    for (const del of req.deletes) {
      const existing = selExisting.get(del.artifact_id) as unknown as ExistingDeltaRow | undefined;
      if (!existing) continue;
      if (existing.origin_node !== callerOriginNode) {
        skippedConflicts.push(del.artifact_id);
        continue;
      }
      const oldCids = getChunkIds.all(del.artifact_id) as unknown as { cid: number }[];
      for (const c of oldCids) {
        delFtsByRowid.run(c.cid);
        delVecByCid.run(c.cid);
      }
      delChunksByArt.run(del.artifact_id);
      delEdgesByArt.run(del.artifact_id, del.artifact_id);
      delDocRelsByArt.run(del.artifact_id, del.artifact_id);
      delVaultQByArt.run(del.artifact_id);
      delUnlockedClaims.run(del.artifact_id);
      delViewsByArt.run(del.artifact_id);
      const delRes = delArtifactScoped.run(del.artifact_id, callerOriginNode);
      if (Number(delRes.changes) > 0) {
        if (existing.doc_family_id) affectedFamilies.add(existing.doc_family_id);
        if (existing.entity_id && existing.lifecycle_status === "canonical") {
          dirtyTouches.set(existing.entity_id, { domain: existing.domain, reason: "delta_deleted" });
        }
        prunedArtifactIds.add(del.artifact_id);
        changedArtifactIds.delete(del.artifact_id);
        deleted++;
      }
    }

    // 4. Recompute affected families (2-stage transitive canonical election)
    for (const famId of affectedFamilies) {
      const res = recomputeFamily(db, famId, cfg);
      for (const cid of res.changedIds) {
        updSupersededInbox.run(cid);
        changedArtifactIds.add(cid);
        const info = selEntityDomain.get(cid) as { entity_id: string | null; domain: string } | undefined;
        if (info?.entity_id) {
          dirtyTouches.set(info.entity_id, { domain: info.domain, reason: "delta_family_changed" });
        }
      }
    }

    // 5. Sync doc_relations for affected families & pruned artifacts
    if (affectedFamilies.size > 0 || prunedArtifactIds.size > 0 || applied > 0) {
      syncDocRelations(db, {
        affectedFamilyIds: affectedFamilies,
        prunedArtifactIds,
        cfg,
        nowIso,
        includeGraphEdges: true,
      });
    }

    // 6. Touch dirty_entities for incremental Layer 1 Wiki compilation
    for (const [eid, info] of dirtyTouches.entries()) {
      touchDirtyEntity(db, eid, info.domain, info.reason, nowIso);
    }

    // 7. Log batch_id atomically inside the same transaction
    db.prepare(`
      INSERT INTO kb_delta_log(batch_id, origin_node, item_count, applied_at)
      VALUES (?, ?, ?, ?)
    `).run(req.batch_id, callerOriginNode, req.upserts.length + req.deletes.length, nowIso);

    // 8. Collect up to 200 updated doc summaries for Hub `/node/v1/kb/notify`
    const updatedDocs: KbDocSummaryRow[] = [];
    for (const aid of changedArtifactIds) {
      if (updatedDocs.length >= MAX_NOTIFY_DOCS) break;
      const summary = getKbDocSummaryById(db, aid, "owner");
      if (summary) updatedDocs.push(summary);
    }

    if (ownTx && db.isTransaction) db.exec("COMMIT;");
    return {
      ok: true,
      duplicate: false,
      applied,
      deleted,
      skipped_conflicts: skippedConflicts,
      updated_docs: updatedDocs,
    };
  } catch (err) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw err;
  }
}
