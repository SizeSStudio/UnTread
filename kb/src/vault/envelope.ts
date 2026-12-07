// UTEV1 chunked AES-256-GCM envelope encryption & O(1)-RAM range/stream decryption.
// Zero runtime dependencies — Node >= 24 built-ins only.
//
// Binary layout (80-byte header + sequential frames):
//   [0..5]   Magic ASCII "UTEV1\0" (6B)
//   [6]      flags uint8 (0x01 = raw payload, 0x02 = gzip-compressed payload)
//   [7]      reserved 0x00 (1B)
//   [8..15]  payloadBytes uint64be (unencrypted payload length; 0-byte safe)
//   [16..19] chunkSize uint32be (default 524288 = 512 KiB)
//   [20..31] wrapIv (12 random bytes)
//   [32..63] wrappedDek (32B AES-256-GCM ciphertext; AAD = "UTEV1:dek:" + blobKey || header[0..19])
//   [64..79] wrapTag (16B GCM tag)
//   Frames i = 0 .. totalFrames - 1:
//     [ptLen: uint32be (4B)][ct: ptLen bytes][tag: 16B]
//     nonce = [0, 0, 0, 0, uint64be(i)]
//     AAD   = "UTEV1:chunk:" + blobKey || uint64be(i) || [isLast ? 1 : 0]
import { createCipheriv, createDecipheriv, randomBytes } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { open, unlink } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import {
  expectedUtev1Size,
  UTEV1_CHUNK_SIZE,
  UTEV1_FRAME_OVERHEAD,
  UTEV1_HEADER_BYTES,
  VaultKeyMissingError,
  type BlobStoreFactoryOpts,
  type VaultConfig,
} from "./types.ts";

export const UTEV1_MAGIC = Buffer.from("UTEV1\0", "ascii");
export const UTEV1_FLAG_RAW = 0x01 as const;
export const UTEV1_FLAG_GZIP = 0x02 as const;
export const UTEV1_HEADER_LRU_LIMIT = 64;
export const UTEV1_MAX_CHUNK_SIZE = 16 * 1024 * 1024;
export const PERSONAL_KEY_ENV = "UT_VAULT_PERSONAL_KEY";

export type Utev1Flags = typeof UTEV1_FLAG_RAW | typeof UTEV1_FLAG_GZIP;

export class VaultEnvelopeError extends Error {
  readonly code = "VAULT_ENVELOPE_ERROR";
  constructor(message: string) {
    super(message);
    this.name = "VaultEnvelopeError";
  }
}

export interface Utev1HeaderPrefix {
  flags: Utev1Flags;
  payloadBytes: number;
  chunkSize: number;
  totalFrames: number;
}

export interface ParsedUtev1Header extends Utev1HeaderPrefix {
  dek: Buffer;
}

export interface CachedUtev1Header extends ParsedUtev1Header {
  storedTotal: number;
}

export interface Utev1RangePlan {
  empty: boolean;
  clampedLen: number;
  startIdx: number;
  endIdx: number;
  cipherStart: number;
  cipherEndInclusive: number;
  sliceOffsetInFirstFrame: number;
}

function expandHomeLocal(p: string): string {
  if (p === "~") return homedir();
  if (p.startsWith("~/")) return join(homedir(), p.slice(2));
  return p;
}

const STRICT_B64_32_RE = /^[A-Za-z0-9+/]{43}=$/;

/** Parse and validate a 32-byte base64 Master KEK without ever echoing key material in errors. */
export function parsePersonalKek(raw: string): Buffer {
  const trimmed = raw.trim();
  const normalized = trimmed.length === 43 ? `${trimmed}=` : trimmed;
  if (!STRICT_B64_32_RE.test(normalized)) {
    throw new VaultKeyMissingError("UT_VAULT_PERSONAL_KEY is invalid (expected 32-byte base64 key)");
  }
  const buf = Buffer.from(normalized, "base64");
  if (buf.length !== 32) {
    throw new VaultKeyMissingError("UT_VAULT_PERSONAL_KEY is invalid (expected 32-byte base64 key)");
  }
  return buf;
}

/**
 * Resolve the optional 32-byte Master KEK following the locked precedence order:
 *   1. opts.getSecret("UT_VAULT_PERSONAL_KEY")
 *   2. cfg.personalKeyFile (0600 key file)
 *   3. process.env.UT_VAULT_PERSONAL_KEY
 * Returns null if no source provides a key; throws VaultKeyMissingError if a provided key is invalid.
 */
export function resolvePersonalKek(
  cfg?: Pick<VaultConfig, "personalKeyFile">,
  opts?: BlobStoreFactoryOpts,
): Buffer | null {
  const fromFactory = opts?.getSecret?.(PERSONAL_KEY_ENV);
  if (fromFactory !== undefined && fromFactory.trim() !== "") {
    return parsePersonalKek(fromFactory);
  }
  if (cfg?.personalKeyFile && cfg.personalKeyFile.trim() !== "") {
    const keyPath = expandHomeLocal(cfg.personalKeyFile.trim());
    if (existsSync(keyPath)) {
      let raw: string;
      try {
        raw = readFileSync(keyPath, "utf8");
      } catch {
        throw new VaultKeyMissingError("Failed to read vault personalKeyFile");
      }
      if (raw.trim() !== "") return parsePersonalKek(raw);
    }
  }
  const fromEnv = process.env[PERSONAL_KEY_ENV];
  if (fromEnv !== undefined && fromEnv.trim() !== "") {
    return parsePersonalKek(fromEnv);
  }
  return null;
}

export function requirePersonalKek(
  cfg?: Pick<VaultConfig, "personalKeyFile">,
  opts?: BlobStoreFactoryOpts,
): Buffer {
  const kek = resolvePersonalKek(cfg, opts);
  if (!kek) throw new VaultKeyMissingError();
  return kek;
}

function uint64Be(n: number): Buffer {
  const b = Buffer.allocUnsafe(8);
  b.writeBigUInt64BE(BigInt(n), 0);
  return b;
}

function buildDekAad(blobKey: string, headerPrefix20: Buffer): Buffer {
  return Buffer.concat([Buffer.from(`UTEV1:dek:${blobKey}`, "utf8"), headerPrefix20]);
}

function buildFrameNonce(frameIndex: number): Buffer {
  const nonce = Buffer.alloc(12);
  nonce.writeBigUInt64BE(BigInt(frameIndex), 4);
  return nonce;
}

function buildFrameAad(blobKey: string, frameIndex: number, isLast: boolean): Buffer {
  return Buffer.concat([
    Buffer.from(`UTEV1:chunk:${blobKey}`, "utf8"),
    uint64Be(frameIndex),
    Buffer.from([isLast ? 1 : 0]),
  ]);
}

function validateChunkSize(chunkSize: number): number {
  if (!Number.isInteger(chunkSize) || chunkSize < 1 || chunkSize > UTEV1_MAX_CHUNK_SIZE) {
    throw new VaultEnvelopeError(`Invalid UTEV1 chunkSize: ${chunkSize}`);
  }
  return chunkSize;
}

/** Validate the 20-byte structural prefix of an 80-byte UTEV1 header (no KEK required). */
export function parseUtev1HeaderPrefix(headerBuf: Buffer): Utev1HeaderPrefix {
  if (headerBuf.length < UTEV1_HEADER_BYTES) {
    throw new VaultEnvelopeError(`Truncated UTEV1 header (${headerBuf.length} < ${UTEV1_HEADER_BYTES})`);
  }
  if (!headerBuf.subarray(0, 6).equals(UTEV1_MAGIC)) {
    throw new VaultEnvelopeError("Invalid UTEV1 magic bytes");
  }
  const flags = headerBuf[6];
  if (flags !== UTEV1_FLAG_RAW && flags !== UTEV1_FLAG_GZIP) {
    throw new VaultEnvelopeError(`Unsupported UTEV1 flags: ${String(flags)}`);
  }
  const reserved = headerBuf[7];
  if (reserved !== 0) {
    throw new VaultEnvelopeError(`Non-zero UTEV1 reserved byte: ${String(reserved)}`);
  }
  const payloadBig = headerBuf.readBigUInt64BE(8);
  if (payloadBig > BigInt(Number.MAX_SAFE_INTEGER)) {
    throw new VaultEnvelopeError("UTEV1 payloadBytes exceeds MAX_SAFE_INTEGER");
  }
  const payloadBytes = Number(payloadBig);
  const chunkSize = validateChunkSize(headerBuf.readUInt32BE(16));
  const totalFrames = payloadBytes === 0 ? 0 : Math.ceil(payloadBytes / chunkSize);
  return { flags, payloadBytes, chunkSize, totalFrames };
}

/** Validate and cryptographically authenticate an 80-byte UTEV1 header (including header[0..19] via wrapTag). */
export function parseUtev1Header(headerBuf: Buffer, blobKey: string, kek: Buffer): ParsedUtev1Header {
  if (kek.length !== 32) {
    throw new VaultKeyMissingError("UT_VAULT_PERSONAL_KEY must be 32 bytes");
  }
  const prefix = parseUtev1HeaderPrefix(headerBuf);
  const wrapIv = headerBuf.subarray(20, 32);
  const wrappedDek = headerBuf.subarray(32, 64);
  const wrapTag = headerBuf.subarray(64, 80);

  try {
    const decipher = createDecipheriv("aes-256-gcm", kek, wrapIv);
    decipher.setAAD(buildDekAad(blobKey, headerBuf.subarray(0, 20)));
    decipher.setAuthTag(wrapTag);
    const dek = Buffer.concat([decipher.update(wrappedDek), decipher.final()]);
    if (dek.length !== 32) {
      throw new VaultEnvelopeError("Unwrapped UTEV1 DEK has invalid length");
    }
    return { ...prefix, dek };
  } catch (err) {
    if (err instanceof VaultEnvelopeError) throw err;
    throw new VaultEnvelopeError("UTEV1 header authentication failed");
  }
}

function buildHeaderAndDek(
  blobKey: string,
  kek: Buffer,
  flags: Utev1Flags,
  payloadBytes: number,
  chunkSize: number,
): { header: Buffer; dek: Buffer } {
  if (kek.length !== 32) {
    throw new VaultKeyMissingError("UT_VAULT_PERSONAL_KEY must be 32 bytes");
  }
  if (!Number.isSafeInteger(payloadBytes) || payloadBytes < 0) {
    throw new VaultEnvelopeError(`Invalid UTEV1 payloadBytes: ${payloadBytes}`);
  }
  validateChunkSize(chunkSize);
  if (flags !== UTEV1_FLAG_RAW && flags !== UTEV1_FLAG_GZIP) {
    throw new VaultEnvelopeError(`Unsupported UTEV1 flags: ${String(flags)}`);
  }

  const header = Buffer.alloc(UTEV1_HEADER_BYTES);
  UTEV1_MAGIC.copy(header, 0);
  header[6] = flags;
  header[7] = 0;
  header.writeBigUInt64BE(BigInt(payloadBytes), 8);
  header.writeUInt32BE(chunkSize, 16);

  const dek = randomBytes(32);
  const wrapIv = randomBytes(12);
  wrapIv.copy(header, 20);

  const cipher = createCipheriv("aes-256-gcm", kek, wrapIv);
  cipher.setAAD(buildDekAad(blobKey, header.subarray(0, 20)));
  const wrappedDek = Buffer.concat([cipher.update(dek), cipher.final()]);
  const wrapTag = cipher.getAuthTag();
  wrappedDek.copy(header, 32);
  wrapTag.copy(header, 64);

  return { header, dek };
}

function encryptFrame(
  plaintextChunk: Buffer,
  dek: Buffer,
  blobKey: string,
  frameIndex: number,
  isLast: boolean,
): Buffer {
  const frame = Buffer.allocUnsafe(UTEV1_FRAME_OVERHEAD + plaintextChunk.length);
  frame.writeUInt32BE(plaintextChunk.length, 0);
  const cipher = createCipheriv("aes-256-gcm", dek, buildFrameNonce(frameIndex));
  cipher.setAAD(buildFrameAad(blobKey, frameIndex, isLast));
  const ct1 = cipher.update(plaintextChunk);
  const ct2 = cipher.final();
  const tag = cipher.getAuthTag();
  ct1.copy(frame, 4);
  ct2.copy(frame, 4 + ct1.length);
  tag.copy(frame, 4 + plaintextChunk.length);
  return frame;
}

function decryptFrame(
  frameBuf: Buffer,
  expectedPtLen: number,
  dek: Buffer,
  blobKey: string,
  frameIndex: number,
  isLast: boolean,
): Buffer {
  if (frameBuf.length < UTEV1_FRAME_OVERHEAD) {
    throw new VaultEnvelopeError(`Truncated UTEV1 frame #${frameIndex}`);
  }
  const ptLen = frameBuf.readUInt32BE(0);
  if (ptLen !== expectedPtLen) {
    throw new VaultEnvelopeError(
      `UTEV1 frame #${frameIndex} length mismatch (got ${ptLen}, expected ${expectedPtLen})`,
    );
  }
  if (frameBuf.length !== UTEV1_FRAME_OVERHEAD + ptLen) {
    throw new VaultEnvelopeError(`UTEV1 frame #${frameIndex} buffer size mismatch`);
  }
  const ct = frameBuf.subarray(4, 4 + ptLen);
  const tag = frameBuf.subarray(4 + ptLen, 4 + ptLen + 16);
  try {
    const decipher = createDecipheriv("aes-256-gcm", dek, buildFrameNonce(frameIndex));
    decipher.setAAD(buildFrameAad(blobKey, frameIndex, isLast));
    decipher.setAuthTag(tag);
    return Buffer.concat([decipher.update(ct), decipher.final()]);
  } catch {
    throw new VaultEnvelopeError(`UTEV1 frame #${frameIndex} authentication failed`);
  }
}

/** Encrypt an in-memory Buffer into a complete UTEV1 object (0-byte safe). */
export function encryptBufferUtev1(
  plaintext: Buffer,
  opts: { blobKey: string; kek: Buffer; flags: Utev1Flags; chunkSize?: number },
): Buffer {
  const chunkSize = validateChunkSize(opts.chunkSize ?? UTEV1_CHUNK_SIZE);
  const payloadBytes = plaintext.length;
  const totalFrames = payloadBytes === 0 ? 0 : Math.ceil(payloadBytes / chunkSize);
  const { header, dek } = buildHeaderAndDek(opts.blobKey, opts.kek, opts.flags, payloadBytes, chunkSize);

  try {
    if (totalFrames === 0) return header;
    const parts: Buffer[] = [header];
    for (let i = 0; i < totalFrames; i++) {
      const start = i * chunkSize;
      const end = Math.min(start + chunkSize, payloadBytes);
      parts.push(encryptFrame(plaintext.subarray(start, end), dek, opts.blobKey, i, i === totalFrames - 1));
    }
    return Buffer.concat(parts, expectedUtev1Size(payloadBytes, chunkSize));
  } finally {
    dek.fill(0);
  }
}

async function writeAll(fh: Awaited<ReturnType<typeof open>>, buf: Buffer): Promise<void> {
  let offset = 0;
  while (offset < buf.length) {
    const { bytesWritten } = await fh.write(buf, offset, buf.length - offset);
    if (bytesWritten <= 0) throw new VaultEnvelopeError("Short write while writing UTEV1 output");
    offset += bytesWritten;
  }
}

/** Stream-encrypt a file into UTEV1 format using O(1) RAM (0-byte safe, 0600 output). */
export async function encryptFileToUtev1(
  inputPath: string,
  outputPath: string,
  opts: { blobKey: string; kek: Buffer; flags: Utev1Flags; payloadBytes?: number; chunkSize?: number },
): Promise<{ payloadBytes: number; storedBytes: number }> {
  const chunkSize = validateChunkSize(opts.chunkSize ?? UTEV1_CHUNK_SIZE);
  const inFh = await open(inputPath, "r");
  let outFh: Awaited<ReturnType<typeof open>> | null = null;
  let dek: Buffer | null = null;
  let wroteOutput = false;

  try {
    const st = await inFh.stat();
    const payloadBytes = opts.payloadBytes ?? st.size;
    if (opts.payloadBytes !== undefined && opts.payloadBytes !== st.size) {
      throw new VaultEnvelopeError(
        `Source file size changed before UTEV1 encryption (expected ${opts.payloadBytes}, got ${st.size})`,
      );
    }
    const built = buildHeaderAndDek(opts.blobKey, opts.kek, opts.flags, payloadBytes, chunkSize);
    dek = built.dek;

    outFh = await open(outputPath, "w", 0o600);
    wroteOutput = true;
    await writeAll(outFh, built.header);

    const totalFrames = payloadBytes === 0 ? 0 : Math.ceil(payloadBytes / chunkSize);
    if (totalFrames > 0) {
      const readBuf = Buffer.allocUnsafe(chunkSize);
      let fileOffset = 0;
      for (let i = 0; i < totalFrames; i++) {
        const expectedLen = i === totalFrames - 1 ? payloadBytes - i * chunkSize : chunkSize;
        let filled = 0;
        while (filled < expectedLen) {
          const res = await inFh.read(readBuf, filled, expectedLen - filled, fileOffset + filled);
          if (res.bytesRead === 0) {
            throw new VaultEnvelopeError(
              `Source file truncated during UTEV1 encryption at offset ${fileOffset + filled}`,
            );
          }
          filled += res.bytesRead;
        }
        fileOffset += filled;
        const frame = encryptFrame(readBuf.subarray(0, filled), dek, opts.blobKey, i, i === totalFrames - 1);
        await writeAll(outFh, frame);
      }
      // Guard against concurrent growth beyond payloadBytes recorded in header.
      const extraProbe = Buffer.allocUnsafe(1);
      const extraRes = await inFh.read(extraProbe, 0, 1, fileOffset);
      if (extraRes.bytesRead > 0) {
        throw new VaultEnvelopeError("Source file grew during UTEV1 encryption");
      }
    }

    const storedBytes = expectedUtev1Size(payloadBytes, chunkSize);
    return { payloadBytes, storedBytes };
  } catch (err) {
    if (outFh) {
      try { await outFh.close(); } catch { /* ignore */ }
      outFh = null;
    }
    if (wroteOutput) {
      try { await unlink(outputPath); } catch { /* ignore */ }
    }
    throw err;
  } finally {
    if (dek) dek.fill(0);
    if (outFh) {
      try { await outFh.close(); } catch { /* ignore */ }
    }
    try { await inFh.close(); } catch { /* ignore */ }
  }
}

/** Decrypt a complete in-memory UTEV1 Buffer and verify exact stored length + every frame tag. */
export function decryptBufferUtev1(
  ciphertext: Buffer,
  opts: { blobKey: string; kek: Buffer },
): { plaintext: Buffer; flags: Utev1Flags; payloadBytes: number; chunkSize: number } {
  const header = parseUtev1Header(ciphertext, opts.blobKey, opts.kek);
  try {
    const expectedTotal = expectedUtev1Size(header.payloadBytes, header.chunkSize);
    if (ciphertext.length !== expectedTotal) {
      throw new VaultEnvelopeError(
        `UTEV1 ciphertext size mismatch (got ${ciphertext.length}, expected ${expectedTotal})`,
      );
    }
    if (header.totalFrames === 0) {
      return {
        plaintext: Buffer.alloc(0),
        flags: header.flags,
        payloadBytes: 0,
        chunkSize: header.chunkSize,
      };
    }
    const chunks: Buffer[] = [];
    let pos = UTEV1_HEADER_BYTES;
    for (let i = 0; i < header.totalFrames; i++) {
      const expectedPtLen =
        i === header.totalFrames - 1
          ? header.payloadBytes - i * header.chunkSize
          : header.chunkSize;
      const frameBytes = UTEV1_FRAME_OVERHEAD + expectedPtLen;
      const pt = decryptFrame(
        ciphertext.subarray(pos, pos + frameBytes),
        expectedPtLen,
        header.dek,
        opts.blobKey,
        i,
        i === header.totalFrames - 1,
      );
      chunks.push(pt);
      pos += frameBytes;
    }
    return {
      plaintext: Buffer.concat(chunks, header.payloadBytes),
      flags: header.flags,
      payloadBytes: header.payloadBytes,
      chunkSize: header.chunkSize,
    };
  } finally {
    header.dek.fill(0);
  }
}

/** Compute exact O(1) ciphertext byte range for a decrypted range request (0-byte & past-EOF safe). */
export function computeUtev1RangePlan(
  meta: { payloadBytes: number; chunkSize: number; totalFrames: number },
  offset: number,
  len: number,
): Utev1RangePlan {
  if (!Number.isSafeInteger(offset) || offset < 0) {
    throw new RangeError(`Invalid range offset: ${offset}`);
  }
  if (!Number.isSafeInteger(len) || len < 0) {
    throw new RangeError(`Invalid range length: ${len}`);
  }
  const clampedLen = Math.min(len, Math.max(0, meta.payloadBytes - offset));
  if (meta.payloadBytes === 0 || clampedLen === 0) {
    return {
      empty: true,
      clampedLen: 0,
      startIdx: 0,
      endIdx: -1,
      cipherStart: UTEV1_HEADER_BYTES,
      cipherEndInclusive: UTEV1_HEADER_BYTES - 1,
      sliceOffsetInFirstFrame: 0,
    };
  }
  const startIdx = Math.floor(offset / meta.chunkSize);
  const endIdx = Math.floor((offset + clampedLen - 1) / meta.chunkSize);
  const storedSize = expectedUtev1Size(meta.payloadBytes, meta.chunkSize);
  const stride = meta.chunkSize + UTEV1_FRAME_OVERHEAD;
  const cipherStart = UTEV1_HEADER_BYTES + startIdx * stride;
  const cipherEndInclusive = Math.min(storedSize, UTEV1_HEADER_BYTES + (endIdx + 1) * stride) - 1;
  return {
    empty: false,
    clampedLen,
    startIdx,
    endIdx,
    cipherStart,
    cipherEndInclusive,
    sliceOffsetInFirstFrame: offset - startIdx * meta.chunkSize,
  };
}

/** Verify and decrypt the frames fetched for a UTEV1RangePlan, returning the exact requested plaintext slice. */
export function decryptUtev1RangeFrames(
  ciphertextSlice: Buffer,
  meta: ParsedUtev1Header,
  blobKey: string,
  plan: Utev1RangePlan,
): Buffer {
  if (plan.empty) return Buffer.alloc(0);
  const expectedSliceBytes = plan.cipherEndInclusive - plan.cipherStart + 1;
  if (ciphertextSlice.length !== expectedSliceBytes) {
    throw new VaultEnvelopeError(
      `UTEV1 range fetch size mismatch (got ${ciphertextSlice.length}, expected ${expectedSliceBytes})`,
    );
  }
  const decryptedFrames: Buffer[] = [];
  let pos = 0;
  for (let i = plan.startIdx; i <= plan.endIdx; i++) {
    const isLast = i === meta.totalFrames - 1;
    const expectedPtLen = isLast ? meta.payloadBytes - i * meta.chunkSize : meta.chunkSize;
    const frameBytes = UTEV1_FRAME_OVERHEAD + expectedPtLen;
    if (pos + frameBytes > ciphertextSlice.length) {
      throw new VaultEnvelopeError(`UTEV1 range frame #${i} truncated`);
    }
    const pt = decryptFrame(
      ciphertextSlice.subarray(pos, pos + frameBytes),
      expectedPtLen,
      meta.dek,
      blobKey,
      i,
      isLast,
    );
    decryptedFrames.push(pt);
    pos += frameBytes;
  }
  if (pos !== ciphertextSlice.length) {
    throw new VaultEnvelopeError("UTEV1 range slice had unexpected trailing bytes");
  }
  const joined = decryptedFrames.length === 1 ? decryptedFrames[0]! : Buffer.concat(decryptedFrames);
  return Buffer.from(joined.subarray(plan.sliceOffsetInFirstFrame, plan.sliceOffsetInFirstFrame + plan.clampedLen));
}

/**
 * Wrap a raw byte stream starting immediately AFTER the 80-byte UTEV1 header into an O(1)-RAM
 * authenticated plaintext Readable stream. Destroying the output destroys the upstream source.
 */
export function createUtev1DecryptStream(
  rawFramesStream: NodeJS.ReadableStream,
  meta: ParsedUtev1Header,
  blobKey: string,
  signal?: AbortSignal,
): Readable {
  // Clone DEK so closing/evicting the LRU cache cannot zero a key still used by an active stream.
  const dekCopy = Buffer.from(meta.dek);

  async function* decryptFramesGen(): AsyncGenerator<Buffer> {
    let buf: Buffer = Buffer.alloc(0);
    let frameIdx = 0;

    const onAbort = () => {
      if ("destroy" in rawFramesStream && typeof rawFramesStream.destroy === "function") {
        rawFramesStream.destroy(signal?.reason instanceof Error ? signal.reason : new Error("Aborted"));
      }
    };
    if (signal?.aborted) {
      onAbort();
      throw signal.reason instanceof Error ? signal.reason : new Error("Aborted");
    }
    signal?.addEventListener("abort", onAbort, { once: true });

    try {
      for await (const rawChunk of rawFramesStream) {
        const piece = Buffer.isBuffer(rawChunk)
          ? rawChunk
          : typeof rawChunk === "string"
            ? Buffer.from(rawChunk)
            : Buffer.from(rawChunk as Uint8Array);
        buf = buf.length === 0 ? piece : Buffer.concat([buf, piece]);

        while (frameIdx < meta.totalFrames) {
          const isLast = frameIdx === meta.totalFrames - 1;
          const expectedPtLen = isLast ? meta.payloadBytes - frameIdx * meta.chunkSize : meta.chunkSize;
          const frameBytes = UTEV1_FRAME_OVERHEAD + expectedPtLen;
          if (buf.length < frameBytes) break;

          const frameSlice = buf.subarray(0, frameBytes);
          const pt = decryptFrame(frameSlice, expectedPtLen, dekCopy, blobKey, frameIdx, isLast);
          buf = buf.length === frameBytes ? Buffer.alloc(0) : Buffer.from(buf.subarray(frameBytes));
          frameIdx++;
          yield pt;
        }

        if (frameIdx === meta.totalFrames && buf.length > 0) {
          throw new VaultEnvelopeError("UTEV1 stream contained unexpected trailing bytes");
        }
      }

      if (frameIdx !== meta.totalFrames || buf.length !== 0) {
        throw new VaultEnvelopeError(
          `UTEV1 stream truncated (decrypted ${frameIdx}/${meta.totalFrames} frames, ${buf.length} leftover bytes)`,
        );
      }
    } finally {
      signal?.removeEventListener("abort", onAbort);
      dekCopy.fill(0);
      if ("destroy" in rawFramesStream && typeof rawFramesStream.destroy === "function") {
        rawFramesStream.destroy();
      }
    }
  }

  return Readable.from(decryptFramesGen());
}

/** Per-instance bounded LRU cache for verified UTEV1 headers (<= 64 entries, zeroes DEKs on eviction/close). */
export class Utev1HeaderCache {
  private readonly maxEntries: number;
  private readonly map = new Map<string, CachedUtev1Header>();

  constructor(maxEntries: number = UTEV1_HEADER_LRU_LIMIT) {
    this.maxEntries = Math.max(1, maxEntries);
  }

  get(blobKey: string): CachedUtev1Header | undefined {
    const hit = this.map.get(blobKey);
    if (!hit) return undefined;
    // Refresh LRU order.
    this.map.delete(blobKey);
    this.map.set(blobKey, hit);
    return hit;
  }

  set(blobKey: string, entry: CachedUtev1Header): void {
    const prev = this.map.get(blobKey);
    if (prev && prev !== entry) {
      prev.dek.fill(0);
      this.map.delete(blobKey);
    }
    while (this.map.size >= this.maxEntries) {
      const oldestKey = this.map.keys().next().value;
      if (oldestKey === undefined) break;
      const oldest = this.map.get(oldestKey);
      if (oldest) oldest.dek.fill(0);
      this.map.delete(oldestKey);
    }
    this.map.set(blobKey, entry);
  }

  delete(blobKey: string): void {
    const prev = this.map.get(blobKey);
    if (prev) prev.dek.fill(0);
    this.map.delete(blobKey);
  }

  clear(): void {
    for (const entry of this.map.values()) {
      entry.dek.fill(0);
    }
    this.map.clear();
  }

  get size(): number {
    return this.map.size;
  }
}
