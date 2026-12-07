// Queued files: Phase 1 extracts changed binaries asynchronously (outside any SQLite tx) and preloads text files;
// Phase 2 indexes everything inside one unbroken transaction with capped OCR retries, Vault backfill, L3 preservation,
// and size-tiered partial indexing (<=2 MB full text / >2 MB 64 KB preview / >64 MiB archived-only / >500 MiB metadata-only).
import { closeSync, openSync, readFileSync, readSync } from "node:fs";
import { open, readFile } from "node:fs/promises";
import { basename, join } from "node:path";
import { isCatchAllOrNull } from "../curation/ingest-hook.ts";
import { domainDefaultSensitivity } from "../db.ts";
import { safeJsonStringArray } from "../query.ts";
import type {
  ArtifactKind,
  ClassificationSource,
  DocCategory,
  DocClass,
  InboxState,
  KbConfig,
} from "../types.ts";
import { mimeForExt } from "../vault/archive.ts";
import { MAX_ORIGINAL_BYTES } from "../vault/types.ts";
import type { IngestContext } from "./context.ts";
import { batchExtractPythonAsync, type ExtractedDoc, gz, ungz } from "./parse-binary.ts";
import { extractMdMeta } from "./parse-text.ts";
import type { ExistingArtifactRow, IngestOptions, ParseCacheRow, PendingFile } from "./types.ts";
import { BINARY_OR_HTML, TEXT_EXTS } from "./util.ts";
import { applyHumanOverride, upsertArtifactFull } from "./writer.ts";

export const DEFAULT_OCR_MAX_ATTEMPTS = 3;
export const DEFAULT_OCR_RETRY_BACKOFF_MS = [60_000, 300_000, 1_800_000] as const;
export const MAX_TEXT_PARSE_BYTES = 2_000_000;
export const MAX_TEXT_PREVIEW_BYTES = 65_536; // 64 KiB preview for >2 MB text/CSV files
export const MAX_BINARY_EXTRACT_BYTES = 64 * 1024 * 1024; // 64 MiB ceiling for Python extraction

async function readPrefixUtf8Async(uri: string, maxBytes: number): Promise<string> {
  const fh = await open(uri, "r");
  try {
    const buf = Buffer.allocUnsafe(maxBytes);
    let filled = 0;
    while (filled < maxBytes) {
      const r = await fh.read(buf, filled, maxBytes - filled, filled);
      if (r.bytesRead === 0) break;
      filled += r.bytesRead;
    }
    return buf.subarray(0, filled).toString("utf8");
  } finally {
    await fh.close();
  }
}

function readPrefixUtf8Sync(uri: string, maxBytes: number): string {
  const fd = openSync(uri, "r");
  try {
    const buf = Buffer.allocUnsafe(maxBytes);
    let filled = 0;
    while (filled < maxBytes) {
      const n = readSync(fd, buf, filled, maxBytes - filled, filled);
      if (n <= 0) break;
      filled += n;
    }
    return buf.subarray(0, filled).toString("utf8");
  } finally {
    closeSync(fd);
  }
}

export function parseOcrAttempts(parseNote: string): number {
  const m = /\bocr_attempts=(\d+)\b/i.exec(parseNote);
  if (m) return Number(m[1]);
  // Legacy rows written before retry capping recorded ocr=false; treat as 1 attempt already taken.
  if (/\bocr=false\b/i.test(parseNote)) return 1;
  return 0;
}

export function parseOcrRetryAfter(parseNote: string): number {
  const m = /\bocr_retry_after=(\d+)\b/i.exec(parseNote);
  return m ? Number(m[1]) : 0;
}

/**
 * Bounded OCR retry predicate: caps attempts at `maxAttempts` (default 3) and respects exponential backoff
 * (`ocr_retry_after`) so low-text/image-only PDFs never spin in an infinite extraction loop.
 */
export function shouldRetryOcr(
  meta: {
    ext: string;
    category: string;
    parseStatus: string;
    parsedChars: number;
    parseNote: string;
  },
  nowMs: number,
  maxAttempts: number = DEFAULT_OCR_MAX_ATTEMPTS,
): boolean {
  if (meta.category === "archive" || meta.ext !== ".pdf") return false;
  if (meta.parseStatus !== "partial" || meta.parsedChars >= 40) return false;
  if (/\bocr=true\b/i.test(meta.parseNote) || /\bocr_exhausted=true\b/i.test(meta.parseNote)) return false;
  const attempts = parseOcrAttempts(meta.parseNote);
  if (attempts >= Math.max(1, maxAttempts)) return false;
  const retryAfter = parseOcrRetryAfter(meta.parseNote);
  if (retryAfter > nowMs) return false;
  return true;
}

export function formatOcrRetryNote(
  baseNote: string,
  prevAttempts: number,
  nowMs: number,
  opts?: { maxAttempts?: number; backoffMs?: readonly number[] },
): string {
  const maxAttempts = Math.max(1, opts?.maxAttempts ?? DEFAULT_OCR_MAX_ATTEMPTS);
  const backoff = opts?.backoffMs && opts.backoffMs.length > 0 ? opts.backoffMs : DEFAULT_OCR_RETRY_BACKOFF_MS;
  const nextAttempts = prevAttempts + 1;
  const cleanBase = baseNote
    .replace(/(?:,\s*)?\b(?:ocr_attempts=\d+|ocr_retry_after=\d+|ocr_exhausted=(?:true|false))\b/gi, "")
    .replace(/^,\s*/, "")
    .trim();
  const suffix =
    nextAttempts >= maxAttempts
      ? `ocr_attempts=${nextAttempts}, ocr_exhausted=true`
      : `ocr_attempts=${nextAttempts}, ocr_retry_after=${nowMs + (backoff[Math.min(nextAttempts - 1, backoff.length - 1)] ?? 60_000)}`;
  return cleanBase ? `${cleanBase}, ${suffix}` : suffix;
}

export interface Phase1FileCandidate {
  id: string;
  uri: string;
  category: DocCategory;
  mtime: number;
  bytes: number;
  ext: string;
}

export interface PreparedFilePayloads {
  extractedBinaries: Map<string, ExtractedDoc>;
  preloadedText: Map<string, string>;
}

/**
 * Phase 1 (lock-free, zero SQLite write tx): determine which discovered binary/HTML files require Python extraction,
 * run batchExtractPythonAsync (BATCH=10, 45s timeout), and preload changed text files asynchronously.
 */
export async function prepareFilePayloads(
  lookupCache: (uri: string) => ParseCacheRow | undefined,
  candidates: Phase1FileCandidate[],
  existingById: Map<string, ExistingArtifactRow>,
  cfg: KbConfig,
  rootDir: string,
  opts: IngestOptions,
  nowMs: number,
  shouldAbort?: () => boolean,
): Promise<PreparedFilePayloads> {
  const maxOcrAttempts = Math.max(1, opts.ocrMaxAttempts ?? DEFAULT_OCR_MAX_ATTEMPTS);
  const vaultEnabled = Boolean(opts.blobStore || cfg.vault);
  const maxVaultBytes = cfg.vault?.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;
  const effectiveMax = vaultEnabled ? Math.max(cfg.maxFileBytes, maxVaultBytes) : cfg.maxFileBytes;

  const seenUris = new Set<string>();
  const binaryToExtract: string[] = [];
  const textToLoad: Array<{ uri: string; previewOnly: boolean }> = [];

  for (const c of candidates) {
    if (seenUris.has(c.uri) || c.bytes <= 0) continue;
    if (!vaultEnabled && c.bytes > effectiveMax) continue;
    seenUris.add(c.uri);

    const prev = existingById.get(c.id);
    const prevRetryOcr = prev
      ? shouldRetryOcr(
          {
            ext: c.ext,
            category: c.category,
            parseStatus: prev.parse_status,
            parsedChars: prev.parsed_chars,
            parseNote: String(prev.parse_note || ""),
          },
          nowMs,
          maxOcrAttempts,
        )
      : false;
    const unchangedByStat =
      !opts.forceReindex &&
      !prevRetryOcr &&
      Boolean(prev && prev.mtime === c.mtime && prev.bytes === c.bytes && prev.uri === c.uri);
    const needsVaultBackfill = Boolean(
      vaultEnabled &&
        prev &&
        (prev.vault_status !== "stored" ||
          (prev.sensitivity === "private_self" && !prev.blob_key.startsWith("personal/"))),
    );

    if (BINARY_OR_HTML.has(c.ext)) {
      if (unchangedByStat || c.bytes > MAX_BINARY_EXTRACT_BYTES || c.bytes > effectiveMax) continue;
      const hit = lookupCache(c.uri);
      const hitText = hit ? ungz(hit) : "";
      const hitRetryOcr = hit
        ? shouldRetryOcr(
            {
              ext: c.ext,
              category: c.category,
              parseStatus: hit.parse_status,
              parsedChars: hitText.length,
              parseNote: String(hit.parse_note || ""),
            },
            nowMs,
            maxOcrAttempts,
          )
        : false;
      const cacheValid = Boolean(
        hit && !hitRetryOcr && Number(hit.mtime) === c.mtime && Number(hit.bytes) === c.bytes,
      );
      if (!cacheValid) binaryToExtract.push(c.uri);
    } else if (TEXT_EXTS.has(c.ext)) {
      // Preload text asynchronously on first-time Vault backfill too so Phase 2 never blocks on synchronous readFileSync.
      if (!unchangedByStat || needsVaultBackfill) {
        textToLoad.push({ uri: c.uri, previewOnly: c.bytes > MAX_TEXT_PARSE_BYTES });
      }
    }
  }

  let extractedBinaries = new Map<string, ExtractedDoc>();
  if (binaryToExtract.length > 0 && !shouldAbort?.()) {
    const pyExtractor = join(rootDir, "scripts", "extract_doc.py");
    extractedBinaries = await batchExtractPythonAsync(pyExtractor, binaryToExtract, cfg.ocrBinaryPath, {
      shouldAbort,
    });
  }

  const preloadedText = new Map<string, string>();
  const READ_CONCURRENCY = 16;
  let nextIdx = 0;
  const readWorker = async () => {
    while (nextIdx < textToLoad.length) {
      if (shouldAbort?.()) return;
      const job = textToLoad[nextIdx++]!;
      try {
        const content = job.previewOnly
          ? await readPrefixUtf8Async(job.uri, MAX_TEXT_PREVIEW_BYTES)
          : await readFile(job.uri, "utf8");
        preloadedText.set(job.uri, content);
      } catch {
        // ignore unreadable/vanished file
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(READ_CONCURRENCY, textToLoad.length) }, readWorker));

  return { extractedBinaries, preloadedText };
}

/** Phase 2 (pure synchronous inside caller's single unbroken BEGIN IMMEDIATE tx): index all queued files. */
export function indexPendingFiles(ctx: IngestContext, prepared?: PreparedFilePayloads): void {
  const { opts, runId, nowMs, existingById, pendingFiles, n } = ctx;
  const { touchSeen, getCache, putCache, getChunksTextByArt } = ctx.st;
  const maxOcrAttempts = Math.max(1, opts.ocrMaxAttempts ?? DEFAULT_OCR_MAX_ATTEMPTS);
  const ocrBackoffMs = opts.ocrRetryBackoffMs ?? DEFAULT_OCR_RETRY_BACKOFF_MS;
  const freshlyExtracted = prepared?.extractedBinaries ?? new Map<string, ExtractedDoc>();
  const preloadedText = prepared?.preloadedText ?? new Map<string, string>();

  // 6. Incremental Split & Binary/HTML Cache Resolution (zero subprocesses / zero tx splits)
  const changedFiles: PendingFile[] = [];
  for (const pf of pendingFiles) {
    const prev = existingById.get(pf.id);
    const resolved = applyHumanOverride(ctx, pf.id, pf.domain, pf.entityId);
    const directOv = ctx.overrides.get(`doc:${pf.id}`) || ctx.overrides.get(`artifact:${pf.id}`);
    const hasL1EntityOverride = Boolean(directOv && (directOv.reassign_entity || directOv.reassign_domain));
    const preserveL3OnSkip = Boolean(
      prev &&
        prev.classification_source === "l3_llm" &&
        isCatchAllOrNull(resolved.entityId, ctx.cfg) &&
        !hasL1EntityOverride,
    );
    const entityDomainMatch = Boolean(
      prev &&
        (preserveL3OnSkip || (prev.domain === resolved.domain && prev.entity_id === resolved.entityId)),
    );
    const touchEntityId = preserveL3OnSkip && prev ? prev.entity_id : resolved.entityId;
    const touchDomain = preserveL3OnSkip && prev ? prev.domain : resolved.domain;
    const nextSens =
      prev?.sensitivity === "private_self" ||
      pf.domain === "study:personal" ||
      resolved.domain === "study:personal" ||
      touchDomain === "study:personal"
        ? "private_self"
        : domainDefaultSensitivity(touchDomain);
    const vaultSatisfied =
      !ctx.blobStore ||
      Boolean(pf.skipVaultReason) ||
      (prev?.vault_status === "stored" &&
        (nextSens !== "private_self" || prev.blob_key.startsWith("personal/")));

    const retryOcr = prev
      ? shouldRetryOcr(
          {
            ext: pf.ext,
            category: pf.category,
            parseStatus: prev.parse_status,
            parsedChars: prev.parsed_chars,
            parseNote: String(prev.parse_note || ""),
          },
          nowMs,
          maxOcrAttempts,
        )
      : false;
    if (
      !opts.forceReindex &&
      !retryOcr &&
      prev &&
      prev.mtime === pf.mtime &&
      prev.bytes === pf.bytes &&
      prev.uri === pf.uri &&
      entityDomainMatch &&
      vaultSatisfied
    ) {
      touchSeen.run(runId, touchEntityId, touchDomain, nextSens, pf.id);
      n.incrementalSkipped++;
    } else {
      changedFiles.push(pf);
    }
  }

  const cachedBinary = new Map<
    string,
    { text: string; headings: string[]; status: "ok" | "partial" | "error"; note: string }
  >();
  for (const pf of changedFiles) {
    if (!BINARY_OR_HTML.has(pf.ext)) continue;
    if (pf.skipVaultReason || pf.bytes > MAX_BINARY_EXTRACT_BYTES) continue;
    const hit = getCache.get(pf.uri) as unknown as ParseCacheRow | undefined;
    const hitText = hit ? ungz(hit) : "";
    const sameFileCache = Boolean(hit && Number(hit.mtime) === pf.mtime && Number(hit.bytes) === pf.bytes);
    const hitRetryOcr =
      sameFileCache && hit
        ? shouldRetryOcr(
            {
              ext: pf.ext,
              category: pf.category,
              parseStatus: hit.parse_status,
              parsedChars: hitText.length,
              parseNote: String(hit.parse_note || ""),
            },
            nowMs,
            maxOcrAttempts,
          )
        : false;

    if (sameFileCache && hit && !hitRetryOcr) {
      n.officeCacheHits++;
      if (!hit.text_gz && hitText.length > 0) {
        putCache.run(
          pf.uri,
          pf.mtime,
          pf.bytes,
          gz(hitText),
          String(hit.headings_json || "[]"),
          hit.parse_status,
          String(hit.parse_note || ""),
          nowMs,
        );
      }
      cachedBinary.set(pf.uri, {
        text: hitText,
        headings: safeJsonStringArray(hit.headings_json),
        status: hit.parse_status,
        note: String(hit.parse_note || ""),
      });
      continue;
    }

    const prev = existingById.get(pf.id);
    const samePrev = Boolean(prev && prev.mtime === pf.mtime && prev.bytes === pf.bytes && prev.uri === pf.uri);
    const prevAttempts = sameFileCache && hit
      ? parseOcrAttempts(String(hit.parse_note || ""))
      : samePrev && prev
        ? parseOcrAttempts(String(prev.parse_note || ""))
        : 0;

    const ex = freshlyExtracted.get(pf.uri);
    if (!ex) {
      // Routing or Vault backfill changed on an already-indexed unchanged binary whose parse_cache entry was purged: reuse stored chunks without spawning.
      if (samePrev && prev) {
        const chunkRows = getChunksTextByArt.all(prev.id) as unknown as { raw_text: string }[];
        const text = chunkRows.map((r) => r.raw_text).join("\n\n");
        cachedBinary.set(pf.uri, {
          text,
          headings: [],
          status: (prev.parse_status as "ok" | "partial" | "error") || "ok",
          note: String(prev.parse_note || ""),
        });
        continue;
      }
      n.officeErrors++;
      const note =
        pf.ext === ".pdf" && pf.category !== "archive"
          ? formatOcrRetryNote("extractor unavailable", prevAttempts, nowMs, {
              maxAttempts: maxOcrAttempts,
              backoffMs: ocrBackoffMs,
            })
          : "extractor unavailable";
      putCache.run(pf.uri, pf.mtime, pf.bytes, null, "[]", "error", note, nowMs);
      cachedBinary.set(pf.uri, { text: "", headings: [], status: "error", note });
    } else if (!ex.ok) {
      n.officeErrors++;
      const baseNote = ex.error ?? "extractor unavailable";
      const note =
        pf.ext === ".pdf" && pf.category !== "archive"
          ? formatOcrRetryNote(baseNote, prevAttempts, nowMs, {
              maxAttempts: maxOcrAttempts,
              backoffMs: ocrBackoffMs,
            })
          : baseNote;
      putCache.run(pf.uri, pf.mtime, pf.bytes, null, "[]", "error", note, nowMs);
      cachedBinary.set(pf.uri, { text: "", headings: [], status: "error", note });
    } else {
      n.officeParsed++;
      if (ex.meta?.ocr) n.ocrUsedCount++;
      const baseNote = Object.entries(ex.meta ?? {})
        .map(([k, v]) => `${k}=${String(v)}`)
        .join(", ");
      const status: "ok" | "partial" = ex.text.length < 30 ? "partial" : "ok";
      const needsOcrCap = pf.ext === ".pdf" && pf.category !== "archive" && status === "partial" && !ex.meta?.ocr;
      const note = needsOcrCap
        ? formatOcrRetryNote(baseNote, prevAttempts, nowMs, {
            maxAttempts: maxOcrAttempts,
            backoffMs: ocrBackoffMs,
          })
        : baseNote;
      putCache.run(pf.uri, pf.mtime, pf.bytes, gz(ex.text), JSON.stringify(ex.headings ?? []), status, note, nowMs);
      cachedBinary.set(pf.uri, { text: ex.text, headings: ex.headings ?? [], status, note });
    }
  }

  // 7. Index changed/new files
  for (const pf of changedFiles) {
    const prev = existingById.get(pf.id);
    const resolved = applyHumanOverride(ctx, pf.id, pf.domain, pf.entityId);
    const directOv = ctx.overrides.get(`doc:${pf.id}`) || ctx.overrides.get(`artifact:${pf.id}`);
    const hasL1EntityOverride = Boolean(directOv && (directOv.reassign_entity || directOv.reassign_domain));
    const sameUnchangedFile = Boolean(
      prev && prev.mtime === pf.mtime && prev.bytes === pf.bytes && prev.uri === pf.uri,
    );
    // Preserve prior L3 classification when re-indexing an unchanged file (e.g. Vault backfill transitioning blob_sha256 "" -> sha).
    const preserveL3ForBackfill = Boolean(
      sameUnchangedFile &&
        prev &&
        prev.classification_source === "l3_llm" &&
        isCatchAllOrNull(resolved.entityId, ctx.cfg) &&
        !hasL1EntityOverride,
    );
    const l3Fields =
      preserveL3ForBackfill && prev
        ? {
            domain: prev.domain,
            entityId: prev.entity_id,
            docClass: prev.doc_class as DocClass,
            docClassConfidence: prev.doc_class_confidence,
            entityConfidence: prev.entity_confidence,
            classificationSource: "l3_llm" as ClassificationSource,
            classificationReason: prev.classification_reason,
            inboxState: prev.inbox_state as InboxState,
          }
        : {};

    const skippedVaultBlob = pf.skipVaultReason
      ? {
          blobKey: "",
          blobSha256: "",
          blobEncoding: "identity" as const,
          blobBytes: 0,
          originalBytes: pf.bytes,
          blobMime: mimeForExt(pf.ext),
          vaultStatus: "none" as const,
        }
      : undefined;

    if (TEXT_EXTS.has(pf.ext)) {
      const isLargeText = pf.bytes > MAX_TEXT_PARSE_BYTES;
      let txt = preloadedText.get(pf.uri);
      if (txt === undefined) {
        try {
          txt = isLargeText
            ? readPrefixUtf8Sync(pf.uri, MAX_TEXT_PREVIEW_BYTES)
            : readFileSync(pf.uri, "utf8");
        } catch {
          continue;
        }
      }
      const meta = extractMdMeta(txt, basename(pf.uri, pf.ext));
      const kind: ArtifactKind =
        pf.mountId === "antigravity:brain"
          ? "ai_artifact"
          : pf.ext === ".csv"
            ? "csv"
            : pf.ext === ".txt"
              ? "txt"
              : "markdown";
      const sizeNote = pf.skipVaultReason ?? (isLargeText ? "preview_only_gt_2mb" : undefined);
      upsertArtifactFull(ctx, {
        id: pf.id,
        kind,
        category: pf.category,
        domain: pf.domain,
        entityId: pf.entityId,
        mountId: pf.mountId,
        uri: pf.uri,
        title: meta.title,
        summary: meta.summary,
        mtime: pf.mtime,
        bytes: pf.bytes,
        text: txt,
        headings: meta.headings,
        links: meta.links,
        parseStatus: isLargeText || pf.skipVaultReason ? "partial" : "ok",
        parseNote: [pf.parseNoteExtra, sizeNote].filter(Boolean).join(" · "),
        ...l3Fields,
        ...(skippedVaultBlob ? { blob: skippedVaultBlob } : {}),
      });
    } else {
      const kind: ArtifactKind =
        pf.mountId === "antigravity:brain"
          ? "ai_artifact"
          : pf.ext === ".htm"
            ? "html"
            : (pf.ext.slice(1) as ArtifactKind);

      if (pf.skipVaultReason || pf.bytes > MAX_BINARY_EXTRACT_BYTES) {
        const sizeNote = pf.skipVaultReason ?? "archived_only_gt_64mb";
        upsertArtifactFull(ctx, {
          id: pf.id,
          kind,
          category: pf.category,
          domain: pf.domain,
          entityId: pf.entityId,
          mountId: pf.mountId,
          uri: pf.uri,
          title: basename(pf.uri, pf.ext),
          summary: "",
          mtime: pf.mtime,
          bytes: pf.bytes,
          text: "",
          headings: [],
          parseStatus: "partial",
          parseNote: [pf.parseNoteExtra, sizeNote].filter(Boolean).join(" · "),
          ...l3Fields,
          ...(skippedVaultBlob ? { blob: skippedVaultBlob } : {}),
        });
        continue;
      }

      const res = cachedBinary.get(pf.uri);
      if (!res) continue;
      const firstLine =
        res.text
          .split("\n")
          .map((l) => l.trim())
          .find((l) => l && !l.startsWith("#")) ?? "";
      const title =
        (pf.ext === ".html" || pf.ext === ".htm") && res.text.startsWith("# ")
          ? res.text.slice(2, res.text.indexOf("\n") > 0 ? res.text.indexOf("\n") : 80).trim()
          : basename(pf.uri, pf.ext);
      upsertArtifactFull(ctx, {
        id: pf.id,
        kind,
        category: pf.category,
        domain: pf.domain,
        entityId: pf.entityId,
        mountId: pf.mountId,
        uri: pf.uri,
        title: title || basename(pf.uri, pf.ext),
        summary: res.status === "error" ? `解析失败: ${res.note}` : firstLine.slice(0, 140),
        mtime: pf.mtime,
        bytes: pf.bytes,
        text: res.text,
        headings: res.headings,
        parseStatus: res.status,
        parseNote: [pf.parseNoteExtra, res.note].filter(Boolean).join(" · "),
        ...l3Fields,
      });
    }
  }
}
