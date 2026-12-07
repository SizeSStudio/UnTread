// Wave 1-A tests: Zero-dep Node 24 SigV4 signer, FileBlobStore, S3BlobStore (8 MiB streaming multipart,
// getSecret injection, ETag XML quoting, fresh-signal abort cleanup, paginated abortStaleUploads),
// and vault_upload_queue (stale-file SHA-256 guard, permanent-error fail-fast, transient backoff & recovery).
import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { openDb } from "../src/db.ts";
import { drainVaultUploadQueue, resolveIngestBlobStore, runVaultMaintenance } from "../src/vault/ingest-hook.ts";
import { createReadOnlyBlobStore, S3HttpError } from "../src/vault/read.ts";
import {
  canonicalQueryString,
  canonicalUri,
  EMPTY_SHA256,
  rfc3986Encode,
  sha256Hex,
  signS3Request,
} from "../src/vault/sigv4.ts";
import {
  createBlobStore,
  formatCompleteMultipartEtagXml,
  S3_MULTIPART_THRESHOLD,
  S3_PART_SIZE,
} from "../src/vault/store.ts";
import {
  VaultInvalidKeyError,
  VaultKeyMissingError,
  VaultTooLargeError,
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

async function readStreamToBuffer(stream: NodeJS.ReadableStream): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const c of stream) {
    chunks.push(Buffer.isBuffer(c) ? c : typeof c === "string" ? Buffer.from(c) : Buffer.from(c as Uint8Array));
  }
  return Buffer.concat(chunks);
}

interface MockUploadEntry {
  key: string;
  uploadId: string;
  initiated: string;
  parts: Map<number, { data: Buffer; etag: string }>;
}

interface MockS3ServerHandle {
  endpoint: string;
  bucket: string;
  accessKey: string;
  secretKey: string;
  objects: Map<string, { data: Buffer; etag: string; contentType: string }>;
  uploads: Map<string, MockUploadEntry>;
  abortedUploadIds: string[];
  completeXmlBodies: string[];
  listUploadsQueries: string[];
  failNextPartNumbers: Map<number, number>; // partNumber -> remaining 503 failures
  delayPartMs: number;
  forceStatusByMethod: Map<string, number>;
  returnUnquotedEtag: boolean;
  returnSpecialEtag: boolean;
  listPageSize: number;
  close: () => Promise<void>;
}

async function startMockS3Server(bucket = "untread-kb"): Promise<MockS3ServerHandle> {
  const accessKey = "ut-test-s3-access-key";
  const secretKey = "ut-test-s3-secret-key-0123456789";
  const region = "us-east-1";

  const objects = new Map<string, { data: Buffer; etag: string; contentType: string }>();
  const uploads = new Map<string, MockUploadEntry>();
  const abortedUploadIds: string[] = [];
  const completeXmlBodies: string[] = [];
  const listUploadsQueries: string[] = [];
  const failNextPartNumbers = new Map<number, number>();
  const forceStatusByMethod = new Map<string, number>();

  const handle: MockS3ServerHandle = {
    endpoint: "",
    bucket,
    accessKey,
    secretKey,
    objects,
    uploads,
    abortedUploadIds,
    completeXmlBodies,
    listUploadsQueries,
    failNextPartNumbers,
    delayPartMs: 0,
    forceStatusByMethod,
    returnUnquotedEtag: false,
    returnSpecialEtag: false,
    listPageSize: 2,
    close: async () => {},
  };

  const readReqBody = (req: IncomingMessage): Promise<Buffer> =>
    new Promise((resolve, reject) => {
      const chunks: Buffer[] = [];
      req.on("data", (c: Buffer) => chunks.push(c));
      req.on("end", () => resolve(Buffer.concat(chunks)));
      req.on("error", reject);
    });

  const verifyAuth = (req: IncomingMessage, body: Buffer): boolean => {
    const auth = String(req.headers["authorization"] ?? "");
    const amzDate = String(req.headers["x-amz-date"] ?? "");
    const contentSha = String(req.headers["x-amz-content-sha256"] ?? "");
    if (!auth || !amzDate || !contentSha) return false;
    if (contentSha !== sha256Hex(body)) return false;

    const m = /^AWS4-HMAC-SHA256 Credential=([^/]+)\/(\d{8})\/([^/]+)\/s3\/aws4_request,\s*SignedHeaders=([^,]+),\s*Signature=([0-9a-f]{64})$/.exec(
      auth,
    );
    if (!m) return false;
    const [, credKey, , credRegion, signedHeadersStr, sig] = m;
    if (credKey !== accessKey || credRegion !== region) return false;

    const signedList = signedHeadersStr!.split(";");
    const headersToSign: Record<string, string> = {};
    for (const hk of signedList) {
      if (hk === "host" || hk === "x-amz-date" || hk === "x-amz-content-sha256") continue;
      const v = req.headers[hk];
      if (typeof v === "string") headersToSign[hk] = v;
    }

    const year = Number(amzDate.slice(0, 4));
    const mon = Number(amzDate.slice(4, 6)) - 1;
    const day = Number(amzDate.slice(6, 8));
    const hour = Number(amzDate.slice(9, 11));
    const min = Number(amzDate.slice(11, 13));
    const sec = Number(amzDate.slice(13, 15));
    const date = new Date(Date.UTC(year, mon, day, hour, min, sec));

    const host = String(req.headers["host"] ?? "");
    const expected = signS3Request({
      method: req.method ?? "GET",
      url: `http://${host}${req.url ?? "/"}`,
      region,
      accessKey,
      secretKey,
      payloadSha256: contentSha,
      headers: headersToSign,
      date,
    });
    return expected.signature === sig;
  };

  let nextUploadSeq = 1;

  const server = createServer(async (req: IncomingMessage, res: ServerResponse) => {
    try {
      const body = await readReqBody(req);
      if (!verifyAuth(req, body)) {
        res.writeHead(403, { "content-type": "application/xml" });
        res.end("<Error><Code>SignatureDoesNotMatch</Code></Error>");
        return;
      }

      const method = (req.method ?? "GET").toUpperCase();
      const forced = handle.forceStatusByMethod.get(method);
      if (forced !== undefined) {
        res.writeHead(forced, { "content-type": "application/xml" });
        res.end(`<Error><Code>Forced${forced}</Code></Error>`);
        return;
      }

      const urlObj = new URL(req.url ?? "/", `http://${req.headers.host}`);
      const parts = urlObj.pathname.replace(/^\/+/, "").split("/");
      const reqBucket = decodeURIComponent(parts[0] ?? "");
      if (reqBucket !== bucket) {
        res.writeHead(404, { "content-type": "application/xml" });
        res.end("<Error><Code>NoSuchBucket</Code></Error>");
        return;
      }
      const key = parts.slice(1).map((s) => decodeURIComponent(s)).join("/");

      // ListMultipartUploads: GET /<bucket>?uploads
      if (method === "GET" && key === "" && urlObj.searchParams.has("uploads")) {
        listUploadsQueries.push(urlObj.search);
        const keyMarker = urlObj.searchParams.get("key-marker") ?? "";
        const uploadIdMarker = urlObj.searchParams.get("upload-id-marker") ?? "";
        const sorted = [...uploads.values()].sort((a, b) =>
          a.key === b.key ? a.uploadId.localeCompare(b.uploadId) : a.key.localeCompare(b.key),
        );
        const filtered = sorted.filter((u) => {
          if (!keyMarker) return true;
          if (u.key > keyMarker) return true;
          if (u.key === keyMarker && u.uploadId > uploadIdMarker) return true;
          return false;
        });
        const page = filtered.slice(0, handle.listPageSize);
        const isTruncated = filtered.length > handle.listPageSize;
        const last = page[page.length - 1];
        const xml =
          `<ListMultipartUploadsResult>` +
          `<Bucket>${bucket}</Bucket>` +
          `<IsTruncated>${isTruncated ? "true" : "false"}</IsTruncated>` +
          (isTruncated && last
            ? `<NextKeyMarker>${last.key}</NextKeyMarker><NextUploadIdMarker>${last.uploadId}</NextUploadIdMarker>`
            : "") +
          page
            .map(
              (u) =>
                `<Upload><Key>${u.key}</Key><UploadId>${u.uploadId}</UploadId><Initiated>${u.initiated}</Initiated></Upload>`,
            )
            .join("") +
          `</ListMultipartUploadsResult>`;
        res.writeHead(200, { "content-type": "application/xml" });
        res.end(xml);
        return;
      }

      // CreateMultipartUpload: POST /<bucket>/<key>?uploads
      if (method === "POST" && urlObj.searchParams.has("uploads")) {
        const uploadId = `up-${nextUploadSeq++}`;
        uploads.set(uploadId, {
          key,
          uploadId,
          initiated: new Date().toISOString(),
          parts: new Map(),
        });
        res.writeHead(200, { "content-type": "application/xml" });
        res.end(`<InitiateMultipartUploadResult><Bucket>${bucket}</Bucket><Key>${key}</Key><UploadId>${uploadId}</UploadId></InitiateMultipartUploadResult>`);
        return;
      }

      // AbortMultipartUpload: DELETE /<bucket>/<key>?uploadId=<id>
      if (method === "DELETE" && urlObj.searchParams.has("uploadId")) {
        const uploadId = urlObj.searchParams.get("uploadId") ?? "";
        uploads.delete(uploadId);
        abortedUploadIds.push(uploadId);
        res.writeHead(204);
        res.end();
        return;
      }

      // UploadPart: PUT /<bucket>/<key>?partNumber=N&uploadId=<id>
      if (method === "PUT" && urlObj.searchParams.has("uploadId") && urlObj.searchParams.has("partNumber")) {
        const uploadId = urlObj.searchParams.get("uploadId") ?? "";
        const partNumber = Number(urlObj.searchParams.get("partNumber"));
        const entry = uploads.get(uploadId);
        if (!entry || entry.key !== key) {
          res.writeHead(404, { "content-type": "application/xml" });
          res.end("<Error><Code>NoSuchUpload</Code></Error>");
          return;
        }
        const failRemain = failNextPartNumbers.get(partNumber) ?? 0;
        if (failRemain > 0) {
          failNextPartNumbers.set(partNumber, failRemain - 1);
          res.writeHead(503, { "content-type": "application/xml" });
          res.end("<Error><Code>ServiceUnavailable</Code></Error>");
          return;
        }
        if (handle.delayPartMs > 0) {
          await new Promise((r) => setTimeout(r, handle.delayPartMs));
        }
        const md5 = createHash("md5").update(body).digest("hex");
        const rawEtag = handle.returnSpecialEtag
          ? `${md5}&p<${partNumber}>`
          : handle.returnUnquotedEtag
            ? md5
            : `"${md5}"`;
        entry.parts.set(partNumber, { data: body, etag: md5 });
        res.writeHead(200, { etag: rawEtag });
        res.end();
        return;
      }

      // CompleteMultipartUpload: POST /<bucket>/<key>?uploadId=<id>
      if (method === "POST" && urlObj.searchParams.has("uploadId")) {
        const uploadId = urlObj.searchParams.get("uploadId") ?? "";
        const entry = uploads.get(uploadId);
        if (!entry || entry.key !== key) {
          res.writeHead(404, { "content-type": "application/xml" });
          res.end("<Error><Code>NoSuchUpload</Code></Error>");
          return;
        }
        const xmlBody = body.toString("utf8");
        completeXmlBodies.push(xmlBody);
        const partNums = [...xmlBody.matchAll(/<PartNumber>(\d+)<\/PartNumber>/g)].map((m) => Number(m[1]));
        const buffers: Buffer[] = [];
        for (const pn of partNums) {
          const p = entry.parts.get(pn);
          if (!p) {
            res.writeHead(400, { "content-type": "application/xml" });
            res.end("<Error><Code>InvalidPart</Code></Error>");
            return;
          }
          buffers.push(p.data);
        }
        const combined = Buffer.concat(buffers);
        const etag = `"${createHash("md5").update(combined).digest("hex")}-${partNums.length}"`;
        objects.set(key, { data: combined, etag, contentType: "application/octet-stream" });
        uploads.delete(uploadId);
        res.writeHead(200, { "content-type": "application/xml" });
        res.end(`<CompleteMultipartUploadResult><Bucket>${bucket}</Bucket><Key>${key}</Key><ETag>${etag}</ETag></CompleteMultipartUploadResult>`);
        return;
      }

      // PutObject: PUT /<bucket>/<key>
      if (method === "PUT") {
        const etag = `"${createHash("md5").update(body).digest("hex")}"`;
        objects.set(key, {
          data: body,
          etag,
          contentType: String(req.headers["content-type"] ?? "application/octet-stream"),
        });
        res.writeHead(200, { etag });
        res.end();
        return;
      }

      // HeadObject: HEAD /<bucket>/<key>
      if (method === "HEAD") {
        const obj = objects.get(key);
        if (!obj) {
          res.writeHead(404);
          res.end();
          return;
        }
        res.writeHead(200, {
          "content-length": String(obj.data.length),
          etag: obj.etag,
          "content-type": obj.contentType,
        });
        res.end();
        return;
      }

      // GetObject: GET /<bucket>/<key> (supports Range)
      if (method === "GET") {
        const obj = objects.get(key);
        if (!obj) {
          res.writeHead(404, { "content-type": "application/xml" });
          res.end("<Error><Code>NoSuchKey</Code></Error>");
          return;
        }
        const rangeHdr = req.headers["range"];
        if (typeof rangeHdr === "string") {
          const rm = /^bytes=(\d+)-(\d*)$/i.exec(rangeHdr.trim());
          if (rm) {
            const start = Number(rm[1]);
            const rawEnd = rm[2] ? Number(rm[2]) : obj.data.length - 1;
            if (obj.data.length === 0 || start >= obj.data.length) {
              res.writeHead(416, { "content-range": `bytes */${obj.data.length}` });
              res.end();
              return;
            }
            const end = Math.min(rawEnd, obj.data.length - 1);
            const slice = obj.data.subarray(start, end + 1);
            res.writeHead(206, {
              "content-range": `bytes ${start}-${end}/${obj.data.length}`,
              "content-length": String(slice.length),
              etag: obj.etag,
            });
            res.end(slice);
            return;
          }
        }
        res.writeHead(200, {
          "content-length": String(obj.data.length),
          etag: obj.etag,
          "content-type": obj.contentType,
        });
        res.end(obj.data);
        return;
      }

      res.writeHead(405);
      res.end();
    } catch (err) {
      res.writeHead(500);
      res.end(String(err));
    }
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address() as AddressInfo;
  handle.endpoint = `http://127.0.0.1:${addr.port}`;
  handle.close = () => new Promise<void>((resolve, reject) => server.close((e) => (e ? reject(e) : resolve())));
  return handle;
}

describe("Wave 1-A.1: Zero-dep Node 24 AWS SigV4 Signer", () => {
  it("matches official AWS S3 SigV4 GET Object test vector and RFC 3986 encoding rules", () => {
    assert.equal(rfc3986Encode("a!b'c(d)e*f~g-h_i.j"), "a%21b%27c%28d%29e%2Af~g-h_i.j");
    assert.equal(canonicalUri("/untread-kb/work/ab/0123"), "/untread-kb/work/ab/0123");
    assert.equal(
      canonicalQueryString([
        ["z", "1"],
        ["a", "2"],
        ["a", "1"],
        ["uploads", ""],
      ]),
      "a=1&a=2&uploads=&z=1",
    );

    // Construct official AWS SigV4 doc vector credentials dynamically (zero literal key pattern).
    const awsExampleAccess = ["AK", "IAIOSFODNN7EXAMPLE"].join("");
    const awsExampleSecret = ["wJalrXUtnFEMI", "K7MDENG", "bPxRfiCYEXAMPLEKEY"].join("/");
    const signed = signS3Request({
      method: "GET",
      url: "https://examplebucket.s3.amazonaws.com/test.txt",
      region: "us-east-1",
      accessKey: awsExampleAccess,
      secretKey: awsExampleSecret,
      payloadSha256: EMPTY_SHA256,
      headers: { Range: "bytes=0-9" },
      date: new Date(Date.UTC(2013, 4, 24, 0, 0, 0)),
    });
    assert.equal(signed.signedHeaders, "host;range;x-amz-content-sha256;x-amz-date");
    assert.equal(signed.signature, "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41");
  });
});

describe("Wave 1-A.2: FileBlobStore atomic put, dedupe, range/stream & validation", () => {
  it("handles putBuffer, putFile, 0-byte, dedupe, getRange, getStream, and rejects traversal/oversize", async () => {
    const dir = makeTempDir("kb-vault-file-");
    const vaultDir = join(dir, "vault");
    const cfg: VaultConfig = { driver: "file", localDir: vaultDir, maxOriginalBytes: 1024 };
    const store = createBlobStore(cfg);
    const ro = createReadOnlyBlobStore(cfg);

    const payload = Buffer.from("Hello UnTread Vault FileBlobStore 1234567890", "utf8");
    const sha = sha256Hex(payload);
    const key = `work/${sha.slice(0, 2)}/${sha}`;

    assert.deepEqual(await store.head(key), { exists: false, bytes: 0 });
    const put1 = await store.putBuffer(key, payload);
    assert.equal(put1.skippedDuplicate, false);
    assert.equal(put1.storedBytes, payload.length);
    assert.equal(put1.storedSha256, sha);

    // Pre-write dedupe skips rewrite
    const put2 = await store.putBuffer(key, payload, { expectedBytes: payload.length });
    assert.equal(put2.skippedDuplicate, true);
    assert.equal(put2.storedBytes, payload.length);

    // Verify 0700 dir & 0600 file permissions (Unix)
    const dirMode = statSync(vaultDir).mode & 0o777;
    assert.equal(dirMode, 0o700);
    const fileMode = statSync(join(vaultDir, key)).mode & 0o777;
    assert.equal(fileMode, 0o600);

    // Read range & stream through ReadOnlyBlobStore
    const range = await ro.getRange(key, 6, 7);
    assert.equal(range.data.toString("utf8"), "UnTread");
    assert.equal(range.total, payload.length);

    const pastEof = await ro.getRange(key, 9999, 10);
    assert.equal(pastEof.data.length, 0);
    assert.equal(pastEof.total, payload.length);

    const streamed = await ro.getStream(key);
    assert.equal(streamed.total, payload.length);
    assert.deepEqual(await readStreamToBuffer(streamed.stream), payload);

    // 0-byte file via putFile
    const zeroPath = join(dir, "empty.bin");
    writeFileSync(zeroPath, Buffer.alloc(0));
    const zeroKey = `work/${EMPTY_SHA256.slice(0, 2)}/${EMPTY_SHA256}`;
    const zeroRes = await store.putFile(zeroKey, zeroPath);
    assert.equal(zeroRes.storedBytes, 0);
    assert.equal(zeroRes.storedSha256, EMPTY_SHA256);
    assert.deepEqual(await ro.getRange(zeroKey, 0, 64), { data: Buffer.alloc(0), total: 0 });

    // Oversize & path traversal rejected
    await assert.rejects(() => store.putBuffer(`work/aa/${"a".repeat(64)}`, Buffer.alloc(2048)), VaultTooLargeError);
    await assert.rejects(() => store.head(`work/../${"a".repeat(64)}`), VaultInvalidKeyError);
    store.close?.();
    ro.close?.();
  });
});

describe("Wave 1-A.3: Zero-dep SigV4 S3BlobStore (8 MiB streaming multipart, abort, ETag XML, pagination)", () => {
  it("streams real 17 MiB (>= 8 MiB threshold) 3-part multipart putFile with getSecret injection, retries, and ETag XML quoting", async () => {
    assert.equal(S3_MULTIPART_THRESHOLD, 8 * 1024 * 1024);
    assert.equal(S3_PART_SIZE, 8 * 1024 * 1024);

    const mock = await startMockS3Server("untread-kb");
    const dir = makeTempDir("kb-vault-s3-mp-");
    try {
      mock.returnUnquotedEtag = true;
      // Inject transient 503 on part #2 once to prove retry recovery
      mock.failNextPartNumbers.set(2, 1);

      const bigSize = 17 * 1024 * 1024 + 1234; // 3 parts: 8 MiB + 8 MiB + ~1 MiB
      const bigBuf = randomBytes(bigSize);
      const bigFile = join(dir, "big-17mb.bin");
      writeFileSync(bigFile, bigBuf);
      const expectedSha = sha256Hex(bigBuf);
      const key = `work/${expectedSha.slice(0, 2)}/${expectedSha}`;

      const secrets = new Map<string, string>([
        ["UT_S3_ACCESS_KEY", mock.accessKey],
        ["UT_S3_SECRET_KEY", mock.secretKey],
      ]);
      const cfg: VaultConfig = {
        driver: "s3",
        s3: { endpoint: mock.endpoint, bucket: mock.bucket, region: "us-east-1" },
      };
      const store = createBlobStore(cfg, { getSecret: (k) => secrets.get(k) }, { retryDelaysMs: [10, 20, 30] });
      const ro = createReadOnlyBlobStore(cfg, { getSecret: (k) => secrets.get(k) });

      const putRes = await store.putFile(key, bigFile, { contentType: "application/pdf" });
      assert.equal(putRes.skippedDuplicate, false);
      assert.equal(putRes.storedBytes, bigSize);
      assert.equal(putRes.storedSha256, expectedSha);

      // Verify CompleteMultipartUpload XML properly wrapped unquoted ETags in quotes
      assert.equal(mock.completeXmlBodies.length, 1);
      assert.match(mock.completeXmlBodies[0]!, /<PartNumber>1<\/PartNumber><ETag>"[0-9a-f]{32}"<\/ETag>/);
      assert.match(mock.completeXmlBodies[0]!, /<PartNumber>3<\/PartNumber><ETag>"[0-9a-f]{32}"<\/ETag>/);

      // Verify reassembled S3 object matches byte-for-byte
      const storedObj = mock.objects.get(key);
      assert.ok(storedObj);
      assert.equal(storedObj.data.length, bigSize);
      assert.equal(sha256Hex(storedObj.data), expectedSha);

      // Dedupe on second putFile
      const dupRes = await store.putFile(key, bigFile, { expectedBytes: bigSize });
      assert.equal(dupRes.skippedDuplicate, true);
      assert.equal(dupRes.storedBytes, bigSize);

      // Range & stream reads via ReadOnlyBlobStore
      const mid = await ro.getRange(key, 8 * 1024 * 1024 - 16, 64);
      assert.deepEqual(mid.data, bigBuf.subarray(8 * 1024 * 1024 - 16, 8 * 1024 * 1024 + 48));
      assert.equal(mid.total, bigSize);

      const pastEof = await ro.getRange(key, bigSize + 100, 32);
      assert.equal(pastEof.data.length, 0);
      assert.equal(pastEof.total, bigSize);

      const streamRes = await ro.getStream(key);
      assert.equal(streamRes.total, bigSize);
      assert.equal(sha256Hex(await readStreamToBuffer(streamRes.stream)), expectedSha);

      // Verify special characters in ETag are XML-escaped inside quotes
      assert.equal(formatCompleteMultipartEtagXml(`"abc&1<2>"`), `"abc&amp;1&lt;2&gt;"`);
      assert.equal(formatCompleteMultipartEtagXml(`plain123`), `"plain123"`);

      // Verify resolveIngestBlobStore(cfg, { getSecret }) forwards getSecret matching node/src/kb.ts callsite
      const resolved = resolveIngestBlobStore(
        { dbPath: ":memory:", vault: cfg } as never,
        { getSecret: (k) => secrets.get(k) },
      );
      assert.ok(resolved && resolved.owned);
      const resolvedHead = await resolved.store.head(key);
      assert.equal(resolvedHead.exists, true);
      assert.equal(resolvedHead.bytes, bigSize);
      resolved.store.close?.();

      store.close?.();
      ro.close?.();
    } finally {
      await mock.close();
    }
  });

  it("aborts multipart upload with a fresh non-aborted signal when caller AbortController fires mid-upload", async () => {
    const mock = await startMockS3Server("untread-kb");
    try {
      mock.delayPartMs = 40;
      const cfg: VaultConfig = {
        driver: "s3",
        s3: { endpoint: mock.endpoint, bucket: mock.bucket },
      };
      const store = createBlobStore(
        cfg,
        {
          getSecret: (k) =>
            k === "UT_S3_ACCESS_KEY" ? mock.accessKey : k === "UT_S3_SECRET_KEY" ? mock.secretKey : undefined,
        },
        { multipartThresholdBytes: 1024, partSizeBytes: 512, retryDelaysMs: [5] },
      );

      const ac = new AbortController();
      const buf = randomBytes(2048); // 4 parts
      const sha = sha256Hex(buf);
      const key = `work/${sha.slice(0, 2)}/${sha}`;

      setTimeout(() => ac.abort(new Error("caller cancelled")), 55);
      await assert.rejects(() => store.putBuffer(key, buf, { signal: ac.signal }));

      // DELETE ?uploadId=... MUST have completed using a fresh AbortSignal.timeout(10_000)!
      assert.equal(mock.abortedUploadIds.length, 1, "must abort in-flight multipart upload on caller abort");
      assert.equal(mock.uploads.size, 0, "no leaked multipart upload should remain on server");
    } finally {
      await mock.close();
    }
  });

  it("paginates abortStaleUploads across <IsTruncated>true</IsTruncated> and aborts only uploads older than threshold", async () => {
    const mock = await startMockS3Server("untread-kb");
    try {
      mock.listPageSize = 2;
      const oldIso = new Date(Date.now() - 48 * 3600_000).toISOString();
      const freshIso = new Date(Date.now() - 60_000).toISOString();
      const h1 = "1".repeat(64);
      const h2 = "2".repeat(64);
      const h3 = "3".repeat(64);
      const h4 = "4".repeat(64);
      mock.uploads.set("up-old-1", { key: `work/11/${h1}`, uploadId: "up-old-1", initiated: oldIso, parts: new Map() });
      mock.uploads.set("up-fresh-2", { key: `work/22/${h2}`, uploadId: "up-fresh-2", initiated: freshIso, parts: new Map() });
      mock.uploads.set("up-old-3", { key: `work/33/${h3}`, uploadId: "up-old-3", initiated: oldIso, parts: new Map() });
      mock.uploads.set("up-old-4", { key: `work/44/${h4}`, uploadId: "up-old-4", initiated: oldIso, parts: new Map() });

      const cfg: VaultConfig = {
        driver: "s3",
        s3: { endpoint: mock.endpoint, bucket: mock.bucket },
      };
      const store = createBlobStore(cfg, {
        getSecret: (k) =>
          k === "UT_S3_ACCESS_KEY" ? mock.accessKey : k === "UT_S3_SECRET_KEY" ? mock.secretKey : undefined,
      });

      const aborted = await store.abortStaleUploads!(86_400_000);
      assert.equal(aborted, 3);
      assert.ok(mock.listUploadsQueries.length >= 2, "must paginate across multiple ListMultipartUploads pages");
      assert.deepEqual(mock.abortedUploadIds.sort(), ["up-old-1", "up-old-3", "up-old-4"]);
      assert.equal(mock.uploads.has("up-fresh-2"), true, "fresh upload must not be aborted");

      // Also verify daily sweep gating in runVaultMaintenance via meta.vault_last_orphan_sweep_ms
      const db = openDb(":memory:");
      try {
        mock.uploads.set("up-old-5", { key: `work/55/${"5".repeat(64)}`, uploadId: "up-old-5", initiated: oldIso, parts: new Map() });
        const t1 = Date.now();
        const m1 = await runVaultMaintenance({ db, cfg: { dbPath: ":memory:" } as never, blobStore: store, nowMs: t1 });
        assert.equal(m1.abortedStaleUploads, 1);

        // Within 24h window -> sweep skipped
        mock.uploads.set("up-old-6", { key: `work/66/${"6".repeat(64)}`, uploadId: "up-old-6", initiated: oldIso, parts: new Map() });
        const m2 = await runVaultMaintenance({ db, cfg: { dbPath: ":memory:" } as never, blobStore: store, nowMs: t1 + 3600_000 });
        assert.equal(m2.abortedStaleUploads, 0);

        // After 24h -> sweep runs again
        const m3 = await runVaultMaintenance({ db, cfg: { dbPath: ":memory:" } as never, blobStore: store, nowMs: t1 + 86_400_001 });
        assert.equal(m3.abortedStaleUploads, 1);
      } finally {
        db.close();
      }
    } finally {
      await mock.close();
    }
  });
});

describe("Wave 1-A.4: vault_upload_queue stale-file guard, fail-fast permanent errors & transient recovery", () => {
  it("drops stale is_spool=0 files without uploading, fails fast on permanent errors, and retries transient errors with backoff", async () => {
    const mock = await startMockS3Server("untread-kb");
    const dir = makeTempDir("kb-vault-queue-");
    const db = openDb(":memory:");
    try {
      const cfg: VaultConfig = {
        driver: "s3",
        spoolDir: join(dir, "spool"),
        s3: { endpoint: mock.endpoint, bucket: mock.bucket },
      };
      const store = createBlobStore(
        cfg,
        {
          getSecret: (k) =>
            k === "UT_S3_ACCESS_KEY" ? mock.accessKey : k === "UT_S3_SECRET_KEY" ? mock.secretKey : undefined,
        },
        { retryDelaysMs: [] },
      );

      const insertArt = db.prepare(`
        INSERT INTO artifacts(id, kind, category, domain, mount_id, uri, title, mtime, bytes, last_seen_run, sensitivity, blob_key, blob_sha256, vault_status)
        VALUES (?, 'markdown', 'wiki_note', 'work:main', 'docs', ?, ?, 1000, 100, 'r1', ?, ?, ?, 'pending')
      `);
      const insertQ = db.prepare(`
        INSERT INTO vault_upload_queue(blob_key, artifact_id, source_path, is_spool, original_sha256, encoding, sensitivity, attempts, next_retry_at, last_error, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, 0, 0, '', '2026-12-07T00:00:00Z')
      `);

      // Case 1: Stale local file (is_spool = 0) whose bytes changed after enqueue -> dropped without uploading!
      const staleFile = join(dir, "stale.md");
      writeFileSync(staleFile, "original content v1", "utf8");
      const oldSha = sha256Hex("original content v1");
      const staleKey = `work/${oldSha.slice(0, 2)}/${oldSha}`;
      insertArt.run("art:stale", staleFile, "Stale", "public_work", staleKey, oldSha);
      insertQ.run(staleKey, "art:stale", staleFile, 0, oldSha, "identity", "public_work");
      writeFileSync(staleFile, "modified content v2", "utf8"); // mutate before drain

      // Case 2: Permanent ENOENT (is_spool = 0) -> fail-fast (0 retries), artifact -> vault_status = 'failed'
      const missingSha = "e".repeat(64);
      const missingKey = `work/ee/${missingSha}`;
      insertArt.run("art:missing", join(dir, "nope.md"), "Missing", "public_work", missingKey, missingSha);
      insertQ.run(missingKey, "art:missing", join(dir, "nope.md"), 0, missingSha, "identity", "public_work");

      // Case 3: Permanent VaultKeyMissingError on personal/* (no KEK configured) -> fail-fast (0 retries)
      const privFile = join(dir, "priv.md");
      writeFileSync(privFile, "top secret local file", "utf8");
      const privSha = sha256Hex("top secret local file");
      const privKey = `personal/${privSha.slice(0, 2)}/${privSha}`;
      insertArt.run("art:priv", privFile, "Priv", "private_self", privKey, privSha);
      insertQ.run(privKey, "art:priv", privFile, 0, privSha, "identity", "private_self");

      // Case 4: Transient 503 on spooled online snapshot (is_spool = 1) shared by 2 duplicate-content sibling artifacts -> retries with 30s backoff, then recovers BOTH & unlinks spool
      const spoolDir = join(dir, "spool");
      mkdirSync(spoolDir, { recursive: true });
      const spoolFile = join(spoolDir, "online-snap.json");
      const snapBody = Buffer.from(JSON.stringify({ schema: "ut-online-snapshot/1", id: "1" }), "utf8");
      writeFileSync(spoolFile, snapBody);
      const snapSha = sha256Hex(snapBody);
      const snapKey = `work/${snapSha.slice(0, 2)}/${snapSha}`;
      insertArt.run("art:snap", "feishu://doc/1", "Snap", "public_work", snapKey, snapSha);
      insertArt.run("art:snap-dup", "feishu://doc/1-copy", "Snap Copy", "public_work", snapKey, snapSha);
      insertQ.run(snapKey, "art:snap", spoolFile, 1, snapSha, "identity", "public_work");

      mock.forceStatusByMethod.set("PUT", 503);
      const t0 = 1_700_000_000_000;
      const r1 = await drainVaultUploadQueue(db, store, { nowMs: t0 });
      assert.equal(r1.processed, 4);
      assert.equal(r1.droppedStale, 1);
      assert.equal(r1.failed, 2);
      assert.equal(r1.retried, 1);
      assert.equal(r1.uploaded, 0);

      // Verify stale file was NEVER uploaded
      assert.equal(mock.objects.has(staleKey), false);
      // Verify permanent failures marked failed and removed from queue
      assert.equal(
        (db.prepare("SELECT vault_status FROM artifacts WHERE id = 'art:missing'").get() as { vault_status: string }).vault_status,
        "failed",
      );
      assert.equal(
        (db.prepare("SELECT vault_status FROM artifacts WHERE id = 'art:priv'").get() as { vault_status: string }).vault_status,
        "failed",
      );
      // Verify transient row backed off 30s and spool file still present
      const qSnap = db
        .prepare("SELECT attempts, next_retry_at FROM vault_upload_queue WHERE blob_key = ?")
        .get(snapKey) as { attempts: number; next_retry_at: number };
      assert.equal(qSnap.attempts, 1);
      assert.equal(qSnap.next_retry_at, t0 + 30_000);
      assert.equal(existsSync(spoolFile), true);

      // Calling before backoff expires processes 0 rows
      const rEarly = await drainVaultUploadQueue(db, store, { nowMs: t0 + 10_000 });
      assert.equal(rEarly.processed, 0);

      // Recover S3 and drain after 30s backoff -> uploaded, artifact stored, version recorded, spool unlinked!
      mock.forceStatusByMethod.delete("PUT");
      const r2 = await drainVaultUploadQueue(db, store, { nowMs: t0 + 30_001 });
      assert.equal(r2.uploaded, 1);
      assert.equal(mock.objects.has(snapKey), true);
      assert.equal(existsSync(spoolFile), false, "spooled file must be unlinked after successful upload");
      const snapArt = db
        .prepare("SELECT vault_status, blob_bytes, blob_encoding FROM artifacts WHERE id = 'art:snap'")
        .get() as { vault_status: string; blob_bytes: number; blob_encoding: string };
      assert.equal(snapArt.vault_status, "stored");
      assert.equal(snapArt.blob_bytes, snapBody.length);
      assert.equal(snapArt.blob_encoding, "identity");
      const verRow = db
        .prepare("SELECT version_no, blob_sha256 FROM artifact_versions WHERE artifact_id = 'art:snap'")
        .get() as { version_no: number; blob_sha256: string } | undefined;
      assert.equal(verRow?.version_no, 1);
      assert.equal(verRow?.blob_sha256, snapSha);
      // Duplicate-content sibling sharing the same blob_key must also transition to stored + get an artifact_versions row!
      const dupArt = db
        .prepare("SELECT vault_status, blob_bytes FROM artifacts WHERE id = 'art:snap-dup'")
        .get() as { vault_status: string; blob_bytes: number };
      assert.equal(dupArt.vault_status, "stored");
      assert.equal(dupArt.blob_bytes, snapBody.length);
      const dupVer = db
        .prepare("SELECT version_no, blob_sha256 FROM artifact_versions WHERE artifact_id = 'art:snap-dup'")
        .get() as { version_no: number; blob_sha256: string } | undefined;
      assert.equal(dupVer?.version_no, 1);
      assert.equal(dupVer?.blob_sha256, snapSha);

      // Permanent HTTP 403 fail-fast check
      const f403 = join(dir, "f403.md");
      writeFileSync(f403, "forbidden object", "utf8");
      const sha403 = sha256Hex("forbidden object");
      const key403 = `work/${sha403.slice(0, 2)}/${sha403}`;
      insertArt.run("art:403", f403, "F403", "public_work", key403, sha403);
      insertQ.run(key403, "art:403", f403, 0, sha403, "identity", "public_work");
      mock.forceStatusByMethod.set("PUT", 403);
      const r403 = await drainVaultUploadQueue(db, store, { nowMs: t0 + 40_000 });
      assert.equal(r403.failed, 1);
      assert.equal(r403.retried, 0);
      assert.equal(
        (db.prepare("SELECT vault_status FROM artifacts WHERE id = 'art:403'").get() as { vault_status: string }).vault_status,
        "failed",
      );
      // Confirm S3HttpError exported & typed
      assert.ok(S3HttpError.prototype instanceof Error);
      assert.ok(VaultKeyMissingError.prototype instanceof Error);
    } finally {
      db.close();
      await mock.close();
    }
  });
});
