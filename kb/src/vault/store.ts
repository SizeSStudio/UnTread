// Read-write Vault blob stores (FileBlobStore + zero-dep Node >= 24 SigV4 S3BlobStore).
// Used strictly by kb/ and node/ — NEVER imported by hub/ (enforced by scripts/import-check.ts).
import { createHash, randomBytes } from "node:crypto";
import { createReadStream, createWriteStream, mkdirSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { open, rename, stat, unlink } from "node:fs/promises";
import { dirname } from "node:path";
import { pipeline } from "node:stream/promises";
import {
  parseUtev1Header,
  parseUtev1HeaderPrefix,
  requirePersonalKek,
  UTEV1_MAGIC,
  VaultEnvelopeError,
} from "./envelope.ts";
import {
  assertValidVaultKey,
  DEFAULT_S3_PART_TIMEOUT_MS,
  FileReadOnlyBlobStore,
  S3HttpError,
  S3ReadOnlyBlobStore,
} from "./read.ts";
import { EMPTY_SHA256, sha256Hex } from "./sigv4.ts";
import {
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  UTEV1_HEADER_BYTES,
  VaultTooLargeError,
  type BlobPutOpts,
  type BlobPutResult,
  type BlobStore,
  type BlobStoreFactoryOpts,
  type VaultConfig,
} from "./types.ts";

export const S3_MULTIPART_THRESHOLD = 8 * 1024 * 1024; // 8 MiB
export const S3_PART_SIZE = 8 * 1024 * 1024; // 8 MiB (500 MiB = 63 parts, peak RAM <= 16 MiB)
export const S3_RETRY_DELAYS_MS = [500, 2_000, 5_000] as const;
export const S3_ABORT_TIMEOUT_MS = 10_000;

export interface S3BlobStoreTuning {
  multipartThresholdBytes?: number;
  partSizeBytes?: number;
  retryDelaysMs?: readonly number[];
}

export interface BlobStoreRuntimeMeta {
  cfg: VaultConfig;
  opts?: BlobStoreFactoryOpts;
}

const blobStoreRuntimeMeta = new WeakMap<BlobStore, BlobStoreRuntimeMeta>();

/** Retrieve the VaultConfig + secret resolver attached to a created BlobStore (for queue.ts & archive.ts). */
export function getBlobStoreRuntimeMeta(store: BlobStore): BlobStoreRuntimeMeta | undefined {
  return blobStoreRuntimeMeta.get(store);
}

function xmlEscape(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

function xmlUnescape(text: string): string {
  return text
    .replace(/&apos;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&gt;/g, ">")
    .replace(/&lt;/g, "<")
    .replace(/&amp;/g, "&");
}

function extractXmlTag(xml: string, tag: string): string | undefined {
  const re = new RegExp(`<${tag}>([\\s\\S]*?)<\\/${tag}>`, "i");
  const m = re.exec(xml);
  return m ? xmlUnescape(m[1]!.trim()) : undefined;
}

/** Normalize ETag for S3 CompleteMultipartUpload: strip outer quotes, XML-escape, wrap in quotes. */
export function formatCompleteMultipartEtagXml(rawEtag: string): string {
  const inner = rawEtag.trim().replace(/^"+|"+$/g, "");
  if (!inner) throw new Error("S3 UploadPart response missing ETag");
  return `"${xmlEscape(inner)}"`;
}

function isRetryableS3Error(err: unknown, callerSignal?: AbortSignal): boolean {
  if (callerSignal?.aborted) return false;
  if (err instanceof S3HttpError) {
    return err.status === 429 || err.status === 408 || err.status >= 500;
  }
  // Network errors, socket resets, and internal per-part AbortSignal.timeout errors are retryable.
  return true;
}

async function sleepWithAbort(ms: number, signal?: AbortSignal): Promise<void> {
  if (ms <= 0) return;
  if (signal?.aborted) throw signal.reason ?? new Error("Aborted");
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    timer.unref();
    const onAbort = () => {
      clearTimeout(timer);
      reject(signal?.reason ?? new Error("Aborted"));
    };
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function ensureDir0700(dirPath: string): void {
  mkdirSync(dirPath, { recursive: true, mode: 0o700 });
}

function checkMaxOriginalSizeForBuffer(buf: Buffer, maxOriginalBytes: number): void {
  if (buf.length >= UTEV1_HEADER_BYTES && buf.subarray(0, 6).equals(UTEV1_MAGIC)) {
    const prefix = parseUtev1HeaderPrefix(buf);
    if (prefix.payloadBytes > maxOriginalBytes) {
      throw new VaultTooLargeError(prefix.payloadBytes, maxOriginalBytes);
    }
    return;
  }
  if (buf.length > maxOriginalBytes) {
    throw new VaultTooLargeError(buf.length, maxOriginalBytes);
  }
}

async function readLeadingBytes(filePath: string, count: number): Promise<Buffer> {
  const fh = await open(filePath, "r");
  try {
    const buf = Buffer.allocUnsafe(count);
    let offset = 0;
    while (offset < count) {
      const res = await fh.read(buf, offset, count - offset, offset);
      if (res.bytesRead === 0) break;
      offset += res.bytesRead;
    }
    return offset === count ? buf : buf.subarray(0, offset);
  } finally {
    await fh.close();
  }
}

export class FileBlobStore extends FileReadOnlyBlobStore implements BlobStore {
  private readonly maxOriginalBytes: number;

  constructor(cfg: VaultConfig, opts?: BlobStoreFactoryOpts) {
    super(cfg, opts);
    this.maxOriginalBytes = cfg.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;
    ensureDir0700(this.localDir);
  }

  private assertPersonalPreviewUtev1BeforePut(key: string, headerBuf: Buffer, totalSize: number): void {
    const kek = requirePersonalKek(this.cfg, this.opts);
    const parsed = parseUtev1Header(headerBuf, key, kek);
    try {
      const expectedTotal = expectedUtev1Size(parsed.payloadBytes, parsed.chunkSize);
      if (totalSize !== expectedTotal) {
        throw new VaultEnvelopeError(
          `Refusing personal/preview/* upload with size mismatch (got ${totalSize}, expected ${expectedTotal})`,
        );
      }
      if (parsed.payloadBytes > this.maxOriginalBytes) {
        throw new VaultTooLargeError(parsed.payloadBytes, this.maxOriginalBytes);
      }
    } finally {
      parsed.dek.fill(0);
    }
  }

  async putBuffer(key: string, buf: Buffer, opts?: BlobPutOpts): Promise<BlobPutResult> {
    assertValidVaultKey(key);
    if (opts?.signal?.aborted) throw opts.signal.reason ?? new Error("Aborted");
    if (key.startsWith("personal/preview/")) {
      this.assertPersonalPreviewUtev1BeforePut(key, buf.subarray(0, UTEV1_HEADER_BYTES), buf.length);
    } else {
      checkMaxOriginalSizeForBuffer(buf, this.maxOriginalBytes);
    }

    const existing = await this.head(key, opts?.signal);
    if (existing.exists && (opts?.expectedBytes === undefined || existing.bytes === opts.expectedBytes)) {
      return { key, storedBytes: existing.bytes, skippedDuplicate: true };
    }

    const target = this.keyPath(key);
    ensureDir0700(dirname(target));
    const tmp = `${target}.tmp-${process.pid}-${randomBytes(6).toString("hex")}`;
    const storedSha256 = sha256Hex(buf);
    try {
      writeFileSync(tmp, buf, { mode: 0o600 });
      renameSync(tmp, target);
      this.headerCache.delete(key);
      return { key, storedBytes: buf.length, storedSha256, skippedDuplicate: false };
    } catch (err) {
      try { unlinkSync(tmp); } catch { /* ignore */ }
      throw err;
    }
  }

  async putFile(key: string, filePath: string, opts?: BlobPutOpts): Promise<BlobPutResult> {
    assertValidVaultKey(key);
    if (opts?.signal?.aborted) throw opts.signal.reason ?? new Error("Aborted");

    const st = await stat(filePath);
    if (key.startsWith("personal/preview/")) {
      const headerBuf = await readLeadingBytes(filePath, UTEV1_HEADER_BYTES);
      this.assertPersonalPreviewUtev1BeforePut(key, headerBuf, st.size);
    } else if (st.size > this.maxOriginalBytes) {
      // Allow a <=500 MiB UTEV1-encrypted file whose envelope overhead pushes stored size slightly over 500 MiB.
      const lead = await readLeadingBytes(filePath, UTEV1_HEADER_BYTES);
      if (lead.length === UTEV1_HEADER_BYTES && lead.subarray(0, 6).equals(UTEV1_MAGIC)) {
        const prefix = parseUtev1HeaderPrefix(lead);
        if (prefix.payloadBytes > this.maxOriginalBytes) {
          throw new VaultTooLargeError(prefix.payloadBytes, this.maxOriginalBytes);
        }
      } else {
        throw new VaultTooLargeError(st.size, this.maxOriginalBytes);
      }
    }

    const existing = await this.head(key, opts?.signal);
    if (existing.exists && (opts?.expectedBytes === undefined || existing.bytes === opts.expectedBytes)) {
      return { key, storedBytes: existing.bytes, skippedDuplicate: true };
    }

    const target = this.keyPath(key);
    ensureDir0700(dirname(target));
    const tmp = `${target}.tmp-${process.pid}-${randomBytes(6).toString("hex")}`;
    const hash = createHash("sha256");
    let storedBytes = 0;

    try {
      const rs = createReadStream(filePath);
      const ws = createWriteStream(tmp, { mode: 0o600 });
      rs.on("data", (chunk: Buffer | string) => {
        const b = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
        hash.update(b);
        storedBytes += b.length;
      });
      await pipeline(rs, ws, ...(opts?.signal ? [{ signal: opts.signal }] : []));
      await rename(tmp, target);
      this.headerCache.delete(key);
      return {
        key,
        storedBytes,
        storedSha256: hash.digest("hex"),
        skippedDuplicate: false,
      };
    } catch (err) {
      try { await unlink(tmp); } catch { /* ignore */ }
      throw err;
    }
  }
}

export class S3BlobStore extends S3ReadOnlyBlobStore implements BlobStore {
  private readonly maxOriginalBytes: number;
  private readonly multipartThresholdBytes: number;
  private readonly partSizeBytes: number;
  private readonly retryDelaysMs: readonly number[];

  constructor(cfg: VaultConfig, opts?: BlobStoreFactoryOpts, tuning?: S3BlobStoreTuning) {
    super(cfg, opts);
    this.maxOriginalBytes = cfg.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;
    this.multipartThresholdBytes = Math.max(1, tuning?.multipartThresholdBytes ?? S3_MULTIPART_THRESHOLD);
    this.partSizeBytes = Math.max(1, tuning?.partSizeBytes ?? S3_PART_SIZE);
    this.retryDelaysMs = tuning?.retryDelaysMs ?? S3_RETRY_DELAYS_MS;
  }

  /** Fail closed: personal/* uploads to S3 require a valid KEK AND a verified UTEV1 header matching size. */
  private assertPersonalUtev1BeforePut(key: string, headerBuf: Buffer, totalSize: number): void {
    const kek = requirePersonalKek(this.cfg, this.opts);
    const parsed = parseUtev1Header(headerBuf, key, kek);
    try {
      const expectedTotal = expectedUtev1Size(parsed.payloadBytes, parsed.chunkSize);
      if (totalSize !== expectedTotal) {
        throw new VaultEnvelopeError(
          `Refusing personal/* S3 upload with size mismatch (got ${totalSize}, expected ${expectedTotal})`,
        );
      }
      if (parsed.payloadBytes > this.maxOriginalBytes) {
        throw new VaultTooLargeError(parsed.payloadBytes, this.maxOriginalBytes);
      }
    } finally {
      parsed.dek.fill(0);
    }
  }

  private async withRetries<T>(
    callerSignal: AbortSignal | undefined,
    op: () => Promise<T>,
  ): Promise<T> {
    let lastErr: unknown;
    for (let attempt = 0; attempt <= this.retryDelaysMs.length; attempt++) {
      if (callerSignal?.aborted) throw callerSignal.reason ?? new Error("Aborted");
      try {
        return await op();
      } catch (err) {
        lastErr = err;
        if (attempt >= this.retryDelaysMs.length || !isRetryableS3Error(err, callerSignal)) {
          throw err;
        }
        await sleepWithAbort(this.retryDelaysMs[attempt]!, callerSignal);
      }
    }
    throw lastErr;
  }

  private async abortMultipartUploadBestEffort(key: string, uploadId: string): Promise<void> {
    try {
      // ALWAYS use a fresh 10s AbortSignal — never reuse an already-aborted caller signal!
      const res = await this.signedFetch({
        method: "DELETE",
        key,
        query: [["uploadId", uploadId]],
        payloadSha256: EMPTY_SHA256,
        signal: AbortSignal.timeout(S3_ABORT_TIMEOUT_MS),
        timeoutMs: S3_ABORT_TIMEOUT_MS,
      });
      try { await res.body?.cancel(); } catch { /* ignore */ }
    } catch {
      // Best-effort cleanup; stale uploads are also swept by abortStaleUploads().
    }
  }

  private async putSingleBuffer(
    key: string,
    buf: Buffer,
    contentType: string,
    signal?: AbortSignal,
  ): Promise<BlobPutResult> {
    const storedSha256 = sha256Hex(buf);
    await this.withRetries(signal, async () => {
      const res = await this.signedFetch({
        method: "PUT",
        key,
        headers: {
          "content-type": contentType,
        },
        body: buf,
        payloadSha256: storedSha256,
        signal,
        timeoutMs: this.cfg.s3?.partTimeoutMs ?? DEFAULT_S3_PART_TIMEOUT_MS,
      });
      if (!res.ok) {
        throw new S3HttpError("PUT", res.status, await this.readErrorBody(res));
      }
      try { await res.body?.cancel(); } catch { /* ignore */ }
    });
    this.headerCache.delete(key);
    return { key, storedBytes: buf.length, storedSha256, skippedDuplicate: false };
  }

  private async initiateMultipart(key: string, contentType: string, signal?: AbortSignal): Promise<string> {
    return this.withRetries(signal, async () => {
      const res = await this.signedFetch({
        method: "POST",
        key,
        query: [["uploads", ""]],
        headers: { "content-type": contentType },
        payloadSha256: EMPTY_SHA256,
        signal,
      });
      if (!res.ok) {
        throw new S3HttpError("POST", res.status, await this.readErrorBody(res));
      }
      const xml = await res.text();
      const uploadId = extractXmlTag(xml, "UploadId");
      if (!uploadId) {
        throw new Error("S3 CreateMultipartUpload response missing <UploadId>");
      }
      return uploadId;
    });
  }

  private async uploadPart(
    key: string,
    uploadId: string,
    partNumber: number,
    partBuf: Buffer,
    signal?: AbortSignal,
  ): Promise<string> {
    const partSha256 = sha256Hex(partBuf);
    return this.withRetries(signal, async () => {
      const res = await this.signedFetch({
        method: "PUT",
        key,
        query: [
          ["partNumber", String(partNumber)],
          ["uploadId", uploadId],
        ],
        body: partBuf,
        payloadSha256: partSha256,
        signal,
        timeoutMs: this.cfg.s3?.partTimeoutMs ?? DEFAULT_S3_PART_TIMEOUT_MS,
      });
      if (!res.ok) {
        throw new S3HttpError("PUT", res.status, await this.readErrorBody(res));
      }
      const etag = res.headers.get("etag") ?? "";
      try { await res.body?.cancel(); } catch { /* ignore */ }
      if (!etag.trim()) {
        throw new Error(`S3 UploadPart #${partNumber} response missing ETag header`);
      }
      return etag;
    });
  }

  private async completeMultipart(
    key: string,
    uploadId: string,
    parts: Array<{ partNumber: number; etag: string }>,
    signal?: AbortSignal,
  ): Promise<void> {
    const bodyXml =
      `<CompleteMultipartUpload>` +
      parts
        .map(
          (p) =>
            `<Part><PartNumber>${p.partNumber}</PartNumber><ETag>${formatCompleteMultipartEtagXml(p.etag)}</ETag></Part>`,
        )
        .join("") +
      `</CompleteMultipartUpload>`;
    const xmlBuf = Buffer.from(bodyXml, "utf8");
    const xmlSha256 = sha256Hex(xmlBuf);

    await this.withRetries(signal, async () => {
      const res = await this.signedFetch({
        method: "POST",
        key,
        query: [["uploadId", uploadId]],
        headers: { "content-type": "application/xml" },
        body: xmlBuf,
        payloadSha256: xmlSha256,
        signal,
        timeoutMs: this.cfg.s3?.partTimeoutMs ?? DEFAULT_S3_PART_TIMEOUT_MS,
      });
      const text = await res.text();
      if (!res.ok) {
        throw new S3HttpError("POST", res.status, text);
      }
      // S3 CompleteMultipartUpload may signal delayed failures inside an HTTP 200 XML <Error> body.
      if (/<Error[\s>]/i.test(text) && !/<CompleteMultipartUploadResult[\s>]/i.test(text)) {
        throw new S3HttpError("POST", 500, text);
      }
    });
  }

  async putBuffer(key: string, buf: Buffer, opts?: BlobPutOpts): Promise<BlobPutResult> {
    assertValidVaultKey(key);
    if (opts?.signal?.aborted) throw opts.signal.reason ?? new Error("Aborted");
    if (key.startsWith("personal/")) {
      this.assertPersonalUtev1BeforePut(key, buf.subarray(0, UTEV1_HEADER_BYTES), buf.length);
    } else {
      checkMaxOriginalSizeForBuffer(buf, this.maxOriginalBytes);
    }

    const existing = await this.head(key, opts?.signal);
    if (existing.exists && (opts?.expectedBytes === undefined || existing.bytes === opts.expectedBytes)) {
      return { key, storedBytes: existing.bytes, skippedDuplicate: true };
    }

    const contentType = opts?.contentType ?? "application/octet-stream";
    if (buf.length < this.multipartThresholdBytes) {
      return this.putSingleBuffer(key, buf, contentType, opts?.signal);
    }

    const uploadId = await this.initiateMultipart(key, contentType, opts?.signal);
    const parts: Array<{ partNumber: number; etag: string }> = [];
    const totalHash = createHash("sha256");

    try {
      let partNumber = 1;
      for (let offset = 0; offset < buf.length; offset += this.partSizeBytes) {
        const slice = buf.subarray(offset, Math.min(offset + this.partSizeBytes, buf.length));
        totalHash.update(slice);
        const etag = await this.uploadPart(key, uploadId, partNumber, slice, opts?.signal);
        parts.push({ partNumber, etag });
        partNumber++;
      }
      await this.completeMultipart(key, uploadId, parts, opts?.signal);
      this.headerCache.delete(key);
      return {
        key,
        storedBytes: buf.length,
        storedSha256: totalHash.digest("hex"),
        skippedDuplicate: false,
      };
    } catch (err) {
      await this.abortMultipartUploadBestEffort(key, uploadId);
      throw err;
    }
  }

  async putFile(key: string, filePath: string, opts?: BlobPutOpts): Promise<BlobPutResult> {
    assertValidVaultKey(key);
    if (opts?.signal?.aborted) throw opts.signal.reason ?? new Error("Aborted");

    const st = await stat(filePath);
    if (key.startsWith("personal/")) {
      const headerBuf = await readLeadingBytes(filePath, UTEV1_HEADER_BYTES);
      this.assertPersonalUtev1BeforePut(key, headerBuf, st.size);
    } else if (st.size > this.maxOriginalBytes) {
      throw new VaultTooLargeError(st.size, this.maxOriginalBytes);
    }

    const existing = await this.head(key, opts?.signal);
    if (existing.exists && (opts?.expectedBytes === undefined || existing.bytes === opts.expectedBytes)) {
      return { key, storedBytes: existing.bytes, skippedDuplicate: true };
    }

    const contentType = opts?.contentType ?? "application/octet-stream";
    const fh = await open(filePath, "r");
    let uploadId: string | null = null;

    try {
      if (st.size < this.multipartThresholdBytes) {
        const buf = Buffer.allocUnsafe(st.size);
        let filled = 0;
        while (filled < st.size) {
          const r = await fh.read(buf, filled, st.size - filled, filled);
          if (r.bytesRead === 0) break;
          filled += r.bytesRead;
        }
        const exactBuf = filled === st.size ? buf : buf.subarray(0, filled);
        return await this.putSingleBuffer(key, exactBuf, contentType, opts?.signal);
      }

      uploadId = await this.initiateMultipart(key, contentType, opts?.signal);
      // Single reusable part buffer keeps peak memory <= ~16 MiB even for 500 MiB uploads.
      const reusableBuf = Buffer.allocUnsafe(this.partSizeBytes);
      const totalHash = createHash("sha256");
      const parts: Array<{ partNumber: number; etag: string }> = [];
      let fileOffset = 0;
      let storedBytes = 0;
      let partNumber = 1;

      while (true) {
        let filled = 0;
        while (filled < this.partSizeBytes) {
          const r = await fh.read(reusableBuf, filled, this.partSizeBytes - filled, fileOffset + filled);
          if (r.bytesRead === 0) break;
          filled += r.bytesRead;
        }
        if (filled === 0) break;
        fileOffset += filled;
        storedBytes += filled;

        const partBuf = reusableBuf.subarray(0, filled);
        totalHash.update(partBuf);
        const etag = await this.uploadPart(key, uploadId, partNumber, partBuf, opts?.signal);
        parts.push({ partNumber, etag });
        partNumber++;
      }

      await this.completeMultipart(key, uploadId, parts, opts?.signal);
      this.headerCache.delete(key);
      return {
        key,
        storedBytes,
        storedSha256: totalHash.digest("hex"),
        skippedDuplicate: false,
      };
    } catch (err) {
      if (uploadId) {
        await this.abortMultipartUploadBestEffort(key, uploadId);
      }
      throw err;
    } finally {
      try { await fh.close(); } catch { /* ignore */ }
    }
  }

  /** Paginate ListMultipartUploads across <IsTruncated>true</IsTruncated> and abort uploads older than olderThanMs. */
  async abortStaleUploads(olderThanMs: number): Promise<number> {
    const cutoffMs = Date.now() - Math.max(0, olderThanMs);
    let aborted = 0;
    let keyMarker = "";
    let uploadIdMarker = "";

    for (let page = 0; page < 1000; page++) {
      const query: Array<[string, string]> = [["uploads", ""]];
      if (keyMarker) query.push(["key-marker", keyMarker]);
      if (uploadIdMarker) query.push(["upload-id-marker", uploadIdMarker]);

      const res = await this.signedFetch({
        method: "GET",
        key: "",
        query,
        payloadSha256: EMPTY_SHA256,
      });
      if (!res.ok) {
        throw new S3HttpError("GET", res.status, await this.readErrorBody(res));
      }
      const xml = await res.text();

      let lastKey = "";
      let lastUploadId = "";
      const uploadBlocks = xml.matchAll(/<Upload>([\s\S]*?)<\/Upload>/gi);
      for (const m of uploadBlocks) {
        const block = m[1] ?? "";
        const key = extractXmlTag(block, "Key") ?? "";
        const uploadId = extractXmlTag(block, "UploadId") ?? "";
        const initiated = extractXmlTag(block, "Initiated") ?? "";
        if (!key || !uploadId) continue;
        lastKey = key;
        lastUploadId = uploadId;
        const initiatedMs = Date.parse(initiated);
        if (Number.isFinite(initiatedMs) && initiatedMs <= cutoffMs) {
          const delRes = await this.signedFetch({
            method: "DELETE",
            key,
            query: [["uploadId", uploadId]],
            payloadSha256: EMPTY_SHA256,
            signal: AbortSignal.timeout(S3_ABORT_TIMEOUT_MS),
            timeoutMs: S3_ABORT_TIMEOUT_MS,
          });
          if (delRes.ok || delRes.status === 404) {
            aborted++;
          }
          try { await delRes.body?.cancel(); } catch { /* ignore */ }
        }
      }

      const isTruncated = /^true$/i.test(extractXmlTag(xml, "IsTruncated") ?? "");
      if (!isTruncated) break;

      const nextKeyMarker = extractXmlTag(xml, "NextKeyMarker") || lastKey;
      const nextUploadIdMarker = extractXmlTag(xml, "NextUploadIdMarker") || lastUploadId;
      if (!nextKeyMarker || (nextKeyMarker === keyMarker && nextUploadIdMarker === uploadIdMarker)) {
        break;
      }
      keyMarker = nextKeyMarker;
      uploadIdMarker = nextUploadIdMarker;
    }

    return aborted;
  }
}

/** Create a read-write Vault blob store (File or zero-dep Node 24 SigV4 S3/RustFS). */
export function createBlobStore(
  cfg: VaultConfig,
  opts?: BlobStoreFactoryOpts,
  s3Tuning?: S3BlobStoreTuning,
): BlobStore {
  const store: BlobStore =
    cfg.driver === "s3" ? new S3BlobStore(cfg, opts, s3Tuning) : new FileBlobStore(cfg, opts);
  blobStoreRuntimeMeta.set(store, { cfg, opts });
  return store;
}
