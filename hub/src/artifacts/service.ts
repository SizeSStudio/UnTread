// Versioned multi-file HTML site artifacts & inline Generative UI widgets (v0.27).
// Backed by v6.sql `artifacts` table + content-addressed CAS `blobs/` (`putBlob`/`getBlob`).
// Pre-store validation (adapted from Eta `artifacts/files.ts`) rejects path traversal, NUL/backslash/colon,
// duplicates, and oversized bundles before writing any bytes to disk.
// External network access defaults to enabled (`allow_network = 1`) and is toggleable per artifact.
import { extname } from "node:path";
import type {
  Artifact,
  ArtifactBundleFile,
  ArtifactBundleRes,
  ArtifactCreateReq,
  ArtifactFile,
  ArtifactKind,
  ArtifactPatchReq,
} from "../../../protocol/api/artifacts.ts";
import { getBlob, putBlob } from "../blobs.ts";
import type { Db, Row } from "../db/db.ts";
import { redact } from "../tools/redact.ts";

export const MAX_ARTIFACT_FILES = 500;
export const MAX_ARTIFACT_TOTAL_BYTES = 25 * 1024 * 1024; // 25 MiB

const SHA256_RE = /^[0-9a-f]{64}$/;

const EXT_TO_MIME: Readonly<Record<string, string>> = {
  ".html": "text/html; charset=utf-8",
  ".htm": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".cjs": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
  ".ico": "image/x-icon",
  ".txt": "text/plain; charset=utf-8",
  ".md": "text/markdown; charset=utf-8",
  ".csv": "text/csv; charset=utf-8",
  ".xml": "application/xml; charset=utf-8",
  ".wasm": "application/wasm",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
  ".otf": "font/otf",
};

export class ArtifactError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = "ArtifactError";
    this.status = status;
  }
}

export interface ArtifactServiceOpts {
  db: Db;
  blobs: string;
  now?: () => number;
}

export interface ArtifactListQuery {
  kind?: ArtifactKind;
  thread_id?: string;
  room_id?: string;
  task_id?: string;
  name?: string;
  limit?: number;
}

export interface StagedArtifactFileInput {
  path: string;
  mime: string;
  bytes: Buffer;
}

const strOrNull = (v: unknown): string | null =>
  v === null || v === undefined ? null : String(v);

/** Validate a relative path inside an artifact bundle (rejects leading `/`, `..`, `.`, `\`, `:`, `\0`). */
export function validateArtifactPath(rawPath: string): string {
  const trimmed = rawPath.trim();
  if (!trimmed || trimmed.length > 500) {
    throw new ArtifactError(400, `非法产物路径：${JSON.stringify(rawPath)}`);
  }
  if (trimmed.startsWith("/") || trimmed.endsWith("/")) {
    throw new ArtifactError(400, `产物路径必须是相对路径，不能以 / 开头或结尾：${JSON.stringify(rawPath)}`);
  }
  if (/[\\\0:]/.test(trimmed)) {
    throw new ArtifactError(400, `产物路径不能包含反斜杠、冒号或空字节：${JSON.stringify(rawPath)}`);
  }
  const parts = trimmed.split("/");
  for (const part of parts) {
    if (!part || part === "." || part === ".." || part.length > 255) {
      throw new ArtifactError(400, `产物路径包含越界或非法段：${JSON.stringify(rawPath)}`);
    }
  }
  return parts.join("/");
}

/** Infer MIME type from file extension unless an explicit clean MIME is supplied. */
export function mimeForArtifactPath(filePath: string, explicit?: string): string {
  if (explicit && explicit.trim() && !/[\r\n\0]/.test(explicit)) {
    return explicit.trim().slice(0, 160);
  }
  const ext = extname(filePath).toLowerCase();
  return EXT_TO_MIME[ext] ?? "application/octet-stream";
}

/** Build the sandbox CSP header matching an artifact's `allow_network` policy. */
export function artifactCspFor(allowNetwork: boolean): string {
  if (allowNetwork) {
    return [
      "default-src 'self' https: http: data: blob: 'unsafe-inline' 'unsafe-eval'",
      "script-src 'self' https: http: data: blob: 'unsafe-inline' 'unsafe-eval'",
      "style-src 'self' https: http: data: blob: 'unsafe-inline'",
      "img-src 'self' https: http: data: blob:",
      "font-src 'self' https: http: data: blob:",
      "connect-src 'self' https: http: ws: wss: data: blob:",
      "frame-ancestors 'self' ut-app:",
    ].join("; ");
  }
  return [
    "default-src 'self' data: blob: 'unsafe-inline' 'unsafe-eval'",
    "script-src 'self' data: blob: 'unsafe-inline' 'unsafe-eval'",
    "style-src 'self' data: blob: 'unsafe-inline'",
    "img-src 'self' data: blob:",
    "font-src 'self' data: blob:",
    "connect-src 'none'",
    "frame-ancestors 'self' ut-app:",
  ].join("; ");
}

function parseFilesJson(raw: unknown): ArtifactFile[] | undefined {
  if (typeof raw !== "string" || !raw) return undefined;
  try {
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return undefined;
    const files: ArtifactFile[] = [];
    for (const item of parsed) {
      if (!item || typeof item !== "object") continue;
      const rec = item as Record<string, unknown>;
      if (
        typeof rec.path === "string" &&
        typeof rec.mime === "string" &&
        typeof rec.blob_sha === "string" &&
        SHA256_RE.test(rec.blob_sha) &&
        typeof rec.size === "number" &&
        Number.isFinite(rec.size) &&
        rec.size >= 0
      ) {
        files.push({
          path: rec.path,
          size: Math.trunc(rec.size),
          mime: rec.mime,
          blob_sha: rec.blob_sha,
        });
      }
    }
    return files;
  } catch {
    return undefined;
  }
}

function artifactFromRow(r: Row): Artifact {
  const files = parseFilesJson(r.files_json);
  return {
    id: String(r.id),
    kind: String(r.kind) as ArtifactKind,
    name: String(r.name),
    title: strOrNull(r.title),
    version: Number(r.version),
    entry: String(r.entry),
    blob_sha: String(r.blob_sha),
    size: Number(r.size),
    ...(files ? { files } : {}),
    allow_network: Number(r.allow_network) !== 0,
    thread_id: strOrNull(r.thread_id),
    room_id: strOrNull(r.room_id),
    task_id: strOrNull(r.task_id),
    ts: Number(r.ts),
  };
}

function decodeBase64Strict(raw: string, label: string): Buffer {
  const cleaned = raw.replace(/\s+/g, "");
  if (cleaned.length > 0 && !/^[A-Za-z0-9+/]*={0,2}$/.test(cleaned)) {
    throw new ArtifactError(400, `${label} 不是合法的 base64 编码`);
  }
  return Buffer.from(cleaned, "base64");
}

function isTextHtmlMime(mime: string, entry: string): boolean {
  const lowerMime = mime.toLowerCase();
  if (lowerMime.startsWith("text/html") || lowerMime.startsWith("image/svg+xml")) return true;
  const ext = extname(entry).toLowerCase();
  return ext === ".html" || ext === ".htm" || ext === ".svg";
}

export class ArtifactService {
  readonly #db: Db;
  readonly #blobs: string;
  readonly #now: () => number;

  constructor(opts: ArtifactServiceOpts) {
    this.#db = opts.db;
    this.#blobs = opts.blobs;
    this.#now = opts.now ?? Date.now;
  }

  /** List published artifacts, newest first. */
  list(query: ArtifactListQuery = {}): Artifact[] {
    const where: string[] = [];
    const params: (string | number)[] = [];
    if (query.kind) {
      where.push("kind = ?");
      params.push(query.kind);
    }
    if (query.thread_id) {
      where.push("thread_id = ?");
      params.push(query.thread_id);
    }
    if (query.room_id) {
      where.push("room_id = ?");
      params.push(query.room_id);
    }
    if (query.task_id) {
      where.push("task_id = ?");
      params.push(query.task_id);
    }
    if (query.name) {
      where.push("name = ?");
      params.push(query.name);
    }
    const limit = Math.max(1, Math.min(200, Math.trunc(query.limit ?? 50)));
    const sql = `SELECT * FROM artifacts ${where.length ? `WHERE ${where.join(" AND ")}` : ""} ORDER BY ts DESC, version DESC, id DESC LIMIT ?`;
    return this.#db.all<Row>(sql, ...params, limit).map(artifactFromRow);
  }

  get(id: string): Artifact | undefined {
    const r = this.#db.one<Row>("SELECT * FROM artifacts WHERE id = ?", id);
    return r ? artifactFromRow(r) : undefined;
  }

  mustGet(id: string): Artifact {
    const art = this.get(id);
    if (!art) throw new ArtifactError(404, `没有这个产物：${id}`);
    return art;
  }

  /**
   * Validate all files wholly before writing a byte, persist file blobs in CAS `blobs/`,
   * auto-increment `version` per `(name, scope)`, and insert into `artifacts`.
   * Defaults `allow_network` to `true` (`1`) per v0.27 policy.
   */
  publish(req: ArtifactCreateReq): Artifact {
    const cleanName = redact(req.name.trim());
    if (!cleanName) throw new ArtifactError(400, "产物名称不能为空");
    const cleanTitle = req.title !== undefined ? redact(req.title.trim()) || null : null;

    const prepared: StagedArtifactFileInput[] = [];
    let entry: string;

    if (req.files && req.files.length > 0) {
      if (req.files.length > MAX_ARTIFACT_FILES) {
        throw new ArtifactError(400, `单个产物最多包含 ${MAX_ARTIFACT_FILES} 个文件`);
      }
      for (const f of req.files) {
        const cleanPath = validateArtifactPath(f.path);
        const bytes = this.#resolveFileBytes(f, cleanPath);
        prepared.push({
          path: cleanPath,
          mime: mimeForArtifactPath(cleanPath, f.mime),
          bytes,
        });
      }
      if (req.entry !== undefined) {
        entry = validateArtifactPath(req.entry);
      } else {
        entry = prepared.some((f) => f.path === "index.html") ? "index.html" : prepared[0]!.path;
      }
      if (!prepared.some((f) => f.path === entry)) {
        throw new ArtifactError(400, `入口文件 ${entry} 不在 files 清单中`);
      }
    } else {
      const defaultEntry = req.kind === "file" ? "artifact.txt" : "index.html";
      entry = req.entry !== undefined ? validateArtifactPath(req.entry) : defaultEntry;
      const bytes = this.#resolveSingleEntryBytes(req, entry);
      prepared.push({
        path: entry,
        mime: mimeForArtifactPath(entry),
        bytes,
      });
    }

    // Pre-store whole-bundle validation: count, duplicates, and total byte size.
    if (prepared.length === 0) {
      throw new ArtifactError(400, "产物至少需要包含一个文件");
    }
    if (prepared.length > MAX_ARTIFACT_FILES) {
      throw new ArtifactError(400, `单个产物最多包含 ${MAX_ARTIFACT_FILES} 个文件`);
    }
    const seenPaths = new Set<string>();
    let totalSize = 0;
    for (const file of prepared) {
      if (seenPaths.has(file.path)) {
        throw new ArtifactError(400, `产物包含重复路径：${file.path}`);
      }
      seenPaths.add(file.path);
      totalSize += file.bytes.byteLength;
    }
    if (totalSize > MAX_ARTIFACT_TOTAL_BYTES) {
      throw new ArtifactError(413, `产物总大小超出 ${Math.round(MAX_ARTIFACT_TOTAL_BYTES / (1024 * 1024))} MiB 上限`);
    }

    // Persist validated file blobs into CAS storage.
    const storedFiles: ArtifactFile[] = prepared.map((file) => {
      const ref = putBlob(this.#blobs, file.bytes);
      const blobSha = ref.slice("blob:".length);
      return {
        path: file.path,
        size: file.bytes.byteLength,
        mime: file.mime,
        blob_sha: blobSha,
      };
    });

    const entryRecord = storedFiles.find((f) => f.path === entry)!;
    const allowNetwork = req.allow_network !== false;
    const threadId = req.thread_id?.trim() || null;
    const roomId = req.room_id?.trim() || null;
    const taskId = req.task_id?.trim() || null;
    const now = this.#now();

    const id = this.#db.tx(() => {
      const nextNum = Number(this.#db.kvGet("artifact.seq") ?? "0") + 1;
      this.#db.kvSet("artifact.seq", String(nextNum));
      const artId = `art_${nextNum}`;

      const verRow = this.#db.one<{ v: number | null }>(
        `SELECT MAX(version) AS v
           FROM artifacts
          WHERE name = ?
            AND thread_id IS ?
            AND room_id IS ?
            AND task_id IS ?`,
        cleanName,
        threadId,
        roomId,
        taskId,
      );
      const version = Number(verRow?.v ?? 0) + 1;

      this.#db.run(
        `INSERT INTO artifacts(
           id, kind, name, title, version, entry, blob_sha, size, files_json,
           allow_network, thread_id, room_id, task_id, ts
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        artId,
        req.kind,
        cleanName,
        cleanTitle,
        version,
        entry,
        entryRecord.blob_sha,
        totalSize,
        JSON.stringify(storedFiles),
        allowNetwork ? 1 : 0,
        threadId,
        roomId,
        taskId,
        now,
      );
      this.#db.emit("artifact", artId);
      return artId;
    });

    return this.mustGet(id);
  }

  /** Toggle per-artifact network policy or update its display title. */
  patch(id: string, patch: ArtifactPatchReq): Artifact {
    const existing = this.mustGet(id);
    const sets: string[] = [];
    const params: (string | number | null)[] = [];

    if (patch.allow_network !== undefined) {
      sets.push("allow_network = ?");
      params.push(patch.allow_network ? 1 : 0);
    }
    if (patch.title !== undefined) {
      sets.push("title = ?");
      params.push(patch.title === null ? null : redact(patch.title.trim()) || null);
    }

    if (sets.length > 0) {
      this.#db.tx(() => {
        this.#db.run(`UPDATE artifacts SET ${sets.join(", ")} WHERE id = ?`, ...params, existing.id);
        this.#db.emit("artifact", existing.id);
      });
    }
    return this.mustGet(existing.id);
  }

  /** Fetch staged payload(s) for isolated client preview (matching `protocol/api/artifacts.ts` `ArtifactBundleRes`). */
  bundle(id: string, opts: { file?: string } = {}): ArtifactBundleRes {
    const artifact = this.mustGet(id);
    const manifest: ArtifactFile[] =
      artifact.files && artifact.files.length > 0
        ? artifact.files
        : [
            {
              path: artifact.entry,
              size: artifact.size,
              mime: mimeForArtifactPath(artifact.entry),
              blob_sha: artifact.blob_sha,
            },
          ];

    let selected = manifest;
    if (opts.file !== undefined && opts.file.trim() !== "") {
      const wanted = validateArtifactPath(opts.file);
      selected = manifest.filter((f) => f.path === wanted);
      if (selected.length === 0) {
        throw new ArtifactError(404, `产物 ${id} 中不存在文件：${wanted}`);
      }
    }

    const files: ArtifactBundleFile[] = [];
    let html: string | undefined;

    for (const item of selected) {
      const buf = getBlob(this.#blobs, `blob:${item.blob_sha}`);
      if (!buf) {
        throw new ArtifactError(404, `产物文件内容已缺失或已被清理：${item.path}`);
      }
      files.push({
        path: item.path,
        mime: item.mime,
        size: buf.byteLength,
        data_b64: buf.toString("base64"),
      });
      if (item.path === artifact.entry && isTextHtmlMime(item.mime, item.path)) {
        html = buf.toString("utf8");
      }
    }

    return {
      artifact,
      entry: artifact.entry,
      ...(html !== undefined ? { html } : {}),
      files,
      csp: artifactCspFor(artifact.allow_network),
    };
  }

  #resolveFileBytes(
    f: { content?: string; data_b64?: string; blob_sha?: string },
    pathLabel: string,
  ): Buffer {
    if (f.data_b64 !== undefined) {
      return decodeBase64Strict(f.data_b64, pathLabel);
    }
    if (f.content !== undefined) {
      return Buffer.from(f.content, "utf8");
    }
    if (f.blob_sha !== undefined) {
      if (!SHA256_RE.test(f.blob_sha)) {
        throw new ArtifactError(400, `无效的 blob_sha：${f.blob_sha}`);
      }
      const buf = getBlob(this.#blobs, `blob:${f.blob_sha}`);
      if (!buf) {
        throw new ArtifactError(404, `找不到引用的 blob：${f.blob_sha}`);
      }
      return buf;
    }
    throw new ArtifactError(400, `文件 ${pathLabel} 必须提供 content、data_b64 或 blob_sha`);
  }

  #resolveSingleEntryBytes(req: ArtifactCreateReq, entryLabel: string): Buffer {
    if (req.html !== undefined) {
      return Buffer.from(req.html, "utf8");
    }
    if (req.content !== undefined) {
      return Buffer.from(req.content, "utf8");
    }
    if (req.data_b64 !== undefined) {
      return decodeBase64Strict(req.data_b64, entryLabel);
    }
    if (req.blob_sha !== undefined) {
      if (!SHA256_RE.test(req.blob_sha)) {
        throw new ArtifactError(400, `无效的 blob_sha：${req.blob_sha}`);
      }
      const buf = getBlob(this.#blobs, `blob:${req.blob_sha}`);
      if (!buf) {
        throw new ArtifactError(404, `找不到引用的 blob：${req.blob_sha}`);
      }
      return buf;
    }
    throw new ArtifactError(400, "必须提供 html、content、data_b64、blob_sha 或 files");
  }
}
