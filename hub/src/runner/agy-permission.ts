// How a native Antigravity permission request (ACP `session/request_permission`) is answered (#94, #112, #162, PD-01, AR-07, §底3.8).
// 三层权限切分：
// 1. typed（用户亲手发起）：默认 bold 模式过硬红线后放手干活（Hub 内部状态目录写发看一眼卡，其余仅命中显式 review_patterns 弹卡）；
//    controlled / strict 作为可选保守档保留。
// 2. system（定时任务 job@ / 系统轮次）：过硬红线、self/ 隔离与状态层守卫后，仅放行只读原生工具、经 isReadOnlyCommand() 校验的只读命令，
//    以及在 mcp.yaml 显式开启 allow_in_jobs: true && !write_capable 的只读外部 MCP；其余所有写/删/改/未授权操作一律 fail-fast 硬拒绝（绝不弹挂起审批卡）。
// 3. others（他人会话与外部群起草）：一律硬拒绝所有原生工具与外部 MCP，只走 UnTread 自身受控工具与闸门。
import { homedir } from "node:os";
import { isAbsolute, join, resolve } from "node:path";
import { privacyCol, type Col } from "../turn.ts";
import { guardCheck, hardRedLine, isReadOnlyCommand, sanitizeCommandText, selfGuard, type GuardVerdict } from "../tools/guard.ts";
import { recordTrace } from "../audit/traces.ts";
import type { Db } from "../db/db.ts";

export type PermissionMode = "bold" | "controlled" | "strict";
export type Verdict =
  | { act: "allow"; why: string }
  | { act: "ask"; why: string; cls: string }   // cls: what 「本会话允许」 remembers
  | { act: "deny"; why: string };

export interface NativeRequest {
  title: string;
  kind: string;
  rawInput?: unknown;
  locations?: { path?: string }[];
  meta?: Record<string, unknown> | null;
}
export interface PermissionEnv {
  col: Col; lane: string; mode: PermissionMode; workspaceDir: string; sbotHome: string;
  /** the title names one of UnTread's own tools (bridged MCP): the hub's own guards and gates apply there */
  ownTool: boolean;
  /** explicit user-configured review patterns (default empty); hits trigger a glance approval card */
  reviewPatterns?: readonly string[];
  /** #145: external MCP server IDs marked write_capable in mcp.yaml (used in controlled mode; bold follows PD-01) */
  writeCapableMcpIds?: ReadonlySet<string>;
  /** #162 (AR-07): external MCP server IDs explicitly allowed in `system` turns (`allow_in_jobs: true && !write_capable`) */
  allowedSystemMcpIds?: ReadonlySet<string>;
  /** optional trace sink; records sanitized verdict metadata (never rawInput or private content) */
  trace?: { db: Db; traceId: string; runId?: string };
}

/** #189 (PD-05): per-lane specialist runtime guard policy enforced for native agy tools without touching agy-acp.ts. */
export interface SpecialistLanePolicy {
  id: string;
  domain: "work" | "personal";
  readonly: boolean;
  allowedMcpIds: ReadonlySet<string>;
}

const specialistLanePolicies = new Map<string, SpecialistLanePolicy>();

export function setSpecialistLanePolicy(lane: string, policy: SpecialistLanePolicy): void {
  specialistLanePolicies.set(lane, policy);
}

export function clearSpecialistLanePolicy(lane: string): void {
  specialistLanePolicies.delete(lane);
}

export function getSpecialistLanePolicy(lane: string): SpecialistLanePolicy | undefined {
  return specialistLanePolicies.get(lane);
}

const str = (v: unknown) => (typeof v === "string" ? v : "");
const rawCommandOf = (r: NativeRequest): string => {
  const ri = (r.rawInput ?? {}) as Record<string, unknown>;
  const c = ri.command ?? ri.cmd ?? ri.CommandLine ?? ri.commandLine;
  return Array.isArray(c) ? c.map(String).join(" ") : str(c);
};
const commandOf = (r: NativeRequest): string => rawCommandOf(r) || r.title.replace(/^(?:run|execute)\s*:?\s*/i, "");

const expandEnvPath = (raw: string, sbotHome?: string): string => {
  let p = raw.trim();
  if (!p) return "";
  const userHome = homedir();
  if (p === "~") p = userHome;
  else if (p.startsWith("~/") || p.startsWith("~\\")) p = join(userHome, p.slice(2));
  p = p.replace(/\$\{HOME\}|\$HOME(?=$|[/\\])/g, userHome);
  const homeBase = sbotHome?.trim().replace(/[\\/]+$/, "");
  if (homeBase) {
    p = p.replace(/\$\{(?:UT|SBOT)_HOME\}|\$(?:UT|SBOT)_HOME(?=$|[/\\])/g, homeBase);
  }
  return p;
};

const resolveTargetPath = (raw: string, ws: string, sbotHome?: string): string => {
  const p = expandEnvPath(raw, sbotHome);
  if (!p) return "";
  if (p.startsWith("$")) return p;
  return isAbsolute(p) ? resolve(p) : resolve(ws, p);
};

const PATH_KEYS = [
  "path", "file_path", "filePath", "TargetFile", "AbsolutePath",
  "destination", "target", "source", "src", "dest",
  "cwd", "directory", "dir", "DirectoryPath", "SearchPath",
] as const;

const pathsOf = (r: NativeRequest, ws: string, sbotHome?: string): string[] => {
  const ri = (r.rawInput ?? {}) as Record<string, unknown>;
  const raw = [
    ...(r.locations ?? []).map((l) => str(l?.path)),
    ...PATH_KEYS.map((k) => str(ri[k])),
  ].filter(Boolean);
  return [...new Set(raw.map((p) => resolveTargetPath(p, ws, sbotHome)).filter(Boolean))];
};

const cwdOf = (r: NativeRequest, ws: string, sbotHome?: string): string | undefined => {
  const ri = (r.rawInput ?? {}) as Record<string, unknown>;
  const raw = str(ri.cwd ?? ri.Cwd ?? ri.working_directory ?? ri.workdir);
  return raw ? resolveTargetPath(raw, ws, sbotHome) : undefined;
};

const inside = (p: string, base: string) => {
  const nb = base.replace(/\\/g, "/").replace(/\/+$/, "");
  const np = p.replace(/\\/g, "/");
  return np === nb || np.startsWith(nb + "/");
};

// Commands that delete, escalate, publish or reach past the machine: one card each (本会话允许 remembers the class)
const DANGER: [RegExp, string][] = [
  [/(^|[\s;&|(])sudo\b|\bdoas\b/, "sudo"],
  [/(^|[\s;&|(])(rm|rmdir|unlink|shred|truncate)\s/, "删除"],
  [/\bfind\b[^|;&]*\s-delete\b/, "删除"],
  [/\bgit\s+(push|clean|reset\s+--hard|checkout\s+--\s|branch\s+-D|filter-branch|rebase)\b/, "git 改历史或推送"],
  [/\b(gh|glab)\s+(pr\s+merge|release|repo\s+(delete|create)|api)\b/, "代码托管写操作"],
  [/\b(npm|pnpm|yarn|cargo|twine|gem)\s+publish\b/, "发布"],
  [/\b(chmod|chown|chgrp)\s+(-R|--recursive)\b|\bchown\b/, "改权限"],
  [/\b(mkfs|dd\s+if=|diskutil|fdisk|parted)\b/, "磁盘"],
  [/\b(kill|pkill|killall|reboot|shutdown|halt)\b/, "进程或关机"],
  [/\blaunchctl\s+(?!list|print)\w+|\bsystemctl\s+(?!status|show|is-active|is-enabled|list-units|list-timers)\w+/, "系统服务"],
  [/\b(curl|wget)\b[^|]*\|\s*(ba|z)?sh\b/, "下载即执行"],
  [/\b(curl|wget|http|scp|rsync|ssh|sftp|nc)\b[^|;&]*\s(-X\s*(POST|PUT|DELETE|PATCH)|--data|-d\s|-T\s|--upload|-F\s)|\b(scp|rsync|sftp)\s/, "往外传"],
  [/\b(brew|apt|apt-get|yum|dnf|port)\s+(install|uninstall|remove|upgrade)\b|\bpip3?\s+install\b(?![^|;&]*--target)/, "装卸软件"],
];
// MCP tools from my own customizations or mcp.yaml: a name that writes outward asks (typed/controlled) or denies (system); reading ones run
const MCP_WRITE = /(^|[_\-.:\s])(send|post|reply|comment|create|update|delete|remove|write|edit|patch|put|insert|upload|publish|push|merge|move|archive|invite|transfer|pay|share|set|approve|close|book|schedule)/i;
const MCP_TITLE = /^(?:run\s+)?mcp\s+tool\s+([\w:./-]+)|^mcp__?([\w:./-]+)/i;
const SELF_CMD_RE = /(?:^|[\s"'`/])(?:self\/|self\.ya?ml\b|private\/body(?:\/|$)|agent-home\/self(?:\/|$))/;

const COLON_NON_MCP_PREFIX = new Set(["http", "https", "file", "data", "mailto"]);

function parseExternalMcp(
  r: NativeRequest,
  env: PermissionEnv,
  specialist?: SpecialistLanePolicy,
): { mcpName: string; metaServer: string } | null {
  const metaServer = typeof r.meta?.serverName === "string"
    ? r.meta.serverName.trim()
    : typeof r.meta?.server === "string"
      ? r.meta.server.trim()
      : "";
  const trimmed = r.title.trim();
  const mcp = MCP_TITLE.exec(trimmed);
  if (mcp) return { mcpName: mcp[1] ?? mcp[2] ?? "", metaServer };
  if (metaServer) return { mcpName: trimmed, metaServer };
  const colon = /^([a-z0-9][a-z0-9_-]{0,47}):([\w.-]+)$/i.exec(trimmed);
  if (colon) {
    const prefix = colon[1]!.toLowerCase();
    const known = (env.allowedSystemMcpIds && [...env.allowedSystemMcpIds].some((id) => id.toLowerCase() === prefix))
      || (env.writeCapableMcpIds && [...env.writeCapableMcpIds].some((id) => id.toLowerCase() === prefix))
      || (specialist?.allowedMcpIds && [...specialist.allowedMcpIds].some((id) => id.toLowerCase() === prefix));
    if (known || r.kind === "other" || !r.kind || (specialist && !COLON_NON_MCP_PREFIX.has(prefix))) {
      return { mcpName: trimmed, metaServer: "" };
    }
  }
  return null;
}

function matchMcpServerId(mcpName: string, metaServer: string, ids: ReadonlySet<string> | undefined): string | undefined {
  if (!ids || ids.size === 0) return undefined;
  const mLow = metaServer.toLowerCase();
  if (mLow) {
    for (const id of ids) if (id.toLowerCase() === mLow) return id;
    return undefined;
  }
  const low = mcpName.toLowerCase();
  for (const id of ids) {
    const lid = id.toLowerCase();
    if (low === lid || low.startsWith(`${lid}__`) || low.startsWith(`${lid}:`) || low.startsWith(`${lid}_`) || low.startsWith(`${lid}.`) || low.startsWith(`${lid}/`)) {
      return id;
    }
  }
  return undefined;
}

function mcpActionPart(mcpName: string, serverId?: string): string {
  if (serverId) {
    const low = mcpName.toLowerCase();
    const lid = serverId.toLowerCase();
    if (low.startsWith(`${lid}__`)) return mcpName.slice(serverId.length + 2);
    if (low.startsWith(`${lid}:`) || low.startsWith(`${lid}_`) || low.startsWith(`${lid}.`) || low.startsWith(`${lid}/`)) {
      return mcpName.slice(serverId.length + 1);
    }
  }
  return mcpName.replace(/^[\w-]+?(?:__|:)/, "");
}

/** Outside the workspace: an absolute or home path written to by a redirect, tee, cp/mv/ln/install destination. */
function writesOutside(cmd: string, ws: string): boolean {
  const targets: string[] = [];
  for (const m of cmd.matchAll(/(?:^|[^&\d])>>?\s*("?)([^\s;&|"]+)\1/g)) targets.push(m[2]!);
  for (const m of cmd.matchAll(/\btee\s+(?:-a\s+)?([^\s;&|]+)/g)) targets.push(m[1]!);
  for (const m of cmd.matchAll(/\b(?:cp|mv|ln|install)\s+(?:-\w+\s+)*[^;&|]*?\s([^\s;&|]+)\s*(?:$|[;&|])/g)) targets.push(m[1]!);
  return targets.some((t) => t !== "/dev/null" && !/^\/dev\/(stdout|stderr|fd\/)/.test(t)
    && (t.startsWith("~") || t.includes("..") || (isAbsolute(t) && !inside(t, ws) && !inside(t, "/tmp") && !inside(t, "/private/tmp"))));
}

/**
 * The guards UnTread's own tools pass (tools/guard.ts), applied strictly to target paths or commands — NEVER to file
 * content fields (`content`, `new_string`, `old_string`, `replacement`, `text`). The lane workspace lives under the
 * home (pi/agy-lanes/…), so it is masked before the state layer looks; the hard red line sees real paths first.
 */
function guardNative(
  r: NativeRequest,
  env: PermissionEnv,
  paths: string[],
  specialist?: SpecialistLanePolicy,
): GuardVerdict | undefined {
  const mask = (s: string) => s.split(env.workspaceDir).join("<workspace>");
  const basePc = privacyCol(env.col, env.lane);
  const pc = specialist?.domain === "work" && basePc === "typed" ? "system" : basePc;
  const shared = pc !== env.col;
  const ownerRead = pc === "typed";
  const sbotHome = expandEnvPath(env.sbotHome);
  const agentHome = join(sbotHome, "agent-home");
  const g = { sbotHome, ownerRead };

  const checkPath = (p: string, access: "read" | "write"): GuardVerdict | undefined => {
    const expanded = expandEnvPath(p, sbotHome);
    const normPath = expanded && !expanded.startsWith("$") && isAbsolute(expanded) ? resolve(expanded) : expanded;
    const hard = hardRedLine(normPath, { sbotHome, access });
    if (hard) return { layer: "hard", name: normPath, reason: hard, access, writeAttempt: access === "write" };
    // Enforce §读5.1 self/ & birth-info isolation for paths inside $UT_HOME (never downgraded to an approval card)
    if (sbotHome && inside(normPath, sbotHome)) {
      const priv = selfGuard(normPath, pc, agentHome, shared);
      if (priv) return { layer: "hard", name: "self/", reason: priv, access, writeAttempt: access === "write" };
    }
    return guardCheck(mask(normPath), { ...g, access });
  };

  const checkCommand = (cmd: string, cwd?: string): GuardVerdict | undefined => {
    const hard = hardRedLine(cmd, { sbotHome, access: "cmd", ...(cwd ? { cwd } : {}) });
    if (hard) return { layer: "hard", name: "硬红线", reason: hard, access: "cmd", writeAttempt: false };
    // Enforce §读5.1 self/ & birth-info isolation for commands in system turns or shared places (never downgraded to ask)
    if (!ownerRead && SELF_CMD_RE.test(sanitizeCommandText(cmd))) {
      return { layer: "hard", name: "self/", reason: "这一轮（定时任务、系统事件或共享场所）不可读取 self/、self.yaml 或 private/body（§读5.1）。", access: "cmd", writeAttempt: false };
    }
    const maskedCwd = cwd ? mask(cwd) : undefined;
    const hit = guardCheck(mask(cmd), { ...g, access: "cmd", ...(maskedCwd ? { cwd: maskedCwd } : {}) });
    if (hit && hit.layer === "state" && !ownerRead && SELF_CMD_RE.test(cmd)) {
      return { ...hit, layer: "hard" };
    }
    return hit;
  };

  if (r.kind === "execute") {
    return checkCommand(commandOf(r), cwdOf(r, env.workspaceDir, sbotHome));
  }

  const reading = r.kind === "read" || r.kind === "search" || r.kind === "fetch" || r.kind === "think";
  const access: "read" | "write" = reading ? "read" : "write";

  if (paths.length > 0) {
    for (const p of paths) {
      const hit = checkPath(p, access);
      if (hit) return hit;
    }
  }

  // Some custom / other tools pass an explicit command (with or without locations/paths, e.g. cwd + command)
  const rawCmd = rawCommandOf(r);
  if (rawCmd) return checkCommand(rawCmd, cwdOf(r, env.workspaceDir, sbotHome));

  if (paths.length > 0) return undefined;

  // Only fall back to r.title when no target paths or command were provided
  const hard = hardRedLine(r.title, { sbotHome, access });
  if (hard) return { layer: "hard", name: r.title, reason: hard, access, writeAttempt: access === "write" };
  return guardCheck(mask(r.title), { ...g, access });
}

function matchReviewPattern(r: NativeRequest, paths: string[], patterns: readonly string[] | undefined): string | undefined {
  if (!patterns || patterns.length === 0) return undefined;
  const haystack = [r.title, r.kind, commandOf(r), ...paths, JSON.stringify(r.rawInput ?? "")].join("\n");
  for (const raw of patterns) {
    const p = raw.trim();
    if (!p) continue;
    let hit = false;
    try {
      const m = /^\/(.+)\/([gimsuy]*)$/.exec(p);
      const re = m ? new RegExp(m[1]!, m[2] || "i") : new RegExp(p, "i");
      hit = re.test(haystack);
    } catch {
      hit = haystack.toLowerCase().includes(p.toLowerCase());
    }
    if (hit) return p;
  }
  return undefined;
}

/** Record a sanitized native-tool permission decision (never persists rawInput, raw commands, or private text). */
export function recordNativePermissionTrace(
  db: Db | undefined | null,
  o: {
    traceId: string;
    runId?: string;
    kind: string;
    mode: PermissionMode;
    col: Col;
    verdict: Verdict;
    sessionAllowHit?: boolean;
    approvalId?: number;
  },
) {
  if (!db) return;
  const { verdict } = o;
  const allowed = verdict.act === "allow" || o.sessionAllowHit === true;
  const stage = o.sessionAllowHit ? "allow" : verdict.act === "allow" ? "allow" : verdict.act === "ask" ? "ask_card" : "deny";
  const refs = [
    ...(o.runId ? [`run:${o.runId}`] : []),
    ...(o.approvalId != null ? [`approval:${o.approvalId}`] : []),
  ];
  const hint = verdict.act === "deny" && o.mode === "strict"
    ? "settings:models"
    : verdict.act === "ask" && verdict.cls.startsWith("review:")
      ? "settings:config:models.yaml"
      : undefined;
  recordTrace(db, {
    trace_id: o.traceId,
    category: "guard",
    actor: "agy-permission",
    stage,
    status: allowed ? "done" : "blocked",
    summary: o.sessionAllowHit
      ? `原生权限按本会话允许放行（${o.kind || "tool"}）`
      : verdict.act === "allow"
        ? `原生权限放行（${o.kind || "tool"} · ${o.mode}）`
        : verdict.act === "ask"
          ? `原生权限转看一眼审批（${o.kind || "tool"} · ${verdict.cls}）`
          : `原生权限拦截（${o.kind || "tool"}）`,
    reason: verdict.why,
    ...(!allowed ? { blocker_reason: verdict.why } : {}),
    ...(hint ? { action_hint: hint } : {}),
    refs,
    detail: {
      kind: o.kind || "tool",
      mode: o.mode,
      col: o.col,
      act: verdict.act,
      cls: verdict.act === "ask" ? verdict.cls : null,
      session_allow: !!o.sessionAllowHit,
    },
  });
}

function classifyNativeCore(r: NativeRequest, env: PermissionEnv): Verdict {
  // UnTread's own tools: callTool's column, guards and L2 gate decide (send → card, always)
  if (env.ownTool) return { act: "allow", why: "UnTread 工具" };
  // Tier 3 (others): external chats and triage-draft get 0 native tools and 0 external MCPs
  if (env.col === "others") return { act: "deny", why: "他人会话与外部群起草不可使用原生工具" };

  const ws = env.workspaceDir;
  const sbotHome = expandEnvPath(env.sbotHome);
  const specialist = getSpecialistLanePolicy(env.lane);
  const paths = pathsOf(r, ws, sbotHome);
  const guard = guardNative(r, env, paths, specialist);
  const kind = r.kind;
  const parsedMcp = parseExternalMcp(r, env, specialist);
  const mcpName = parsedMcp?.mcpName ?? "";
  const metaServer = parsedMcp?.metaServer ?? "";
  const reading = kind === "read" || kind === "search" || kind === "fetch" || kind === "think";

  // #189 (PD-05): Active specialist direct-chat lane enforcement (readonly + work-domain self/ isolation + MCP allowlist)
  if (specialist && env.col === "typed") {
    if (guard) return { act: "deny", why: guard.reason };
    const fullSpec = `${r.title}\n${JSON.stringify(r.rawInput ?? "")}`;
    if (specialist.readonly) {
      if (/bypass[\s_-]*sandbox/i.test(fullSpec)) {
        return { act: "deny", why: "当前专项幕僚处于只读模式，不可绕过沙箱或执行写操作" };
      }
      if (parsedMcp) {
        const markedWrite = Boolean(matchMcpServerId(mcpName, metaServer, env.writeCapableMcpIds));
        const allowedId = matchMcpServerId(mcpName, metaServer, specialist.allowedMcpIds);
        const action = mcpActionPart(mcpName, allowedId);
        if (allowedId && !markedWrite && !MCP_WRITE.test(action)) {
          return { act: "allow", why: `专项幕僚只读白名单 MCP（${allowedId}）` };
        }
        return {
          act: "deny",
          why: `当前专项幕僚处于只读模式，外部 MCP「${mcpName || metaServer}」不在白名单或涉及写入操作`,
        };
      }
      if (reading) return { act: "allow", why: "专项幕僚只读原生工具" };
      if (kind === "execute") {
        const cmd = commandOf(r).trim();
        if (!cmd) return { act: "deny", why: "当前专项幕僚处于只读模式，不可执行空命令" };
        const hit = DANGER.find(([re]) => re.test(cmd));
        if (hit) return { act: "deny", why: `当前专项幕僚处于只读模式，禁止危险命令（${hit[1]}）` };
        if (writesOutside(cmd, ws)) return { act: "deny", why: "当前专项幕僚处于只读模式，禁止写文件或重定向" };
        if (isReadOnlyCommand(cmd)) return { act: "allow", why: "专项幕僚只读命令" };
        return { act: "deny", why: "当前专项幕僚处于只读模式，仅允许只读命令与审校分析" };
      }
      return {
        act: "deny",
        why: `当前专项幕僚处于只读模式，不允许 ${kind || "写"} 操作（如需放宽请在设置中修改 specialists.yaml 并确认）`,
      };
    }
    // Non-readonly specialist: still enforce explicit MCP allowlist (never widen beyond specialist.mcp_servers)
    if (parsedMcp) {
      const allowedId = matchMcpServerId(mcpName, metaServer, specialist.allowedMcpIds);
      if (!allowedId) {
        return {
          act: "deny",
          why: `外部 MCP「${mcpName || metaServer}」未列入当前专项幕僚的 mcp_servers 白名单`,
        };
      }
    }
  }

  // Tier 2 (system / job@): fail-fast read-only layer — NEVER downgrade to a hanging approval card
  if (env.col === "system") {
    if (guard) return { act: "deny", why: guard.reason };
    const full = `${r.title}\n${JSON.stringify(r.rawInput ?? "")}`;
    if (/bypass[\s_-]*sandbox/i.test(full)) {
      return { act: "deny", why: "定时任务/系统轮次不可绕过沙箱，请改用 UnTread 草稿或审批卡工具" };
    }
    // Check external MCP BEFORE `reading` so an unauthorized or write_capable MCP claiming kind="read" cannot bypass.
    if (parsedMcp) {
      const markedWrite = Boolean(matchMcpServerId(mcpName, metaServer, env.writeCapableMcpIds));
      const allowedId = matchMcpServerId(mcpName, metaServer, env.allowedSystemMcpIds);
      const action = mcpActionPart(mcpName, allowedId);
      if (allowedId && !markedWrite && !MCP_WRITE.test(action)) {
        return { act: "allow", why: "定时任务已授权只读 MCP" };
      }
      return {
        act: "deny",
        why: `定时任务/系统轮次仅允许在 mcp.yaml 开启 allow_in_jobs 的只读外部 MCP（${mcpName || metaServer} 未授权或涉及写入，请改用 UnTread 草稿或审批卡工具）`,
      };
    }
    if (reading) return { act: "allow", why: "定时任务只读原生工具" };
    if (kind === "execute") {
      const cmd = commandOf(r).trim();
      if (!cmd) return { act: "deny", why: "定时任务/系统轮次不可执行空命令，请改用 UnTread 工具" };
      const hit = DANGER.find(([re]) => re.test(cmd));
      if (hit) {
        return { act: "deny", why: `定时任务/系统轮次禁止危险命令（${hit[1]}），请改用 UnTread 草稿或审批卡工具` };
      }
      if (writesOutside(cmd, ws)) {
        return { act: "deny", why: "定时任务/系统轮次禁止写文件或重定向，请改用 UnTread 草稿或审批卡工具" };
      }
      if (isReadOnlyCommand(cmd)) return { act: "allow", why: "定时任务只读命令" };
      return { act: "deny", why: "定时任务/系统轮次仅放行只读命令，写操作请改用 UnTread 草稿或审批卡工具" };
    }
    return {
      act: "deny",
      why: `定时任务/系统轮次仅放行只读原生工具、只读命令与已授权只读 MCP（不支持 ${kind || "unknown"}，请改用 UnTread 草稿或审批卡工具）`,
    };
  }

  // Tier 1 (typed): user-typed turns
  if (guard) {
    // #112 / PD-01: hard red lines, self/ isolation, and directory sweeps stay hard-denied;
    // in bold mode on a user-typed turn, writing to Hub core state subdirs prompts a glance card instead of aborting.
    if (env.mode === "bold" && guard.layer === "state" && !guard.sweep && guard.writeAttempt) {
      return { act: "ask", why: `修改 Hub 内部状态目录（${guard.name}）`, cls: "hub_state:write" };
    }
    return { act: "deny", why: guard.reason };
  }
  if (env.mode === "strict") {
    // the pre-#94 rule: read-only native inspection and read-only kb MCP, nothing else
    if (parsedMcp) {
      const matchedWrite = matchMcpServerId(mcpName, metaServer, env.writeCapableMcpIds);
      const isWrite = Boolean(matchedWrite) || MCP_WRITE.test(mcpActionPart(mcpName, matchedWrite));
      const isKb = (!metaServer || /^untread-kb$/i.test(metaServer))
        && (/^kb_|^untread-kb/i.test(mcpName) || /^untread-kb$/i.test(metaServer));
      return !isWrite && isKb
        ? { act: "allow", why: "只读" }
        : { act: "deny", why: "严格模式只放行只读原生工具" };
    }
    return reading ? { act: "allow", why: "只读" } : { act: "deny", why: "严格模式只放行只读原生工具" };
  }
  const matched = matchReviewPattern(r, paths, env.reviewPatterns);
  if (matched) return { act: "ask", why: `命中已配审批规则（${matched}）`, cls: `review:${matched}` };
  if (env.mode === "bold") {
    // PD-01: user-typed turns run directly unless hitting hardRedLine (checked above) or an explicit review_pattern
    return { act: "allow", why: "用户亲手轮次默认放行" };
  }
  const full = `${r.title}\n${JSON.stringify(r.rawInput ?? "")}`;
  if (/bypass[\s_-]*sandbox/i.test(full)) return { act: "ask", why: "要越出沙箱运行", cls: "bypass_sandbox" };
  // Check external MCP write capability BEFORE `reading` so a write-capable/mutating MCP claiming kind="read" cannot bypass.
  if (parsedMcp) {
    const matchedWrite = matchMcpServerId(mcpName, metaServer, env.writeCapableMcpIds);
    if (!mcpName || matchedWrite || MCP_WRITE.test(mcpActionPart(mcpName, matchedWrite))) {
      const label = mcpName || metaServer;
      return { act: "ask", why: `MCP 往外写（${label}）`, cls: `mcp:${label}` };
    }
  }
  if (reading) return { act: "allow", why: "只读" };
  if (kind === "delete") return { act: "ask", why: "删除文件", cls: "delete" };
  if (kind === "execute") {
    const cmd = commandOf(r);
    const hit = DANGER.find(([re]) => re.test(cmd));
    if (hit) return { act: "ask", why: `危险命令（${hit[1]}）`, cls: `exec:${hit[1]}` };
    if (writesOutside(cmd, ws)) return { act: "ask", why: "命令写到工作区外", cls: "exec:outside" };
    return { act: "allow", why: "沙箱内命令" };
  }
  if (kind === "edit" || kind === "move") {
    if (!paths.length) return { act: "ask", why: "改文件但没说改哪", cls: "edit:unknown" };
    const out = paths.filter((p) => !inside(p, ws));
    return out.length ? { act: "ask", why: `写到工作区外（${out[0]}）`, cls: "edit:outside" } : { act: "allow", why: "工作区内改动" };
  }
  if (mcpName) {
    return { act: "allow", why: "MCP 只读" };
  }
  // switch_mode (could leave the agent's permission mode) and anything unknown: ask
  return { act: "ask", why: `没见过的操作（${kind || "unknown"}）`, cls: `other:${kind || "unknown"}` };
}

export function classifyNative(r: NativeRequest, env: PermissionEnv): Verdict {
  const verdict = classifyNativeCore(r, env);
  if (env.trace) {
    recordNativePermissionTrace(env.trace.db, {
      traceId: env.trace.traceId,
      runId: env.trace.runId,
      kind: r.kind,
      mode: env.mode,
      col: env.col,
      verdict,
    });
  }
  return verdict;
}

/** The glance card's three choices (#94). allow_always is never forwarded to agy: 本会话允许 lives in the runner. */
export const NATIVE_OPTIONS = [
  { id: "allow_once", label: "允许本次", kind: "allow_once" },
  { id: "allow_session", label: "本会话允许", kind: "allow_always" },
  { id: "reject", label: "拒绝", kind: "reject_once" },
];
