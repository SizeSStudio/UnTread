// Read-only Vault blob reader facade (allowed in HUB_KB_READONLY).
// Supports local FileBlobStore and zero-dep Node >= 24 SigV4 S3/RustFS with UTEV1 chunked AES-256-GCM decryption.
import { closeSync, createReadStream, fstatSync, openSync, readSync } from "node:fs";
import { stat } from "node:fs/promises";
import { homedir } from "node:os";
import { join, resolve, sep } from "node:path";
import { Readable, Transform } from "node:stream";
import {
  computeUtev1RangePlan,
  createUtev1DecryptStream,
  decryptUtev1RangeFrames,
  parseUtev1Header,
  parseUtev1HeaderPrefix,
  requirePersonalKek,
  resolvePersonalKek,
  Utev1HeaderCache,
  VaultEnvelopeError,
  type CachedUtev1Header,
} from "./envelope.ts";
import { EMPTY_SHA256, rfc3986Encode, signS3Request } from "./sigv4.ts";
import {
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  UTEV1_CHUNK_SIZE,
  UTEV1_HEADER_BYTES,
  VAULT_KEY_RE,
  VaultDecryptRequiredError,
  VaultInvalidKeyError,
  VaultKeyMissingError,
  VaultTooLargeError,
  type BlobHead,
  type BlobReadOpts,
  type BlobStoreFactoryOpts,
  type ReadOnlyBlobStore,
  type VaultConfig,
  type VaultS3Config,
} from "./types.ts";

export type {
  BlobEncoding,
  BlobHead,
  BlobReadOpts,
  BlobStoreFactoryOpts,
  PayloadEncoding,
  ReadOnlyBlobStore,
  VaultConfig,
  VaultS3Config,
} from "./types.ts";
export {
  computePreviewVaultKey,
  derivePreviewPdfFilename,
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  PREVIEW_MAX_SOURCE_BYTES,
  PREVIEWABLE_OFFICE_EXTS,
  resolvePreviewOfficeExt,
  UTEV1_CHUNK_SIZE,
  UTEV1_HEADER_BYTES,
  VAULT_KEY_RE,
  VaultDecryptRequiredError,
  VaultInvalidKeyError,
  VaultKeyMissingError,
  VaultTooLargeError,
} from "./types.ts";
export { VaultEnvelopeError } from "./envelope.ts";

export const DEFAULT_S3_REGION = "us-east-1";
export const DEFAULT_S3_ACCESS_KEY_ENV = "UT_S3_ACCESS_KEY";
export const DEFAULT_S3_SECRET_KEY_ENV = "UT_S3_SECRET_KEY";
export const DEFAULT_S3_CONNECT_TIMEOUT_MS = 10_000;
export const DEFAULT_S3_PART_TIMEOUT_MS = 30_000;

export class S3HttpError extends Error {
  readonly code = "VAULT_S3_HTTP_ERROR";
  readonly status: number;
  readonly method: string;
  readonly s3Code?: string;
  readonly bodySnippet?: string;

  constructor(method: string, status: number, bodySnippet = "") {
    const s3Code = /<Code>([^<]{1,64})<\/Code>/i.exec(bodySnippet)?.[1]?.trim();
    const detail = s3Code ? `${status} ${s3Code}` : `HTTP ${status}`;
    super(`S3 ${method} failed (${detail})`);
    this.name = "S3HttpError";
    this.status = status;
    this.method = method;
    if (s3Code) this.s3Code = s3Code;
    if (bodySnippet) this.bodySnippet = bodySnippet.slice(0, 300);
  }
}

export function expandHomeLocal(p: string): string {
  if (p === "~") return homedir();
  if (p.startsWith("~/")) return join(homedir(), p.slice(2));
  return p;
}

export function assertValidVaultKey(key: string): void {
  if (!VAULT_KEY_RE.test(key)) throw new VaultInvalidKeyError(key);
}

export function vaultKeyToLocalPath(localDir: string, key: string): string {
  assertValidVaultKey(key);
  const base = resolve(expandHomeLocal(localDir));
  const full = resolve(base, key);
  if (full !== base && !full.startsWith(base + sep)) {
    throw new VaultInvalidKeyError(key);
  }
  return full;
}

export function resolveVaultSecret(name: string, opts?: BlobStoreFactoryOpts): string | undefined {
  const fromFactory = opts?.getSecret?.(name);
  if (fromFactory !== undefined && fromFactory.trim() !== "") return fromFactory.trim();
  const fromEnv = process.env[name];
  if (fromEnv !== undefined && fromEnv.trim() !== "") return fromEnv.trim();
  return undefined;
}

export function resolveS3Credentials(
  s3: VaultS3Config,
  opts?: BlobStoreFactoryOpts,
): { accessKey: string; secretKey: string; region: string } {
  const accessEnv = s3.accessKeyEnv || DEFAULT_S3_ACCESS_KEY_ENV;
  const secretEnv = s3.secretKeyEnv || DEFAULT_S3_SECRET_KEY_ENV;
  const accessKey = resolveVaultSecret(accessEnv, opts);
  const secretKey = resolveVaultSecret(secretEnv, opts);
  if (!accessKey || !secretKey) {
    throw new Error(`Missing S3 credentials (${accessEnv} / ${secretEnv})`);
  }
  return {
    accessKey,
    secretKey,
    region: s3.region || DEFAULT_S3_REGION,
  };
}

export function buildS3Url(
  s3: VaultS3Config,
  key: string,
  query?: Array<[string, string]>,
): URL {
  const endpoint = s3.endpoint.trim().replace(/\/+$/, "");
  const url = new URL(endpoint);
  const forcePathStyle = s3.forcePathStyle !== false;
  const encodedKey = key
    ? key
        .split("/")
        .map((seg) => rfc3986Encode(seg))
        .join("/")
    : "";

  if (forcePathStyle) {
    const basePath = url.pathname.replace(/\/+$/, "");
    const bucketPart = rfc3986Encode(s3.bucket);
    url.pathname = encodedKey ? `${basePath}/${bucketPart}/${encodedKey}` : `${basePath}/${bucketPart}`;
  } else {
    url.hostname = `${s3.bucket}.${url.hostname}`;
    const basePath = url.pathname.replace(/\/+$/, "");
    url.pathname = encodedKey ? `${basePath}/${encodedKey}` : `${basePath}/`;
  }

  if (query) {
    for (const [k, v] of query) {
      url.searchParams.append(k, v);
    }
  }
  return url;
}

export function combineAbortSignals(callerSignal: AbortSignal | undefined, timeoutMs: number): AbortSignal {
  const timeoutSignal = AbortSignal.timeout(Math.max(100, timeoutMs));
  return callerSignal ? AbortSignal.any([callerSignal, timeoutSignal]) : timeoutSignal;
}

export function parseContentRangeTotal(contentRange: string | null): number | null {
  if (!contentRange) return null;
  const m = /^bytes\s+(?:\d+-\d+|\*)\/(\d+)$/i.exec(contentRange.trim());
  if (!m) return null;
  const total = Number(m[1]);
  return Number.isSafeInteger(total) && total >= 0 ? total : null;
}

function readExactFromFd(fd: number, offset: number, length: number): Buffer {
  if (length <= 0) return Buffer.alloc(0);
  const out = Buffer.allocUnsafe(length);
  let totalRead = 0;
  while (totalRead < length) {
    const n = readSync(fd, out, totalRead, length - totalRead, offset + totalRead);
    if (n <= 0) break;
    totalRead += n;
  }
  return totalRead === length ? out : out.subarray(0, totalRead);
}

function skipLeadingBytesStream(skipBytes: number): Transform {
  let remaining = skipBytes;
  return new Transform({
    transform(chunk: Buffer, _enc, cb) {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      if (remaining <= 0) {
        cb(null, buf);
        return;
      }
      if (buf.length <= remaining) {
        remaining -= buf.length;
        cb();
        return;
      }
      const slice = buf.subarray(remaining);
      remaining = 0;
      cb(null, slice);
    },
  });
}

function attachAbortToNodeStream(stream: Readable, signal?: AbortSignal): void {
  if (!signal) return;
  const onAbort = () => {
    stream.destroy(signal.reason instanceof Error ? signal.reason : new Error("Aborted"));
  };
  if (signal.aborted) {
    onAbort();
    return;
  }
  signal.addEventListener("abort", onAbort, { once: true });
  stream.once("close", () => signal.removeEventListener("abort", onAbort));
}

export class FileReadOnlyBlobStore implements ReadOnlyBlobStore {
  readonly driver = "file" as const;
  protected readonly cfg: VaultConfig;
  protected readonly opts?: BlobStoreFactoryOpts;
  protected readonly localDir: string;
  protected readonly headerCache = new Utev1HeaderCache();

  constructor(cfg: VaultConfig, opts?: BlobStoreFactoryOpts) {
    this.cfg = cfg;
    this.opts = opts;
    this.localDir = resolve(expandHomeLocal(cfg.localDir || join(homedir(), ".config", "ut", "vault")));
  }

  protected keyPath(key: string): string {
    return vaultKeyToLocalPath(this.localDir, key);
  }

  async head(key: string, signal?: AbortSignal): Promise<BlobHead> {
    assertValidVaultKey(key);
    if (signal?.aborted) throw signal.reason ?? new Error("Aborted");
    const fp = this.keyPath(key);
    try {
      const st = await stat(fp);
      if (!st.isFile()) return { exists: false, bytes: 0 };
      return { exists: true, bytes: st.size };
    } catch (err) {
      if ((err as NodeJS.ErrnoException)?.code === "ENOENT") return { exists: false, bytes: 0 };
      throw err;
    }
  }

  protected loadUtev1HeaderFromFile(key: string, fp: string): CachedUtev1Header {
    const cached = this.headerCache.get(key);
    if (cached) return cached;

    const kek = requirePersonalKek(this.cfg, this.opts);
    const fd = openSync(fp, "r");
    try {
      const st = fstatSync(fd);
      const headerBuf = readExactFromFd(fd, 0, UTEV1_HEADER_BYTES);
      const parsed = parseUtev1Header(headerBuf, key, kek);
      const expectedTotal = expectedUtev1Size(parsed.payloadBytes, parsed.chunkSize);
      if (st.size !== expectedTotal) {
        parsed.dek.fill(0);
        throw new VaultEnvelopeError(
          `UTEV1 file size mismatch for ${key} (got ${st.size}, expected ${expectedTotal})`,
        );
      }
      const entry: CachedUtev1Header = { ...parsed, storedTotal: st.size };
      this.headerCache.set(key, entry);
      return entry;
    } finally {
      closeSync(fd);
    }
  }

  async getRange(
    key: string,
    offset: number,
    len: number,
    opts?: BlobReadOpts,
  ): Promise<{ data: Buffer; total: number }> {
    assertValidVaultKey(key);
    if (key.startsWith("personal/preview/") && opts?.decrypt !== true) {
      throw new VaultDecryptRequiredError(key);
    }
    if (!Number.isSafeInteger(offset) || offset < 0) throw new RangeError(`Invalid offset: ${offset}`);
    if (!Number.isSafeInteger(len) || len < 0) throw new RangeError(`Invalid len: ${len}`);
    if (opts?.signal?.aborted) throw opts.signal.reason ?? new Error("Aborted");

    const fp = this.keyPath(key);
    if (opts?.decrypt === true) {
      const meta = this.loadUtev1HeaderFromFile(key, fp);
      const plan = computeUtev1RangePlan(meta, offset, len);
      if (plan.empty) return { data: Buffer.alloc(0), total: meta.payloadBytes };

      const fd = openSync(fp, "r");
      try {
        const cipherLen = plan.cipherEndInclusive - plan.cipherStart + 1;
        const cipherSlice = readExactFromFd(fd, plan.cipherStart, cipherLen);
        const data = decryptUtev1RangeFrames(cipherSlice, meta, key, plan);
        return { data, total: meta.payloadBytes };
      } finally {
        closeSync(fd);
      }
    }

    const fd = openSync(fp, "r");
    try {
      const st = fstatSync(fd);
      const total = st.size;
      if (offset >= total || len === 0) return { data: Buffer.alloc(0), total };
      const toRead = Math.min(len, total - offset);
      const data = readExactFromFd(fd, offset, toRead);
      return { data, total };
    } finally {
      closeSync(fd);
    }
  }

  async getStream(
    key: string,
    opts?: BlobReadOpts,
  ): Promise<{ stream: NodeJS.ReadableStream; total: number }> {
    assertValidVaultKey(key);
    if (key.startsWith("personal/preview/") && opts?.decrypt !== true) {
      throw new VaultDecryptRequiredError(key);
    }
    if (opts?.signal?.aborted) throw opts.signal.reason ?? new Error("Aborted");
    const fp = this.keyPath(key);

    if (opts?.decrypt === true) {
      const meta = this.loadUtev1HeaderFromFile(key, fp);
      if (meta.payloadBytes === 0) {
        return { stream: Readable.from([]), total: 0 };
      }
      const raw = createReadStream(fp, { start: UTEV1_HEADER_BYTES });
      const stream = createUtev1DecryptStream(raw, meta, key, opts.signal);
      return { stream, total: meta.payloadBytes };
    }

    const st = await stat(fp);
    const stream = createReadStream(fp);
    attachAbortToNodeStream(stream, opts?.signal);
    return { stream, total: st.size };
  }

  async readUtev1Meta(
    key: string,
    signal?: AbortSignal,
  ): Promise<{ flags: number; payloadBytes: number; chunkSize: number }> {
    assertValidVaultKey(key);
    if (signal?.aborted) throw signal.reason ?? new Error("Aborted");
    const fp = this.keyPath(key);
    const fd = openSync(fp, "r");
    try {
      const st = fstatSync(fd);
      const headerBuf = readExactFromFd(fd, 0, UTEV1_HEADER_BYTES);
      const kek = resolvePersonalKek(this.cfg, this.opts);
      if (kek) {
        const parsed = parseUtev1Header(headerBuf, key, kek);
        try {
          const expectedTotal = expectedUtev1Size(parsed.payloadBytes, parsed.chunkSize);
          if (st.size !== expectedTotal) {
            throw new VaultEnvelopeError(
              `UTEV1 file size mismatch for ${key} (got ${st.size}, expected ${expectedTotal})`,
            );
          }
          return { flags: parsed.flags, payloadBytes: parsed.payloadBytes, chunkSize: parsed.chunkSize };
        } finally {
          parsed.dek.fill(0);
        }
      }
      const prefix = parseUtev1HeaderPrefix(headerBuf);
      const expectedTotal = expectedUtev1Size(prefix.payloadBytes, prefix.chunkSize);
      if (st.size !== expectedTotal) {
        throw new VaultEnvelopeError(
          `UTEV1 file size mismatch for ${key} (got ${st.size}, expected ${expectedTotal})`,
        );
      }
      return { flags: prefix.flags, payloadBytes: prefix.payloadBytes, chunkSize: prefix.chunkSize };
    } finally {
      closeSync(fd);
    }
  }

  close(): void {
    this.headerCache.clear();
  }
}

export class S3ReadOnlyBlobStore implements ReadOnlyBlobStore {
  readonly driver = "s3" as const;
  protected readonly cfg: VaultConfig;
  protected readonly opts?: BlobStoreFactoryOpts;
  protected readonly headerCache = new Utev1HeaderCache();

  constructor(cfg: VaultConfig, opts?: BlobStoreFactoryOpts) {
    this.cfg = cfg;
    this.opts = opts;
  }

  protected requireS3Config(): VaultS3Config {
    const s3 = this.cfg.s3;
    if (!s3 || !s3.endpoint || !s3.bucket) {
      throw new Error("Vault S3 configuration is missing endpoint or bucket");
    }
    return s3;
  }

  protected async signedFetch(params: {
    method: string;
    key: string;
    query?: Array<[string, string]>;
    headers?: Record<string, string | undefined>;
    body?: Buffer | Uint8Array | string;
    payloadSha256: string;
    signal?: AbortSignal;
    timeoutMs?: number;
  }): Promise<Response> {
    const s3 = this.requireS3Config();
    const { accessKey, secretKey, region } = resolveS3Credentials(s3, this.opts);
    const url = buildS3Url(s3, params.key, params.query);
    const signed = signS3Request({
      method: params.method,
      url,
      region,
      accessKey,
      secretKey,
      payloadSha256: params.payloadSha256,
      headers: params.headers,
    });
    const timeoutMs = params.timeoutMs ?? s3.connectTimeoutMs ?? DEFAULT_S3_CONNECT_TIMEOUT_MS;
    const signal = combineAbortSignals(params.signal, timeoutMs);
    return fetch(url, {
      method: params.method,
      headers: signed.headers,
      body: params.body !== undefined ? (params.body as unknown as NonNullable<Parameters<typeof fetch>[1]>["body"]) : undefined,
      signal,
      redirect: "error",
    });
  }

  protected async readErrorBody(res: Response): Promise<string> {
    try {
      const txt = await res.text();
      return txt.slice(0, 500);
    } catch {
      return "";
    }
  }

  async head(key: string, signal?: AbortSignal): Promise<BlobHead> {
    assertValidVaultKey(key);
    const res = await this.signedFetch({
      method: "HEAD",
      key,
      payloadSha256: EMPTY_SHA256,
      signal,
    });
    if (res.status === 404) {
      try { await res.body?.cancel(); } catch { /* ignore */ }
      return { exists: false, bytes: 0 };
    }
    if (!res.ok) {
      throw new S3HttpError("HEAD", res.status, await this.readErrorBody(res));
    }
    try { await res.body?.cancel(); } catch { /* ignore */ }
    const bytes = Number(res.headers.get("content-length") ?? 0);
    const etag = res.headers.get("etag") ?? undefined;
    return {
      exists: true,
      bytes: Number.isFinite(bytes) && bytes >= 0 ? bytes : 0,
      ...(etag ? { etag } : {}),
    };
  }

  protected async fetchUtev1HeaderBytes(
    key: string,
    signal?: AbortSignal,
  ): Promise<{ headerBuf: Buffer; storedTotal: number }> {
    const res = await this.signedFetch({
      method: "GET",
      key,
      headers: { range: `bytes=0-${UTEV1_HEADER_BYTES - 1}` },
      payloadSha256: EMPTY_SHA256,
      signal,
    });
    if (res.status !== 206 && res.status !== 200) {
      throw new S3HttpError("GET", res.status, await this.readErrorBody(res));
    }
    const raw = Buffer.from(await res.arrayBuffer());
    const storedTotal =
      res.status === 206
        ? (parseContentRangeTotal(res.headers.get("content-range")) ?? raw.length)
        : raw.length;
    const headerBuf = raw.length >= UTEV1_HEADER_BYTES ? raw.subarray(0, UTEV1_HEADER_BYTES) : raw;
    return { headerBuf, storedTotal };
  }

  protected async loadUtev1HeaderCached(key: string, signal?: AbortSignal): Promise<CachedUtev1Header> {
    const cached = this.headerCache.get(key);
    if (cached) return cached;

    const kek = requirePersonalKek(this.cfg, this.opts);
    const { headerBuf, storedTotal } = await this.fetchUtev1HeaderBytes(key, signal);
    const parsed = parseUtev1Header(headerBuf, key, kek);
    const expectedTotal = expectedUtev1Size(parsed.payloadBytes, parsed.chunkSize);
    if (storedTotal !== expectedTotal) {
      parsed.dek.fill(0);
      throw new VaultEnvelopeError(
        `UTEV1 object size mismatch for ${key} (got ${storedTotal}, expected ${expectedTotal})`,
      );
    }
    const entry: CachedUtev1Header = { ...parsed, storedTotal };
    this.headerCache.set(key, entry);
    return entry;
  }

  async getRange(
    key: string,
    offset: number,
    len: number,
    opts?: BlobReadOpts,
  ): Promise<{ data: Buffer; total: number }> {
    assertValidVaultKey(key);
    if (key.startsWith("personal/") && opts?.decrypt !== true) {
      throw new VaultDecryptRequiredError(key);
    }
    if (!Number.isSafeInteger(offset) || offset < 0) throw new RangeError(`Invalid offset: ${offset}`);
    if (!Number.isSafeInteger(len) || len < 0) throw new RangeError(`Invalid len: ${len}`);

    if (opts?.decrypt === true) {
      const meta = await this.loadUtev1HeaderCached(key, opts.signal);
      const plan = computeUtev1RangePlan(meta, offset, len);
      if (plan.empty) return { data: Buffer.alloc(0), total: meta.payloadBytes };

      const res = await this.signedFetch({
        method: "GET",
        key,
        headers: { range: `bytes=${plan.cipherStart}-${plan.cipherEndInclusive}` },
        payloadSha256: EMPTY_SHA256,
        signal: opts.signal,
        timeoutMs: this.cfg.s3?.partTimeoutMs ?? DEFAULT_S3_PART_TIMEOUT_MS,
      });
      if (res.status !== 206 && res.status !== 200) {
        throw new S3HttpError("GET", res.status, await this.readErrorBody(res));
      }
      const raw = Buffer.from(await res.arrayBuffer());
      const cipherSlice =
        res.status === 200
          ? raw.subarray(plan.cipherStart, plan.cipherEndInclusive + 1)
          : raw;
      const data = decryptUtev1RangeFrames(cipherSlice, meta, key, plan);
      return { data, total: meta.payloadBytes };
    }

    if (len === 0) {
      const h = await this.head(key, opts?.signal);
      if (!h.exists) throw new S3HttpError("GET", 404, "<Code>NoSuchKey</Code>");
      return { data: Buffer.alloc(0), total: h.bytes };
    }

    const res = await this.signedFetch({
      method: "GET",
      key,
      headers: { range: `bytes=${offset}-${offset + len - 1}` },
      payloadSha256: EMPTY_SHA256,
      signal: opts?.signal,
      timeoutMs: this.cfg.s3?.partTimeoutMs ?? DEFAULT_S3_PART_TIMEOUT_MS,
    });
    if (res.status === 416) {
      const totalFromHdr = parseContentRangeTotal(res.headers.get("content-range"));
      try { await res.body?.cancel(); } catch { /* ignore */ }
      const total = totalFromHdr ?? (await this.head(key, opts?.signal)).bytes;
      return { data: Buffer.alloc(0), total };
    }
    if (res.status === 206) {
      const data = Buffer.from(await res.arrayBuffer());
      const total = parseContentRangeTotal(res.headers.get("content-range")) ?? offset + data.length;
      return { data, total };
    }
    if (res.status === 200) {
      const full = Buffer.from(await res.arrayBuffer());
      const total = full.length;
      const data = offset >= total ? Buffer.alloc(0) : Buffer.from(full.subarray(offset, Math.min(total, offset + len)));
      return { data, total };
    }
    throw new S3HttpError("GET", res.status, await this.readErrorBody(res));
  }

  async getStream(
    key: string,
    opts?: BlobReadOpts,
  ): Promise<{ stream: NodeJS.ReadableStream; total: number }> {
    assertValidVaultKey(key);
    if (key.startsWith("personal/") && opts?.decrypt !== true) {
      throw new VaultDecryptRequiredError(key);
    }

    if (opts?.decrypt === true) {
      const meta = await this.loadUtev1HeaderCached(key, opts.signal);
      if (meta.payloadBytes === 0) {
        return { stream: Readable.from([]), total: 0 };
      }

      const streamAc = new AbortController();
      const forwardAbort = () => streamAc.abort(opts.signal?.reason);
      if (opts.signal?.aborted) {
        streamAc.abort(opts.signal.reason);
      } else {
        opts.signal?.addEventListener("abort", forwardAbort, { once: true });
      }

      const res = await this.signedFetch({
        method: "GET",
        key,
        headers: { range: `bytes=${UTEV1_HEADER_BYTES}-${meta.storedTotal - 1}` },
        payloadSha256: EMPTY_SHA256,
        signal: streamAc.signal,
        timeoutMs: Math.max(this.cfg.s3?.partTimeoutMs ?? DEFAULT_S3_PART_TIMEOUT_MS, 120_000),
      });
      if (res.status !== 206 && res.status !== 200) {
        opts.signal?.removeEventListener("abort", forwardAbort);
        throw new S3HttpError("GET", res.status, await this.readErrorBody(res));
      }
      const webBody = res.body;
      const rawNode = webBody ? Readable.fromWeb(webBody as never) : Readable.from([]);
      let framesInput: NodeJS.ReadableStream = rawNode;
      if (res.status === 200) {
        const skip = skipLeadingBytesStream(UTEV1_HEADER_BYTES);
        rawNode.on("error", (err) => skip.destroy(err));
        skip.once("close", () => rawNode.destroy());
        framesInput = rawNode.pipe(skip);
      }
      const decrypted = createUtev1DecryptStream(framesInput, meta, key, streamAc.signal);
      decrypted.once("close", () => {
        opts.signal?.removeEventListener("abort", forwardAbort);
        if (!streamAc.signal.aborted) streamAc.abort();
      });
      return { stream: decrypted, total: meta.payloadBytes };
    }

    const res = await this.signedFetch({
      method: "GET",
      key,
      payloadSha256: EMPTY_SHA256,
      signal: opts?.signal,
      timeoutMs: Math.max(this.cfg.s3?.partTimeoutMs ?? DEFAULT_S3_PART_TIMEOUT_MS, 120_000),
    });
    if (!res.ok) {
      throw new S3HttpError("GET", res.status, await this.readErrorBody(res));
    }
    const total = Number(res.headers.get("content-length") ?? 0);
    const stream = res.body ? Readable.fromWeb(res.body as never) : Readable.from([]);
    attachAbortToNodeStream(stream, opts?.signal);
    return { stream, total: Number.isFinite(total) && total >= 0 ? total : 0 };
  }

  async readUtev1Meta(
    key: string,
    signal?: AbortSignal,
  ): Promise<{ flags: number; payloadBytes: number; chunkSize: number }> {
    assertValidVaultKey(key);
    const { headerBuf, storedTotal } = await this.fetchUtev1HeaderBytes(key, signal);
    const kek = resolvePersonalKek(this.cfg, this.opts);
    if (kek) {
      const parsed = parseUtev1Header(headerBuf, key, kek);
      try {
        const expectedTotal = expectedUtev1Size(parsed.payloadBytes, parsed.chunkSize);
        if (storedTotal !== expectedTotal) {
          throw new VaultEnvelopeError(
            `UTEV1 object size mismatch for ${key} (got ${storedTotal}, expected ${expectedTotal})`,
          );
        }
        return { flags: parsed.flags, payloadBytes: parsed.payloadBytes, chunkSize: parsed.chunkSize };
      } finally {
        parsed.dek.fill(0);
      }
    }
    const prefix = parseUtev1HeaderPrefix(headerBuf);
    const expectedTotal = expectedUtev1Size(prefix.payloadBytes, prefix.chunkSize);
    if (storedTotal !== expectedTotal) {
      throw new VaultEnvelopeError(
        `UTEV1 object size mismatch for ${key} (got ${storedTotal}, expected ${expectedTotal})`,
      );
    }
    return { flags: prefix.flags, payloadBytes: prefix.payloadBytes, chunkSize: prefix.chunkSize };
  }

  close(): void {
    this.headerCache.clear();
  }
}

/** Create a read-only Vault blob store (File or zero-dep Node 24 SigV4 S3/RustFS). */
export function createReadOnlyBlobStore(
  cfg: VaultConfig,
  opts?: BlobStoreFactoryOpts,
): ReadOnlyBlobStore {
  if (cfg.driver === "s3") {
    return new S3ReadOnlyBlobStore(cfg, opts);
  }
  return new FileReadOnlyBlobStore(cfg, opts);
}
