// On-demand headless LibreOffice Office→PDF preview converter & Vault cache writer (Wave 4-B).
// Zero external npm dependencies — Node >= 24 built-ins only.
//
// Security & privacy invariants:
//   - NEVER stores plaintext `personal/*` previews: `private_self` or `personal/*` sources MUST cache at
//     `personal/preview/<sha[0:2]>/<sha>.pdf` encrypted via UTEV1 (`aes256gcm`), failing closed if KEK is absent.
//   - Per-(vaultNamespace, previewKey) in-memory single-flight deduplication prevents concurrent duplicate renders.
//   - Source size ceiling: 50 MiB (`413 preview_source_too_large`), enforced both pre-download and while streaming.
//   - Isolated 0700 temp dir with fresh LibreOffice UserInstallation profile, read-only (0400) fixed input filename,
//     sanitized minimal env (zero secret leakage), `execFile` (zero shell), 30s timeout, always removed in `finally`.
import { execFile } from "node:child_process";
import {
  chmodSync,
  closeSync,
  createWriteStream,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readSync,
  rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { Transform } from "node:stream";
import { pipeline } from "node:stream/promises";
import { pathToFileURL } from "node:url";
import { createGunzip } from "node:zlib";
import { encryptFileToUtev1, requirePersonalKek, UTEV1_FLAG_RAW } from "./envelope.ts";
import { expandHomeLocal } from "./read.ts";
import { getBlobStoreRuntimeMeta } from "./store.ts";
import {
  computePreviewVaultKey,
  derivePreviewPdfFilename,
  MAX_ORIGINAL_BYTES,
  PREVIEW_MAX_SOURCE_BYTES,
  PREVIEWABLE_OFFICE_EXTS,
  resolvePreviewOfficeExt,
  type BlobEncoding,
  type BlobStore,
  type BlobStoreFactoryOpts,
  type VaultConfig,
} from "./types.ts";

export {
  computePreviewVaultKey,
  derivePreviewPdfFilename,
  PREVIEW_MAX_SOURCE_BYTES,
  PREVIEWABLE_OFFICE_EXTS,
  resolvePreviewOfficeExt,
};

export const PREVIEW_TIMEOUT_MS = 30_000;
const PDF_MAGIC = Buffer.from("%PDF-", "ascii");
const DEFAULT_SAFE_PATH = "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin";

export class PreviewError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "PreviewError";
    this.status = status;
    this.code = code;
  }
}

export class PreviewUnsupportedFormatError extends PreviewError {
  constructor(detail = "该文件格式不支持 PDF 预览转换") {
    super(400, "unsupported_preview_format", detail);
    this.name = "PreviewUnsupportedFormatError";
  }
}

export class PreviewSourceTooLargeError extends PreviewError {
  readonly bytes: number;
  readonly limitBytes: number;

  constructor(bytes: number, limitBytes: number = PREVIEW_MAX_SOURCE_BYTES) {
    super(
      413,
      "preview_source_too_large",
      `原件体积 (${bytes} B) 超过预览转换上限 (${limitBytes} B)，请直接下载查看`,
    );
    this.name = "PreviewSourceTooLargeError";
    this.bytes = bytes;
    this.limitBytes = limitBytes;
  }
}

export class PreviewUnavailableError extends PreviewError {
  constructor(detail = "LibreOffice (soffice) 未安装或当前不可用") {
    super(503, "preview_unavailable", detail);
    this.name = "PreviewUnavailableError";
  }
}

export class PreviewConversionError extends PreviewError {
  constructor(detail = "Office 转 PDF 预览失败") {
    super(503, "preview_conversion_failed", detail);
    this.name = "PreviewConversionError";
  }
}

export interface SofficeRunParams {
  sofficeBin: string;
  args: readonly string[];
  env: NodeJS.ProcessEnv;
  timeoutMs: number;
  signal?: AbortSignal;
  inPath: string;
  outDir: string;
  profileDir: string;
  tmpDir: string;
}

export type SofficeRunner = (params: SofficeRunParams) => Promise<void>;

export interface RenderOfficePreviewInput {
  blobStore: BlobStore;
  vaultCfg?: VaultConfig;
  factoryOpts?: BlobStoreFactoryOpts;
  sourceBlobKey: string;
  sourceSha256: string;
  sourceBlobEncoding: BlobEncoding;
  sourceOriginalBytes?: number;
  uri?: string;
  filename?: string;
  kind?: string;
  mime?: string;
  isPrivate: boolean;
  maxSourceBytes?: number;
  timeoutMs?: number;
  sofficeBin?: string;
  tmpBaseDir?: string;
  runSoffice?: SofficeRunner;
  signal?: AbortSignal;
}

export interface RenderOfficePreviewResult {
  previewKey: string;
  storedBytes: number;
  blobEncoding: BlobEncoding;
  cached: boolean;
}

const storeIds = new WeakMap<BlobStore, number>();
let nextStoreId = 1;
const inFlightRenders = new Map<string, Promise<RenderOfficePreviewResult>>();

function vaultNamespaceOf(blobStore: BlobStore, vaultCfg?: VaultConfig): string {
  const cfg = vaultCfg ?? getBlobStoreRuntimeMeta(blobStore)?.cfg;
  if (cfg?.driver === "s3" && cfg.s3?.endpoint && cfg.s3?.bucket) {
    return `s3:${cfg.s3.endpoint.trim().replace(/\/+$/, "")}/${cfg.s3.bucket}`;
  }
  if (cfg?.driver === "file" && cfg.localDir) {
    return `file:${resolve(expandHomeLocal(cfg.localDir))}`;
  }
  let id = storeIds.get(blobStore);
  if (id === undefined) {
    id = nextStoreId++;
    storeIds.set(blobStore, id);
  }
  return `store#${id}`;
}

/** Default LibreOffice headless invocation using `execFile` (zero shell interpolation, sanitized env, SIGKILL timeout). */
export function defaultSofficeRunner(params: SofficeRunParams): Promise<void> {
  return new Promise<void>((resolveRun, rejectRun) => {
    execFile(
      params.sofficeBin,
      [...params.args],
      {
        timeout: Math.max(500, params.timeoutMs),
        killSignal: "SIGKILL",
        maxBuffer: 2 * 1024 * 1024,
        env: params.env,
        signal: params.signal,
        windowsHide: true,
      },
      (err, _stdout, stderr) => {
        if (!err) {
          resolveRun();
          return;
        }
        const e = err as NodeJS.ErrnoException & { killed?: boolean; signal?: NodeJS.Signals | null };
        if (e.code === "ENOENT") {
          rejectRun(new PreviewUnavailableError(`LibreOffice 可执行文件不存在: ${params.sofficeBin}`));
          return;
        }
        if (e.code === "EACCES") {
          rejectRun(new PreviewUnavailableError(`LibreOffice 可执行文件无执行权限: ${params.sofficeBin}`));
          return;
        }
        if (e.killed || e.signal === "SIGKILL" || e.code === "ETIMEDOUT") {
          rejectRun(new PreviewConversionError(`Office 转 PDF 预览超时（>${params.timeoutMs}ms）`));
          return;
        }
        const detail = String(stderr || e.message || err).replace(/\s+/g, " ").trim().slice(0, 200);
        rejectRun(new PreviewConversionError(`Office 转 PDF 失败：${detail || "soffice exited non-zero"}`));
      },
    );
  });
}

function readLeadingMagic(filePath: string, count: number): Buffer {
  const fd = openSync(filePath, "r");
  try {
    const buf = Buffer.allocUnsafe(count);
    let filled = 0;
    while (filled < count) {
      const n = readSync(fd, buf, filled, count - filled, filled);
      if (n <= 0) break;
      filled += n;
    }
    return filled === count ? buf : buf.subarray(0, filled);
  } finally {
    closeSync(fd);
  }
}

function locateAndValidatePdfOutput(outDir: string): { pdfPath: string; pdfBytes: number } {
  let candidate = join(outDir, "input.pdf");
  if (!existsSync(candidate)) {
    const entries = readdirSync(outDir).filter((name) => name.toLowerCase().endsWith(".pdf"));
    if (entries.length !== 1) {
      throw new PreviewConversionError("LibreOffice 未产出预期的 PDF 文件");
    }
    candidate = join(outDir, entries[0]!);
  }

  // Reject symlinks to prevent any escape outside the isolated output directory.
  const lst = lstatSync(candidate);
  if (!lst.isFile() || lst.isSymbolicLink()) {
    throw new PreviewConversionError("预览输出文件类型非法");
  }
  if (lst.size <= 0) {
    throw new PreviewConversionError("LibreOffice 产出了空 PDF 文件");
  }
  if (lst.size > MAX_ORIGINAL_BYTES) {
    throw new PreviewConversionError(`生成的 PDF 体积 (${lst.size} B) 超过 Vault 最大上限`);
  }
  const magic = readLeadingMagic(candidate, PDF_MAGIC.length);
  if (!magic.equals(PDF_MAGIC)) {
    throw new PreviewConversionError("预览输出文件缺少有效 %PDF- 头");
  }
  return { pdfPath: candidate, pdfBytes: lst.size };
}

async function streamSourceToReadOnlyFile(params: {
  blobStore: BlobStore;
  sourceBlobKey: string;
  sourceBlobEncoding: BlobEncoding;
  inPath: string;
  maxSourceBytes: number;
  signal?: AbortSignal;
}): Promise<number> {
  const decrypt =
    params.sourceBlobEncoding === "aes256gcm" || params.sourceBlobEncoding === "gzip+aes256gcm";
  const isGzip =
    params.sourceBlobEncoding === "gzip" || params.sourceBlobEncoding === "gzip+aes256gcm";

  const { stream: rawStream } = await params.blobStore.getStream(params.sourceBlobKey, {
    decrypt,
    signal: params.signal,
  });

  let writtenBytes = 0;
  const limitTransform = new Transform({
    transform(chunk: Buffer, _enc, cb) {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      writtenBytes += buf.length;
      if (writtenBytes > params.maxSourceBytes) {
        cb(new PreviewSourceTooLargeError(writtenBytes, params.maxSourceBytes));
        return;
      }
      cb(null, buf);
    },
  });

  const ws = createWriteStream(params.inPath, { mode: 0o600 });
  const pipelineOpts = params.signal ? [{ signal: params.signal }] : [];
  if (isGzip) {
    await pipeline(rawStream, createGunzip(), limitTransform, ws, ...pipelineOpts);
  } else {
    await pipeline(rawStream, limitTransform, ws, ...pipelineOpts);
  }

  if (writtenBytes <= 0) {
    throw new PreviewConversionError("原件为空，无法生成 PDF 预览");
  }
  chmodSync(params.inPath, 0o400);
  return writtenBytes;
}

/**
 * Render an Office artifact (`.pptx`/`.ppt`/`.docx`/`.doc`/`.xlsx`/`.xls`) from Vault to PDF via
 * isolated headless LibreOffice and cache it back in Vault (`preview/<2hex>/<sha>.pdf` or
 * UTEV1-encrypted `personal/preview/<2hex>/<sha>.pdf`). Deduplicates concurrent renders via an
 * in-memory single-flight mutex keyed by `(vaultNamespace, previewKey)`.
 */
export async function renderOfficePreview(
  input: RenderOfficePreviewInput,
): Promise<RenderOfficePreviewResult> {
  if (input.signal?.aborted) {
    throw input.signal.reason ?? new Error("Aborted");
  }
  const ext = resolvePreviewOfficeExt({
    uri: input.uri,
    filename: input.filename,
    kind: input.kind,
    mime: input.mime,
  });
  if (!ext) {
    throw new PreviewUnsupportedFormatError();
  }

  const maxSourceBytes = input.maxSourceBytes ?? PREVIEW_MAX_SOURCE_BYTES;
  if (input.sourceOriginalBytes !== undefined && input.sourceOriginalBytes > maxSourceBytes) {
    throw new PreviewSourceTooLargeError(input.sourceOriginalBytes, maxSourceBytes);
  }

  // Defense in depth: any `personal/*` source blob ALWAYS maps to an encrypted `personal/preview/*` key.
  const isPrivate = input.isPrivate || input.sourceBlobKey.startsWith("personal/");
  const previewKey = computePreviewVaultKey(input.sourceSha256, isPrivate);
  const runtimeMeta = getBlobStoreRuntimeMeta(input.blobStore);
  const vaultCfg = input.vaultCfg ?? runtimeMeta?.cfg;
  const factoryOpts = input.factoryOpts ?? runtimeMeta?.opts;

  // Fail closed immediately when personal preview encryption key is missing/invalid.
  if (isPrivate) {
    const probeKek = requirePersonalKek(vaultCfg, factoryOpts);
    probeKek.fill(0);
  }

  const flightKey = `${vaultNamespaceOf(input.blobStore, vaultCfg)}:${previewKey}`;
  const existingFlight = inFlightRenders.get(flightKey);
  if (existingFlight) {
    const res = await existingFlight;
    return { ...res, cached: true };
  }

  const runLeader = async (): Promise<RenderOfficePreviewResult> => {
    // Fast cache check inside single-flight leader avoids duplicate conversions after prior finish.
    // Leader does not bind to a single caller's AbortSignal so one caller cancelling cannot fail coalesced waiters.
    const existing = await input.blobStore.head(previewKey);
    if (existing.exists) {
      return {
        previewKey,
        storedBytes: existing.bytes,
        blobEncoding: isPrivate ? "aes256gcm" : "identity",
        cached: true,
      };
    }

    const kek = isPrivate ? requirePersonalKek(vaultCfg, factoryOpts) : null;
    const baseTmp = input.tmpBaseDir ? resolve(input.tmpBaseDir) : tmpdir();
    mkdirSync(baseTmp, { recursive: true, mode: 0o700 });
    const tmpDir = mkdtempSync(join(baseTmp, "ut-preview-"));
    chmodSync(tmpDir, 0o700);

    try {
      const inDir = join(tmpDir, "in");
      const outDir = join(tmpDir, "out");
      const profileDir = join(tmpDir, "lo-profile");
      const homeDir = join(tmpDir, "home");
      for (const dir of [inDir, outDir, profileDir, homeDir]) {
        mkdirSync(dir, { recursive: true, mode: 0o700 });
      }

      const inPath = join(inDir, `input${ext}`);
      await streamSourceToReadOnlyFile({
        blobStore: input.blobStore,
        sourceBlobKey: input.sourceBlobKey,
        sourceBlobEncoding: input.sourceBlobEncoding,
        inPath,
        maxSourceBytes,
      });

      const sofficeBin = input.sofficeBin?.trim() || process.env.UT_SOFFICE_BIN?.trim() || "soffice";
      const timeoutMs = input.timeoutMs ?? PREVIEW_TIMEOUT_MS;
      const args = [
        `-env:UserInstallation=${pathToFileURL(profileDir).href}`,
        "--headless",
        "--nologo",
        "--nofirststartwizard",
        "--norestore",
        "--convert-to",
        "pdf",
        "--outdir",
        outDir,
        inPath,
      ];
      // Strictly minimal env — NEVER forward process.env secrets into LibreOffice.
      const env: NodeJS.ProcessEnv = {
        HOME: homeDir,
        TMPDIR: tmpDir,
        XDG_CONFIG_HOME: join(homeDir, ".config"),
        XDG_CACHE_HOME: join(homeDir, ".cache"),
        PATH: process.env.PATH || DEFAULT_SAFE_PATH,
        LANG: "C.UTF-8",
      };

      const runner = input.runSoffice ?? defaultSofficeRunner;
      await runner({
        sofficeBin,
        args,
        env,
        timeoutMs,
        inPath,
        outDir,
        profileDir,
        tmpDir,
      });

      const { pdfPath, pdfBytes } = locateAndValidatePdfOutput(outDir);

      if (isPrivate) {
        const encPath = join(tmpDir, "preview.utev1");
        const enc = await encryptFileToUtev1(pdfPath, encPath, {
          blobKey: previewKey,
          kek: kek!,
          flags: UTEV1_FLAG_RAW,
          payloadBytes: pdfBytes,
        });
        const putRes = await input.blobStore.putFile(previewKey, encPath, {
          contentType: "application/octet-stream",
          expectedBytes: enc.storedBytes,
        });
        return {
          previewKey,
          storedBytes: putRes.storedBytes,
          blobEncoding: "aes256gcm",
          cached: false,
        };
      }

      const putRes = await input.blobStore.putFile(previewKey, pdfPath, {
        contentType: "application/pdf",
        expectedBytes: pdfBytes,
      });
      return {
        previewKey,
        storedBytes: putRes.storedBytes,
        blobEncoding: "identity",
        cached: false,
      };
    } finally {
      if (kek) kek.fill(0);
      try {
        rmSync(tmpDir, { recursive: true, force: true });
      } catch {
        // best-effort temp cleanup
      }
    }
  };

  const promise = runLeader().finally(() => {
    if (inFlightRenders.get(flightKey) === promise) {
      inFlightRenders.delete(flightKey);
    }
  });
  inFlightRenders.set(flightKey, promise);
  return promise;
}
