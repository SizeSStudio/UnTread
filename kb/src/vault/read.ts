// Read-only Vault blob reader facade (allowed in HUB_KB_READONLY).
// Wave 1-0 compilable stub — completed with FileBlobStore / S3BlobStore RO readers in w1-vault.
import {
  VaultDecryptRequiredError,
  VaultInvalidKeyError,
  VAULT_KEY_RE,
  type BlobHead,
  type BlobReadOpts,
  type BlobStoreFactoryOpts,
  type ReadOnlyBlobStore,
  type VaultConfig,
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
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  UTEV1_CHUNK_SIZE,
  UTEV1_HEADER_BYTES,
  VAULT_KEY_RE,
  VaultDecryptRequiredError,
  VaultInvalidKeyError,
  VaultKeyMissingError,
  VaultTooLargeError,
} from "./types.ts";

/** Create a read-only Vault blob store (Wave 1-0 stub; w1-vault supplies full file/S3 implementations). */
export function createReadOnlyBlobStore(
  cfg: VaultConfig,
  _opts?: BlobStoreFactoryOpts,
): ReadOnlyBlobStore {
  const driver = cfg.driver;
  const assertValidKey = (key: string): void => {
    if (!VAULT_KEY_RE.test(key)) throw new VaultInvalidKeyError(key);
  };
  return {
    driver,
    async head(key: string, _signal?: AbortSignal): Promise<BlobHead> {
      assertValidKey(key);
      return { exists: false, bytes: 0 };
    },
    async getRange(
      key: string,
      _offset: number,
      _len: number,
      opts?: BlobReadOpts,
    ): Promise<{ data: Buffer; total: number }> {
      assertValidKey(key);
      if (driver === "s3" && key.startsWith("personal/") && opts?.decrypt !== true) {
        throw new VaultDecryptRequiredError(key);
      }
      throw new Error(`Vault read store (${driver}) is not initialized yet for key: ${key}`);
    },
    async getStream(
      key: string,
      opts?: BlobReadOpts,
    ): Promise<{ stream: NodeJS.ReadableStream; total: number }> {
      assertValidKey(key);
      if (driver === "s3" && key.startsWith("personal/") && opts?.decrypt !== true) {
        throw new VaultDecryptRequiredError(key);
      }
      throw new Error(`Vault read store (${driver}) is not initialized yet for key: ${key}`);
    },
    async readUtev1Meta(
      key: string,
      _signal?: AbortSignal,
    ): Promise<{ flags: number; payloadBytes: number; chunkSize: number }> {
      assertValidKey(key);
      throw new Error(`Vault read store (${driver}) is not initialized yet for key: ${key}`);
    },
    close(): void {
      // no-op in Wave 1-0 stub
    },
  };
}
