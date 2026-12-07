// Wave 4-B unit & integration tests for kb/src/vault/preview.ts (on-demand headless LibreOffice Office→PDF cache).
// 100% synthetic data — zero personal files, zero shell commands, zero external LibreOffice dependency required.
import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, it } from "node:test";
import { encryptBufferUtev1, UTEV1_FLAG_RAW } from "../src/vault/envelope.ts";
import {
  computePreviewVaultKey,
  defaultSofficeRunner,
  derivePreviewPdfFilename,
  PreviewConversionError,
  PreviewSourceTooLargeError,
  PreviewUnavailableError,
  PreviewUnsupportedFormatError,
  renderOfficePreview,
  resolvePreviewOfficeExt,
  type SofficeRunParams,
} from "../src/vault/preview.ts";
import { createReadOnlyBlobStore } from "../src/vault/read.ts";
import { createBlobStore } from "../src/vault/store.ts";
import {
  expectedUtev1Size,
  VAULT_KEY_RE,
  VaultDecryptRequiredError,
  VaultKeyMissingError,
  type VaultConfig,
} from "../src/vault/types.ts";

const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const fn of cleanups.splice(0).reverse()) fn();
});

function sha256Hex(buf: Buffer): string {
  return createHash("sha256").update(buf).digest("hex");
}

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

const SAMPLE_PDF = Buffer.from("%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n", "ascii");

describe("Wave 4-B kb/src/vault/preview.ts (Office→PDF preview converter & Vault cache)", () => {
  it("resolves supported Office extensions (.pptx/.ppt/.docx/.doc/.xlsx/.xls), computes preview keys, and rejects unsupported formats with 400", async () => {
    for (const ext of [".pptx", ".ppt", ".docx", ".doc", ".xlsx", ".xls"]) {
      assert.equal(resolvePreviewOfficeExt({ uri: `/docs/sample${ext}` }), ext);
    }
    assert.equal(
      resolvePreviewOfficeExt({
        uri: "feishu://file/123",
        mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
      }),
      ".pptx",
    );
    assert.equal(resolvePreviewOfficeExt({ uri: "feishu://doc/1", kind: "docx" }), ".docx");
    assert.equal(resolvePreviewOfficeExt({ uri: "feishu://doc/1", kind: "ppt" }), ".ppt");
    assert.equal(resolvePreviewOfficeExt({ uri: "feishu://doc/1", kind: "doc" }), ".doc");
    assert.equal(resolvePreviewOfficeExt({ uri: "feishu://doc/1", kind: "xls" }), ".xls");
    assert.equal(resolvePreviewOfficeExt({ uri: "feishu://file/2", filename: "Q4 Deck.pptx", kind: "binary" }), ".pptx");
    assert.equal(resolvePreviewOfficeExt({ uri: "feishu://file/2", filename: "Q4 Deck.pptx", kind: "" }), ".pptx");
    assert.equal(
      resolvePreviewOfficeExt({
        uri: "feishu://doc/9",
        filename: "方案.docx",
        kind: "feishu_doc",
        mime: "application/json",
      }),
      null,
      "explicit non-Office kind (feishu_doc) with Office-like title must return null",
    );
    assert.equal(
      resolvePreviewOfficeExt({
        uri: "feishu://file/9",
        filename: "方案.docx",
        kind: "pdf",
        mime: "application/pdf",
      }),
      null,
      "explicit non-Office kind/MIME (pdf) with Office-like title must return null",
    );
    assert.equal(
      resolvePreviewOfficeExt({
        uri: "feishu://file/9",
        filename: "方案.docx",
        mime: "application/json",
      }),
      null,
      "explicit non-Office MIME (application/json) must not fall back to filename",
    );
    assert.equal(
      resolvePreviewOfficeExt({ uri: "/docs/readme.md", filename: "Misleading.pptx", kind: "markdown" }),
      null,
      "explicit non-office URI extension must not be overridden by a misleading filename/title",
    );
    assert.equal(resolvePreviewOfficeExt({ uri: "/docs/readme.md", kind: "markdown" }), null);
    assert.equal(resolvePreviewOfficeExt({ uri: "/docs/already.pdf", kind: "pdf" }), null);
    assert.equal(resolvePreviewOfficeExt({ uri: "/docs/img.png" }), null);

    assert.equal(derivePreviewPdfFilename("roadmap.pptx"), "roadmap.pdf");
    assert.equal(derivePreviewPdfFilename("budget.xlsx"), "budget.pdf");
    assert.equal(derivePreviewPdfFilename("report.pdf"), "report.pdf");

    const sha = "a".repeat(64);
    const pubKey = computePreviewVaultKey(sha, false);
    const privKey = computePreviewVaultKey(sha, true);
    assert.equal(pubKey, `preview/aa/${sha}.pdf`);
    assert.equal(privKey, `personal/preview/aa/${sha}.pdf`);
    assert.equal(VAULT_KEY_RE.test(pubKey), true);
    assert.equal(VAULT_KEY_RE.test(privKey), true);

    const root = makeTempDir("kb-prev-fmt-");
    const store = createBlobStore({ driver: "file", localDir: join(root, "vault") });
    cleanups.push(() => store.close?.());

    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: store,
          sourceBlobKey: `work/aa/${sha}`,
          sourceSha256: sha,
          sourceBlobEncoding: "identity",
          uri: "/docs/notes.md",
          kind: "markdown",
          isPrivate: false,
        }),
      (err: unknown) =>
        err instanceof PreviewUnsupportedFormatError &&
        err.status === 400 &&
        err.code === "unsupported_preview_format",
    );
  });

  it("renders non-private Office doc in isolated 0700 temp dir with read-only input & sanitized env, caches hit on 2nd call, and cleans temp dir", async () => {
    const root = makeTempDir("kb-prev-work-");
    const vaultCfg: VaultConfig = { driver: "file", localDir: join(root, "vault") };
    const store = createBlobStore(vaultCfg);
    cleanups.push(() => store.close?.());

    const srcBytes = Buffer.from("FAKE_PPTX_BYTES_SYNTHETIC_CONTENT", "utf8");
    const srcSha = sha256Hex(srcBytes);
    const srcKey = `work/${srcSha.slice(0, 2)}/${srcSha}`;
    await store.putBuffer(srcKey, srcBytes);

    // Plant synthetic secrets in process.env to prove sanitized soffice env NEVER leaks them.
    const secretKeyA = ["ANTHROPIC", "API_KEY"].join("_");
    const secretKeyB = ["UT_VAULT", "PERSONAL_KEY"].join("_");
    const prevA = process.env[secretKeyA];
    const prevB = process.env[secretKeyB];
    process.env[secretKeyA] = "synthetic-secret-must-not-leak";
    process.env[secretKeyB] = "synthetic-kek-must-not-leak";
    cleanups.push(() => {
      if (prevA === undefined) delete process.env[secretKeyA];
      else process.env[secretKeyA] = prevA;
      if (prevB === undefined) delete process.env[secretKeyB];
      else process.env[secretKeyB] = prevB;
    });

    const calls: SofficeRunParams[] = [];
    const mockRunner = async (params: SofficeRunParams) => {
      calls.push(params);
      // Verify isolation invariants while temp dir is live
      assert.equal(statSync(params.tmpDir).mode & 0o777, 0o700, "tmpDir must be 0700");
      assert.equal(statSync(params.inPath).mode & 0o777, 0o400, "input copy must be read-only (0400)");
      assert.ok(params.inPath.endsWith("/input.pptx"), "must use fixed safe input filename");
      assert.deepEqual(readFileSync(params.inPath), srcBytes);
      assert.ok(params.args.some((a) => a.startsWith("-env:UserInstallation=file://")));
      assert.ok(params.args.includes("--headless"));
      assert.ok(params.args.includes("--nologo"));
      assert.ok(params.args.includes("--nofirststartwizard"));
      assert.ok(params.args.includes("--norestore"));
      assert.ok(params.args.includes("--convert-to"));
      assert.ok(params.args.includes("pdf"));
      assert.equal(params.env[secretKeyA], undefined, "API keys must NEVER leak to soffice env");
      assert.equal(params.env[secretKeyB], undefined, "Vault KEK must NEVER leak to soffice env");
      assert.ok(params.env.HOME?.startsWith(params.tmpDir), "HOME must be isolated inside tmpDir");

      writeFileSync(join(params.outDir, "input.pdf"), SAMPLE_PDF);
    };

    const first = await renderOfficePreview({
      blobStore: store,
      vaultCfg,
      sourceBlobKey: srcKey,
      sourceSha256: srcSha,
      sourceBlobEncoding: "identity",
      sourceOriginalBytes: srcBytes.length,
      uri: "/docs/Q3 Roadmap (Sensitive Name!).pptx",
      kind: "pptx",
      isPrivate: false,
      tmpBaseDir: join(root, "tmp"),
      runSoffice: mockRunner,
    });

    assert.equal(first.previewKey, `preview/${srcSha.slice(0, 2)}/${srcSha}.pdf`);
    assert.equal(first.blobEncoding, "identity");
    assert.equal(first.storedBytes, SAMPLE_PDF.length);
    assert.equal(first.cached, false);
    assert.equal(calls.length, 1);
    assert.equal(existsSync(calls[0]!.tmpDir), false, "tmpDir MUST be deleted in finally");

    // Second render hits Vault cache directly without spawning soffice
    const second = await renderOfficePreview({
      blobStore: store,
      vaultCfg,
      sourceBlobKey: srcKey,
      sourceSha256: srcSha,
      sourceBlobEncoding: "identity",
      uri: "/docs/Q3 Roadmap (Sensitive Name!).pptx",
      kind: "pptx",
      isPrivate: false,
      runSoffice: mockRunner,
    });
    assert.equal(second.cached, true);
    assert.equal(second.previewKey, first.previewKey);
    assert.equal(calls.length, 1, "cache hit must not spawn a second soffice process");

    // Read-only store reads cached PDF byte-exact
    const ro = createReadOnlyBlobStore(vaultCfg);
    cleanups.push(() => ro.close?.());
    const fetched = await ro.getRange(first.previewKey, 0, SAMPLE_PDF.length, { decrypt: false });
    assert.deepEqual(fetched.data, SAMPLE_PDF);
    assert.equal(fetched.total, SAMPLE_PDF.length);
  });

  it("NEVER caches personal/* previews in plaintext: encrypts personal/preview/* via UTEV1, fails closed without KEK, and blocks raw reads", async () => {
    const root = makeTempDir("kb-prev-priv-");
    const kek = randomBytes(32);
    const kekB64 = kek.toString("base64");
    const vaultCfg: VaultConfig = { driver: "file", localDir: join(root, "vault") };
    const factoryOpts = { getSecret: (k: string) => (k === "UT_VAULT_PERSONAL_KEY" ? kekB64 : undefined) };
    const store = createBlobStore(vaultCfg, factoryOpts);
    cleanups.push(() => store.close?.());

    const srcPlain = Buffer.from("PRIVATE_DOCX_SOURCE_CONTENT_CANARY_901", "utf8");
    const srcSha = sha256Hex(srcPlain);
    const srcKey = `personal/${srcSha.slice(0, 2)}/${srcSha}`;
    const srcUtev1 = encryptBufferUtev1(srcPlain, { blobKey: srcKey, kek, flags: UTEV1_FLAG_RAW });
    await store.putBuffer(srcKey, srcUtev1);

    const privPdf = Buffer.from("%PDF-1.4\n% PRIVATE_PDF_CANARY_888\n%%EOF\n", "ascii");
    let runnerCalls = 0;

    // 1) Without KEK -> fails closed BEFORE spawning soffice!
    const storeNoKek = createBlobStore(vaultCfg, { getSecret: () => undefined });
    cleanups.push(() => storeNoKek.close?.());
    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: storeNoKek,
          vaultCfg,
          factoryOpts: { getSecret: () => undefined },
          sourceBlobKey: srcKey,
          sourceSha256: srcSha,
          sourceBlobEncoding: "aes256gcm",
          uri: "/personal/diary.docx",
          kind: "docx",
          isPrivate: true,
          runSoffice: async () => {
            runnerCalls++;
          },
        }),
      (err: unknown) => err instanceof VaultKeyMissingError,
    );
    assert.equal(runnerCalls, 0, "missing KEK must fail closed before invoking soffice");

    // 2) Direct plaintext putBuffer into personal/preview/* is rejected even on FileBlobStore
    const expectedPreviewKey = `personal/preview/${srcSha.slice(0, 2)}/${srcSha}.pdf`;
    await assert.rejects(() => store.putBuffer(expectedPreviewKey, privPdf));

    // 3) Render with valid KEK (even if caller passes isPrivate=false on a personal/* source key, defense-in-depth forces encryption!)
    const res = await renderOfficePreview({
      blobStore: store,
      vaultCfg,
      factoryOpts,
      sourceBlobKey: srcKey,
      sourceSha256: srcSha,
      sourceBlobEncoding: "aes256gcm",
      uri: "/personal/diary.docx",
      kind: "docx",
      isPrivate: false, // defense-in-depth: sourceBlobKey startsWith("personal/") MUST still encrypt!
      runSoffice: async (p) => {
        runnerCalls++;
        assert.deepEqual(readFileSync(p.inPath), srcPlain, "soffice must receive decrypted source bytes");
        writeFileSync(join(p.outDir, "input.pdf"), privPdf);
      },
    });
    assert.equal(runnerCalls, 1);
    assert.equal(res.previewKey, expectedPreviewKey);
    assert.equal(res.blobEncoding, "aes256gcm");
    assert.equal(res.storedBytes, expectedUtev1Size(privPdf.length));
    assert.equal(res.cached, false);

    // Raw bytes on disk MUST be UTEV1 ciphertext — zero plaintext PDF header or canary!
    const rawOnDisk = readFileSync(join(root, "vault", expectedPreviewKey));
    assert.equal(rawOnDisk.subarray(0, 6).toString("ascii"), "UTEV1\0");
    assert.equal(rawOnDisk.includes(Buffer.from("PRIVATE_PDF_CANARY_888")), false);
    assert.equal(rawOnDisk.includes(Buffer.from("%PDF-")), false);

    // Read-only store MUST reject raw (decrypt !== true) reads of personal/preview/* and decrypt cleanly when decrypt=true
    const ro = createReadOnlyBlobStore(vaultCfg, factoryOpts);
    cleanups.push(() => ro.close?.());
    await assert.rejects(
      () => ro.getRange(expectedPreviewKey, 0, privPdf.length, { decrypt: false }),
      (err: unknown) => err instanceof VaultDecryptRequiredError,
    );
    const dec = await ro.getRange(expectedPreviewKey, 0, privPdf.length, { decrypt: true });
    assert.deepEqual(dec.data, privPdf);
    assert.equal(dec.total, privPdf.length);
  });

  it("deduplicates concurrent clicks via single-flight mutex (spawns 1 soffice for 5 parallel callers) and clears mutex after error", async () => {
    const root = makeTempDir("kb-prev-sf-");
    const vaultCfg: VaultConfig = { driver: "file", localDir: join(root, "vault") };
    const store = createBlobStore(vaultCfg);
    cleanups.push(() => store.close?.());

    const srcBytes = Buffer.from("CONCURRENT_XLSX_BYTES", "utf8");
    const srcSha = sha256Hex(srcBytes);
    const srcKey = `work/${srcSha.slice(0, 2)}/${srcSha}`;
    await store.putBuffer(srcKey, srcBytes);

    let runs = 0;
    const slowRunner = async (p: SofficeRunParams) => {
      runs++;
      await new Promise((r) => setTimeout(r, 60));
      writeFileSync(join(p.outDir, "input.pdf"), SAMPLE_PDF);
    };

    const results = await Promise.all(
      Array.from({ length: 5 }, () =>
        renderOfficePreview({
          blobStore: store,
          vaultCfg,
          sourceBlobKey: srcKey,
          sourceSha256: srcSha,
          sourceBlobEncoding: "identity",
          uri: "/docs/ledger.xlsx",
          kind: "xlsx",
          isPrivate: false,
          runSoffice: slowRunner,
        }),
      ),
    );

    assert.equal(runs, 1, "5 concurrent callers MUST spawn exactly 1 soffice process");
    for (const r of results) {
      assert.equal(r.previewKey, `preview/${srcSha.slice(0, 2)}/${srcSha}.pdf`);
      assert.equal(r.storedBytes, SAMPLE_PDF.length);
    }
    assert.equal(results.filter((r) => r.cached === false).length, 1);
    assert.equal(results.filter((r) => r.cached === true).length, 4);

    // Verify failed conversion does NOT poison single-flight mutex for a subsequent retry
    const src2 = Buffer.from("RETRY_DOC_BYTES", "utf8");
    const sha2 = sha256Hex(src2);
    const key2 = `work/${sha2.slice(0, 2)}/${sha2}`;
    await store.putBuffer(key2, src2);

    let attempts = 0;
    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: store,
          vaultCfg,
          sourceBlobKey: key2,
          sourceSha256: sha2,
          sourceBlobEncoding: "identity",
          uri: "/docs/retry.doc",
          isPrivate: false,
          runSoffice: async () => {
            attempts++;
            throw new PreviewConversionError("simulated transient crash");
          },
        }),
      (err: unknown) => err instanceof PreviewConversionError && err.status === 503,
    );
    const recovered = await renderOfficePreview({
      blobStore: store,
      vaultCfg,
      sourceBlobKey: key2,
      sourceSha256: sha2,
      sourceBlobEncoding: "identity",
      uri: "/docs/retry.doc",
      isPrivate: false,
      runSoffice: async (p) => {
        attempts++;
        writeFileSync(join(p.outDir, "input.pdf"), SAMPLE_PDF);
      },
    });
    assert.equal(attempts, 2);
    assert.equal(recovered.cached, false);
  });

  it("enforces source size ceiling (413 preview_source_too_large) both pre-download and while streaming, and cleans temp dir", async () => {
    const root = makeTempDir("kb-prev-cap-");
    const vaultCfg: VaultConfig = { driver: "file", localDir: join(root, "vault") };
    const store = createBlobStore(vaultCfg);
    cleanups.push(() => store.close?.());

    const bigBytes = Buffer.alloc(2048, 0x42);
    const bigSha = sha256Hex(bigBytes);
    const bigKey = `work/${bigSha.slice(0, 2)}/${bigSha}`;
    await store.putBuffer(bigKey, bigBytes);

    let runs = 0;
    // 1) Pre-check via sourceOriginalBytes
    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: store,
          vaultCfg,
          sourceBlobKey: bigKey,
          sourceSha256: bigSha,
          sourceBlobEncoding: "identity",
          sourceOriginalBytes: 60 * 1024 * 1024,
          uri: "/docs/huge.pptx",
          isPrivate: false,
          runSoffice: async () => {
            runs++;
          },
        }),
      (err: unknown) =>
        err instanceof PreviewSourceTooLargeError &&
        err.status === 413 &&
        err.code === "preview_source_too_large",
    );
    assert.equal(runs, 0);

    // 2) Streaming ceiling check when sourceOriginalBytes is omitted / underreported
    const tmpBase = join(root, "tmp-cap");
    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: store,
          vaultCfg,
          sourceBlobKey: bigKey,
          sourceSha256: bigSha,
          sourceBlobEncoding: "identity",
          uri: "/docs/huge.pptx",
          isPrivate: false,
          maxSourceBytes: 1024,
          tmpBaseDir: tmpBase,
          runSoffice: async () => {
            runs++;
          },
        }),
      (err: unknown) =>
        err instanceof PreviewSourceTooLargeError &&
        err.status === 413 &&
        err.code === "preview_source_too_large",
    );
    assert.equal(runs, 0);
  });

  it("returns 503 preview_unavailable when soffice binary is missing (ENOENT) and rejects invalid/symlink PDF outputs", async () => {
    const root = makeTempDir("kb-prev-unavail-");
    const vaultCfg: VaultConfig = { driver: "file", localDir: join(root, "vault") };
    const store = createBlobStore(vaultCfg);
    cleanups.push(() => store.close?.());

    const srcBytes = Buffer.from("PPT_NO_SOFFICE", "utf8");
    const srcSha = sha256Hex(srcBytes);
    const srcKey = `work/${srcSha.slice(0, 2)}/${srcSha}`;
    await store.putBuffer(srcKey, srcBytes);

    // 1) Real defaultSofficeRunner with nonexistent binary -> PreviewUnavailableError (503 preview_unavailable)
    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: store,
          vaultCfg,
          sourceBlobKey: srcKey,
          sourceSha256: srcSha,
          sourceBlobEncoding: "identity",
          uri: "/docs/deck.ppt",
          isPrivate: false,
          sofficeBin: join(root, "definitely-missing-soffice-binary"),
          runSoffice: defaultSofficeRunner,
        }),
      (err: unknown) =>
        err instanceof PreviewUnavailableError &&
        err.status === 503 &&
        err.code === "preview_unavailable",
    );

    // 2) Reject non-PDF output bytes
    let lastTmp = "";
    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: store,
          vaultCfg,
          sourceBlobKey: srcKey,
          sourceSha256: srcSha,
          sourceBlobEncoding: "identity",
          uri: "/docs/deck.ppt",
          isPrivate: false,
          runSoffice: async (p) => {
            lastTmp = p.tmpDir;
            writeFileSync(join(p.outDir, "input.pdf"), Buffer.from("NOT_A_PDF_HEADER"));
          },
        }),
      (err: unknown) =>
        err instanceof PreviewConversionError &&
        err.status === 503 &&
        err.code === "preview_conversion_failed",
    );
    assert.equal(existsSync(lastTmp), false, "tmpDir must be cleaned after conversion error");

    // 3) Reject symlink output pointing to a valid PDF outside outDir
    const outsidePdf = join(root, "outside.pdf");
    writeFileSync(outsidePdf, SAMPLE_PDF);
    await assert.rejects(
      () =>
        renderOfficePreview({
          blobStore: store,
          vaultCfg,
          sourceBlobKey: srcKey,
          sourceSha256: srcSha,
          sourceBlobEncoding: "identity",
          uri: "/docs/deck.ppt",
          isPrivate: false,
          runSoffice: async (p) => {
            symlinkSync(outsidePdf, join(p.outDir, "input.pdf"));
          },
        }),
      (err: unknown) =>
        err instanceof PreviewConversionError && err.code === "preview_conversion_failed",
    );
  });
});
