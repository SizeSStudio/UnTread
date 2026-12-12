// Wave 3 Mac Edge Sync Client & Persistent Offline Outbox (`edge-outbox.sqlite`).
// Active strictly when `kb.cfg.sync?.mode === "edge"` (KB-03):
// - Captures local non-online artifact upserts/deletes from local `kb.sqlite` into durable `edge-outbox.sqlite`
//   (survives Mac sleep, offline periods, and daemon restarts).
// - Drains FIFO on connect/reconnect: `POST /node/v1/kb/missing-blobs` -> chunked 512 KiB `POST /node/v1/blobs`
//   -> `POST /node/v1/kb/push-delta` (handling 409 `missing_blobs` re-upload retry with the exact same `batch_id`
//   and exponential backoff 2s -> 10s -> 30s -> 60s).
import { randomUUID } from "node:crypto";
import { closeSync, existsSync, mkdirSync, openSync, readSync, statSync } from "node:fs";
import { open, stat } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { BLOB_CHUNK } from "../../protocol/api/read.ts";
import {
  KbMissingBlobsRes,
  KbPushDeltaRes,
  type KbDeltaUpsertItem,
  type KbPushDeltaReq,
} from "../../protocol/node/kb.ts";
import { BlobPutRes } from "../../protocol/node/v1.ts";
import {
  isForbiddenOnlineDeltaDelete,
  isForbiddenOnlineDeltaUpsert,
  safeJsonStringArray,
  withReadOnlyDb,
  type KbConfig,
} from "../../kb/src/index.ts";
import { UTEV1_MAGIC } from "../../kb/src/vault/envelope.ts";
import { streamSha256File } from "../../kb/src/vault/queue.ts";
import { vaultKeyToLocalPath } from "../../kb/src/vault/read.ts";
import { VAULT_KEY_RE, type PayloadEncoding } from "../../kb/src/vault/types.ts";

export const EDGE_SYNC_BACKOFF_MS = [2_000, 10_000, 30_000, 60_000] as const;
export const EDGE_SYNC_DEFAULT_BATCH_SIZE = 100;
export const EDGE_SYNC_MAX_DELETES_PER_BATCH = 200;
export const EDGE_SYNC_DEFAULT_DEBOUNCE_MS = 5_000;
export const EDGE_SYNC_MAX_409_RETRIES = 2;
export const EDGE_SYNC_MAX_422_RETRIES = 3;

export type EdgeHubRequest = (
  method: "POST",
  path: string,
  body: unknown,
  timeoutMs?: number,
) => Promise<{ status: number; body?: unknown }>;

export interface EdgeBlobSource {
  blob_key: string;
  local_path: string;
  transfer_sha256: string;
  original_sha256: string;
  payload_bytes: number;
  payload_encoding: PayloadEncoding;
}

export interface KbEdgeSyncOpts {
  kbCfg: KbConfig;
  request: EdgeHubRequest;
  online: () => boolean;
  log?: (msg: string, fields?: Record<string, unknown>) => void;
  outboxDbPath?: string;
  backoffMs?: readonly number[];
  debounceMs?: number;
  chunkBytes?: number;
  now?: () => number;
}

export interface EdgeDrainResult {
  acked: number;
  failed: number;
  deadLettered: number;
  pending: number;
}

export interface KbEdgeSync {
  readonly outboxPath: string;
  /** Inspect local kb.sqlite vs synced_state and durably enqueue any new/modified/deleted non-online deltas. */
  captureLocalDiff(): Promise<{ enqueuedBatches: number; upserts: number; deletes: number }>;
  /** Directly enqueue a pre-built delta batch + blob sources (used internally and in tests). */
  enqueueBatch(payload: KbPushDeltaReq, blobSources?: Record<string, EdgeBlobSource>): void;
  /** Drain persisted outbox batches in strict FIFO order while online. */
  drainOnce(): Promise<EdgeDrainResult>;
  /** Debounced trigger called after local watcher ingest completes. */
  notifyLocalChange(): void;
  /** Called on hub connect / reconnect: resets retry timers, captures offline changes, and drains FIFO. */
  onReconnected(): Promise<void>;
  /** Called on hub disconnect: clears timers while keeping persisted outbox intact. */
  onDisconnected(): void;
  /** Number of batches currently queued in edge-outbox.sqlite. */
  pendingCount(): number;
  /** Number of permanently rejected batches moved to outbox_dead_letter. */
  deadLetterCount(): number;
  close(): void;
}

class EdgeSyncHttpError extends Error {
  readonly status: number;
  readonly code: string;
  readonly body: unknown;
  constructor(status: number, code: string, message: string, body?: unknown) {
    super(message);
    this.name = "EdgeSyncHttpError";
    this.status = status;
    this.code = code;
    this.body = body;
  }
}

interface OutboxRow {
  seq: number;
  batch_id: string;
  payload_json: string;
  blob_sources_json: string;
  attempts: number;
  next_retry_at: number;
  last_error: string;
  created_at: number;
}

interface SyncedStateRow {
  artifact_id: string;
  mount_id: string;
  content_sha256: string;
  blob_sha256: string;
  blob_key: string;
  vault_status: string;
  mtime: number;
  deleted: number;
}

type PendingSyncStatus = "captured" | "dead_letter";

interface PendingStateRow extends SyncedStateRow {
  batch_id: string;
  status: PendingSyncStatus;
}

interface LocalArtifactRow {
  id: string;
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
  headings_json: string;
  parse_status: string;
  parse_note: string;
  content_sha256: string;
  sensitivity: string;
  blob_key: string;
  blob_sha256: string;
  blob_encoding: string;
  original_bytes: number;
  blob_mime: string;
  vault_status: string;
}

function initOutboxDb(outboxPath: string): DatabaseSync {
  mkdirSync(dirname(outboxPath), { recursive: true, mode: 0o700 });
  const db = new DatabaseSync(outboxPath);
  db.exec(`
    PRAGMA busy_timeout = 5000;
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = FULL;

    CREATE TABLE IF NOT EXISTS synced_state(
      artifact_id TEXT PRIMARY KEY,
      mount_id TEXT NOT NULL,
      content_sha256 TEXT NOT NULL DEFAULT '',
      blob_sha256 TEXT NOT NULL DEFAULT '',
      blob_key TEXT NOT NULL DEFAULT '',
      vault_status TEXT NOT NULL DEFAULT 'none',
      mtime INTEGER NOT NULL DEFAULT 0,
      deleted INTEGER NOT NULL DEFAULT 0,
      updated_at INTEGER NOT NULL DEFAULT 0
    );

    CREATE TABLE IF NOT EXISTS pending_state(
      artifact_id TEXT NOT NULL,
      mount_id TEXT NOT NULL,
      content_sha256 TEXT NOT NULL DEFAULT '',
      blob_sha256 TEXT NOT NULL DEFAULT '',
      blob_key TEXT NOT NULL DEFAULT '',
      vault_status TEXT NOT NULL DEFAULT 'none',
      mtime INTEGER NOT NULL DEFAULT 0,
      deleted INTEGER NOT NULL DEFAULT 0,
      batch_id TEXT NOT NULL,
      status TEXT NOT NULL DEFAULT 'captured',
      updated_at INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY (artifact_id, batch_id)
    );

    CREATE TABLE IF NOT EXISTS outbox_batches(
      seq INTEGER PRIMARY KEY AUTOINCREMENT,
      batch_id TEXT NOT NULL UNIQUE,
      payload_json TEXT NOT NULL,
      blob_sources_json TEXT NOT NULL DEFAULT '{}',
      attempts INTEGER NOT NULL DEFAULT 0,
      next_retry_at INTEGER NOT NULL DEFAULT 0,
      last_error TEXT NOT NULL DEFAULT '',
      created_at INTEGER NOT NULL DEFAULT 0
    );

    CREATE TABLE IF NOT EXISTS outbox_dead_letter(
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      batch_id TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      error_code TEXT NOT NULL DEFAULT '',
      error_msg TEXT NOT NULL DEFAULT '',
      failed_at INTEGER NOT NULL DEFAULT 0
    );
  `);
  return db;
}

function fileHasUtev1Magic(filePath: string): boolean {
  let fd: number | null = null;
  try {
    fd = openSync(filePath, "r");
    const buf = Buffer.allocUnsafe(UTEV1_MAGIC.length);
    let offset = 0;
    while (offset < UTEV1_MAGIC.length) {
      const n = readSync(fd, buf, offset, UTEV1_MAGIC.length - offset, offset);
      if (n === 0) break;
      offset += n;
    }
    return offset === UTEV1_MAGIC.length && buf.equals(UTEV1_MAGIC);
  } catch {
    return false;
  } finally {
    if (fd !== null) {
      try { closeSync(fd); } catch { /* ignore */ }
    }
  }
}

export function resolveLocalBlobFile(
  art: Pick<LocalArtifactRow, "blob_key" | "blob_encoding" | "uri" | "vault_status">,
  vaultLocalDir: string,
): { localPath: string; payloadEncoding: PayloadEncoding } | null {
  if (!art.blob_key || art.vault_status !== "stored" || !VAULT_KEY_RE.test(art.blob_key)) {
    return null;
  }
  const isEncryptedEncoding =
    art.blob_encoding === "aes256gcm" || art.blob_encoding === "gzip+aes256gcm";
  const payloadEncoding: PayloadEncoding =
    art.blob_encoding === "gzip" || art.blob_encoding === "gzip+aes256gcm" ? "gzip" : "identity";

  // Never upload an already-UTEV1-encrypted local vault file to VPS commit-blob (which encrypts personal/* on VPS).
  if (!isEncryptedEncoding) {
    try {
      const vaultPath = vaultKeyToLocalPath(vaultLocalDir, art.blob_key);
      if (existsSync(vaultPath) && statSync(vaultPath).isFile() && !fileHasUtev1Magic(vaultPath)) {
        return { localPath: vaultPath, payloadEncoding };
      }
    } catch {
      // fallback below
    }
  }

  if (payloadEncoding === "identity" && art.uri && !/^(?:https?|feishu|conversation|git|mailto):/i.test(art.uri)) {
    const cleaned = art.uri.replace(/^file:\/\//i, "");
    try {
      if (existsSync(cleaned) && statSync(cleaned).isFile() && !fileHasUtev1Magic(cleaned)) {
        return { localPath: cleaned, payloadEncoding };
      }
    } catch {
      // missing
    }
  }

  return null;
}

function normalizeParseStatus(raw: string): "ok" | "partial" | "error" {
  if (raw === "partial" || raw === "error") return raw;
  return "ok";
}

function extractErrorInfo(status: number, body: unknown): { code: string; message: string } {
  const b = body as { code?: unknown; error?: unknown } | undefined;
  const code = typeof b?.code === "string" && b.code ? b.code : `http_${status}`;
  const message = typeof b?.error === "string" && b.error ? b.error : `HTTP ${status}`;
  return { code, message };
}

export function createKbEdgeSync(opts: KbEdgeSyncOpts): KbEdgeSync {
  const log = opts.log ?? (() => {});
  const nowFn = opts.now ?? (() => Date.now());
  const backoffSchedule = opts.backoffMs?.length ? opts.backoffMs : EDGE_SYNC_BACKOFF_MS;
  const debounceMs = Math.max(0, opts.debounceMs ?? opts.kbCfg.sync?.pushDebounceMs ?? EDGE_SYNC_DEFAULT_DEBOUNCE_MS);
  const chunkBytes = Math.max(1, Math.min(opts.chunkBytes ?? BLOB_CHUNK, BLOB_CHUNK));
  const maxUpsertsPerBatch = Math.max(1, Math.min(opts.kbCfg.sync?.batchSize ?? EDGE_SYNC_DEFAULT_BATCH_SIZE, 100));
  const outboxPath = resolve(
    opts.outboxDbPath ??
      opts.kbCfg.sync?.outboxDbPath ??
      join(dirname(opts.kbCfg.dbPath), "edge-outbox.sqlite"),
  );
  const vaultLocalDir = opts.kbCfg.vault?.localDir ?? join(dirname(opts.kbCfg.dbPath), "vault");

  const outboxDb = initOutboxDb(outboxPath);

  let closed = false;
  let capturing = false;
  let draining = false;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;

  const clearTimers = () => {
    if (debounceTimer) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    if (retryTimer) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
  };

  const scheduleRetry = (delayMs: number) => {
    if (closed || !opts.online()) return;
    if (retryTimer) clearTimeout(retryTimer);
    retryTimer = setTimeout(() => {
      retryTimer = null;
      if (!closed && opts.online()) {
        void drainOnce();
      }
    }, Math.max(10, delayMs));
    retryTimer.unref?.();
  };

  const uploadBlobChunked = async (src: EdgeBlobSource): Promise<void> => {
    if (!existsSync(src.local_path)) {
      throw new EdgeSyncHttpError(404, "local_blob_missing", `Local blob source missing: ${src.blob_key}`);
    }
    if (src.blob_key.startsWith("personal/") && fileHasUtev1Magic(src.local_path)) {
      throw new EdgeSyncHttpError(
        422,
        "local_blob_encrypted",
        `Refusing to upload already-UTEV1-encrypted personal blob: ${src.blob_key}`,
      );
    }
    if (src.payload_bytes === 0) {
      let st;
      try {
        st = await stat(src.local_path);
      } catch (e) {
        const eCode = (e as NodeJS.ErrnoException | undefined)?.code;
        if (eCode === "ENOENT" || eCode === "ENOTDIR" || eCode === "EISDIR") {
          throw new EdgeSyncHttpError(404, "local_blob_missing", `Local blob source missing: ${src.blob_key}`);
        }
        throw e;
      }
      if (!st.isFile()) {
        throw new EdgeSyncHttpError(404, "local_blob_missing", `Local blob source is not a file: ${src.blob_key}`);
      }
      if (st.size !== 0) {
        throw new EdgeSyncHttpError(422, "local_blob_changed", `Local 0-byte blob changed on disk: ${src.blob_key}`);
      }
      const r = await opts.request(
        "POST",
        "/node/v1/blobs",
        {
          sha: src.transfer_sha256,
          offset: 0,
          data_b64: "",
          total: 0,
          vault_key: src.blob_key,
          original_sha256: src.original_sha256,
          payload_encoding: src.payload_encoding,
        },
        60_000,
      );
      if (r.status !== 200) {
        const info = extractErrorInfo(r.status, r.body);
        throw new EdgeSyncHttpError(r.status, info.code, info.message, r.body);
      }
      const parsed = BlobPutRes.safeParse(r.body);
      if (!parsed.success || !parsed.data.done) {
        throw new EdgeSyncHttpError(503, "invalid_blob_put_res", "Unexpected 0-byte /node/v1/blobs response", r.body);
      }
      return;
    }

    let fh;
    try {
      fh = await open(src.local_path, "r");
    } catch (e) {
      const eCode = (e as NodeJS.ErrnoException | undefined)?.code;
      if (eCode === "ENOENT" || eCode === "ENOTDIR" || eCode === "EISDIR") {
        throw new EdgeSyncHttpError(404, "local_blob_missing", `Local blob source missing: ${src.blob_key}`);
      }
      throw e;
    }
    try {
      const buf = Buffer.allocUnsafe(Math.min(chunkBytes, src.payload_bytes));
      let offset = 0;
      const maxSteps = Math.ceil(src.payload_bytes / chunkBytes) + 8;

      for (let step = 0; step < maxSteps; step++) {
        if (closed || !opts.online()) {
          throw new Error("edge sync disconnected mid-upload");
        }
        const toRead = Math.min(chunkBytes, src.payload_bytes - offset);
        if (toRead <= 0) break;

        let filled = 0;
        while (filled < toRead) {
          const rd = await fh.read(buf, filled, toRead - filled, offset + filled);
          if (rd.bytesRead === 0) {
            throw new EdgeSyncHttpError(422, "local_blob_truncated", `Local blob truncated before EOF: ${src.blob_key}`);
          }
          filled += rd.bytesRead;
        }
        const slice = buf.subarray(0, filled);
        const r = await opts.request(
          "POST",
          "/node/v1/blobs",
          {
            sha: src.transfer_sha256,
            offset,
            data_b64: slice.toString("base64"),
            total: src.payload_bytes,
            vault_key: src.blob_key,
            original_sha256: src.original_sha256,
            payload_encoding: src.payload_encoding,
          },
          60_000,
        );
        if (r.status !== 200) {
          const info = extractErrorInfo(r.status, r.body);
          if (r.status === 422) {
            // Re-hash local source to distinguish mutated/stale disk files (unrecoverable) from transient corruption.
            let mutated = false;
            try {
              const rehashed = await streamSha256File(src.local_path);
              if (rehashed.bytes !== src.payload_bytes || rehashed.sha256 !== src.transfer_sha256) {
                mutated = true;
              }
            } catch (rehashErr) {
              const eCode = (rehashErr as NodeJS.ErrnoException | undefined)?.code;
              if (eCode === "ENOENT" || eCode === "ENOTDIR" || eCode === "EISDIR") {
                throw new EdgeSyncHttpError(
                  404,
                  "local_blob_missing",
                  `Local blob removed during upload: ${src.blob_key}`,
                  r.body,
                );
              }
            }
            if (mutated) {
              throw new EdgeSyncHttpError(
                422,
                "local_blob_changed",
                `Local blob mutated on disk before drain completed: ${src.blob_key}`,
                r.body,
              );
            }
          }
          throw new EdgeSyncHttpError(r.status, info.code, info.message, r.body);
        }
        const parsed = BlobPutRes.safeParse(r.body);
        if (!parsed.success) {
          throw new EdgeSyncHttpError(503, "invalid_blob_put_res", "Invalid /node/v1/blobs response", r.body);
        }
        if (parsed.data.done) return;
        offset = parsed.data.next_offset;
        if (offset > src.payload_bytes) {
          throw new EdgeSyncHttpError(503, "invalid_next_offset", "Hub returned next_offset > total", r.body);
        }
      }
      throw new EdgeSyncHttpError(503, "upload_loop_exceeded", `Chunked upload exceeded max steps for ${src.blob_key}`);
    } finally {
      try { await fh.close(); } catch { /* ignore */ }
    }
  };

  const enqueueBatch = (payload: KbPushDeltaReq, blobSources: Record<string, EdgeBlobSource> = {}): void => {
    if (closed) return;
    outboxDb
      .prepare(`
        INSERT INTO outbox_batches(batch_id, payload_json, blob_sources_json, attempts, next_retry_at, last_error, created_at)
        VALUES (?, ?, ?, 0, 0, '', ?)
      `)
      .run(payload.batch_id, JSON.stringify(payload), JSON.stringify(blobSources), nowFn());
  };

  const captureLocalDiff = async (): Promise<{ enqueuedBatches: number; upserts: number; deletes: number }> => {
    if (closed || capturing || !existsSync(opts.kbCfg.dbPath)) {
      return { enqueuedBatches: 0, upserts: 0, deletes: 0 };
    }
    capturing = true;
    try {
      const prevRows = outboxDb
        .prepare("SELECT artifact_id, mount_id, content_sha256, blob_sha256, blob_key, vault_status, mtime, deleted FROM synced_state")
        .all() as unknown as SyncedStateRow[];
      const prevById = new Map<string, SyncedStateRow>(prevRows.map((r) => [r.artifact_id, r]));
      const pendingRows = outboxDb
        .prepare("SELECT artifact_id, mount_id, content_sha256, blob_sha256, blob_key, vault_status, mtime, deleted, batch_id, status FROM pending_state ORDER BY updated_at DESC, rowid DESC")
        .all() as unknown as PendingStateRow[];
      const pendingById = new Map<string, PendingStateRow>();
      for (const pending of pendingRows) {
        if (!pendingById.has(pending.artifact_id)) pendingById.set(pending.artifact_id, pending);
      }

      // Read local kb.sqlite strictly read-only (zero WAL pinning)
      const snapshot = withReadOnlyDb(opts.kbCfg.dbPath, (kbDb) => {
        const arts = kbDb
          .prepare(`
            SELECT id, kind, category, domain, entity_id, mount_id, uri, title, summary,
                   mtime, bytes, headings_json, parse_status, parse_note, content_sha256,
                   sensitivity, blob_key, blob_sha256, blob_encoding, original_bytes,
                   blob_mime, vault_status
            FROM artifacts
            ORDER BY mtime ASC, id ASC
          `)
          .all() as unknown as LocalArtifactRow[];

        const localArts = arts.filter(
          (a) =>
            !isForbiddenOnlineDeltaUpsert({
              artifact_id: a.id,
              kind: a.kind,
              category: a.category,
              mount_id: a.mount_id,
            }),
        );

        const changedArts: LocalArtifactRow[] = [];
        const liveIds = new Set<string>();
        for (const a of localArts) {
          liveIds.add(a.id);
          const prev = prevById.get(a.id);
          const changedFromAcked =
            !prev ||
            prev.deleted === 1 ||
            prev.content_sha256 !== (a.content_sha256 || "") ||
            prev.blob_sha256 !== (a.blob_sha256 || "") ||
            prev.blob_key !== (a.blob_key || "") ||
            prev.vault_status !== (a.vault_status || "none") ||
            Number(prev.mtime) !== Number(a.mtime);
          const pending = pendingById.get(a.id);
          const pendingMatches =
            pending?.status === "captured" &&
            pending.deleted === 0 &&
            pending.content_sha256 === (a.content_sha256 || "") &&
            pending.blob_sha256 === (a.blob_sha256 || "") &&
            pending.blob_key === (a.blob_key || "") &&
            pending.vault_status === (a.vault_status || "none") &&
            Number(pending.mtime) === Number(a.mtime);
          if (changedFromAcked && !pendingMatches) changedArts.push(a);
        }

        const selChunks = kbDb.prepare(
          "SELECT ord, heading, raw_text, est_tokens FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 500",
        );
        const selLinks = kbDb.prepare(
          "SELECT a2.title AS target FROM graph_edges g JOIN artifacts a2 ON a2.id = g.dst WHERE g.src = ? AND g.rel = 'links_to' LIMIT 100",
        );

        const chunksByArt = new Map<string, { ord: number; heading: string; raw_text: string; est_tokens: number }[]>();
        const linksByArt = new Map<string, string[]>();
        for (const a of changedArts) {
          const chunks = selChunks.all(a.id) as unknown as {
            ord: number;
            heading: string;
            raw_text: string;
            est_tokens: number;
          }[];
          chunksByArt.set(
            a.id,
            chunks.map((c) => ({
              ord: Number(c.ord) || 0,
              heading: String(c.heading ?? ""),
              raw_text: String(c.raw_text ?? ""),
              est_tokens: Math.max(0, Math.round(Number(c.est_tokens) || 0)),
            })),
          );
          const links = selLinks.all(a.id) as unknown as { target?: string }[];
          if (links.length > 0) {
            linksByArt.set(
              a.id,
              links.map((l) => String(l.target ?? "").slice(0, 300)).filter(Boolean),
            );
          }
        }

        return { changedArts, liveIds, chunksByArt, linksByArt };
      });

      const upserts: KbDeltaUpsertItem[] = [];
      const blobSourcesByKey = new Map<string, EdgeBlobSource>();
      const stateUpdates: {
        artifact_id: string;
        mount_id: string;
        content_sha256: string;
        blob_sha256: string;
        blob_key: string;
        vault_status: string;
        mtime: number;
        deleted: number;
      }[] = [];

      for (const a of snapshot.changedArts) {
        let blobKey = "";
        let blobSha256 = "";
        let payloadBytes = 0;
        let payloadEncoding: PayloadEncoding = "identity";
        let originalBytes = Math.max(0, Math.round(Number(a.original_bytes) || 0));

        const resolvedBlob = resolveLocalBlobFile(a, vaultLocalDir);
        // Preserve blob metadata even when the source is temporarily absent. The authority must
        // reject the batch and leave it dirty instead of accepting an index-only artifact.
        const fallbackPath =
          a.blob_encoding === "identity" &&
          a.uri &&
          !/^(?:https?|feishu|conversation|git|mailto):/i.test(a.uri)
            ? a.uri.replace(/^file:\/\//i, "")
            : null;
        if (!resolvedBlob && fallbackPath && a.blob_key && a.blob_sha256 && a.vault_status === "stored") {
          blobKey = a.blob_key;
          blobSha256 = a.blob_sha256.toLowerCase();
          payloadBytes = Math.max(0, Math.round(Number(a.original_bytes || a.bytes) || 0));
          originalBytes = payloadBytes;
          blobSourcesByKey.set(blobKey, {
            blob_key: blobKey,
            local_path: fallbackPath,
            transfer_sha256: blobSha256,
            original_sha256: blobSha256,
            payload_bytes: payloadBytes,
            payload_encoding: "identity",
          });
        } else if (resolvedBlob && a.blob_sha256) {
          try {
            const hashed = await streamSha256File(resolvedBlob.localPath);
            if (resolvedBlob.payloadEncoding === "identity" && hashed.sha256 !== a.blob_sha256.toLowerCase()) {
              // Live disk source diverged from artifact blob_sha256; omit stale blob metadata rather than failing 400.
              log("kb edge sync skipped stale local blob source during capture", {
                artifact_id: a.id,
                blob_key: a.blob_key,
              });
            } else {
              blobKey = a.blob_key;
              blobSha256 = a.blob_sha256.toLowerCase();
              payloadBytes = hashed.bytes;
              payloadEncoding = resolvedBlob.payloadEncoding;
              if (originalBytes === 0 && payloadEncoding === "identity") originalBytes = hashed.bytes;
              blobSourcesByKey.set(blobKey, {
                blob_key: blobKey,
                local_path: resolvedBlob.localPath,
                transfer_sha256: hashed.sha256,
                original_sha256: blobSha256,
                payload_bytes: payloadBytes,
                payload_encoding: payloadEncoding,
              });
            }
          } catch {
            // Source vanished mid-capture; omit blob metadata rather than deadlocking the batch.
          }
        }

        const headings = safeJsonStringArray(a.headings_json)
          .slice(0, 50)
          .map((h) => h.slice(0, 200));
        const links = snapshot.linksByArt.get(a.id);

        upserts.push({
          artifact_id: a.id,
          kind: a.kind,
          category: a.category,
          domain: a.domain,
          entity_id: a.entity_id ?? null,
          mount_id: a.mount_id,
          uri: a.uri,
          title: String(a.title ?? "").slice(0, 500),
          summary: String(a.summary ?? "").slice(0, 2000),
          mtime: Math.round(Number(a.mtime) || 0),
          bytes: Math.max(0, Math.round(Number(a.bytes) || 0)),
          headings,
          parse_status: normalizeParseStatus(a.parse_status),
          parse_note: String(a.parse_note ?? "").slice(0, 500),
          content_sha256: String(a.content_sha256 ?? "").slice(0, 64),
          sensitivity: String(a.sensitivity ?? "standard").slice(0, 32),
          blob_key: blobKey,
          blob_sha256: blobSha256,
          original_bytes: originalBytes,
          payload_bytes: payloadBytes,
          payload_encoding: payloadEncoding,
          blob_mime: String(a.blob_mime ?? "").slice(0, 120),
          chunks: snapshot.chunksByArt.get(a.id) ?? [],
          ...(links && links.length > 0 ? { links } : {}),
        });

        stateUpdates.push({
          artifact_id: a.id,
          mount_id: a.mount_id,
          content_sha256: a.content_sha256 || "",
          blob_sha256: a.blob_sha256 || "",
          blob_key: a.blob_key || "",
          vault_status: a.vault_status || "none",
          mtime: Math.round(Number(a.mtime) || 0),
          deleted: 0,
        });
      }

      const deletes: { artifact_id: string; mount_id: string }[] = [];
      for (const prev of prevRows) {
        if (prev.deleted === 1) continue;
        if (snapshot.liveIds.has(prev.artifact_id)) continue;
        const pending = pendingById.get(prev.artifact_id);
        if (pending?.status === "captured" && pending.deleted === 1) continue;
        if (isForbiddenOnlineDeltaDelete({ artifact_id: prev.artifact_id, mount_id: prev.mount_id })) continue;
        deletes.push({ artifact_id: prev.artifact_id, mount_id: prev.mount_id });
        stateUpdates.push({
          artifact_id: prev.artifact_id,
          mount_id: prev.mount_id,
          content_sha256: "",
          blob_sha256: "",
          blob_key: "",
          vault_status: "none",
          mtime: 0,
          deleted: 1,
        });
      }

      if (upserts.length === 0 && deletes.length === 0) {
        return { enqueuedBatches: 0, upserts: 0, deletes: 0 };
      }

      // Partition into protocol-bounded batches (<= 100 upserts, <= 200 deletes) and persist atomically
      const stateById = new Map(stateUpdates.map((state) => [state.artifact_id, state]));
      const batches: {
        payload: KbPushDeltaReq;
        sources: Record<string, EdgeBlobSource>;
        states: typeof stateUpdates;
      }[] = [];
      for (let i = 0; i < upserts.length; i += maxUpsertsPerBatch) {
        const slice = upserts.slice(i, i + maxUpsertsPerBatch);
        const sources: Record<string, EdgeBlobSource> = {};
        for (const u of slice) {
          if (u.blob_key && blobSourcesByKey.has(u.blob_key)) {
            sources[u.blob_key] = blobSourcesByKey.get(u.blob_key)!;
          }
        }
        batches.push({
          payload: { batch_id: randomUUID(), upserts: slice, deletes: [] },
          sources,
          states: slice.flatMap((u) => {
            const state = stateById.get(u.artifact_id);
            return state ? [state] : [];
          }),
        });
      }
      for (let i = 0; i < deletes.length; i += EDGE_SYNC_MAX_DELETES_PER_BATCH) {
        const slice = deletes.slice(i, i + EDGE_SYNC_MAX_DELETES_PER_BATCH);
        if (batches.length > 0 && i === 0 && batches[batches.length - 1]!.payload.deletes.length === 0) {
          const batch = batches[batches.length - 1]!;
          batch.payload.deletes = slice;
          batch.states.push(...slice.flatMap((d) => {
            const state = stateById.get(d.artifact_id);
            return state ? [state] : [];
          }));
        } else {
          batches.push({
            payload: { batch_id: randomUUID(), upserts: [], deletes: slice },
            sources: {},
            states: slice.flatMap((d) => {
              const state = stateById.get(d.artifact_id);
              return state ? [state] : [];
            }),
          });
        }
      }

      const ts = nowFn();
      outboxDb.exec("BEGIN IMMEDIATE;");
      try {
        const insBatch = outboxDb.prepare(`
          INSERT INTO outbox_batches(batch_id, payload_json, blob_sources_json, attempts, next_retry_at, last_error, created_at)
          VALUES (?, ?, ?, 0, 0, '', ?)
        `);
        const insPending = outboxDb.prepare(`
          INSERT INTO pending_state(artifact_id, mount_id, content_sha256, blob_sha256, blob_key, vault_status, mtime, deleted, batch_id, status, updated_at)
          VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'captured', ?)
          ON CONFLICT(artifact_id, batch_id) DO UPDATE SET
            mount_id = excluded.mount_id,
            content_sha256 = excluded.content_sha256,
            blob_sha256 = excluded.blob_sha256,
            blob_key = excluded.blob_key,
            vault_status = excluded.vault_status,
            mtime = excluded.mtime,
            deleted = excluded.deleted,
            status = 'captured',
            updated_at = excluded.updated_at
        `);
        for (const b of batches) {
          insBatch.run(b.payload.batch_id, JSON.stringify(b.payload), JSON.stringify(b.sources), ts);
          for (const st of b.states) {
            insPending.run(
              st.artifact_id,
              st.mount_id,
              st.content_sha256,
              st.blob_sha256,
              st.blob_key,
              st.vault_status,
              st.mtime,
              st.deleted,
              b.payload.batch_id,
              ts,
            );
          }
        }
        outboxDb.exec("COMMIT;");
      } catch (err) {
        try { outboxDb.exec("ROLLBACK;"); } catch { /* ignore */ }
        throw err;
      }

      log("kb edge sync captured local diff", {
        batches: batches.length,
        upserts: upserts.length,
        deletes: deletes.length,
      });
      return { enqueuedBatches: batches.length, upserts: upserts.length, deletes: deletes.length };
    } finally {
      capturing = false;
    }
  };

  const pendingCount = (): number => {
    if (closed) return 0;
    const row = outboxDb.prepare("SELECT COUNT(*) AS n FROM outbox_batches").get() as { n?: number } | undefined;
    return Number(row?.n ?? 0);
  };

  const deadLetterCount = (): number => {
    if (closed) return 0;
    const row = outboxDb.prepare("SELECT COUNT(*) AS n FROM outbox_dead_letter").get() as { n?: number } | undefined;
    return Number(row?.n ?? 0);
  };

  const drainOnce = async (): Promise<EdgeDrainResult> => {
    if (closed || draining || !opts.online()) {
      return { acked: 0, failed: 0, deadLettered: 0, pending: pendingCount() };
    }
    draining = true;
    let acked = 0;
    let failed = 0;
    let deadLettered = 0;

    try {
      while (!closed && opts.online()) {
        const row = outboxDb
          .prepare(
            "SELECT seq, batch_id, payload_json, blob_sources_json, attempts, next_retry_at, last_error, created_at FROM outbox_batches ORDER BY seq ASC LIMIT 1",
          )
          .get() as unknown as OutboxRow | undefined;
        if (!row) break;

        const now = nowFn();
        if (row.next_retry_at > now) {
          scheduleRetry(row.next_retry_at - now);
          break;
        }

        const payload = JSON.parse(row.payload_json) as KbPushDeltaReq;
        const blobSources = JSON.parse(row.blob_sources_json || "{}") as Record<string, EdgeBlobSource>;

        try {
          // Step 1: Query Hub for missing/size-mismatched blobs
          const blobItems = [];
          const seenBlobKeys = new Set<string>();
          for (const u of payload.upserts) {
            if (!u.blob_key || seenBlobKeys.has(u.blob_key)) continue;
            seenBlobKeys.add(u.blob_key);
            blobItems.push({
              blob_key: u.blob_key,
              original_sha256: u.blob_sha256,
              payload_bytes: u.payload_bytes,
              payload_encoding: u.payload_encoding,
            });
          }

          if (blobItems.length > 0) {
            const missRes = await opts.request("POST", "/node/v1/kb/missing-blobs", { items: blobItems }, 30_000);
            if (missRes.status !== 200) {
              const info = extractErrorInfo(missRes.status, missRes.body);
              throw new EdgeSyncHttpError(missRes.status, info.code, info.message, missRes.body);
            }
            const parsedMiss = KbMissingBlobsRes.safeParse(missRes.body);
            if (!parsedMiss.success) {
              throw new EdgeSyncHttpError(503, "invalid_missing_blobs_res", "Invalid missing-blobs response", missRes.body);
            }
            // Step 2: Upload every missing blob via chunked /node/v1/blobs
            for (const key of parsedMiss.data.missing) {
              const src = blobSources[key];
              if (!src) {
                throw new EdgeSyncHttpError(404, "local_blob_source_missing", `No local source recorded for ${key}`);
              }
              await uploadBlobChunked(src);
            }
          }

          // Step 3: Push atomic delta batch (retrying on 409 missing_blobs with exact same batch_id)
          let pushRes = await opts.request("POST", "/node/v1/kb/push-delta", payload, 30_000);
          for (let retry409 = 0; retry409 < EDGE_SYNC_MAX_409_RETRIES && pushRes.status === 409; retry409++) {
            const body409 = pushRes.body as { code?: unknown; missing_blobs?: unknown } | undefined;
            if (body409?.code !== "missing_blobs" || !Array.isArray(body409.missing_blobs) || body409.missing_blobs.length === 0) {
              break;
            }
            for (const rawKey of body409.missing_blobs) {
              const key = String(rawKey);
              const src = blobSources[key];
              if (!src) {
                throw new EdgeSyncHttpError(404, "local_blob_source_missing", `No local source for 409 missing blob ${key}`);
              }
              await uploadBlobChunked(src);
            }
            pushRes = await opts.request("POST", "/node/v1/kb/push-delta", payload, 30_000);
          }

          if (pushRes.status !== 200) {
            const info = extractErrorInfo(pushRes.status, pushRes.body);
            throw new EdgeSyncHttpError(pushRes.status, info.code, info.message, pushRes.body);
          }
          const parsedPush = KbPushDeltaRes.safeParse(pushRes.body);
          if (!parsedPush.success) {
            throw new EdgeSyncHttpError(503, "invalid_push_delta_res", "Invalid push-delta response", pushRes.body);
          }

          // Only an authority ack advances the durable baseline. Capture alone remains pending.
          outboxDb.exec("BEGIN IMMEDIATE;");
          try {
            const pendingForBatch = outboxDb
              .prepare("SELECT artifact_id, mount_id, content_sha256, blob_sha256, blob_key, vault_status, mtime, deleted FROM pending_state WHERE batch_id = ?")
              .all(row.batch_id) as unknown as SyncedStateRow[];
            const upsertState = outboxDb.prepare(`
              INSERT INTO synced_state(artifact_id, mount_id, content_sha256, blob_sha256, blob_key, vault_status, mtime, deleted, updated_at)
              VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
              ON CONFLICT(artifact_id) DO UPDATE SET
                mount_id = excluded.mount_id,
                content_sha256 = excluded.content_sha256,
                blob_sha256 = excluded.blob_sha256,
                blob_key = excluded.blob_key,
                vault_status = excluded.vault_status,
                mtime = excluded.mtime,
                deleted = excluded.deleted,
                updated_at = excluded.updated_at
            `);
            for (const state of pendingForBatch) {
              upsertState.run(
                state.artifact_id,
                state.mount_id,
                state.content_sha256,
                state.blob_sha256,
                state.blob_key,
                state.vault_status,
                state.mtime,
                state.deleted,
                nowFn(),
              );
            }
            outboxDb.prepare("DELETE FROM pending_state WHERE batch_id = ?").run(row.batch_id);
            outboxDb.prepare("DELETE FROM outbox_batches WHERE seq = ?").run(row.seq);
            outboxDb.exec("COMMIT;");
          } catch (dbErr) {
            try { outboxDb.exec("ROLLBACK;"); } catch { /* ignore */ }
            throw dbErr;
          }
          acked++;
          log("kb edge sync batch acked", {
            batch_id: row.batch_id,
            duplicate: parsedPush.data.duplicate,
            applied: parsedPush.data.applied,
            deleted: parsedPush.data.deleted,
            conflicts: parsedPush.data.skipped_conflicts.length,
          });
        } catch (err) {
          const nextAttempts = row.attempts + 1;
          // Dead-letter permanently unrecoverable errors so a dead head batch never wedges the FIFO outbox:
          // - 400 / 403 / online_source_forbidden (protocol or policy rejection)
          // - 404 (except transient staging_missing) — deleted local blob / missing source map
          // - 413 (payload_too_large) — exceeds Vault size ceiling
          // - local_blob_truncated / local_blob_changed / local_blob_encrypted — unrecoverable local file state
          // - 422 (e.g. persistent sha_mismatch even with matching local file) after bounded retries
          const isPermanentReject =
            err instanceof EdgeSyncHttpError &&
            (err.status === 400 ||
              err.status === 403 ||
              err.status === 413 ||
              (err.status === 404 && err.code !== "staging_missing") ||
              err.code === "online_source_forbidden" ||
              err.code === "local_blob_truncated" ||
              err.code === "local_blob_changed" ||
              err.code === "local_blob_encrypted" ||
              (err.status === 422 && nextAttempts >= EDGE_SYNC_MAX_422_RETRIES));

          if (isPermanentReject) {
            const errCode = err.code;
            const errMsg = err.message.slice(0, 300);
            outboxDb.exec("BEGIN IMMEDIATE;");
            try {
              outboxDb
                .prepare(
                  "INSERT INTO outbox_dead_letter(batch_id, payload_json, error_code, error_msg, failed_at) VALUES (?, ?, ?, ?, ?)",
                )
                .run(row.batch_id, row.payload_json, errCode, errMsg, nowFn());
              // Keep the captured target dirty. A later capture after blob recovery must re-enqueue it.
              outboxDb.prepare("UPDATE pending_state SET status = 'dead_letter', updated_at = ? WHERE batch_id = ?").run(nowFn(), row.batch_id);
              outboxDb.prepare("DELETE FROM outbox_batches WHERE seq = ?").run(row.seq);
              outboxDb.exec("COMMIT;");
            } catch (dbErr) {
              try { outboxDb.exec("ROLLBACK;"); } catch { /* ignore */ }
              throw dbErr;
            }
            deadLettered++;
            log("kb edge sync batch permanently rejected (dead-lettered)", {
              batch_id: row.batch_id,
              code: errCode,
              err: errMsg,
            });
            continue;
          }

          // Transient error or unresolved 409: increment attempts, apply exponential backoff (2s->10s->30s->60s), halt FIFO
          const delayMs = backoffSchedule[Math.min(nextAttempts - 1, backoffSchedule.length - 1)]!;
          const errMsg = String((err as Error)?.message ?? err).slice(0, 300);
          outboxDb
            .prepare("UPDATE outbox_batches SET attempts = ?, next_retry_at = ?, last_error = ? WHERE seq = ?")
            .run(nextAttempts, nowFn() + delayMs, errMsg, row.seq);
          failed++;
          log("kb edge sync batch retry scheduled", {
            batch_id: row.batch_id,
            attempts: nextAttempts,
            delayMs,
            err: errMsg,
          });
          scheduleRetry(delayMs);
          break;
        }
      }
    } finally {
      draining = false;
    }

    return { acked, failed, deadLettered, pending: pendingCount() };
  };

  const notifyLocalChange = () => {
    if (closed) return;
    if (debounceTimer) clearTimeout(debounceTimer);
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      if (closed) return;
      void (async () => {
        try {
          await captureLocalDiff();
          if (!closed && opts.online()) {
            await drainOnce();
          }
        } catch (err) {
          log("kb edge sync local change handler failed", {
            err: String((err as Error)?.message ?? err).slice(0, 200),
          });
        }
      })();
    }, debounceMs);
    debounceTimer.unref?.();
  };

  const onReconnected = async (): Promise<void> => {
    if (closed) return;
    if (retryTimer) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
    try {
      // Clear backoff timestamps so batches queued while asleep/offline drain immediately upon reconnect.
      outboxDb.prepare("UPDATE outbox_batches SET next_retry_at = 0 WHERE next_retry_at > 0").run();
      await captureLocalDiff();
      await drainOnce();
    } catch (err) {
      log("kb edge sync reconnect drain failed", {
        err: String((err as Error)?.message ?? err).slice(0, 200),
      });
    }
  };

  const onDisconnected = (): void => {
    if (retryTimer) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
  };

  return {
    outboxPath,
    captureLocalDiff,
    enqueueBatch,
    drainOnce,
    notifyLocalChange,
    onReconnected,
    onDisconnected,
    pendingCount,
    deadLetterCount,
    close(): void {
      if (closed) return;
      closed = true;
      clearTimers();
      try { outboxDb.close(); } catch { /* ignore */ }
    },
  };
}
