// Queued files: skip unchanged ones, parse binaries via cache + Python extractor, then index text and binary docs.
import { readFileSync } from "node:fs";
import { basename, join } from "node:path";
import { domainDefaultSensitivity } from "../db.ts";
import { safeJsonStringArray } from "../query.ts";
import type { ArtifactKind } from "../types.ts";
import { beginTx, commitTx, type IngestContext } from "./context.ts";
import { batchExtractPython, gz, ungz } from "./parse-binary.ts";
import { extractMdMeta } from "./parse-text.ts";
import type { ParseCacheRow, PendingFile } from "./types.ts";
import { BINARY_OR_HTML, TEXT_EXTS } from "./util.ts";
import { applyHumanOverride, upsertArtifactFull } from "./writer.ts";

export function indexPendingFiles(ctx: IngestContext): void {
  const { cfg, opts, rootDir, runId, existingById, pendingFiles, n } = ctx;
  const { touchSeen, getCache, putCache } = ctx.st;
  // 6. Incremental Split & Binary/HTML Extraction
  const changedFiles: PendingFile[] = [];
  for (const pf of pendingFiles) {
    const prev = existingById.get(pf.id);
    const resolved = applyHumanOverride(ctx, pf.id, pf.domain, pf.entityId);
    const retryOcr =
      prev &&
      pf.category !== "archive" &&
      pf.ext === ".pdf" &&
      prev.parse_status === "partial" &&
      prev.parsed_chars < 40 &&
      !String(prev.parse_note).includes("ocr=True") &&
      !String(prev.parse_note).includes("ocr=true");
    if (
      !opts.forceReindex &&
      !retryOcr &&
      prev &&
      prev.mtime === pf.mtime &&
      prev.bytes === pf.bytes &&
      prev.uri === pf.uri &&
      prev.domain === resolved.domain &&
      prev.entity_id === resolved.entityId
    ) {
      const nextSens =
        prev.sensitivity === "private_self" || pf.domain === "study:personal"
          ? "private_self"
          : domainDefaultSensitivity(resolved.domain);
      touchSeen.run(runId, resolved.entityId, resolved.domain, nextSens, pf.id);
      n.incrementalSkipped++;
    } else {
      changedFiles.push(pf);
    }
  }

  const toExtract: PendingFile[] = [];
  const cachedBinary = new Map<
    string,
    { text: string; headings: string[]; status: "ok" | "partial" | "error"; note: string }
  >();
  for (const pf of changedFiles) {
    if (!BINARY_OR_HTML.has(pf.ext)) continue;
    const hit = getCache.get(pf.uri) as unknown as ParseCacheRow | undefined;
    const hitText = hit ? ungz(hit) : "";
    const retryOcr =
      pf.category !== "archive" &&
      pf.ext === ".pdf" &&
      hit &&
      hit.parse_status === "partial" &&
      hitText.length < 40 &&
      !String(hit.parse_note).includes("ocr=True") &&
      !String(hit.parse_note).includes("ocr=true");
    if (hit && !retryOcr && Number(hit.mtime) === pf.mtime && Number(hit.bytes) === pf.bytes) {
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
        );
      }
      cachedBinary.set(pf.uri, {
        text: hitText,
        headings: safeJsonStringArray(hit.headings_json),
        status: hit.parse_status,
        note: String(hit.parse_note || ""),
      });
    } else {
      toExtract.push(pf);
    }
  }

  let freshlyExtracted = new Map<string, { ok: boolean; text: string; headings?: string[]; meta?: Record<string, unknown>; error?: string }>();
  if (toExtract.length > 0) {
    const pyExtractor = join(rootDir, "scripts", "extract_doc.py");
    commitTx(ctx);
    try {
      freshlyExtracted = batchExtractPython(
        pyExtractor,
        toExtract.map((f) => f.uri),
        cfg.ocrBinaryPath,
      );
    } finally {
      beginTx(ctx);
    }
  }
  for (const pf of toExtract) {
    const ex = freshlyExtracted.get(pf.uri);
    if (!ex || !ex.ok) {
      n.officeErrors++;
      const note = ex?.error ?? "extractor unavailable";
      putCache.run(pf.uri, pf.mtime, pf.bytes, null, "[]", "error", note);
      cachedBinary.set(pf.uri, { text: "", headings: [], status: "error", note });
    } else {
      n.officeParsed++;
      if (ex.meta?.ocr) n.ocrUsedCount++;
      const note = Object.entries(ex.meta ?? {})
        .map(([k, v]) => `${k}=${String(v)}`)
        .join(", ");
      const status: "ok" | "partial" = ex.text.length < 30 ? "partial" : "ok";
      putCache.run(pf.uri, pf.mtime, pf.bytes, gz(ex.text), JSON.stringify(ex.headings ?? []), status, note);
      cachedBinary.set(pf.uri, { text: ex.text, headings: ex.headings ?? [], status, note });
    }
  }

  // 7. Index changed/new files
  for (const pf of changedFiles) {
    if (TEXT_EXTS.has(pf.ext)) {
      if (pf.bytes > 2_000_000) continue;
      let txt = "";
      try {
        txt = readFileSync(pf.uri, "utf8");
      } catch {
        continue;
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
        parseNote: pf.parseNoteExtra ?? "",
      });
    } else {
      const res = cachedBinary.get(pf.uri);
      if (!res) continue;
      const kind: ArtifactKind =
        pf.mountId === "antigravity:brain"
          ? "ai_artifact"
          : pf.ext === ".htm"
            ? "html"
            : (pf.ext.slice(1) as ArtifactKind);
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
      });
    }
  }
}
