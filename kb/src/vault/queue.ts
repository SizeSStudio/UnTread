// Offline / transient Vault upload retry queue drainer (`vault_upload_queue`).
// Enforces stale-file SHA-256 guard for local files (`is_spool = 0`), permanent-error fail-fast,
// exponential backoff (30s -> 120s -> 600s -> 1800s, max 20 attempts), and zero network I/O under SQLite lock.
import { createHash, randomBytes } from "node:crypto";
import { createReadStream, createWriteStream, mkdirSync } from "node:fs";
import { stat, unlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pipeline } from "node:stream/promises";
import type { DatabaseSync } from "node:sqlite";
import { createGzip } from "node:zlib";
import { withDbWriteLock } from "../db.ts";
import {
  encryptFileToUtev1,
  requirePersonalKek,
  UTEV1_FLAG_GZIP,
  UTEV1_FLAG_RAW,
  VaultEnvelopeError,
} from "./envelope.ts";
import { expandHomeLocal, S3HttpError } from "./read.ts";
import { getBlobStoreRuntimeMeta } from "./store.ts";
import {
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  VAULT_KEY_RE,
  VaultInvalidKeyError,
  VaultKeyMissingError,
  VaultTooLargeError,
  type BlobEncoding,
  type BlobStore,
} from "./types.ts";

export const VAULT_RETRY_BACKOFF_MS = [30_000, 120_000, 600_000, 1_800_000] as const;
export const MAX_VAULT_RETRY_ATTEMPTS = 20;

export interface VaultQueueRow {
  blob_key: string;
  artifact_id: string;
  source_path: string;
  is_spool: number;
  original_sha256: string;
  encoding: string;
  sensitivity: string;
  attempts: number;
  next_retry_at: number;
  last_error: string;
  created_at: string;
}

export interface DrainQueueOptions {
  maxItems?: number;
  nowMs?: number;
  signal?: AbortSignal;
}

export interface DrainQueueSummary {
  processed: number;
  uploaded: number;
  retried: number;
  failed: number;
  droppedStale: number;
}

export function isPermanentVaultError(err: unknown): boolean {
  if (
    err instanceof VaultKeyMissingError ||
    err instanceof VaultTooLargeError ||
    err instanceof VaultInvalidKeyError ||
    err instanceof VaultEnvelopeError
  ) {
    return true;
  }
  const code = (err as NodeJS.ErrnoException | undefined)?.code;
  if (code === "ENOENT" || code === "ENOTDIR" || code === "EISDIR" || code === "EACCES" || code === "EPERM") {
    return true;
  }
  if (err instanceof S3HttpError) {
    // 400 / 403 / 404 / 405 / 413 are permanent; 408 / 429 / 5xx are transient.
    return err.status >= 400 && err.status < 500 && err.status !== 408 && err.status !== 429;
  }
  return false;
}

/** Stream-hash a file in O(1) RAM, returning lowercase hex SHA-256 and exact byte length. */
export async function streamSha256File(
  filePath: string,
  signal?: AbortSignal,
): Promise<{ sha256: string; bytes: number }> {
  const hash = createHash("sha256");
  let bytes = 0;
  const rs = createReadStream(filePath, { highWaterMark: 64 * 1024 });
  const onAbort = () => rs.destroy(signal?.reason instanceof Error ? signal.reason : new Error("Aborted"));
  if (signal?.aborted) {
    rs.destroy();
    throw signal.reason ?? new Error("Aborted");
  }
  signal?.addEventListener("abort", onAbort, { once: true });
  try {
    for await (const rawChunk of rs) {
      const chunk = Buffer.isBuffer(rawChunk) ? rawChunk : Buffer.from(rawChunk as Uint8Array);
      hash.update(chunk);
      bytes += chunk.length;
    }
    return { sha256: hash.digest("hex"), bytes };
  } finally {
    signal?.removeEventListener("abort", onAbort);
    rs.destroy();
  }
}

/** Stream-compress a file via gzip level 6 into `dstPath` (mode 0600) in O(1) RAM. */
export async function gzipFileToTemp(
  srcPath: string,
  dstPath: string,
  signal?: AbortSignal,
): Promise<{ gzBytes: number }> {
  const rs = createReadStream(srcPath, { highWaterMark: 64 * 1024 });
  const gz = createGzip({ level: 6 });
  const ws = createWriteStream(dstPath, { mode: 0o600 });
  try {
    await pipeline(rs, gz, ws, ...(signal ? [{ signal }] : []));
    const st = await stat(dstPath);
    return { gzBytes: st.size };
  } catch (err) {
    try { await unlink(dstPath); } catch { /* ignore */ }
    throw err;
  }
}

function resolveSpoolDirForStore(blobStore: BlobStore): string {
  const meta = getBlobStoreRuntimeMeta(blobStore);
  const raw = meta?.cfg.spoolDir ? expandHomeLocal(meta.cfg.spoolDir) : join(tmpdir(), "ut-vault-spool");
  mkdirSync(raw, { recursive: true, mode: 0o700 });
  return raw;
}

function recordArtifactVersionStandalone(
  db: DatabaseSync,
  params: {
    artifactId: string;
    blobKey: string;
    blobSha256: string;
    blobEncoding: BlobEncoding;
    blobBytes: number;
    originalBytes: number;
    nowIso: string;
  },
): void {
  const art = db
    .prepare("SELECT mtime, title, parse_note, original_bytes FROM artifacts WHERE id = ?")
    .get(params.artifactId) as
    | { mtime?: number; title?: string; parse_note?: string; original_bytes?: number }
    | undefined;
  if (!art) return;
  const authoritativeOriginalBytes =
    Number(art.original_bytes ?? 0) > 0 ? Number(art.original_bytes) : params.originalBytes;

  const latest = db
    .prepare(`
      SELECT
        (SELECT MAX(version_no) FROM artifact_versions WHERE artifact_id = ?) AS max_no,
        (SELECT blob_sha256 FROM artifact_versions WHERE artifact_id = ? ORDER BY version_no DESC, id DESC LIMIT 1) AS latest_sha
    `)
    .get(params.artifactId, params.artifactId) as { max_no: number | null; latest_sha: string | null } | undefined;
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
    authoritativeOriginalBytes,
    Number(art.mtime ?? 0),
    String(art.title ?? ""),
    String(art.parse_note ?? ""),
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
 * Drain due rows from `vault_upload_queue` outside any long SQLite transaction.
 * Acquires `withDbWriteLock(db)` strictly for brief single-row status updates.
 */
export async function drainVaultUploadQueueImpl(
  db: DatabaseSync,
  blobStore: BlobStore,
  opts?: DrainQueueOptions,
): Promise<DrainQueueSummary> {
  const nowMs = opts?.nowMs ?? Date.now();
  const maxItems = Math.max(1, opts?.maxItems ?? 50);
  const summary: DrainQueueSummary = {
    processed: 0,
    uploaded: 0,
    retried: 0,
    failed: 0,
    droppedStale: 0,
  };

  const rows = await withDbWriteLock(db, () => {
    return db
      .prepare(`
        SELECT blob_key, artifact_id, source_path, is_spool, original_sha256,
               encoding, sensitivity, attempts, next_retry_at, last_error, created_at
        FROM vault_upload_queue
        WHERE next_retry_at <= ?
        ORDER BY next_retry_at ASC, created_at ASC
        LIMIT ?
      `)
      .all(nowMs, maxItems) as unknown as VaultQueueRow[];
  });

  if (rows.length === 0) return summary;

  const runtimeMeta = getBlobStoreRuntimeMeta(blobStore);
  const maxOriginalBytes = runtimeMeta?.cfg.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;

  for (const row of rows) {
    if (opts?.signal?.aborted) break;
    summary.processed++;

    const isSpool = row.is_spool === 1;
    const tempFiles: string[] = [];

    const markPermanentFailure = async (errMsg: string): Promise<void> => {
      await withDbWriteLock(db, () => {
        const ownTx = !db.isTransaction;
        if (ownTx) db.exec("BEGIN IMMEDIATE;");
        try {
          db.prepare("DELETE FROM vault_upload_queue WHERE blob_key = ?").run(row.blob_key);
          db.prepare(`
            UPDATE artifacts
            SET vault_status = 'failed'
            WHERE vault_status = 'pending'
              AND (
                (id = ? AND (blob_key = ? OR blob_sha256 = ?))
                OR (blob_key = ? AND blob_sha256 = ?)
              )
          `).run(row.artifact_id, row.blob_key, row.original_sha256, row.blob_key, row.original_sha256);
          if (ownTx && db.isTransaction) db.exec("COMMIT;");
        } catch (txErr) {
          if (ownTx && db.isTransaction) {
            try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
          }
          throw txErr;
        }
      });
      if (isSpool) {
        try { await unlink(row.source_path); } catch { /* ignore */ }
      }
      summary.failed++;
      void errMsg;
    };

    try {
      if (!VAULT_KEY_RE.test(row.blob_key)) {
        throw new VaultInvalidKeyError(row.blob_key);
      }

      const isPrivate = row.sensitivity === "private_self" || row.blob_key.startsWith("personal/");
      if (blobStore.driver === "s3" && isPrivate && !row.blob_key.startsWith("personal/")) {
        throw new VaultInvalidKeyError(row.blob_key);
      }

      let originalBytes = 0;
      if (!isSpool) {
        // Stale-file guard: stream-hash live local source BEFORE uploading. Never upload mismatched bytes!
        const hashed = await streamSha256File(row.source_path, opts?.signal);
        if (hashed.sha256 !== row.original_sha256) {
          await withDbWriteLock(db, () => {
            db.prepare("DELETE FROM vault_upload_queue WHERE blob_key = ?").run(row.blob_key);
          });
          summary.droppedStale++;
          continue;
        }
        originalBytes = hashed.bytes;
        if (originalBytes > maxOriginalBytes) {
          throw new VaultTooLargeError(originalBytes, maxOriginalBytes);
        }
      } else {
        const st = await stat(row.source_path);
        originalBytes = st.size;
      }

      const isGzip = row.encoding === "gzip" || row.encoding === "gzip+aes256gcm";
      const alreadyEncrypted = isSpool && (row.encoding === "aes256gcm" || row.encoding === "gzip+aes256gcm");
      const needsUtev1 = blobStore.driver === "s3" && isPrivate;

      let payloadPath = row.source_path;
      let payloadBytes = originalBytes;

      if (!isSpool && isGzip) {
        const spoolDir = resolveSpoolDirForStore(blobStore);
        const gzTmp = join(spoolDir, `q-gz-${randomBytes(8).toString("hex")}.gz.tmp`);
        tempFiles.push(gzTmp);
        const gzRes = await gzipFileToTemp(row.source_path, gzTmp, opts?.signal);
        payloadPath = gzTmp;
        payloadBytes = gzRes.gzBytes;
      }

      let uploadPath = payloadPath;
      let expectedBytes: number | undefined = isGzip && !needsUtev1 ? undefined : payloadBytes;

      if (needsUtev1 && !alreadyEncrypted) {
        const kek = requirePersonalKek(runtimeMeta?.cfg, runtimeMeta?.opts);
        const spoolDir = resolveSpoolDirForStore(blobStore);
        const encTmp = join(spoolDir, `q-enc-${randomBytes(8).toString("hex")}.enc.tmp`);
        tempFiles.push(encTmp);
        const encRes = await encryptFileToUtev1(payloadPath, encTmp, {
          blobKey: row.blob_key,
          kek,
          flags: isGzip ? UTEV1_FLAG_GZIP : UTEV1_FLAG_RAW,
          payloadBytes,
        });
        uploadPath = encTmp;
        expectedBytes = expectedUtev1Size(encRes.payloadBytes);
      }

      const finalEncoding: BlobEncoding =
        needsUtev1 || alreadyEncrypted
          ? isGzip
            ? "gzip+aes256gcm"
            : "aes256gcm"
          : isGzip
            ? "gzip"
            : "identity";

      const contentType =
        finalEncoding === "aes256gcm" || finalEncoding === "gzip+aes256gcm"
          ? "application/octet-stream"
          : finalEncoding === "gzip"
            ? "application/gzip"
            : "application/octet-stream";

      const putRes = await blobStore.putFile(row.blob_key, uploadPath, {
        contentType,
        expectedBytes,
        signal: opts?.signal,
      });

      const nowIso = new Date(nowMs).toISOString();
      await withDbWriteLock(db, () => {
        const ownTx = !db.isTransaction;
        if (ownTx) db.exec("BEGIN IMMEDIATE;");
        try {
          db.prepare("DELETE FROM vault_upload_queue WHERE blob_key = ?").run(row.blob_key);
          // Match primary artifact AND any duplicate-content sibling sharing this content-addressed blob_key.
          const matchingIds = (
            db
              .prepare(`
                SELECT id FROM artifacts
                WHERE (id = ? AND (blob_key = ? OR blob_sha256 = ? OR blob_key = ''))
                   OR (blob_key = ? AND blob_sha256 = ? AND vault_status = 'pending')
              `)
              .all(row.artifact_id, row.blob_key, row.original_sha256, row.blob_key, row.original_sha256) as unknown as {
                id: string;
              }[]
          ).map((r) => String(r.id));

          const updStmt = db.prepare(`
            UPDATE artifacts
            SET blob_key = ?,
                blob_sha256 = ?,
                blob_encoding = ?,
                blob_bytes = ?,
                original_bytes = CASE WHEN original_bytes > 0 THEN original_bytes ELSE ? END,
                vault_status = 'stored'
            WHERE id = ?
          `);
          for (const aid of matchingIds) {
            const upd = updStmt.run(
              row.blob_key,
              row.original_sha256,
              finalEncoding,
              putRes.storedBytes,
              originalBytes,
              aid,
            );
            if (Number(upd.changes ?? 0) > 0) {
              recordArtifactVersionStandalone(db, {
                artifactId: aid,
                blobKey: row.blob_key,
                blobSha256: row.original_sha256,
                blobEncoding: finalEncoding,
                blobBytes: putRes.storedBytes,
                originalBytes,
                nowIso,
              });
            }
          }
          if (ownTx && db.isTransaction) db.exec("COMMIT;");
        } catch (txErr) {
          if (ownTx && db.isTransaction) {
            try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
          }
          throw txErr;
        }
      });

      if (isSpool) {
        try { await unlink(row.source_path); } catch { /* ignore */ }
      }
      summary.uploaded++;
    } catch (err) {
      const errMsg = (err instanceof Error ? err.message : String(err)).slice(0, 300);
      if (isPermanentVaultError(err) || row.attempts + 1 >= MAX_VAULT_RETRY_ATTEMPTS) {
        await markPermanentFailure(errMsg);
      } else {
        const nextAttempts = row.attempts + 1;
        const delayMs = VAULT_RETRY_BACKOFF_MS[Math.min(nextAttempts - 1, VAULT_RETRY_BACKOFF_MS.length - 1)]!;
        const nextRetryAt = nowMs + delayMs;
        await withDbWriteLock(db, () => {
          db.prepare(`
            UPDATE vault_upload_queue
            SET attempts = ?, next_retry_at = ?, last_error = ?
            WHERE blob_key = ?
          `).run(nextAttempts, nextRetryAt, errMsg, row.blob_key);
        });
        summary.retried++;
      }
    } finally {
      for (const tmp of tempFiles) {
        try { await unlink(tmp); } catch { /* ignore */ }
      }
    }
  }

  return summary;
}
