// Controlled read-only local files (GET /api/v1/local-file, 2026-12-06): what an agent leaves for me to read —
// markdown, HTML, plain text and images — pulled to the phone to view and annotate (08 §触6.4 「看文件」).
// Every defense of local-image.ts runs again on every chunk, with its policy code shared rather than copied:
//   1. live paired client device               2. query schema, absolute path, extension allowlist
//   3. task on another node → say so (409)     4. lexical allowed-root & blocklist before touching the disk
//   5. realpath + full re-check                6. lstat regular file, O_NOFOLLOW|O_NONBLOCK, fstat dev/ino, size caps
//   7. offset 0 validates the whole file (strict UTF-8 without NUL; image magic / SVG audit) and hashes it;
//      later chunks must carry that answer's etag, so they read the version that was validated.
import { createHash } from "node:crypto";
import { closeSync, constants, fstatSync, lstatSync, openSync, realpathSync } from "node:fs";
import { extname, isAbsolute, resolve } from "node:path";
import {
  BLOB_CHUNK,
  LOCAL_HTML_MAX_BYTES,
  LOCAL_TEXT_MAX_BYTES,
  LocalFileQuery,
  type LocalFileErr,
  type LocalFileKind,
  type LocalFileMime,
  type LocalFileRes,
} from "../../../protocol/api/local-file.ts";
import { LOCAL_IMAGE_MAX_BYTES, LOCAL_SVG_MAX_BYTES } from "../../../protocol/api/local-image.ts";
import type { Req } from "../../../protocol/frames.ts";
import type { Caller } from "./authz.ts";
import {
  buildPolicyRoots,
  detectRasterMime,
  EXT_TO_MIME,
  isPathAllowed,
  readExact,
  validateSafeSvg,
  verifyCaller,
  type LocalImageDeps,
  type LocalImageRoute,
} from "./local-image.ts";
import type { Out } from "./ops.ts";

export type LocalFileDeps = LocalImageDeps;

const bad = (error: string, status = 400): Out => ({ status, body: { error } });

const TEXT_EXT: Readonly<Record<string, { mime: LocalFileMime; kind: LocalFileKind; max: number }>> = {
  ".md": { mime: "text/markdown", kind: "markdown", max: LOCAL_TEXT_MAX_BYTES },
  ".markdown": { mime: "text/markdown", kind: "markdown", max: LOCAL_TEXT_MAX_BYTES },
  ".txt": { mime: "text/plain", kind: "text", max: LOCAL_TEXT_MAX_BYTES },
  ".html": { mime: "text/html", kind: "html", max: LOCAL_HTML_MAX_BYTES },
  ".htm": { mime: "text/html", kind: "html", max: LOCAL_HTML_MAX_BYTES },
};

type Kind = { mime: LocalFileMime; kind: LocalFileKind; max: number };
function kindOf(path: string): Kind | null {
  const ext = extname(path).toLowerCase();
  const text = TEXT_EXT[ext];
  if (text) return text;
  const img = EXT_TO_MIME[ext];
  if (img) return { mime: img, kind: "image", max: img === "image/svg+xml" ? LOCAL_SVG_MAX_BYTES : LOCAL_IMAGE_MAX_BYTES };
  return null;
}

const mb = (n: number) => `${Math.round(n / 1024 / 1024)} MB`;

/** The file is in a task's timeline: when that task's session is on a node other than this machine, say which. */
function remoteNode(d: LocalFileDeps, task: string): Out | null {
  const t = d.db.one<{ node: string | null }>("SELECT node FROM tasks WHERE id = ?", task);
  if (!t) return bad("没有这个任务", 404);
  // `local` is the node on the hub's own machine (node-link.ts); a task that never ran has no node yet
  if (!t.node || t.node === "local") return null;
  const dev = d.db.one<{ name: string }>("SELECT name FROM devices WHERE id = ?", t.node);
  const node = (dev?.name ?? t.node.slice(0, 8)).slice(0, 200);
  const body: LocalFileErr = { error: `文件在 ${node} 上，暂不能远程读`, code: "remote_node", node };
  return { status: 409, body };
}

/** Whole-file pass at offset 0: hash, and for text, strict UTF-8 without NUL (a binary renamed .md is refused). */
function validateWhole(fd: number, size: number, k: Kind): { sha256: string } | Out {
  const hash = createHash("sha256");
  if (k.mime === "image/svg+xml") {
    const all = readExact(fd, size, 0);
    if (all.length !== size || !validateSafeSvg(all)) return bad("SVG 未通过安全校验", 403);
    return { sha256: hash.update(all).digest("hex") };
  }
  if (k.kind === "image") {
    const detected = detectRasterMime(readExact(fd, Math.min(size, 32), 0));
    if (!detected || detected !== k.mime) return bad("文件内容与图片格式不匹配", 403);
  }
  const decoder = k.kind === "image" ? null : new TextDecoder("utf-8", { fatal: true });
  for (let pos = 0; pos < size; ) {
    const buf = readExact(fd, Math.min(BLOB_CHUNK, size - pos), pos);
    if (buf.length === 0) return bad("文件读取中途变短，请重试", 409);
    hash.update(buf);
    if (decoder) {
      if (buf.includes(0)) return bad("文件不是文本（含 NUL）", 403);
      try { decoder.decode(buf, { stream: true }); } catch { return bad("文件不是 UTF-8 文本", 403); }
    }
    pos += buf.length;
  }
  if (decoder) {
    try { decoder.decode(); } catch { return bad("文件不是 UTF-8 文本", 403); }
  }
  return { sha256: hash.digest("hex") };
}

export function serveLocalFile(d: LocalFileDeps, req: Req, caller: Caller): Out {
  const authErr = verifyCaller(d, caller, "本地文件");
  if (authErr) return authErr;

  const parsed = LocalFileQuery.safeParse(req.query ?? {});
  if (!parsed.success) return bad("文件查询参数无效", 400);
  const q = parsed.data;
  const rawPath = q.path;
  if (/[\u0000-\u001f\u007f]/.test(rawPath)) return bad("文件路径包含非法字符", 400);
  if (rawPath.startsWith("//") || rawPath.startsWith("\\\\") || !isAbsolute(rawPath)) return bad("仅支持本机绝对路径", 400);
  if (!kindOf(rawPath)) return bad("不支持的文件类型（只看 md、html、txt 和图片）", 403);

  if (q.task) {
    const remote = remoteNode(d, q.task);
    if (remote) return remote;
  }

  const policy = buildPolicyRoots(d);
  const lexical = resolve(rawPath);
  if (!isPathAllowed(lexical, policy)) return bad("该路径受安全策略保护", 403);

  let realPath: string;
  try {
    realPath = realpathSync.native(lexical);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT" || code === "ENOTDIR") return bad("文件不存在", 404);
    return bad("无法访问该文件", 403);
  }
  const k = kindOf(realPath);
  if (!k) return bad("目标文件不是允许的类型", 403);
  if (!isPathAllowed(realPath, policy)) return bad("目标路径受安全策略保护", 403);

  let lst;
  try {
    lst = lstatSync(realPath);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT" || code === "ENOTDIR") return bad("文件不存在", 404);
    return bad("无法读取目标文件信息", 403);
  }
  if (!lst.isFile()) return bad("目标不是普通文件", 403);

  let fd: number;
  try {
    fd = openSync(realPath, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0));
  } catch (e) {
    const code = (e as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT" || code === "ENOTDIR") return bad("文件不存在", 404);
    return bad("无法打开该文件", 403);
  }

  try {
    const st = fstatSync(fd);
    if (!st.isFile() || st.dev !== lst.dev || st.ino !== lst.ino) return bad("文件状态校验未通过", 403);
    if (st.size > k.max) return bad(`文件 ${mb(st.size)}，超过 ${mb(k.max)} 上限`, 413);
    if (k.kind === "image" && st.size === 0) return bad("空文件不是有效图片", 403);

    const etag = `W/"${st.size}-${Math.trunc(st.mtimeMs)}"`;
    const offset = Number(q.offset ?? 0);
    if (!Number.isSafeInteger(offset) || offset < 0 || offset > st.size) return bad("分片偏移越界", 400);
    if (offset > 0 && !q.if_match) return bad("续读要带首片的 if_match", 400);
    if (q.if_match && q.if_match !== etag) return bad("文件读取中途发生变化，请重试", 409);
    const reqLen = q.len === undefined ? BLOB_CHUNK : Number(q.len);
    if (!Number.isSafeInteger(reqLen) || reqLen < 0) return bad("分片长度无效", 400);

    let sha256: string | undefined;
    if (offset === 0) {
      const v = validateWhole(fd, st.size, k);
      if ("status" in v) return v;
      sha256 = v.sha256;
    }

    const len = Math.min(reqLen, BLOB_CHUNK, st.size - offset);
    const chunk = len === 0 ? Buffer.alloc(0) : readExact(fd, len, offset);
    const end = offset + chunk.length;
    const body: LocalFileRes = {
      data_b64: chunk.toString("base64"),
      mime: k.mime,
      kind: k.kind,
      total: st.size,
      next_offset: end < st.size ? end : null,
      etag,
      ...(sha256 ? { sha256 } : {}),
    };
    return { status: 200, body };
  } finally {
    closeSync(fd);
  }
}

export function localFileRoutes(d: LocalFileDeps): LocalImageRoute[] {
  return [{ method: "GET", path: "/api/v1/local-file", fn: (req, caller) => serveLocalFile(d, req, caller) }];
}
