// Read-only & read-write Vault blob store contracts (Wave 1-0 finalized types, allowed in HUB_KB_READONLY).
// Zero runtime dependencies — Node >= 24 erasable TypeScript only.

export const VAULT_KEY_RE =
  /^(?:work|personal)\/[0-9a-f]{2}\/[0-9a-f]{64}$|^sessions\/[0-9a-f]{2}\/[0-9a-f]{64}\.jsonl\.gz$|^preview\/[0-9a-f]{64}\.pdf$/;

export const MAX_ORIGINAL_BYTES = 524_288_000; // 500 MiB
export const UTEV1_CHUNK_SIZE = 524_288; // 512 KiB
export const UTEV1_HEADER_BYTES = 80;
export const UTEV1_FRAME_OVERHEAD = 20; // 4-byte uint32be ptLen + 16-byte GCM tag

export type BlobEncoding = "identity" | "gzip" | "aes256gcm" | "gzip+aes256gcm";
export type PayloadEncoding = "identity" | "gzip";

/** Exact stored byte length of a UTEV1 chunked AES-256-GCM object (0-byte safe). */
export function expectedUtev1Size(payloadBytes: number, chunkSize: number = UTEV1_CHUNK_SIZE): number {
  const safePayload = Math.max(0, Math.floor(payloadBytes));
  const totalFrames = safePayload === 0 ? 0 : Math.ceil(safePayload / chunkSize);
  return UTEV1_HEADER_BYTES + safePayload + UTEV1_FRAME_OVERHEAD * totalFrames;
}

export interface VaultS3Config {
  endpoint: string;          // e.g. "http://127.0.0.1:9000"
  bucket: string;            // e.g. "untread-kb"
  region?: string;           // default "us-east-1"
  forcePathStyle?: boolean;  // default true
  accessKeyEnv?: string;     // default "UT_S3_ACCESS_KEY" (secret name, NEVER literal value)
  secretKeyEnv?: string;     // default "UT_S3_SECRET_KEY" (secret name, NEVER literal value)
  connectTimeoutMs?: number; // default 10_000
  partTimeoutMs?: number;    // default 30_000
}

export interface VaultConfig {
  driver: "file" | "s3";     // Wave 1-2 Mac: "file"; VPS: "s3"
  localDir?: string;         // FileBlobStore root (default "<dbDir>/vault", mode 0700)
  spoolDir?: string;         // Temp staging for 2-pass/retry (default "<dbDir>/vault-spool", mode 0700)
  s3?: VaultS3Config;
  personalKeyFile?: string;  // Optional 0600 path for 32-byte base64 KEK
  maxOriginalBytes?: number; // default 524_288_000 (500 MiB)
}

export interface BlobStoreFactoryOpts {
  getSecret?: (name: string) => string | undefined;
}

export interface BlobHead {
  exists: boolean;
  bytes: number;
  etag?: string;
}

export interface BlobPutOpts {
  contentType?: string;
  expectedBytes?: number;
  signal?: AbortSignal;
}

export interface BlobPutResult {
  key: string;
  storedBytes: number;
  storedSha256?: string;     // Omitted on skippedDuplicate: true
  skippedDuplicate: boolean;
}

export interface BlobReadOpts {
  /** Authoritative decrypt switch driven by `artifacts`/`artifact_versions.blob_encoding` (`aes256gcm` | `gzip+aes256gcm`), NEVER magic-byte sniffing. */
  decrypt?: boolean;
  signal?: AbortSignal;
}

/** Read-only surface allowed in HUB_KB_READONLY (`kb/src/vault/read.ts`). */
export interface ReadOnlyBlobStore {
  readonly driver: "file" | "s3";
  head(key: string, signal?: AbortSignal): Promise<BlobHead>;
  /** S3BlobStore MUST fail closed (throw `VaultDecryptRequiredError`) when `key.startsWith("personal/") && opts?.decrypt !== true`. FileBlobStore decrypts ONLY when `opts?.decrypt === true`. */
  getRange(key: string, offset: number, len: number, opts?: BlobReadOpts): Promise<{ data: Buffer; total: number }>;
  getStream(key: string, opts?: BlobReadOpts): Promise<{ stream: NodeJS.ReadableStream; total: number }>;
  /** Validates 80-byte UTEV1 header (including GCM wrapTag over header[0..19] when KEK is configured) and returns metadata. */
  readUtev1Meta?(key: string, signal?: AbortSignal): Promise<{ flags: number; payloadBytes: number; chunkSize: number }>;
  close?(): void;
}

/** Full read-write surface used strictly by kb/ and node/ (`kb/src/vault/store.ts`). */
export interface BlobStore extends ReadOnlyBlobStore {
  putBuffer(key: string, buf: Buffer, opts?: BlobPutOpts): Promise<BlobPutResult>;
  putFile(key: string, filePath: string, opts?: BlobPutOpts): Promise<BlobPutResult>;
  abortStaleUploads?(olderThanMs: number): Promise<number>;
}

/** Metadata recorded on an artifact after Phase 1 Vault archival. */
export interface ArchivedBlobMeta {
  blobKey: string;
  blobSha256: string;
  blobEncoding: BlobEncoding;
  blobBytes: number;
  originalBytes: number;
  blobMime: string;
  vaultStatus: "none" | "pending" | "stored" | "failed";
}

export class VaultDecryptRequiredError extends Error {
  readonly code = "VAULT_DECRYPT_REQUIRED";
  readonly key: string;
  constructor(key: string) {
    super(`Refusing raw unencrypted read of personal vault key without decrypt=true: ${key}`);
    this.name = "VaultDecryptRequiredError";
    this.key = key;
  }
}

export class VaultKeyMissingError extends Error {
  readonly code = "VAULT_KEY_MISSING";
  constructor(message = "UT_VAULT_PERSONAL_KEY is missing or invalid (expected 32-byte base64 key)") {
    super(message);
    this.name = "VaultKeyMissingError";
  }
}

export class VaultTooLargeError extends Error {
  readonly code = "VAULT_TOO_LARGE";
  readonly bytes: number;
  readonly limitBytes: number;
  constructor(bytes: number, limitBytes: number = MAX_ORIGINAL_BYTES) {
    super(`Vault object size ${bytes} exceeds maximum allowed ${limitBytes} bytes`);
    this.name = "VaultTooLargeError";
    this.bytes = bytes;
    this.limitBytes = limitBytes;
  }
}

export class VaultInvalidKeyError extends Error {
  readonly code = "VAULT_INVALID_KEY";
  readonly key: string;
  constructor(key: string) {
    super(`Invalid vault key: ${key}`);
    this.name = "VaultInvalidKeyError";
    this.key = key;
  }
}
