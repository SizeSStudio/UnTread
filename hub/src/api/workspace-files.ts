// Read-Only Workspace File Browser routes on /api/v1 (v0.27; protocol/api/search.ts).
// Exposes `GET /api/v1/workspace/files` and `GET /api/v1/workspace/file` within explicitly configured workspace roots.
// Security boundaries:
// - Strictly canonical `realpathSync.native` confinement inside the selected workspace root (blocks traversal & symlink escapes)
// - Skips `.git` and `node_modules` in listings, and refuses secrets.env, keys/, .env*, private keys, db/, run/, etc.
// - Rejects binary payloads (NUL bytes or invalid UTF-8) and enforces <= 256 KiB single-file read cap
import { closeSync, constants, existsSync, fstatSync, lstatSync, openSync, readdirSync, readSync, realpathSync } from "node:fs";
import { basename, extname, isAbsolute, join, relative, resolve, sep } from "node:path";
import type { z } from "zod";
import {
  WorkspaceListQuery,
  WorkspaceReadQuery,
  type WorkspaceEntry,
  type WorkspaceListRes,
  type WorkspaceReadRes,
  type WorkspaceRootInfo,
} from "../../../protocol/api/search.ts";
import type { Req } from "../../../protocol/frames.ts";
import { redact } from "../tools/redact.ts";
import type { Caller } from "./authz.ts";
import type { Out } from "./ops.ts";

export interface WorkspaceRootSpec {
  id: string;
  label: string;
  path: string;
}

export interface WorkspaceFilesDeps {
  /** Configured workspace / repo / agent-home roots available for read-only browsing. */
  roots?: () => readonly WorkspaceRootSpec[];
}

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface WorkspaceRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

export const WORKSPACE_MAX_FILE_BYTES = 256 * 1024; // 256 KiB
const MAX_LIST_ENTRIES = 500;
const LINE_WINDOW_BEFORE = 40;
const LINE_WINDOW_AFTER = 80;

const SKIP_LIST_DIRS = new Set([".git", "node_modules", ".DS_Store"]);

const DENIED_SEGMENTS = new Set([
  ".ssh",
  ".gnupg",
  ".aws",
  ".kube",
  ".docker",
  ".lark-cli",
  ".feishu",
  "keys",
  "db",
  "run",
  "blobs",
  "backup-staging",
]);

const DENIED_FILENAMES: readonly RegExp[] = [
  /^secrets\.env$/i,
  /^\.env(?:\..+)?$/i,
  /\.env$/i,
  /^id_(?:rsa|dsa|ecdsa|ed25519)(?:\..+)?$/i,
  /^self\.ya?ml$/i,
  /\.(?:pem|key|p12|pfx|kdbx|asc|gpg|der|jks|keystore)$/i,
  /^\.(?:netrc|npmrc|pypirc|git-credentials)$/i,
];

const EXT_TO_MIME: Readonly<Record<string, string>> = {
  ".ts": "text/typescript; charset=utf-8",
  ".tsx": "text/typescript; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".jsx": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".cjs": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".md": "text/markdown; charset=utf-8",
  ".txt": "text/plain; charset=utf-8",
  ".yaml": "text/yaml; charset=utf-8",
  ".yml": "text/yaml; charset=utf-8",
  ".toml": "text/plain; charset=utf-8",
  ".sql": "text/x-sql; charset=utf-8",
  ".sh": "text/x-shellscript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".htm": "text/html; charset=utf-8",
  ".xml": "application/xml; charset=utf-8",
  ".svg": "image/svg+xml",
  ".csv": "text/csv; charset=utf-8",
  ".py": "text/x-python; charset=utf-8",
  ".go": "text/x-go; charset=utf-8",
  ".rs": "text/x-rust; charset=utf-8",
};

const bad = (error: string, status = 400): Out => ({ status, body: { error } });

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

function toPosix(rel: string): string {
  return rel.split(sep).join("/");
}

function safeReal(p: string): string | null {
  try {
    return realpathSync.native(resolve(p));
  } catch {
    return null;
  }
}

function isInsideOrEqual(targetReal: string, rootReal: string): boolean {
  const rel = relative(rootReal, targetReal);
  return rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
}

function hitsSensitivePath(relPosix: string): boolean {
  if (!relPosix) return false;
  const parts = relPosix.split("/").filter(Boolean);
  for (const part of parts) {
    if (DENIED_SEGMENTS.has(part.toLowerCase())) return true;
  }
  const file = parts[parts.length - 1] ?? "";
  if (file && DENIED_FILENAMES.some((re) => re.test(file))) return true;
  return false;
}

/** Normalize a caller-supplied relative path; returns null if traversal or invalid characters are detected. */
function normalizeRelPath(raw: string | undefined): string | null {
  if (raw === undefined || raw === "" || raw === ".") return "";
  if (/[\u0000-\u001f\u007f\\]/.test(raw)) return null;
  if (raw.startsWith("/") || /^[A-Za-z]:/.test(raw)) return null;
  const parts = raw.split("/").filter((p) => p.length > 0);
  const out: string[] = [];
  for (const p of parts) {
    if (p === ".") continue;
    if (p === "..") return null;
    out.push(p);
  }
  return out.join("/");
}

interface ResolvedRoot {
  id: string;
  label: string;
  realPath: string;
}

function resolveRoots(d: WorkspaceFilesDeps): ResolvedRoot[] {
  const raw = d.roots?.() ?? [];
  const out: ResolvedRoot[] = [];
  const seenIds = new Set<string>();
  const seenPaths = new Set<string>();

  for (const r of raw) {
    if (!r.id || !r.path || seenIds.has(r.id)) continue;
    if (!existsSync(r.path)) continue;
    const real = safeReal(r.path);
    if (!real || seenPaths.has(real)) continue;
    try {
      if (!lstatSync(real).isDirectory()) continue;
    } catch {
      continue;
    }
    seenIds.add(r.id);
    seenPaths.add(real);
    out.push({ id: r.id, label: r.label || basename(real) || r.id, realPath: real });
  }
  return out;
}

function pickRoot(roots: readonly ResolvedRoot[], requestedId?: string): ResolvedRoot | null {
  if (roots.length === 0) return null;
  if (!requestedId) return roots[0]!;
  return roots.find((r) => r.id === requestedId) ?? null;
}

function rootInfos(roots: readonly ResolvedRoot[]): WorkspaceRootInfo[] {
  return roots.map((r) => ({ id: r.id, label: r.label }));
}

function readExact(fd: number, len: number): Buffer {
  const buf = Buffer.allocUnsafe(len);
  let offset = 0;
  while (offset < len) {
    const n = readSync(fd, buf, offset, len - offset, offset);
    if (n <= 0) break;
    offset += n;
  }
  return offset === len ? buf : buf.subarray(0, offset);
}

function looksBinary(buf: Buffer): boolean {
  const probeLen = Math.min(buf.length, 8192);
  for (let i = 0; i < probeLen; i++) {
    if (buf[i] === 0x00) return true;
  }
  return false;
}

function clipUtf8Bytes(text: string, maxBytes: number): { text: string; clipped: boolean } {
  const buf = Buffer.from(text, "utf8");
  if (buf.byteLength <= maxBytes) return { text, clipped: false };
  const sliced = buf.subarray(0, maxBytes).toString("utf8").replace(/\uFFFD$/, "");
  return { text: sliced, clipped: true };
}

export function workspaceFileRoutes(d: WorkspaceFilesDeps): WorkspaceRoute[] {
  return [
    {
      method: "GET",
      path: "/api/v1/workspace/files",
      fn: (req, c) => {
        if (c.role !== "client") return bad("only a client device", 403);
        const q = parse(WorkspaceListQuery, req.query);
        if (!q) return bad("invalid workspace list query");

        const roots = resolveRoots(d);
        if (roots.length === 0) {
          const empty: WorkspaceListRes = { root: "", path: "", entries: [], roots: [] };
          return { status: 200, body: empty };
        }
        const activeRoot = pickRoot(roots, q.root);
        if (!activeRoot) return bad(`没有这个工作区根目录：${q.root}`, 404);

        const relPath = normalizeRelPath(q.path);
        if (relPath === null) return bad("不允许越界或非法路径", 403);
        if (hitsSensitivePath(relPath)) return bad("该路径受安全策略保护", 403);

        const candidate = relPath ? join(activeRoot.realPath, relPath) : activeRoot.realPath;
        const realTarget = safeReal(candidate);
        if (!realTarget) return bad("目录不存在", 404);
        if (!isInsideOrEqual(realTarget, activeRoot.realPath)) {
          return bad("目标目录超出工作区根目录边界", 403);
        }

        let dirStat;
        try {
          dirStat = lstatSync(realTarget);
        } catch {
          return bad("无法读取目标目录", 404);
        }
        if (!dirStat.isDirectory()) return bad("目标路径不是目录", 400);

        const realRel = toPosix(relative(activeRoot.realPath, realTarget));
        if (hitsSensitivePath(realRel)) return bad("该路径受安全策略保护", 403);

        let dirents;
        try {
          dirents = readdirSync(realTarget, { withFileTypes: true });
        } catch {
          return bad("无权读取目录内容", 403);
        }

        const entries: WorkspaceEntry[] = [];
        for (const ent of dirents) {
          if (SKIP_LIST_DIRS.has(ent.name)) continue;
          const entryRel = realRel ? `${realRel}/${ent.name}` : ent.name;
          if (hitsSensitivePath(entryRel)) continue;

          const full = join(realTarget, ent.name);
          const resolvedFull = safeReal(full);
          if (!resolvedFull || !isInsideOrEqual(resolvedFull, activeRoot.realPath)) continue;

          try {
            const st = lstatSync(resolvedFull);
            if (st.isDirectory()) {
              entries.push({
                name: ent.name,
                path: entryRel,
                kind: "dir",
                size: null,
                mtime: Math.trunc(st.mtimeMs),
              });
            } else if (st.isFile()) {
              entries.push({
                name: ent.name,
                path: entryRel,
                kind: "file",
                size: st.size,
                mtime: Math.trunc(st.mtimeMs),
              });
            }
          } catch {
            // skip unreadable or broken links
          }
        }

        entries.sort((a, b) => {
          if (a.kind !== b.kind) return a.kind === "dir" ? -1 : 1;
          return a.name.localeCompare(b.name);
        });

        const body: WorkspaceListRes = {
          root: activeRoot.id,
          path: realRel,
          entries: entries.slice(0, MAX_LIST_ENTRIES),
          roots: rootInfos(roots),
        };
        return { status: 200, body };
      },
    },

    {
      method: "GET",
      path: "/api/v1/workspace/file",
      fn: (req, c) => {
        if (c.role !== "client") return bad("only a client device", 403);
        const q = parse(WorkspaceReadQuery, req.query);
        if (!q) return bad("path is required; line and max_bytes must be positive integers");

        const roots = resolveRoots(d);
        if (roots.length === 0) return bad("未配置可浏览的工作区目录", 404);
        const activeRoot = pickRoot(roots, q.root);
        if (!activeRoot) return bad(`没有这个工作区根目录：${q.root}`, 404);

        const relPath = normalizeRelPath(q.path);
        if (!relPath) return bad("不允许越界或非法文件路径", 403);
        if (hitsSensitivePath(relPath)) return bad("该文件受安全策略保护", 403);

        const candidate = join(activeRoot.realPath, relPath);
        const realTarget = safeReal(candidate);
        if (!realTarget) return bad("文件不存在", 404);
        if (!isInsideOrEqual(realTarget, activeRoot.realPath)) {
          return bad("目标文件超出工作区根目录边界", 403);
        }

        const realRel = toPosix(relative(activeRoot.realPath, realTarget));
        if (!realRel || hitsSensitivePath(realRel)) {
          return bad("该文件受安全策略保护", 403);
        }

        let lst;
        try {
          lst = lstatSync(realTarget);
        } catch {
          return bad("文件不存在", 404);
        }
        if (!lst.isFile()) return bad("目标路径不是普通文件", 400);
        if (lst.size > WORKSPACE_MAX_FILE_BYTES) {
          return bad(`文件大小超过 ${Math.round(WORKSPACE_MAX_FILE_BYTES / 1024)} KiB 预览上限`, 413);
        }

        const openFlags = constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0);
        let fd: number;
        try {
          fd = openSync(realTarget, openFlags);
        } catch {
          return bad("无法打开该文件", 403);
        }

        try {
          const st = fstatSync(fd);
          if (!st.isFile() || st.dev !== lst.dev || st.ino !== lst.ino) {
            return bad("文件状态校验未通过", 403);
          }
          if (st.size > WORKSPACE_MAX_FILE_BYTES) {
            return bad(`文件大小超过 ${Math.round(WORKSPACE_MAX_FILE_BYTES / 1024)} KiB 预览上限`, 413);
          }

          const rawBuf = st.size > 0 ? readExact(fd, st.size) : Buffer.alloc(0);
          if (looksBinary(rawBuf)) {
            return { status: 415, body: { error: "不支持预览二进制文件", binary: true } };
          }

          let decoded: string;
          try {
            decoded = new TextDecoder("utf-8", { fatal: true }).decode(rawBuf);
          } catch {
            return { status: 415, body: { error: "文件不是有效的 UTF-8 文本", binary: true } };
          }

          const lines = decoded.split("\n");
          const totalLines = lines.length;
          let startLine = 1;
          let textSlice = decoded;
          let truncated = false;

          if (q.line !== undefined) {
            const targetLine = Math.max(1, Math.min(totalLines, q.line));
            startLine = Math.max(1, targetLine - LINE_WINDOW_BEFORE);
            const endLine = Math.min(totalLines, targetLine + LINE_WINDOW_AFTER);
            textSlice = lines.slice(startLine - 1, endLine).join("\n");
            truncated = startLine > 1 || endLine < totalLines;
          }

          const maxBytes = Math.min(q.max_bytes ?? WORKSPACE_MAX_FILE_BYTES, WORKSPACE_MAX_FILE_BYTES);
          const safeText = redact(textSlice);
          const clipped = clipUtf8Bytes(safeText, maxBytes);
          if (clipped.clipped) truncated = true;

          const ext = extname(realTarget).toLowerCase();
          const body: WorkspaceReadRes = {
            root: activeRoot.id,
            path: realRel,
            size: st.size,
            mtime: Math.trunc(st.mtimeMs),
            mime: EXT_TO_MIME[ext] ?? "text/plain; charset=utf-8",
            binary: false,
            truncated,
            content: clipped.text,
            total_lines: totalLines,
            start_line: startLine,
          };
          return { status: 200, body };
        } finally {
          closeSync(fd);
        }
      },
    },
  ];
}
