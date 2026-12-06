// Controlled read-only local image proxy (GET /api/v1/local-image, Issue #143).
// Defense-in-depth pipeline (re-run statelessly on every chunk request):
//   1. Client role & live paired device verification
//   2. Query schema, raw path lexical check & image extension allowlist
//   3. Lexical allowed-root & sensitive-path blocklist pre-check (eliminates 403/404 existence oracle)
//   4. realpathSync.native symlink resolution & full re-check of extension, roots, and blocklist
//   5. lstat regular-file check + O_NOFOLLOW|O_NONBLOCK open + fstat dev/ino TOCTOU verification + size caps
//   6. Magic bytes verification matching extension + fail-closed 4-layer SVG audit
//   7. Weak etag / if_match consistency + BLOB_CHUNK (512 KiB) chunked read
import { closeSync, constants, fstatSync, lstatSync, openSync, readSync, realpathSync } from "node:fs";
import { homedir as osHomedir, tmpdir as osTmpdir } from "node:os";
import { basename, dirname, extname, isAbsolute, join, resolve, sep } from "node:path";
import {
  BLOB_CHUNK,
  LOCAL_IMAGE_MAX_BYTES,
  LOCAL_SVG_MAX_BYTES,
  LocalImageQuery,
  type LocalImageMime,
  type LocalImageRes,
} from "../../../protocol/api/local-image.ts";
import type { Req } from "../../../protocol/frames.ts";
import type { Db } from "../db/db.ts";
import type { Caller } from "./authz.ts";
import type { Out } from "./ops.ts";

export interface LocalImageHomeDeps {
  root: string;
  keys: string;
  secrets: string;
  agentHome: string;
  config: string;
  run: string;
  blobs?: string;
  db?: string;
  staging?: string;
}

export interface LocalImageDeps {
  db: Db;
  blobs: string;
  home?: LocalImageHomeDeps;
  /** True when LinkService is wired (production Hub): requires non-cli callers to exist & be live in `devices`. */
  strictDevices?: boolean;
  /** Test-only override for user home / tmp directories; defaults to os.homedir(), os.tmpdir(), and '/tmp'. */
  envDirs?: { homedir?: string; tmpdir?: string; extraAllowedRoots?: string[] };
}

type RouteHandler = (req: Req, caller: Caller) => Out;
export interface LocalImageRoute { method: Req["method"]; path: string; fn: RouteHandler }

const bad = (error: string, status = 400): Out => ({ status, body: { error } });

export const EXT_TO_MIME: Readonly<Record<string, LocalImageMime>> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
  ".svg": "image/svg+xml",
};

const CASE_INSENSITIVE_FS = process.platform === "darwin" || process.platform === "win32";

const DENIED_SEGMENTS = new Set([
  ".ssh",
  ".gnupg",
  ".aws",
  ".kube",
  ".lark-cli",
  ".feishu",
]);

const DENIED_FILENAMES: readonly RegExp[] = [
  /^\.env(?:\..+)?$/,
  /\.env$/,
  /^id_(?:rsa|dsa|ecdsa|ed25519)(?:\..+)?$/,
  /^(?:self\.ya?ml|birth[^/]*)$/,
  /\.(?:pem|key|p12|pfx|kdbx|asc|gpg|der|jks|keystore)$/,
];

const LARK_CONFIG_RE = /(?:^|\/)\.config\/lark(?:-[a-z0-9_-]+)?(?:\/|$)/;

/** Resolve symlinks via realpathSync.native; if target does not exist yet, resolve deepest existing ancestor. */
function safeReal(p: string): string {
  const abs = resolve(p);
  try {
    return realpathSync.native(abs);
  } catch {
    const tail: string[] = [];
    let cur = abs;
    while (true) {
      const parent = dirname(cur);
      if (parent === cur) return abs;
      tail.push(basename(cur));
      cur = parent;
      try {
        const realParent = realpathSync.native(cur);
        return join(realParent, ...tail.reverse());
      } catch {
        // continue ascending until an existing ancestor is found
      }
    }
  }
}

function canonAllowed(p: string): string {
  const norm = resolve(p).normalize("NFC");
  return CASE_INSENSITIVE_FS ? norm.toLowerCase() : norm;
}

/** Fail-closed case-insensitive canonical form for sensitive-path blocklist comparisons across all OSes. */
function canonDenied(p: string): string {
  return resolve(p).normalize("NFC").toLowerCase();
}

function trimTrailingSep(p: string): string {
  if (p === sep || /^[a-z]:[\\/]$/i.test(p)) return p;
  return p.replace(/[\\/]+$/, "");
}

function isInsideAllowedDir(target: string, dir: string): boolean {
  const t = canonAllowed(target);
  const d = trimTrailingSep(canonAllowed(dir));
  if (t === d) return false;
  const prefix = d.endsWith(sep) ? d : d + sep;
  return t.startsWith(prefix);
}

function isSameOrInsideDenied(target: string, denied: string): boolean {
  const t = canonDenied(target);
  const d = trimTrailingSep(canonDenied(denied));
  if (t === d) return true;
  const prefix = d.endsWith(sep) ? d : d + sep;
  return t.startsWith(prefix);
}

function addBothForms(set: Set<string>, p: string | undefined): void {
  if (!p || !p.trim()) return;
  const abs = resolve(p);
  set.add(abs);
  set.add(safeReal(abs));
}

function addHubDeniedRoots(denied: Set<string>, hubRoot: string, explicit?: Partial<LocalImageHomeDeps>): void {
  const r = resolve(hubRoot);
  for (const sub of ["keys", "secrets.env", "run", "db", "config", "blobs", "backup-staging", "lark", "self"]) {
    addBothForms(denied, join(r, sub));
  }
  const ah = explicit?.agentHome ? resolve(explicit.agentHome) : join(r, "agent-home");
  for (const sub of ["self", "body", "private", "VOICE.md", "timeline", "timeline.md"]) {
    addBothForms(denied, join(ah, sub));
  }
  if (explicit) {
    addBothForms(denied, explicit.keys);
    addBothForms(denied, explicit.secrets);
    addBothForms(denied, explicit.config);
    addBothForms(denied, explicit.run);
    addBothForms(denied, explicit.blobs);
    addBothForms(denied, explicit.staging);
    if (explicit.db) {
      addBothForms(denied, explicit.db);
      addBothForms(denied, dirname(resolve(explicit.db)));
    }
  }
}

export interface PolicyRoots {
  allowed: string[];
  denied: string[];
}

export function buildPolicyRoots(d: Pick<LocalImageDeps, "blobs" | "home" | "envDirs">): PolicyRoots {
  const userHome = resolve(d.envDirs?.homedir ?? osHomedir());
  const sysTmp = resolve(d.envDirs?.tmpdir ?? osTmpdir());

  const allowedSet = new Set<string>();
  addBothForms(allowedSet, userHome);
  addBothForms(allowedSet, sysTmp);
  if (process.platform !== "win32" && d.envDirs?.tmpdir === undefined) addBothForms(allowedSet, "/tmp");
  for (const extra of d.envDirs?.extraAllowedRoots ?? []) addBothForms(allowedSet, extra);

  const deniedSet = new Set<string>();

  // User-home sensitive subtrees and single-file credentials
  const homeSubtrees = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".lark-cli",
    ".feishu",
    join(".config", "gh"),
    join(".config", "lark"),
    join(".config", "ut", "keys"),
    join(".config", "ut", "secrets.env"),
    join(".config", "ut", "self"),
    join(".config", "sbot", "keys"),
    join(".config", "sbot", "secrets.env"),
    join(".config", "sbot", "self"),
    join("Library", "Keychains"),
    join("Library", "Application Support", "UnTread"),
    join("Library", "Application Support", "SStudioBot"),
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
  ];
  for (const baseHome of new Set([userHome, safeReal(userHome)])) {
    for (const rel of homeSubtrees) addBothForms(deniedSet, join(baseHome, rel));
    addHubDeniedRoots(deniedSet, join(baseHome, ".untread"));
    addHubDeniedRoots(deniedSet, join(baseHome, "Library", "Application Support", "UnTread", "local-hub"));
  }

  // Explicit Hub home or fallback derived from blobs directory
  if (d.home) {
    addHubDeniedRoots(deniedSet, d.home.root, d.home);
  } else {
    const blobsAbs = resolve(d.blobs);
    addBothForms(deniedSet, blobsAbs);
    if (basename(blobsAbs) === "blobs") {
      addHubDeniedRoots(deniedSet, dirname(blobsAbs));
    }
  }

  // Environment-configured Hub/secret/Lark roots
  const env = process.env;
  for (const envHome of [env.UT_HOME, env.SBOT_HOME]) {
    if (envHome?.trim()) addHubDeniedRoots(deniedSet, envHome.trim());
  }
  for (const envPath of [env.UT_SECRETS, env.SBOT_SECRETS, env.UT_LARK_HOME, env.SBOT_LARK_HOME]) {
    if (envPath?.trim()) addBothForms(deniedSet, envPath.trim());
  }

  return { allowed: [...allowedSet], denied: [...deniedSet] };
}

function hitsDeniedRule(targetPath: string, deniedRoots: readonly string[]): boolean {
  for (const denied of deniedRoots) {
    if (isSameOrInsideDenied(targetPath, denied)) return true;
  }
  const lowerSlashes = canonDenied(targetPath).replace(/\\/g, "/");
  if (LARK_CONFIG_RE.test(lowerSlashes)) return true;

  const segments = lowerSlashes.split("/").filter(Boolean);
  for (const seg of segments) {
    if (DENIED_SEGMENTS.has(seg)) return true;
  }
  const file = segments.length > 0 ? segments[segments.length - 1]! : "";
  if (file && DENIED_FILENAMES.some((re) => re.test(file))) return true;
  return false;
}

export function isPathAllowed(targetPath: string, policy: PolicyRoots): boolean {
  if (!policy.allowed.some((root) => isInsideAllowedDir(targetPath, root))) return false;
  if (hitsDeniedRule(targetPath, policy.denied)) return false;
  return true;
}

export function readExact(fd: number, len: number, position: number): Buffer {
  const buf = Buffer.allocUnsafe(len);
  let done = 0;
  while (done < len) {
    const n = readSync(fd, buf, done, len - done, position + done);
    if (n <= 0) break;
    done += n;
  }
  return done === len ? buf : buf.subarray(0, done);
}

export function detectRasterMime(buf: Buffer): LocalImageMime | null {
  if (
    buf.length >= 8 &&
    buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4e && buf[3] === 0x47 &&
    buf[4] === 0x0d && buf[5] === 0x0a && buf[6] === 0x1a && buf[7] === 0x0a
  ) {
    return "image/png";
  }
  if (buf.length >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) {
    return "image/jpeg";
  }
  if (buf.length >= 6) {
    const head6 = buf.subarray(0, 6).toString("ascii");
    if (head6 === "GIF87a" || head6 === "GIF89a") return "image/gif";
  }
  if (
    buf.length >= 12 &&
    buf.subarray(0, 4).toString("ascii") === "RIFF" &&
    buf.subarray(8, 12).toString("ascii") === "WEBP"
  ) {
    return "image/webp";
  }
  return null;
}

const NAMED_ENTITIES: Readonly<Record<string, string>> = {
  colon: ":",
  tab: "\t",
  newline: "\n",
  lt: "<",
  gt: ">",
  quot: '"',
  apos: "'",
  amp: "&",
};

function decodeXmlEntities(input: string): string {
  let out = input.replace(/<!\[CDATA\[|\]\]>/g, "");
  for (let pass = 0; pass < 2; pass++) {
    out = out
      .replace(/&#x([0-9a-f]+);?/gi, (_m, hex: string) => {
        const cp = Number.parseInt(hex, 16);
        return Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : "";
      })
      .replace(/&#(\d+);?/g, (_m, dec: string) => {
        const cp = Number.parseInt(dec, 10);
        return Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : "";
      })
      .replace(/&([a-z]+);/gi, (m, name: string) => NAMED_ENTITIES[name.toLowerCase()] ?? m);
  }
  return out;
}

const SVG_DANGEROUS_TAG_RE =
  /<\/?\s*(?:[a-z0-9_-]+:)?(?:script|foreignobject|iframe|frame|frameset|object|embed|applet|audio|video|canvas|meta|base|link|form|input|button|textarea|select|isindex|set|handler|listener)\b/i;
const SVG_SMIL_DANGEROUS_ATTR_RE =
  /\battributename\s*=\s*["']?\s*(?:[a-z0-9_-]+:)?(?:href|on[a-z]+)\b/i;
const SVG_EVENT_HANDLER_RE = /(?:^|[\s"'/<])on[a-z]{2,}\s*=/i;
const SVG_CSS_IMPORT_RE = /@import\b/i;
const SVG_HREF_OR_SRC_RE =
  /(?:^|[\s"'/<])(?:[a-z0-9_-]+:)?(?:href|src)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/gi;
const SVG_CSS_URL_RE = /\burl\s*\(\s*(?:"([^"]*)"|'([^']*)'|([^)]*))\s*\)/gi;
const SVG_FRAGMENT_ONLY_RE = /^#[A-Za-z0-9_.:-]+$/;
const SVG_SAFE_DATA_IMG_RE = /^data:image\/(?:png|jpeg|webp|gif);base64,[A-Za-z0-9+/=\s]+$/i;
const SVG_DANGEROUS_SCHEME_RE = /(?:javascript|vbscript)\s*:|data\s*:\s*(?:text\/|image\/svg)/i;

function isSafeSvgRef(rawVal: string): boolean {
  const decoded = decodeXmlEntities(rawVal).replace(/[\u0000-\u0020\u007f\u200b-\u200f\ufeff]+/g, "").trim();
  if (!decoded) return false;
  if (SVG_FRAGMENT_ONLY_RE.test(decoded)) return true;
  const trimmed = decodeXmlEntities(rawVal).replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f\u200b-\u200f\ufeff]/g, "").trim();
  return SVG_SAFE_DATA_IMG_RE.test(trimmed);
}

/** Fail-closed 4-layer static security audit for local SVG files (<= 1 MiB). */
export function validateSafeSvg(buf: Buffer): boolean {
  // Layer 1: strict UTF-8 & no NUL or disallowed control bytes
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(buf);
  } catch {
    return false;
  }
  if (!text || /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/.test(text)) return false;

  // Layer 2: root <svg> structure, no DOCTYPE/ENTITY, no extra processing instructions (e.g. xml-stylesheet)
  if (/<!DOCTYPE\b/i.test(text) || /<!ENTITY\b/i.test(text)) return false;

  let body = text.replace(/^\uFEFF/, "").trimStart();
  const xmlDecl = /^<\?xml\b[^?]*\?>/i.exec(body);
  if (xmlDecl) body = body.slice(xmlDecl[0].length);
  while (true) {
    const trimmed = body.trimStart();
    if (trimmed.startsWith("<!--")) {
      const end = trimmed.indexOf("-->");
      if (end < 0) return false;
      body = trimmed.slice(end + 3);
      continue;
    }
    body = trimmed;
    break;
  }

  if (!/^<svg(?=[\s/>])/i.test(body)) return false;
  if (/<\?/.test(body)) return false; // forbids <?xml-stylesheet ...?> or any other PI

  let tailStripped = body.trimEnd();
  while (tailStripped.endsWith("-->")) {
    const start = tailStripped.lastIndexOf("<!--");
    if (start < 0) return false;
    tailStripped = tailStripped.slice(0, start).trimEnd();
  }
  const hasClosingSvg = /<\/svg\s*>$/i.test(tailStripped);
  const isSelfClosingRoot = /^<svg\b[^>]*\/>$/i.test(tailStripped);
  if (!hasClosingSvg && !isSelfClosingRoot) return false;

  // Layer 3 & 4: dual-track scan (raw + entity-decoded) for tags, event handlers, and external URLs
  const decoded = decodeXmlEntities(body);
  const compactDecoded = decoded.replace(/[\u0000-\u001f\u007f\u200b-\u200f\ufeff]+/g, "");

  for (const sample of [body, decoded]) {
    if (SVG_DANGEROUS_TAG_RE.test(sample)) return false;
    if (SVG_SMIL_DANGEROUS_ATTR_RE.test(sample)) return false;
    if (SVG_EVENT_HANDLER_RE.test(sample)) return false;
    if (SVG_CSS_IMPORT_RE.test(sample)) return false;

    SVG_HREF_OR_SRC_RE.lastIndex = 0;
    for (let m; (m = SVG_HREF_OR_SRC_RE.exec(sample)); ) {
      const val = m[1] ?? m[2] ?? m[3] ?? "";
      if (!isSafeSvgRef(val)) return false;
    }

    SVG_CSS_URL_RE.lastIndex = 0;
    for (let m; (m = SVG_CSS_URL_RE.exec(sample)); ) {
      const val = m[1] ?? m[2] ?? m[3] ?? "";
      if (!isSafeSvgRef(val)) return false;
    }
  }

  if (SVG_DANGEROUS_SCHEME_RE.test(compactDecoded)) return false;

  return true;
}

/** Shared with local-file.ts: `what` only changes the wording of the refusals. */
export function verifyCaller(d: Pick<LocalImageDeps, "db" | "strictDevices">, caller: Caller, what = "本地图片"): Out | null {
  if (caller.role !== "client" || !caller.device_id) {
    return bad(`无权访问${what}`, 403);
  }
  if (caller.device_id === "cli") return null;

  const dev = d.db.one<{ role: string; removed_at: number | null }>(
    "SELECT role, removed_at FROM devices WHERE id = ?",
    caller.device_id,
  );
  if (dev) {
    if (dev.removed_at !== null || dev.role !== "client") {
      return bad(`设备无权访问${what}`, 403);
    }
    return null;
  }
  if (d.strictDevices === true || d.db.one<{ ok: number }>("SELECT 1 AS ok FROM devices LIMIT 1") !== undefined) {
    return bad(`未配对设备无权访问${what}`, 403);
  }
  return null;
}

export function serveLocalImage(d: LocalImageDeps, req: Req, caller: Caller): Out {
  // Step 1: Role & live paired device verification
  const authErr = verifyCaller(d, caller);
  if (authErr) return authErr;

  // Step 2: Query schema, raw path lexical check & image extension allowlist
  const parsed = LocalImageQuery.safeParse(req.query ?? {});
  if (!parsed.success) return bad("图片查询参数无效", 400);
  const q = parsed.data;
  const rawPath = q.path;
  if (/[\u0000-\u001f\u007f]/.test(rawPath)) return bad("图片路径包含非法字符", 400);
  if (rawPath.startsWith("//") || rawPath.startsWith("\\\\") || !isAbsolute(rawPath)) {
    return bad("仅支持本机绝对路径", 400);
  }

  const rawExt = extname(rawPath).toLowerCase();
  if (!EXT_TO_MIME[rawExt]) {
    return bad("不支持的文件类型", 403);
  }

  // Step 3: Lexical allowed-root & sensitive-path pre-check (403 before touching filesystem)
  const policy = buildPolicyRoots(d);
  const lexical = resolve(rawPath);
  if (!isPathAllowed(lexical, policy)) {
    return bad("该路径受安全策略保护", 403);
  }

  // Step 4: Symlink resolution & full re-check of extension, allowed roots, and blocklist
  let realPath: string;
  try {
    realPath = realpathSync.native(lexical);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT" || code === "ENOTDIR") return bad("未找到该本地图片文件", 404);
    return bad("无法访问该本地图片文件", 403);
  }

  const realExt = extname(realPath).toLowerCase();
  const expectedMime = EXT_TO_MIME[realExt];
  if (!expectedMime) return bad("目标文件不是允许的图片类型", 403);
  if (!isPathAllowed(realPath, policy)) return bad("目标路径受安全策略保护", 403);

  // Step 5: Regular-file check + O_NOFOLLOW|O_NONBLOCK open + dev/ino TOCTOU verification + size caps
  let lst;
  try {
    lst = lstatSync(realPath);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT" || code === "ENOTDIR") return bad("未找到该本地图片文件", 404);
    return bad("无法读取目标文件信息", 403);
  }
  if (!lst.isFile()) return bad("目标不是普通文件", 403);

  const openFlags =
    constants.O_RDONLY |
    (constants.O_NOFOLLOW ?? 0) |
    (constants.O_NONBLOCK ?? 0);

  let fd: number;
  try {
    fd = openSync(realPath, openFlags);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT" || code === "ENOTDIR") return bad("未找到该本地图片文件", 404);
    return bad("无法打开该本地图片文件", 403);
  }

  try {
    const st = fstatSync(fd);
    if (!st.isFile() || st.dev !== lst.dev || st.ino !== lst.ino) {
      return bad("文件状态校验未通过", 403);
    }
    if (st.size === 0) return bad("空文件不是有效图片", 403);
    if (expectedMime === "image/svg+xml" && st.size > LOCAL_SVG_MAX_BYTES) {
      return bad("SVG 图片超过 1 MB 上限", 413);
    }
    if (st.size > LOCAL_IMAGE_MAX_BYTES) {
      return bad("图片超过 10 MB 上限", 413);
    }

    // Step 6: Magic bytes verification / fail-closed SVG static audit
    let svgFullBuf: Buffer | null = null;
    if (expectedMime === "image/svg+xml") {
      svgFullBuf = readExact(fd, st.size, 0);
      if (svgFullBuf.length !== st.size || !validateSafeSvg(svgFullBuf)) {
        return bad("SVG 未通过安全校验", 403);
      }
    } else {
      const headLen = Math.min(st.size, 32);
      const headBuf = readExact(fd, headLen, 0);
      const detected = detectRasterMime(headBuf);
      if (!detected || detected !== expectedMime) {
        return bad("文件内容与图片格式不匹配", 403);
      }
    }

    // Step 7: Weak etag consistency & BLOB_CHUNK chunked read
    const etag = `W/"${st.size}-${Math.trunc(st.mtimeMs)}"`;
    if (q.if_match && q.if_match !== etag) {
      return bad("图片读取中途发生变化，请重试", 409);
    }

    const offset = Number(q.offset ?? 0);
    if (!Number.isSafeInteger(offset) || offset < 0 || offset > st.size) {
      return bad("分片偏移越界", 400);
    }
    const reqLen = q.len === undefined ? BLOB_CHUNK : Number(q.len);
    if (!Number.isSafeInteger(reqLen) || reqLen < 0) {
      return bad("分片长度无效", 400);
    }
    const len = Math.min(reqLen, BLOB_CHUNK, st.size - offset);

    let chunkBuf: Buffer;
    if (len === 0) {
      chunkBuf = Buffer.alloc(0);
    } else if (svgFullBuf) {
      chunkBuf = svgFullBuf.subarray(offset, offset + len);
    } else {
      chunkBuf = readExact(fd, len, offset);
    }

    const end = offset + chunkBuf.length;
    const body: LocalImageRes = {
      data_b64: chunkBuf.toString("base64"),
      mime: expectedMime,
      total: st.size,
      next_offset: end < st.size ? end : null,
      etag,
    };
    return { status: 200, body };
  } finally {
    closeSync(fd);
  }
}

export function localImageRoutes(d: LocalImageDeps): LocalImageRoute[] {
  return [
    { method: "GET", path: "/api/v1/local-image", fn: (req, caller) => serveLocalImage(d, req, caller) },
  ];
}
