// Document family normalization (`doc_family_id`), anti-false-merge invariants, and version token extraction.
// Enforces scope/format/directory guards so Q1/Q2, 2025/2026, Part1/Part2, invoices, Downloads subdirs,
// cross-project files, and cross-format exports (.pptx vs .pdf) NEVER falsely collapse into one family.
import { basename, dirname, extname } from "node:path";
import { expandHome } from "../config.ts";
import { sha256Short } from "../ingest/util.ts";
import type { KbConfig } from "../types.ts";

export type FormatGroup = "doc_text" | "deck" | "pdf" | "sheet" | "web" | "other";

export const SINGLETON_KINDS = new Set<string>([
  "session_digest",
  "repo_card",
  "feishu_chat",
  "feishu_dm",
  "feishu_mail",
  "git_pr",
  "git_issue",
  "git_mr",
  "sdlc_item",
  "jira_issue",
]);

export const GENERIC_STEMS = new Set<string>([
  "readme",
  "index",
  "notes",
  "overview",
  "summary",
  "changelog",
  "todo",
  "spec",
  "design",
  "plan",
  "proposal",
  "report",
  "draft",
  "meeting",
  "minutes",
  "config",
  "roadmap",
  "prd",
  "rfc",
  "方案",
  "报告",
  "纪要",
  "说明",
  "文档",
  "总结",
  "需求",
  "原型",
  "架构",
  "测试",
  "评审",
  "报价",
  "预算",
  "合同",
  "清单",
]);

export const PERIODIC_DOC_RE =
  /(?:日报|周报|月报|季报|年报|日志|纪要|会议|复盘|盘点|发票|账单|合同|协议|公告|访谈|面试|体检|故障|daily|weekly|monthly|quarterly|annual|journal|minutes|meeting|standup|log|invoice|receipt|contract|interview|incident|postmortem)/i;

export interface VersionTokens {
  major: number | null;
  minor: number;
  patch: number;
  explicitFinal: 0 | 1;
  finalRev: number;
  isCopy: 0 | 1;
  isDraftName: boolean;
  dateStamp: number | null;
}

export interface NormalizedStemResult {
  normStem: string;
  versionLabel: string;
  tokens: VersionTokens;
}

export interface FamilyMetaInput {
  id: string;
  kind: string;
  category?: string;
  domain: string;
  entityId: string | null;
  mountId: string;
  sensitivity: string;
  uri: string;
  title: string;
}

export interface FamilyMeta {
  docFamilyId: string;
  isSingleton: boolean;
  formatGroup: FormatGroup;
  scopeKey: string;
  contextDir: string;
  normStem: string;
  /** Shared across distinct formatGroups (e.g. .pptx & .pdf) for `same_source_export` relations; null for singletons. */
  exportKey: string | null;
  versionLabel: string;
  versionRankJson: string;
  tokens: VersionTokens;
}

const KNOWN_DOC_EXTS = new Set([
  ".md",
  ".markdown",
  ".txt",
  ".pdf",
  ".docx",
  ".doc",
  ".xlsx",
  ".xls",
  ".pptx",
  ".ppt",
  ".csv",
  ".html",
  ".htm",
  ".json",
  ".jsonl",
]);

const TRAILING_ARCHIVE_OR_VER_DIR_RE = /^(?:_?archive[sd]?|old|bak|backup|history|v\d+(?:\.\d+)*)$/i;
const DATED_SEGMENT_RE = /^\d{4}[-_.]\d{2}(?:[-_.]\d{2})?(?:$|[-_.])/;
const MULTI_PACKAGE_PARENT_RE = /^(?:packages|apps|clients|services|modules|libs|crates|workspaces)$/i;

// (1) Copy suffix: "(1)".."(99)" (never 4-digit years like "(2026)"), or trailing copy/副本/拷贝
const COPY_PAREN_RE = /\s*\(([1-9]\d?)\)$/;
const COPY_WORD_RE = /(?:[\s._-]+|(?<=[\u4e00-\u9fff]))(?:copy|副本|拷贝)(?:[\s._-]*\d{1,2})?$/i;

// (2) & (4) Trailing Explicit Final ONLY (never strips leading words like release_notes / final_review / signed_agreement)
const TRAILING_FINAL_RE =
  /(?:[\s._-]+|(?<=[\u4e00-\u9fff]))(?:final|终版|终稿|定稿|最终版|正式版|发布版|release|signed|approved)(\d{0,2})$/i;

// (3) Semver / vN (supports CJK-adjacent `方案v2`, `架构v1.2`, plus `第N版`)
const SEMVER_RE =
  /(?:^|[\s._-]|(?<=[\u4e00-\u9fff]))(?:v|ver|version)(\d{1,3})(?:\.(\d{1,3}))?(?:\.(\d{1,3}))?(?=$|[\s._-]|[\u4e00-\u9fff])/gi;
const CJK_EDITION_RE = /(?:[\s._-])?第(\d{1,3})版(?=$|[\s._-]|[\u4e00-\u9fff])/;

// Negative guard: protocol names whose digits are part of the protocol identifier, not doc versions (ipv4/ipv6/sigv4/s3v4).
const PROTOCOL_PREFIX_RE = /(?:^|[\s._-])(?:ip|sig|s3)[\s._-]*$/i;

// (5) Draft marker
const DRAFT_MARKER_RE =
  /(?:^|[\s._-]|(?<=[\u4e00-\u9fff]))(?:draft|wip|草稿|初稿|修改中|审阅中|tmp|temp)(?=$|[\s._-]|[\u4e00-\u9fff])/i;

// (6) Daily 8-digit date stamp at strict start or end
const LEADING_DATE_RE = /^((?:19|20)\d{2})([-_.])?(0[1-9]|1[0-2])\2?(0[1-9]|[12]\d|3[01])(?:[\s._-]+|(?=[\u4e00-\u9fff]))/;
const TRAILING_DATE_RE = /(?:[\s._-]+|(?<=[\u4e00-\u9fff]))((?:19|20)\d{2})([-_.])?(0[1-9]|1[0-2])\2?(0[1-9]|[12]\d|3[01])$/;

export function formatGroupForKind(kind: string): FormatGroup {
  switch (kind) {
    case "markdown":
    case "txt":
    case "docx":
    case "feishu_doc":
    case "feishu_wiki":
    case "ai_artifact":
      return "doc_text";
    case "pptx":
      return "deck";
    case "pdf":
      return "pdf";
    case "xlsx":
    case "csv":
      return "sheet";
    case "html":
      return "web";
    default:
      return "other";
  }
}

export function defaultVersionTokens(): VersionTokens {
  return {
    major: null,
    minor: 0,
    patch: 0,
    explicitFinal: 0,
    finalRev: 0,
    isCopy: 0,
    isDraftName: false,
    dateStamp: null,
  };
}

export function parseVersionTokens(raw: string | null | undefined): VersionTokens {
  const def = defaultVersionTokens();
  if (!raw || typeof raw !== "string") return def;
  try {
    const o = JSON.parse(raw) as Partial<VersionTokens>;
    return {
      major: typeof o.major === "number" && Number.isFinite(o.major) ? o.major : null,
      minor: typeof o.minor === "number" && Number.isFinite(o.minor) ? o.minor : 0,
      patch: typeof o.patch === "number" && Number.isFinite(o.patch) ? o.patch : 0,
      explicitFinal: o.explicitFinal === 1 ? 1 : 0,
      finalRev: typeof o.finalRev === "number" && Number.isFinite(o.finalRev) ? o.finalRev : 0,
      isCopy: o.isCopy === 1 ? 1 : 0,
      isDraftName: Boolean(o.isDraftName),
      dateStamp: typeof o.dateStamp === "number" && Number.isFinite(o.dateStamp) ? o.dateStamp : null,
    };
  } catch {
    return def;
  }
}

export function formatVersionLabel(tokens: VersionTokens): string {
  const parts: string[] = [];
  if (tokens.major !== null) {
    let v = `v${tokens.major}`;
    if (tokens.patch > 0) v += `.${tokens.minor}.${tokens.patch}`;
    else if (tokens.minor > 0) v += `.${tokens.minor}`;
    parts.push(v);
  } else if (tokens.dateStamp !== null) {
    const s = String(tokens.dateStamp);
    parts.push(`${s.slice(0, 4)}-${s.slice(4, 6)}-${s.slice(6, 8)}`);
  }
  if (tokens.explicitFinal === 1) {
    parts.push(tokens.finalRev > 0 ? `final${tokens.finalRev}` : "final");
  }
  if (tokens.isDraftName && parts.length === 0) parts.push("draft");
  if (tokens.isCopy === 1 && parts.length === 0) parts.push("copy");
  return parts.join("-");
}

function stripTrailingFinal(cur: string, tokens: VersionTokens): string {
  let out = cur;
  for (let i = 0; i < 2; i++) {
    const m = TRAILING_FINAL_RE.exec(out);
    if (!m) break;
    const candidate = out.slice(0, m.index).trim();
    if (!candidate) break;
    tokens.explicitFinal = 1;
    const rev = m[1] ? Number(m[1]) : 0;
    if (Number.isFinite(rev) && rev > tokens.finalRev) tokens.finalRev = rev;
    out = candidate;
  }
  return out;
}

function stripSemver(cur: string, tokens: VersionTokens): string {
  // First check CJK `第N版`
  const cjk = CJK_EDITION_RE.exec(cur);
  if (cjk) {
    const major = Number(cjk[1]);
    if (Number.isFinite(major)) {
      const candidate = (cur.slice(0, cjk.index) + cur.slice(cjk.index + cjk[0].length)).trim();
      if (candidate) {
        tokens.major = major;
        tokens.minor = 0;
        tokens.patch = 0;
        return candidate;
      }
    }
  }

  // Scan all v/ver/version matches (preferring the last valid match so prefixes stay intact)
  SEMVER_RE.lastIndex = 0;
  let chosen: { index: number; len: number; major: number; minor: number; patch: number } | null = null;
  for (let m: RegExpExecArray | null; (m = SEMVER_RE.exec(cur)) !== null; ) {
    const before = cur.slice(0, m.index);
    const fullMatch = m[0];
    const major = Number(m[1]);
    const minor = m[2] !== undefined ? Number(m[2]) : 0;
    const patch = m[3] !== undefined ? Number(m[3]) : 0;
    if (!Number.isFinite(major)) continue;
    // Reject protocol names like ipv4/ipv6/sigv4/s3v4 (including separated forms ip_v4, sig_v4, s3_v4)
    const proto = PROTOCOL_PREFIX_RE.exec(before);
    if (proto) {
      const pfx = proto[0].replace(/[^a-z0-9]/gi, "").toLowerCase();
      if ((pfx === "ip" && (major === 4 || major === 6)) || ((pfx === "sig" || pfx === "s3") && major === 4)) {
        continue;
      }
    }
    chosen = { index: m.index, len: fullMatch.length, major, minor, patch };
  }

  if (!chosen) return cur;
  const candidate = (cur.slice(0, chosen.index) + cur.slice(chosen.index + chosen.len)).trim();
  if (!candidate) return cur;
  tokens.major = chosen.major;
  tokens.minor = chosen.minor;
  tokens.patch = chosen.patch;
  return candidate;
}

function stripDailyDate(cur: string, tokens: VersionTokens): string {
  const lead = LEADING_DATE_RE.exec(cur);
  if (lead) {
    // Reject mismatched separators like 2026-0401
    const sep = lead[2] ?? "";
    const rawDate = lead[0].slice(0, sep ? 10 : 8);
    const hasValidSep = !sep || (rawDate[4] === sep && rawDate[7] === sep);
    if (hasValidSep) {
      const rest = cur.slice(lead[0].length).replace(/^[\s._-]+/, "").trim();
      if (rest.length >= 2 && !PERIODIC_DOC_RE.test(rest) && !PERIODIC_DOC_RE.test(cur)) {
        tokens.dateStamp = Number(`${lead[1]}${lead[3]}${lead[4]}`);
        return rest;
      }
    }
  }

  const trail = TRAILING_DATE_RE.exec(cur);
  if (trail) {
    const sep = trail[2] ?? "";
    const digitsOnly = `${trail[1]}${trail[3]}${trail[4]}`;
    const rawTail = cur.slice(cur.length - (sep ? 10 : 8));
    const hasValidSep = !sep || (rawTail[4] === sep && rawTail[7] === sep);
    if (hasValidSep) {
      const rest = cur.slice(0, trail.index).replace(/[\s._-]+$/, "").trim();
      if (rest.length >= 2 && !PERIODIC_DOC_RE.test(rest) && !PERIODIC_DOC_RE.test(cur)) {
        tokens.dateStamp = Number(digitsOnly);
        return rest;
      }
    }
  }

  return cur;
}

/**
 * Normalize a raw filename stem (or online doc title) and extract version tokens in the exact 6-step spec order:
 * (1) Copy suffix -> (2) Trailing Explicit Final -> (3) Semver/vN -> (4) Trailing Explicit Final again ->
 * (5) Draft marker -> (6) Daily Date Stamp.
 */
export function normalizeStemAndExtractTokens(rawStem: string): NormalizedStemResult {
  const trimmed = String(rawStem || "").trim();
  const basenameLower = trimmed.toLowerCase().replace(/[\s._-]+/g, "-").replace(/^-|-$/g, "");
  const tokens = defaultVersionTokens();
  let cur = trimmed;

  // (1) Copy suffix (up to 2 passes for chained "(1)" + "_copy")
  for (let i = 0; i < 2; i++) {
    const mParen = COPY_PAREN_RE.exec(cur);
    if (mParen) {
      const next = cur.slice(0, mParen.index).trim();
      if (next) {
        tokens.isCopy = 1;
        cur = next;
        continue;
      }
    }
    const mWord = COPY_WORD_RE.exec(cur);
    if (mWord) {
      const next = cur.slice(0, mWord.index).trim();
      if (next) {
        tokens.isCopy = 1;
        cur = next;
        continue;
      }
    }
    break;
  }

  // (2) Trailing Explicit Final (Pass 1: handles `方案_v2_final`)
  cur = stripTrailingFinal(cur, tokens);

  // (3) Semver / vN / 第N版
  cur = stripSemver(cur, tokens);

  // (4) Trailing Explicit Final again (Pass 2: handles `方案_final_v2` without touching `release_notes`/`final_review`)
  cur = stripTrailingFinal(cur, tokens);

  // (5) Draft marker
  for (let i = 0; i < 2; i++) {
    const mDraft = DRAFT_MARKER_RE.exec(cur);
    if (!mDraft) break;
    tokens.isDraftName = true;
    const next = (cur.slice(0, mDraft.index) + cur.slice(mDraft.index + mDraft[0].length))
      .replace(/^[\s._-]+|[\s._-]+$/g, "")
      .trim();
    if (!next) break;
    cur = next;
  }

  // (6) Daily Date Stamp (YYYYMMDD / YYYY-MM-DD at strict start or end; never on periodic docs)
  cur = stripDailyDate(cur, tokens);

  const normStem =
    cur
      .toLowerCase()
      .replace(/[\s._-]+/g, "-")
      .replace(/^-|-$/g, "") || basenameLower;

  return {
    normStem,
    versionLabel: formatVersionLabel(tokens),
    tokens,
  };
}

function normalizePosix(p: string): string {
  return p.replace(/^file:\/\//i, "").replace(/\\/g, "/").replace(/\/+$/, "");
}

function isRemoteUri(uri: string): boolean {
  return /^(?:https?|feishu|conversation|git|mailto):/i.test(uri);
}

function extractRawStem(input: FamilyMetaInput): string {
  const uri = String(input.uri || "").trim();
  if (uri && !isRemoteUri(uri)) {
    const base = basename(uri.replace(/^file:\/\//i, "").replace(/\\/g, "/"));
    const ext = extname(base).toLowerCase();
    if (ext && KNOWN_DOC_EXTS.has(ext)) {
      return base.slice(0, -ext.length);
    }
    return base;
  }
  const title = String(input.title || "").trim();
  const ext = extname(title).toLowerCase();
  if (ext && KNOWN_DOC_EXTS.has(ext)) {
    return title.slice(0, -ext.length);
  }
  return title || input.id;
}

interface RelDirInfo {
  relDir: string;
  isProjectHub: boolean;
  isProjectHubFlat: boolean;
}

function resolveRelDir(input: FamilyMetaInput, cfg?: KbConfig): RelDirInfo {
  const uri = String(input.uri || "");
  const normUri = normalizePosix(uri);
  const mountId = String(input.mountId || "");

  // Check if mountId corresponds to a configured projectHubMount
  const matchedPh = cfg?.projectHubMounts?.find((ph) => ph.id === mountId);
  const isProjectHub = Boolean(matchedPh);
  const isProjectHubFlat = Boolean(matchedPh?.flatEntityId);

  // 1. If cfg has a matching mount base path, compute exact relative path inside that mount.
  if (cfg && normUri && !isRemoteUri(uri)) {
    const tryRoot = (rootPath: string): string | null => {
      const base = normalizePosix(expandHome(rootPath));
      if (!base) return null;
      if (normUri.startsWith(`${base}/`)) return normUri.slice(base.length + 1);
      return null;
    };
    if (matchedPh) {
      const rel = tryRoot(matchedPh.path);
      if (rel !== null) {
        const d = dirname(rel);
        return { relDir: d === "." ? "" : d, isProjectHub: true, isProjectHubFlat };
      }
    }
    for (const fm of cfg.folderMounts ?? []) {
      if (fm.id !== mountId) continue;
      const rel = tryRoot(fm.path);
      if (rel !== null) {
        const d = dirname(rel);
        return { relDir: d === "." ? "" : d, isProjectHub: false, isProjectHubFlat: false };
      }
    }
    for (const wm of cfg.wikiMounts ?? []) {
      if (wm.id !== mountId) continue;
      const rel = tryRoot(wm.path);
      if (rel !== null) {
        const d = dirname(rel);
        return { relDir: d === "." ? "" : d, isProjectHub: false, isProjectHubFlat: false };
      }
    }
    for (const am of cfg.aiArtifactMounts ?? []) {
      if (am.id !== mountId) continue;
      const rel = tryRoot(am.path);
      if (rel !== null) {
        const d = dirname(rel);
        return { relDir: d === "." ? "" : d, isProjectHub: false, isProjectHubFlat: false };
      }
    }
  }

  // 2. Artifact IDs from mounts/repos encode `<relPath>` right after `art:<mountId>:`
  const idPrefix = `art:${mountId}:`;
  if (mountId && input.id.startsWith(idPrefix)) {
    const relFromId = input.id.slice(idPrefix.length).replace(/\\/g, "/");
    if (relFromId.includes("/")) {
      const d = dirname(relFromId);
      return { relDir: d === "." ? "" : d, isProjectHub, isProjectHubFlat };
    }
    return { relDir: "", isProjectHub, isProjectHubFlat };
  }

  // 3. Fallback for direct local file URIs (e.g. unit tests or Downloads mounts without cfg)
  if (normUri && !isRemoteUri(uri)) {
    const d = dirname(normUri).replace(/^\/+/, "");
    return { relDir: d === "." ? "" : d, isProjectHub, isProjectHubFlat };
  }

  return { relDir: "", isProjectHub, isProjectHubFlat };
}

function stripTrailingArchiveOrVersionDirs(relDir: string): string {
  if (!relDir) return "";
  const segs = relDir.split("/").filter(Boolean);
  while (segs.length > 0 && TRAILING_ARCHIVE_OR_VER_DIR_RE.test(segs[segs.length - 1]!)) {
    segs.pop();
  }
  return segs.join("/").toLowerCase();
}

function computeContextDir(input: FamilyMetaInput, normStem: string, cfg?: KbConfig): string {
  const { relDir: rawRelDir, isProjectHub, isProjectHubFlat } = resolveRelDir(input, cfg);
  const cleanRelDir = stripTrailingArchiveOrVersionDirs(rawRelDir);

  // Rule 1: Unassigned / Downloads / inbox (`entity_id === null`) always keeps full normalized relDir
  if (input.entityId === null) {
    return cleanRelDir;
  }

  // Rule 2: Generic stems or short stems (< 4 chars) always keep full normalized relDir
  // (For non-flat projectHubMounts, strip the leading dated work-package folder so dated packages of the same
  // project still fold while distinct subdirs like `submod1/需求.docx` vs `submod2/需求.docx` stay separate.)
  if (GENERIC_STEMS.has(normStem) || normStem.length < 4) {
    if (isProjectHub && !isProjectHubFlat && cleanRelDir) {
      const segs = cleanRelDir.split("/").filter(Boolean);
      const inner = segs.slice(1).filter((s) => !DATED_SEGMENT_RE.test(s) && !TRAILING_ARCHIVE_OR_VER_DIR_RE.test(s));
      return inner.join("/");
    }
    return cleanRelDir;
  }

  // Rule 3: ProjectHub mounts with distinct non-dated/non-archive subdirectories
  if (isProjectHub && cleanRelDir) {
    const segs = cleanRelDir.split("/").filter(Boolean);
    const relevant = isProjectHubFlat ? segs : segs.slice(1);
    const nonDated = relevant.filter((s) => !DATED_SEGMENT_RE.test(s) && !TRAILING_ARCHIVE_OR_VER_DIR_RE.test(s));
    if (nonDated.length > 0) return nonDated.join("/");
    return "";
  }

  // Rule 4: Multi-package repos (`repo_doc`/`wiki_note`) keep top-level package dir; flat mount root uses ""
  if ((input.category === "repo_doc" || input.category === "wiki_note") && cleanRelDir) {
    const segs = cleanRelDir.split("/").filter(Boolean);
    if (segs.length >= 2 && MULTI_PACKAGE_PARENT_RE.test(segs[0]!)) {
      return `${segs[0]}/${segs[1]}`;
    }
    return segs[0] ?? "";
  }

  return "";
}

/**
 * Compute full family metadata (`doc_family_id`, `exportKey`, `version_rank`, `version_label`) for an artifact.
 */
export function computeFamilyMeta(input: FamilyMetaInput, cfg?: KbConfig): FamilyMeta {
  const formatGroup = formatGroupForKind(input.kind);
  const scopeKey = `${input.domain}|${input.entityId ?? input.mountId}|${input.sensitivity}`;

  if (SINGLETON_KINDS.has(input.kind)) {
    const tokens = defaultVersionTokens();
    return {
      docFamilyId: `fam:single:${sha256Short(input.id)}`,
      isSingleton: true,
      formatGroup,
      scopeKey,
      contextDir: "",
      normStem: input.id,
      exportKey: null,
      versionLabel: "",
      versionRankJson: JSON.stringify(tokens),
      tokens,
    };
  }

  const rawStem = extractRawStem(input);
  const { normStem, versionLabel, tokens } = normalizeStemAndExtractTokens(rawStem);
  const contextDir = computeContextDir(input, normStem, cfg);
  const docFamilyId = `fam:${sha256Short(`${scopeKey}|${formatGroup}|${contextDir}|${normStem}`)}`;
  const exportKey = sha256Short(`${scopeKey}|${contextDir}|${normStem}`);

  return {
    docFamilyId,
    isSingleton: false,
    formatGroup,
    scopeKey,
    contextDir,
    normStem,
    exportKey,
    versionLabel,
    versionRankJson: JSON.stringify(tokens),
    tokens,
  };
}
