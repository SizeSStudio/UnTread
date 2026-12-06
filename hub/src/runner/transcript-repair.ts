// Pi JSONL session transcript self-repair (ported from Eta's transcript-repair.ts + image-limits.ts).
// Scans a Pi JSONL session file on open or HTTP 400:
// - drops malformed trailing JSON lines from mid-write crashes
// - drops orphaned toolResult messages whose toolCallId has no matching assistant toolCall
// - pads unanswered assistant toolCalls with INTERRUPTED_TOOL_RESULT (never re-runs tools)
// - degrades oversized, unsupported-MIME, or invalid base64 images to text notes
// - re-chains parentId cleanly and rewrites the file atomically (0600) only when repairs occurred.
import { randomBytes } from "node:crypto";
import { existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";

export const INTERRUPTED_TOOL_RESULT =
  "No result: the process ended while this call was running, so whether it " +
  "took effect is unknown. Do not assume it succeeded — check before relying " +
  "on it, and repeat the work deliberately if it needs repeating.";

export interface ImageLimits {
  /** Largest accepted width or height in pixels. */
  maxSide: number;
  /** Largest accepted decoded payload in bytes. */
  maxBytes: number;
  /** Container MIME types accepted by providers. */
  mimeTypes: readonly string[];
}

export const DEFAULT_IMAGE_LIMITS: ImageLimits = {
  maxSide: 8192,
  maxBytes: 5 * 1024 * 1024,
  mimeTypes: ["image/png", "image/jpeg", "image/gif", "image/webp"],
};

export interface TranscriptRepairReport {
  droppedResults: Array<{ entryId: string; toolCallId: string; toolName: string }>;
  paddedCalls: Array<{ entryId: string; toolCallId: string; toolName: string }>;
  degradedImages: Array<{ entryId: string; mimeType: string; bytes: number; detail: string }>;
  droppedMalformedLines: number;
}

interface JsonlEntry {
  type?: string;
  id?: string;
  parentId?: string | null;
  timestamp?: string;
  firstKeptEntryId?: string;
  message?: {
    role?: string;
    content?: unknown;
    toolCallId?: string;
    tool_call_id?: string;
    toolName?: string;
    isError?: boolean;
    timestamp?: number;
    [k: string]: unknown;
  };
  [k: string]: unknown;
}

const PNG_SIG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const HEADER_DECODE_BYTES = 64 * 1024;
const VALID_BASE64_RE = /^[A-Za-z0-9+/]*={0,2}$/;

function startsWithBytes(buf: Uint8Array, sig: readonly number[]): boolean {
  if (buf.length < sig.length) return false;
  for (let i = 0; i < sig.length; i++) if (buf[i] !== sig[i]) return false;
  return true;
}

function startsWithAscii(buf: Uint8Array, offset: number, text: string): boolean {
  if (buf.length < offset + text.length) return false;
  for (let i = 0; i < text.length; i++) if (buf[offset + i] !== text.charCodeAt(i)) return false;
  return true;
}

const u16LE = (b: Uint8Array, o: number) => (b[o] ?? 0) + ((b[o + 1] ?? 0) << 8);
const u16BE = (b: Uint8Array, o: number) => ((b[o] ?? 0) << 8) + (b[o + 1] ?? 0);
const u24LE = (b: Uint8Array, o: number) => (b[o] ?? 0) + ((b[o + 1] ?? 0) << 8) + ((b[o + 2] ?? 0) << 16);
const u32BE = (b: Uint8Array, o: number) =>
  (b[o] ?? 0) * 0x1000000 + ((b[o + 1] ?? 0) << 16) + ((b[o + 2] ?? 0) << 8) + (b[o + 3] ?? 0);
const u32LE = (b: Uint8Array, o: number) =>
  (b[o] ?? 0) + ((b[o + 1] ?? 0) << 8) + ((b[o + 2] ?? 0) << 16) + (b[o + 3] ?? 0) * 0x1000000;

function readImageDimensions(buf: Uint8Array): { width: number; height: number } | undefined {
  if (startsWithBytes(buf, PNG_SIG) && buf.length >= 24 && startsWithAscii(buf, 12, "IHDR")) {
    return { width: u32BE(buf, 16), height: u32BE(buf, 20) };
  }
  if (startsWithAscii(buf, 0, "GIF") && buf.length >= 10) {
    return { width: u16LE(buf, 6), height: u16LE(buf, 8) };
  }
  if (startsWithBytes(buf, [0xff, 0xd8, 0xff])) {
    let off = 2;
    while (off + 9 <= buf.length) {
      if (buf[off] !== 0xff) { off += 1; continue; }
      const marker = buf[off + 1] ?? 0;
      if (marker === 0xff) { off += 1; continue; }
      const isFrame = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
      if (isFrame) return { height: u16BE(buf, off + 5), width: u16BE(buf, off + 7) };
      const segLen = u16BE(buf, off + 2);
      if (segLen < 2) return undefined;
      off += 2 + segLen;
    }
    return undefined;
  }
  if (startsWithAscii(buf, 0, "RIFF") && startsWithAscii(buf, 8, "WEBP") && buf.length >= 16) {
    if (startsWithAscii(buf, 12, "VP8X") && buf.length >= 30) {
      return { width: 1 + u24LE(buf, 24), height: 1 + u24LE(buf, 27) };
    }
    if (startsWithAscii(buf, 12, "VP8L") && buf.length >= 25) {
      const bits = u32LE(buf, 21);
      return { width: 1 + (bits & 0x3fff), height: 1 + ((bits >> 14) & 0x3fff) };
    }
    if (startsWithAscii(buf, 12, "VP8 ") && buf.length >= 30) {
      return { width: u16LE(buf, 26) & 0x3fff, height: u16LE(buf, 28) & 0x3fff };
    }
  }
  return undefined;
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes}B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)}KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)}MB`;
}

function base64ByteLength(clean: string): number {
  if (clean.length === 0) return 0;
  const padding = clean.endsWith("==") ? 2 : clean.endsWith("=") ? 1 : 0;
  return Math.floor((clean.length * 3) / 4) - padding;
}

function checkBase64Image(
  rawData: string,
  mimeType: string,
  limits: ImageLimits,
): { bytes: number; detail: string } | undefined {
  const clean = rawData.replace(/\s+/g, "");
  if (clean.length === 0 || clean.length % 4 !== 0 || !VALID_BASE64_RE.test(clean)) {
    return { bytes: 0, detail: "malformed or empty base64 image payload" };
  }
  const bytes = base64ByteLength(clean);
  if (!limits.mimeTypes.includes(mimeType)) {
    return {
      bytes,
      detail: `${mimeType} is not a supported image format (${limits.mimeTypes.join(", ")})`,
    };
  }
  if (bytes > limits.maxBytes) {
    return {
      bytes,
      detail: `${formatSize(bytes)} exceeds the ${formatSize(limits.maxBytes)} limit`,
    };
  }
  const headChars = Math.min(clean.length, Math.ceil(HEADER_DECODE_BYTES / 3) * 4);
  const aligned = clean.slice(0, headChars - (headChars % 4));
  let head: Uint8Array;
  try {
    head = Buffer.from(aligned, "base64");
  } catch {
    return { bytes, detail: "base64 decoding failed" };
  }
  const dim = readImageDimensions(head);
  if (dim && Math.max(dim.width, dim.height) > limits.maxSide) {
    return {
      bytes,
      detail: `${dim.width}x${dim.height} exceeds the ${limits.maxSide}px per-side limit`,
    };
  }
  return undefined;
}

function extractImageBlock(part: unknown): { data: string; mimeType: string } | undefined {
  if (!part || typeof part !== "object") return undefined;
  const p = part as Record<string, unknown>;
  if (p.type !== "image") return undefined;
  if (typeof p.data === "string" && typeof p.mimeType === "string") {
    return { data: p.data, mimeType: p.mimeType };
  }
  if (p.source && typeof p.source === "object") {
    const src = p.source as Record<string, unknown>;
    if (src.type === "base64" && typeof src.data === "string" && typeof src.media_type === "string") {
      return { data: src.data, mimeType: src.media_type };
    }
  }
  return undefined;
}

function degradeMessageImages(
  message: NonNullable<JsonlEntry["message"]>,
  limits: ImageLimits,
): { message: NonNullable<JsonlEntry["message"]>; images: Array<{ mimeType: string; bytes: number; detail: string }> } | undefined {
  if (!Array.isArray(message.content)) return undefined;
  const images: Array<{ mimeType: string; bytes: number; detail: string }> = [];
  const nextContent = message.content.map((part: unknown) => {
    const img = extractImageBlock(part);
    if (!img) return part;
    const problem = checkBase64Image(img.data, img.mimeType, limits);
    if (!problem) return part;
    images.push({ mimeType: img.mimeType, bytes: problem.bytes, detail: problem.detail });
    return {
      type: "text",
      text:
        `[An image was here and was removed from the history: ${img.mimeType}, ` +
        `${formatSize(problem.bytes)} — ${problem.detail}. ` +
        `A request carrying it is refused by the provider, so it could not stay. ` +
        `Read a smaller version if you need to see it again.]`,
    };
  });
  if (images.length === 0) return undefined;
  return { message: { ...message, content: nextContent }, images };
}

function extractToolCalls(message: NonNullable<JsonlEntry["message"]>): Array<{ id: string; name: string }> {
  if (!Array.isArray(message.content)) return [];
  const calls: Array<{ id: string; name: string }> = [];
  for (const part of message.content) {
    if (!part || typeof part !== "object") continue;
    const p = part as Record<string, unknown>;
    if ((p.type === "toolCall" || p.type === "tool_use") && typeof p.id === "string" && p.id) {
      calls.push({ id: p.id, name: typeof p.name === "string" ? p.name : "tool" });
    }
  }
  return calls;
}

function freshEntryId(used: Set<string>): string {
  for (;;) {
    const id = randomBytes(4).toString("hex");
    if (!used.has(id)) {
      used.add(id);
      return id;
    }
  }
}

/**
 * Scan a Pi JSONL session file and repair structural defects in-place via atomic rewrite:
 * - malformed JSON lines dropped
 * - orphaned toolResults dropped
 * - unanswered toolCalls padded with INTERRUPTED_TOOL_RESULT
 * - oversized/bad base64 images degraded to text notes
 * Returns a repair report when modifications were made, or `undefined` when the file was already clean.
 */
export function repairSessionJsonl(
  filePath: string,
  limits: ImageLimits = DEFAULT_IMAGE_LIMITS,
): TranscriptRepairReport | undefined {
  if (!filePath || !existsSync(filePath)) return undefined;
  const rawText = readFileSync(filePath, "utf8");
  const rawLines = rawText.split(/\r?\n/);

  let droppedMalformedLines = 0;
  const parsed: JsonlEntry[] = [];
  for (const line of rawLines) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    try {
      const obj = JSON.parse(trimmed) as unknown;
      if (obj && typeof obj === "object" && !Array.isArray(obj)) {
        parsed.push(obj as JsonlEntry);
      } else {
        droppedMalformedLines += 1;
      }
    } catch {
      droppedMalformedLines += 1;
    }
  }

  if (parsed.length === 0 && droppedMalformedLines === 0) return undefined;

  const headerIdx = parsed.findIndex((e) => e.type === "session");
  const header = headerIdx >= 0 ? parsed[headerIdx] : undefined;
  const nonHeaders = parsed.filter((e, idx) => idx !== headerIdx);

  // Build active branch (walking parentId from the last non-header entry, matching Pi's SessionManager._buildIndex/getBranch).
  const byId = new Map<string, JsonlEntry>();
  const usedIds = new Set<string>();
  let leaf: JsonlEntry | undefined;
  for (const e of nonHeaders) {
    if (typeof e.id === "string" && e.id) {
      byId.set(e.id, e);
      usedIds.add(e.id);
    }
    leaf = e;
  }

  let activePath: JsonlEntry[];
  let inactiveEntries: JsonlEntry[] = [];
  if (leaf && typeof leaf.id === "string" && byId.size === nonHeaders.length) {
    const path: JsonlEntry[] = [];
    const seen = new Set<string>();
    let cur: JsonlEntry | undefined = leaf;
    while (cur && typeof cur.id === "string" && !seen.has(cur.id)) {
      seen.add(cur.id);
      path.push(cur);
      cur = typeof cur.parentId === "string" && cur.parentId ? byId.get(cur.parentId) : undefined;
    }
    path.reverse();
    activePath = path;
    inactiveEntries = nonHeaders.filter((e) => !e.id || !seen.has(e.id));
  } else {
    activePath = nonHeaders;
  }

  const report: TranscriptRepairReport = {
    droppedResults: [],
    paddedCalls: [],
    degradedImages: [],
    droppedMalformedLines,
  };

  const repairedPath: JsonlEntry[] = [];
  const droppedIds = new Set<string>();
  let openCalls = new Map<string, { name: string; ownerEntryId: string }>();

  const flushOpenCalls = () => {
    if (openCalls.size === 0) return;
    for (const [toolCallId, info] of openCalls) {
      const id = freshEntryId(usedIds);
      const nowIso = new Date().toISOString();
      repairedPath.push({
        type: "message",
        id,
        parentId: null,
        timestamp: nowIso,
        message: {
          role: "toolResult",
          toolCallId,
          toolName: info.name,
          content: [{ type: "text", text: INTERRUPTED_TOOL_RESULT }],
          isError: true,
          timestamp: Date.now(),
        },
      });
      report.paddedCalls.push({ entryId: info.ownerEntryId, toolCallId, toolName: info.name });
    }
    openCalls = new Map();
  };

  for (const entry of activePath) {
    if (entry.type === "compaction" || entry.type === "branch_summary") {
      openCalls = new Map();
      repairedPath.push(entry);
      continue;
    }
    if (entry.type !== "message" || !entry.message) {
      repairedPath.push(entry);
      continue;
    }
    const msg = entry.message;
    const entryId = String(entry.id ?? "");

    if (msg.role === "assistant") {
      flushOpenCalls();
      for (const call of extractToolCalls(msg)) {
        openCalls.set(call.id, { name: call.name, ownerEntryId: entryId });
      }
      const deg = degradeMessageImages(msg, limits);
      if (deg) {
        repairedPath.push({ ...entry, message: deg.message });
        for (const im of deg.images) report.degradedImages.push({ entryId, ...im });
      } else {
        repairedPath.push(entry);
      }
      continue;
    }

    if (msg.role === "toolResult" || msg.role === "tool") {
      const toolCallId = String(msg.toolCallId ?? msg.tool_call_id ?? "");
      if (!toolCallId || !openCalls.has(toolCallId)) {
        report.droppedResults.push({
          entryId,
          toolCallId,
          toolName: String(msg.toolName ?? ""),
        });
        if (entryId) droppedIds.add(entryId);
        continue;
      }
      openCalls.delete(toolCallId);
      const deg = degradeMessageImages(msg, limits);
      if (deg) {
        repairedPath.push({ ...entry, message: deg.message });
        for (const im of deg.images) report.degradedImages.push({ entryId, ...im });
      } else {
        repairedPath.push(entry);
      }
      continue;
    }

    // User or other message closes any open assistant tool-call scope before appending.
    flushOpenCalls();
    const deg = degradeMessageImages(msg, limits);
    if (deg) {
      repairedPath.push({ ...entry, message: deg.message });
      for (const im of deg.images) report.degradedImages.push({ entryId, ...im });
    } else {
      repairedPath.push(entry);
    }
  }
  flushOpenCalls();

  const changed =
    report.droppedMalformedLines > 0 ||
    report.droppedResults.length > 0 ||
    report.paddedCalls.length > 0 ||
    report.degradedImages.length > 0;

  if (!changed) return undefined;

  // Repair `firstKeptEntryId` on compaction entries if it pointed to a dropped orphaned result.
  const keptIdSet = new Set(repairedPath.map((e) => e.id).filter((id): id is string => typeof id === "string"));
  const activeOriginalIds = activePath.map((e) => e.id);
  for (const entry of repairedPath) {
    if (entry.type === "compaction" && typeof entry.firstKeptEntryId === "string" && droppedIds.has(entry.firstKeptEntryId)) {
      const origIdx = activeOriginalIds.indexOf(entry.firstKeptEntryId);
      let replacement: string | undefined;
      if (origIdx >= 0) {
        for (let i = origIdx + 1; i < activeOriginalIds.length; i++) {
          const cand = activeOriginalIds[i];
          if (cand && keptIdSet.has(cand) && cand !== entry.id) {
            replacement = cand;
            break;
          }
        }
      }
      entry.firstKeptEntryId = replacement ?? entry.id;
    }
  }

  // Re-chain `parentId` linearly across `repairedPath` so Pi's SessionManager replays the repaired branch cleanly.
  let prevId: string | null = null;
  const chainedPath = repairedPath.map((entry) => {
    const id = typeof entry.id === "string" && entry.id ? entry.id : freshEntryId(usedIds);
    const out: JsonlEntry = { ...entry, id, parentId: prevId };
    prevId = id;
    return out;
  });

  // Put inactive branches before the repaired active branch so `leafId` lands on the repaired tip.
  const finalEntries: JsonlEntry[] = [
    ...(header ? [header] : []),
    ...inactiveEntries,
    ...chainedPath,
  ];

  const tmp = `${filePath}.repair.${process.pid}.${Date.now()}.tmp`;
  const payload = finalEntries.map((e) => JSON.stringify(e)).join("\n") + (finalEntries.length > 0 ? "\n" : "");
  writeFileSync(tmp, payload, { mode: 0o600 });
  renameSync(tmp, filePath);
  return report;
}

/** Concise human-readable description of a transcript repair for logs. */
export function describeRepair(report: TranscriptRepairReport): string {
  const parts: string[] = [];
  if (report.droppedMalformedLines > 0) {
    parts.push(`dropped ${report.droppedMalformedLines} malformed JSONL line(s)`);
  }
  if (report.droppedResults.length > 0) {
    const ids = report.droppedResults.map((r) => r.toolCallId || "?").join(", ");
    parts.push(`dropped ${report.droppedResults.length} orphaned toolResult(s) (${ids})`);
  }
  if (report.paddedCalls.length > 0) {
    const ids = report.paddedCalls.map((r) => r.toolCallId).join(", ");
    parts.push(`padded ${report.paddedCalls.length} unanswered toolCall(s) (${ids})`);
  }
  if (report.degradedImages.length > 0) {
    const imgs = report.degradedImages.map((r) => `${r.mimeType} (${r.detail})`).join("; ");
    parts.push(`degraded ${report.degradedImages.length} image(s) (${imgs})`);
  }
  return parts.join("; ");
}

/** Detect provider HTTP 400 errors likely caused by malformed tool-pair or image transcript state. */
export function isTranscript400Error(err: string | undefined): boolean {
  if (!err) return false;
  return /\b400\b|invalid_request_error|tool_use_id|tool_call_id|tool_calls|role\s*['"]tool['"]|image.*(?:too large|invalid|dimensions|exceed|pixel)/i.test(err);
}
