// Wave 1-A tests: UTEV1 80-byte header chunked AES-256-GCM envelope, header[0..19] AAD authentication,
// 0-byte safety, O(1) range & stream decryption, LRU header cache, fail-closed personal/* guards,
// and FORBIDDEN_ONLINE_ENV_RE isolation for UT_S3_* & UT_VAULT_*.
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { buildOnlinePluginEnv, FORBIDDEN_ONLINE_ENV_RE } from "../src/ingest/sources/online.ts";
import {
  decryptBufferUtev1,
  encryptBufferUtev1,
  encryptFileToUtev1,
  parsePersonalKek,
  parseUtev1Header,
  resolvePersonalKek,
  UTEV1_FLAG_GZIP,
  UTEV1_FLAG_RAW,
  UTEV1_MAGIC,
  VaultEnvelopeError,
} from "../src/vault/envelope.ts";
import { createReadOnlyBlobStore } from "../src/vault/read.ts";
import { sha256Hex } from "../src/vault/sigv4.ts";
import { createBlobStore } from "../src/vault/store.ts";
import {
  expectedUtev1Size,
  UTEV1_CHUNK_SIZE,
  UTEV1_HEADER_BYTES,
  VaultDecryptRequiredError,
  VaultKeyMissingError,
  type VaultConfig,
} from "../src/vault/types.ts";

const tempRoots: string[] = [];
function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempRoots.push(dir);
  return dir;
}

after(() => {
  for (const dir of tempRoots) {
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      // ignore cleanup errors
    }
  }
});

async function streamToBuf(s: NodeJS.ReadableStream): Promise<Buffer> {
  const parts: Buffer[] = [];
  for await (const c of s) {
    parts.push(Buffer.isBuffer(c) ? c : typeof c === "string" ? Buffer.from(c) : Buffer.from(c as Uint8Array));
  }
  return Buffer.concat(parts);
}

interface SimpleRangeS3 {
  endpoint: string;
  objects: Map<string, Buffer>;
  getRanges: string[];
  close: () => Promise<void>;
}

async function startRangeS3Server(bucket = "untread-kb"): Promise<SimpleRangeS3> {
  const objects = new Map<string, Buffer>();
  const getRanges: string[] = [];

  const readBody = (req: IncomingMessage): Promise<Buffer> =>
    new Promise((resolve, reject) => {
      const c: Buffer[] = [];
      req.on("data", (d: Buffer) => c.push(d));
      req.on("end", () => resolve(Buffer.concat(c)));
      req.on("error", reject);
    });

  const server = createServer(async (req: IncomingMessage, res: ServerResponse) => {
    const body = await readBody(req);
    const urlObj = new URL(req.url ?? "/", `http://${req.headers.host}`);
    const segs = urlObj.pathname.replace(/^\/+/, "").split("/");
    const reqBucket = decodeURIComponent(segs[0] ?? "");
    const key = segs.slice(1).map((s) => decodeURIComponent(s)).join("/");
    if (reqBucket !== bucket) {
      res.writeHead(404);
      res.end();
      return;
    }
    if (req.method === "PUT") {
      objects.set(key, body);
      res.writeHead(200, { etag: `"${sha256Hex(body).slice(0, 32)}"` });
      res.end();
      return;
    }
    if (req.method === "HEAD") {
      const obj = objects.get(key);
      if (!obj) {
        res.writeHead(404);
        res.end();
        return;
      }
      res.writeHead(200, { "content-length": String(obj.length) });
      res.end();
      return;
    }
    if (req.method === "GET") {
      const obj = objects.get(key);
      if (!obj) {
        res.writeHead(404);
        res.end();
        return;
      }
      const range = req.headers["range"];
      if (typeof range === "string") {
        getRanges.push(range);
        const m = /^bytes=(\d+)-(\d*)$/.exec(range);
        if (m) {
          const start = Number(m[1]);
          const end = Math.min(m[2] ? Number(m[2]) : obj.length - 1, obj.length - 1);
          if (obj.length === 0 || start >= obj.length) {
            res.writeHead(416, { "content-range": `bytes */${obj.length}` });
            res.end();
            return;
          }
          const slice = obj.subarray(start, end + 1);
          res.writeHead(206, {
            "content-range": `bytes ${start}-${end}/${obj.length}`,
            "content-length": String(slice.length),
          });
          res.end(slice);
          return;
        }
      }
      getRanges.push("FULL");
      res.writeHead(200, { "content-length": String(obj.length) });
      res.end(obj);
      return;
    }
    res.writeHead(405);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as AddressInfo).port;
  return {
    endpoint: `http://127.0.0.1:${port}`,
    objects,
    getRanges,
    close: () => new Promise<void>((resolve, reject) => server.close((e) => (e ? reject(e) : resolve()))),
  };
}

describe("Wave 1-A.5: UTEV1 binary format, 0-byte safety & tamper resistance", () => {
  it("validates exact 80-byte header fields, 0-byte encryption, and multi-chunk round-trip", async () => {
    const kek = randomBytes(32);
    const key0 = `personal/00/${"0".repeat(64)}`;

    // 0-byte buffer -> exact 80 bytes (0 frames)
    const ct0 = encryptBufferUtev1(Buffer.alloc(0), { blobKey: key0, kek, flags: UTEV1_FLAG_RAW });
    assert.equal(ct0.length, UTEV1_HEADER_BYTES);
    assert.equal(ct0.length, expectedUtev1Size(0));
    assert.ok(ct0.subarray(0, 6).equals(UTEV1_MAGIC));
    assert.equal(ct0[6], UTEV1_FLAG_RAW);
    assert.equal(ct0[7], 0);
    assert.equal(ct0.readBigUInt64BE(8), 0n);
    assert.equal(ct0.readUInt32BE(16), UTEV1_CHUNK_SIZE);

    const dec0 = decryptBufferUtev1(ct0, { blobKey: key0, kek });
    assert.equal(dec0.plaintext.length, 0);
    assert.equal(dec0.payloadBytes, 0);
    assert.equal(dec0.flags, UTEV1_FLAG_RAW);

    // 0-byte file via encryptFileToUtev1
    const dir = makeTempDir("kb-utev1-");
    const emptyIn = join(dir, "empty.bin");
    const emptyOut = join(dir, "empty.utev1");
    writeFileSync(emptyIn, Buffer.alloc(0));
    const f0 = await encryptFileToUtev1(emptyIn, emptyOut, { blobKey: key0, kek, flags: UTEV1_FLAG_GZIP });
    assert.equal(f0.payloadBytes, 0);
    assert.equal(f0.storedBytes, 80);
    assert.equal(readFileSync(emptyOut).length, 80);

    // Multi-chunk file (exact boundary, boundary + 1, 3 chunks)
    const sizes = [1, UTEV1_CHUNK_SIZE - 1, UTEV1_CHUNK_SIZE, UTEV1_CHUNK_SIZE + 1, UTEV1_CHUNK_SIZE * 2 + 777];
    for (const sz of sizes) {
      const pt = randomBytes(sz);
      const sha = sha256Hex(pt);
      const k = `personal/${sha.slice(0, 2)}/${sha}`;
      const ct = encryptBufferUtev1(pt, { blobKey: k, kek, flags: UTEV1_FLAG_RAW });
      assert.equal(ct.length, expectedUtev1Size(sz), `expectedUtev1Size mismatch for size=${sz}`);
      const dec = decryptBufferUtev1(ct, { blobKey: k, kek });
      assert.equal(dec.payloadBytes, sz);
      assert.deepEqual(dec.plaintext, pt);
    }

    // Streaming file encryption round-trip across 3 chunks
    const multiPt = randomBytes(UTEV1_CHUNK_SIZE * 2 + 4099);
    const multiSha = sha256Hex(multiPt);
    const multiKey = `personal/${multiSha.slice(0, 2)}/${multiSha}`;
    const multiIn = join(dir, "multi.bin");
    const multiOut = join(dir, "multi.utev1");
    writeFileSync(multiIn, multiPt);
    const encRes = await encryptFileToUtev1(multiIn, multiOut, { blobKey: multiKey, kek, flags: UTEV1_FLAG_RAW });
    assert.equal(encRes.storedBytes, expectedUtev1Size(multiPt.length));
    const decMulti = decryptBufferUtev1(readFileSync(multiOut), { blobKey: multiKey, kek });
    assert.deepEqual(decMulti.plaintext, multiPt);
  });

  it("rejects header[0..19] tampering (flags/payloadBytes/chunkSize), key swaps, wrong KEK, and frame tampering", () => {
    const kek = randomBytes(32);
    const wrongKek = randomBytes(32);
    const pt = randomBytes(UTEV1_CHUNK_SIZE + 256); // 2 frames
    const sha = sha256Hex(pt);
    const blobKey = `personal/${sha.slice(0, 2)}/${sha}`;
    const otherKey = `personal/ff/${"f".repeat(64)}`;
    const ct = encryptBufferUtev1(pt, { blobKey, kek, flags: UTEV1_FLAG_RAW });

    // 1. Tamper flags byte (header[6]: 0x01 -> 0x02) -> GCM wrapTag AAD fails!
    const badFlags = Buffer.from(ct);
    badFlags[6] = UTEV1_FLAG_GZIP;
    assert.throws(() => parseUtev1Header(badFlags, blobKey, kek), VaultEnvelopeError);

    // 2. Silent truncation attack: overwrite payloadBytes header[8..15] to 0 and truncate to 80 bytes -> GCM wrapTag AAD fails!
    const truncatedToZero = Buffer.from(ct.subarray(0, 80));
    truncatedToZero.writeBigUInt64BE(0n, 8);
    assert.throws(() => decryptBufferUtev1(truncatedToZero, { blobKey, kek }), VaultEnvelopeError);

    // 3. Tamper chunkSize (header[16..19]) -> GCM wrapTag AAD fails!
    const badChunkSize = Buffer.from(ct);
    badChunkSize.writeUInt32BE(65536, 16);
    assert.throws(() => parseUtev1Header(badChunkSize, blobKey, kek), VaultEnvelopeError);

    // 4. Wrong blobKey (key-swap attack) -> GCM wrapTag AAD fails!
    assert.throws(() => decryptBufferUtev1(ct, { blobKey: otherKey, kek }), VaultEnvelopeError);

    // 5. Wrong KEK -> GCM wrapTag fails!
    assert.throws(() => decryptBufferUtev1(ct, { blobKey, kek: wrongKek }), VaultEnvelopeError);

    // 6. Flip 1 bit in frame 0 ciphertext -> frame GCM tag fails!
    const badFrameCt = Buffer.from(ct);
    badFrameCt[UTEV1_HEADER_BYTES + 10] = (badFrameCt[UTEV1_HEADER_BYTES + 10] ?? 0) ^ 0x01;
    assert.throws(() => decryptBufferUtev1(badFrameCt, { blobKey, kek }), VaultEnvelopeError);

    // 7. Flip 1 bit in frame 1 tag -> frame GCM tag fails!
    const badFrameTag = Buffer.from(ct);
    const lastIdx = badFrameTag.length - 1;
    badFrameTag[lastIdx] = (badFrameTag[lastIdx] ?? 0) ^ 0x80;
    assert.throws(() => decryptBufferUtev1(badFrameTag, { blobKey, kek }), VaultEnvelopeError);

    // 8. Invalid KEK base64 rejected without echoing raw input
    assert.throws(() => parsePersonalKek("not-a-valid-key"), VaultKeyMissingError);
  });
});

describe("Wave 1-A.6: O(1) range reads, LRU header cache, fail-closed personal/* guards & env isolation", () => {
  it("performs O(1) cross-chunk decrypted range reads, caches 80B header, handles 0-byte S3 personal/*, and fails closed", async () => {
    const s3 = await startRangeS3Server("untread-kb");
    const dir = makeTempDir("kb-utev1-s3-");
    try {
      const kek = randomBytes(32);
      const kekB64 = kek.toString("base64");
      const keyFile = join(dir, "vault-personal.key");
      writeFileSync(keyFile, `${kekB64}\n`, { mode: 0o600 });

      // Test personalKeyFile resolution & getSecret precedence
      const fromFile = resolvePersonalKek({ personalKeyFile: keyFile });
      assert.ok(fromFile && fromFile.equals(kek));
      const overrideKek = randomBytes(32);
      const fromFactory = resolvePersonalKek(
        { personalKeyFile: keyFile },
        { getSecret: (n) => (n === "UT_VAULT_PERSONAL_KEY" ? overrideKek.toString("base64") : undefined) },
      );
      assert.ok(fromFactory && fromFactory.equals(overrideKek));

      const secrets = new Map<string, string>([
        ["UT_S3_ACCESS_KEY", "test-access"],
        ["UT_S3_SECRET_KEY", "test-secret"],
        ["UT_VAULT_PERSONAL_KEY", kekB64],
      ]);
      const cfg: VaultConfig = {
        driver: "s3",
        s3: { endpoint: s3.endpoint, bucket: "untread-kb" },
      };
      const store = createBlobStore(cfg, { getSecret: (k) => secrets.get(k) });
      const ro = createReadOnlyBlobStore(cfg, { getSecret: (k) => secrets.get(k) });

      // 3-chunk encrypted personal object (~1.2 MiB)
      const pt = randomBytes(UTEV1_CHUNK_SIZE * 2 + 200_000);
      const sha = sha256Hex(pt);
      const key = `personal/${sha.slice(0, 2)}/${sha}`;
      const ct = encryptBufferUtev1(pt, { blobKey: key, kek, flags: UTEV1_FLAG_RAW });

      // Raw S3 bytes must start with UTEV1\0
      await store.putBuffer(key, ct);
      assert.ok(s3.objects.get(key)!.subarray(0, 6).equals(UTEV1_MAGIC));

      // Fail-closed: reading personal/* on S3 without decrypt: true MUST throw VaultDecryptRequiredError
      await assert.rejects(() => ro.getRange(key, 0, 64), VaultDecryptRequiredError);
      await assert.rejects(() => ro.getRange(key, 0, 64, { decrypt: false }), VaultDecryptRequiredError);
      await assert.rejects(() => ro.getStream(key), VaultDecryptRequiredError);
      await assert.rejects(() => ro.getStream(key, { decrypt: false }), VaultDecryptRequiredError);

      // Fail-closed: writing personal/* on S3 without KEK MUST throw VaultKeyMissingError
      const noKekStore = createBlobStore(cfg, {
        getSecret: (k) => (k === "UT_S3_ACCESS_KEY" ? "a" : k === "UT_S3_SECRET_KEY" ? "b" : undefined),
      });
      const prevEnvKek = process.env.UT_VAULT_PERSONAL_KEY;
      delete process.env.UT_VAULT_PERSONAL_KEY;
      try {
        await assert.rejects(() => noKekStore.putBuffer(key, ct), VaultKeyMissingError);
      } finally {
        if (prevEnvKek !== undefined) process.env.UT_VAULT_PERSONAL_KEY = prevEnvKek;
      }

      // Fail-closed: writing raw unencrypted plaintext to personal/* on S3 MUST throw VaultEnvelopeError
      await assert.rejects(
        () => store.putBuffer(`personal/aa/${"a".repeat(64)}`, Buffer.from("plaintext leak attempt")),
        VaultEnvelopeError,
      );

      // O(1) range read crossing chunk 0 -> chunk 1 boundary
      s3.getRanges.length = 0;
      const cross = await ro.getRange(key, UTEV1_CHUNK_SIZE - 32, 64, { decrypt: true });
      assert.equal(cross.total, pt.length);
      assert.deepEqual(cross.data, pt.subarray(UTEV1_CHUNK_SIZE - 32, UTEV1_CHUNK_SIZE + 32));
      // Fetch 1: header 0-79; Fetch 2: exact 2 frames (not full object!)
      assert.equal(s3.getRanges.length, 2);
      assert.equal(s3.getRanges[0], "bytes=0-79");
      assert.ok(s3.getRanges[1]!.startsWith("bytes=80-"));

      // Second range read hits LRU header cache -> only 1 range fetch (chunk 2 only!)
      s3.getRanges.length = 0;
      const tail = await ro.getRange(key, UTEV1_CHUNK_SIZE * 2 + 100, 500, { decrypt: true });
      assert.equal(tail.total, pt.length);
      assert.deepEqual(tail.data, pt.subarray(UTEV1_CHUNK_SIZE * 2 + 100, UTEV1_CHUNK_SIZE * 2 + 600));
      assert.equal(s3.getRanges.length, 1, "second range read must use cached UTEV1 header");

      // Stream decrypt matches byte-for-byte
      const { stream, total } = await ro.getStream(key, { decrypt: true });
      assert.equal(total, pt.length);
      assert.deepEqual(await streamToBuf(stream), pt);

      // readUtev1Meta validates 80-byte header + wrapTag
      const meta = await ro.readUtev1Meta!(key);
      assert.deepEqual(meta, { flags: UTEV1_FLAG_RAW, payloadBytes: pt.length, chunkSize: UTEV1_CHUNK_SIZE });

      // 0-byte encrypted personal/* on S3: getRange & getStream return empty safely
      const key0 = `personal/00/${"0".repeat(64)}`;
      await store.putBuffer(key0, encryptBufferUtev1(Buffer.alloc(0), { blobKey: key0, kek, flags: UTEV1_FLAG_RAW }));
      const r0 = await ro.getRange(key0, 0, 128, { decrypt: true });
      assert.equal(r0.total, 0);
      assert.equal(r0.data.length, 0);
      const s0 = await ro.getStream(key0, { decrypt: true });
      assert.equal(s0.total, 0);
      assert.equal((await streamToBuf(s0.stream)).length, 0);

      // close() clears LRU cache (next read re-fetches 0-79 header)
      ro.close?.();
      s3.getRanges.length = 0;
      await ro.getRange(key, 0, 16, { decrypt: true });
      assert.equal(s3.getRanges[0], "bytes=0-79");
      store.close?.();
    } finally {
      await s3.close();
    }
  });

  it("strips UT_S3_* and UT_VAULT_* secrets in buildOnlinePluginEnv even if requested via allowEnv", () => {
    assert.equal(FORBIDDEN_ONLINE_ENV_RE.test("UT_S3_ACCESS_KEY"), true);
    assert.equal(FORBIDDEN_ONLINE_ENV_RE.test("UT_S3_SECRET_KEY"), true);
    assert.equal(FORBIDDEN_ONLINE_ENV_RE.test("UT_VAULT_PERSONAL_KEY"), true);

    const env = buildOnlinePluginEnv(
      {
        id: "demo",
        name: "Demo",
        script: "demo.mjs",
        enabled: true,
        allowEnv: ["UT_S3_ACCESS_KEY", "UT_S3_SECRET_KEY", "UT_VAULT_PERSONAL_KEY", "CUSTOM_SAFE_FLAG"],
      },
      {
        PATH: "/usr/bin",
        UT_S3_ACCESS_KEY: "secret-a",
        UT_S3_SECRET_KEY: "secret-b",
        UT_VAULT_PERSONAL_KEY: "secret-kek",
        CUSTOM_SAFE_FLAG: "allowed-value",
      },
    );
    assert.equal(env.UT_S3_ACCESS_KEY, undefined);
    assert.equal(env.UT_S3_SECRET_KEY, undefined);
    assert.equal(env.UT_VAULT_PERSONAL_KEY, undefined);
    assert.equal(env.CUSTOM_SAFE_FLAG, "allowed-value");
  });
});
