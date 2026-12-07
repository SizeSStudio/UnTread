import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, lstatSync, readdirSync } from "node:fs";
import { extname, join } from "node:path";
import { domainDefaultSensitivity } from "../db.ts";
import type { ArtifactKind, SensitivityLevel } from "../types.ts";

export const DECISION_CUE_RE =
  /(决定|拍板|定下来|采用|不用|否决|改成|架构|方案|路线|结论|原则|红线|迁移|切换|权衡|trade.?off|decided|instead of)/i;
export const HANDOFF_RE = /^(Context handoff|\[T3 Code:|Conduct a concise|You are an independent)/i;
export const BINARY_OR_HTML = new Set([".pdf", ".docx", ".xlsx", ".pptx", ".html", ".htm"]);
export const TEXT_EXTS = new Set([".md", ".txt", ".csv"]);
export const DOC_ALL_EXTS = new Set([".md", ".pdf", ".docx", ".xlsx", ".pptx", ".html", ".htm", ".txt"]);

const NON_PERSON_EXACT_RE =
  /^(?:unknown|root|noreply|donotreply|claude|codex|github|bot|assistant|审批|通知|系统|系统管理员|飞书|机器人|助手|助理|管理员|客服|运维|文档助手|云文档|日程|日历助手|邮箱助手|妙搭助手|任务|假勤|qclaw|system|admin)$/i;
const NON_PERSON_PART_RE =
  /(?:机器人|助手|助理|通知|审批|系统|飞书|qclaw|\[bot\]|\bbot\b|noreply|no-reply|donotreply|daemon|webhook|github-actions|dependabot|service\s*account|团队$|小组$|中心$|部门$|项目$|邮箱$|官方$|team$|support$|^ou_[a-f0-9]+$)/i;
export const CN_PAREN_NAME_RE = /^([一-鿿]{2,4})\s*[（(]([A-Za-z0-9._\-\s]{1,24})[)）]$/;
export const EN_PAREN_NAME_RE = /^([A-Za-z][A-Za-z\s.-]{2,32}?)\s*[（(]([一-鿿]{2,4})[)）]$/;

export const DEFAULT_PERSONAL_TOOLING_RE =
  /(?:google\s*one|\bclash\b|\bvpn\b|(?:个人|手机|家庭|会员)套餐|路由器|\bvps\b|订阅规则|代理节点|科学上网|家宽|住宅\s*ip|openwrt|personal\s+resource\s+dashboard|个人设备、服务器)/i;

export const GENERIC_ALIAS_STOP = new Set([
  "ai", "ut", "rea", "agent", "tech", "steel", "site", "docs", "data", "app", "web", "test", "demo", "tools",
  "research", "codex", "methods", "infrastructure", "compliance", "airport", "agentic", "benchmark", "memory",
]);
export const ASCII_ALIAS_RE = /^[a-z0-9_-]+$/i;

export function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

export function compileOptionalRegex(pattern?: string): RegExp | null {
  if (!pattern || !pattern.trim()) return null;
  try {
    return new RegExp(pattern, "i");
  } catch {
    return null;
  }
}

export function matchesAlias(text: string, lowText: string, alias: string, asciiRe: RegExp | null): boolean {
  if (asciiRe) return asciiRe.test(text);
  return lowText.includes(alias);
}

export function isNonPersonName(clean: string): boolean {
  if (clean.length < 2 || clean.length > 40 || /@/.test(clean)) return true;
  return NON_PERSON_EXACT_RE.test(clean) || NON_PERSON_PART_RE.test(clean);
}

export function parsePluginSensitivity(raw: unknown, kind: ArtifactKind, domain: string): SensitivityLevel {
  if (kind === "feishu_dm") return "private_self";
  if (raw === "public_work" || raw === "standard" || raw === "private_self") return raw;
  return domainDefaultSensitivity(domain);
}

export function walkFiles(
  root: string,
  excludeRes: RegExp[],
  maxDepth: number,
  exts: Set<string>,
  excludeTopDirs = new Set<string>(),
  depth = 0,
  out: string[] = [],
): string[] {
  if (!existsSync(root) || depth > maxDepth) return out;
  let entries;
  try {
    entries = readdirSync(root, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const e of entries) {
    if (e.name.startsWith(".")) continue;
    if (depth === 0 && excludeTopDirs.has(e.name)) continue;
    const full = join(root, e.name);
    try {
      if (lstatSync(full).isSymbolicLink()) continue;
    } catch {
      continue;
    }
    const norm = full.replace(/\\/g, "/");
    if (excludeRes.some((re) => re.test(norm))) continue;
    if (e.isDirectory()) {
      if (depth < maxDepth) walkFiles(full, excludeRes, maxDepth, exts, excludeTopDirs, depth + 1, out);
    } else if (e.isFile()) {
      const ext = extname(e.name).toLowerCase();
      if (exts.has(ext)) out.push(full);
    }
  }
  return out;
}

export function sha256Short(text: string): string {
  return createHash("sha256").update(text).digest("hex").slice(0, 24);
}


export function runGit(cwd: string, args: string[]): string {
  try {
    return execFileSync("git", ["-C", cwd, ...args], {
      encoding: "utf8",
      timeout: 4000,
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
  } catch {
    return "";
  }
}
