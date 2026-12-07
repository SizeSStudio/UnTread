// Deterministic reality architecture scanner for UnTread.
// Scans the actual codebase (no dream blueprints), runs import-check, overlays curated arch-notes.json,
// and emits arch-reality.json + self-contained single-file arch.html into --living-dir.
// Usage: node scripts/arch-scan.ts [--code-dir <repo>] [--living-dir <dir>]

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative, resolve, sep } from "node:path";
import { checkTree, specifiers } from "./import-check.ts";
import { renderArchHtml } from "./living/arch-html.ts";
import { verifyArchModel } from "./living/arch-model.ts";
import type { VerifiedArchModel } from "./living/arch-model.ts";

export type UnitName = "protocol" | "executors" | "hub" | "node" | "relay" | "kb" | "clients" | "core" | "scripts";

export type UnitSummary = {
  name: UnitName;
  role: string;
  status: "active" | "frozen" | "tooling";
  srcFiles: number;
  testFiles: number;
  srcLines: number;
  testLines: number;
  totalBytes: number;
};

export type EdgeCount = { from: UnitName; to: UnitName; count: number };

export type HotspotFile = { path: string; unit: UnitName; lines: number; bytes: number };

export type HubModule = {
  name: string;
  files: number;
  lines: number;
  topFiles: string[];
};

export type ApiRoute = {
  method: string;
  path: string;
  rawPath: string;
  domain: string;
  file: string;
  line: number;
};

export type SqlTable = {
  name: string;
  db: "hub" | "kb";
  kind: "table" | "fts5";
  domain: string;
  columns: number;
  file: string;
  line: number;
};

export type RuntimePiece = {
  kind: "runner" | "adapter" | "channel" | "launchd" | "deploy";
  name: string;
  path: string;
  lines: number;
  exports: string[];
};

export type ClientSurface = {
  area: "web-view" | "web-shell" | "web-component" | "desktop" | "app";
  name: string;
  path: string;
  lines: number;
  exports: string[];
};

export type ArchNote = {
  id: string;
  severity: "P0" | "P1" | "P2";
  category: string;
  status: "open" | "in_progress" | "done" | "wontfix";
  title: string;
  summary: string;
  files: string[];
  direction: string;
  issue: string;
};

export type ArchNoteChecked = ArchNote & {
  missingFiles: string[];
};

export type ArchSnapshot = {
  generatedAt: string;
  codeDir: string;
  git: {
    branch: string;
    sha: string;
    shortSha: string;
    commitDate: string;
    commitSubject: string;
    dirtyCount: number;
    aheadOfMain: number | null;
  };
  totals: {
    activeSrcFiles: number;
    activeSrcLines: number;
    testFiles: number;
    testLines: number;
    frozenLines: number;
    apiRoutes: number;
    sqlTables: number;
    ftsTables: number;
    importViolations: number;
  };
  importProblems: { file: string; spec: string; why: string }[];
  units: UnitSummary[];
  edges: EdgeCount[];
  hotspots: HotspotFile[];
  hubModules: HubModule[];
  runtime: RuntimePiece[];
  routes: ApiRoute[];
  tables: SqlTable[];
  clientSurfaces: ClientSurface[];
  architecture: VerifiedArchModel;
  notes: ArchNoteChecked[];
};

const UNITS: readonly { name: UnitName; role: string; status: "active" | "frozen" | "tooling" }[] = [
  { name: "protocol", role: "共享线协议、帧格式、Noise 握手与实体 Schema（零运行态）", status: "active" },
  { name: "executors", role: "服务端共享执行器线协议与子进程环境白名单（Hub / Node 共用）", status: "active" },
  { name: "hub", role: "单用户控制面：SQLite 账本、Runner、代理、审批闸门、渠道与 API", status: "active" },
  { name: "node", role: "执行节点守护进程：Claude/Codex/Pi/ACP 适配、Worktree 与本地 KB", status: "active" },
  { name: "relay", role: "可选密文中继 WebSocket：仅转发密文，不持信任边界", status: "active" },
  { name: "kb", role: "本地优先联邦知识库引擎：5 原语摄取、Claims、检索与 MCP", status: "active" },
  { name: "clients", role: "桌面端（Electron + Vite Web 4 分区）与移动端（Expo App）", status: "active" },
  { name: "scripts", role: "门禁、架构扫描、故事校验与部署脚本", status: "tooling" },
  { name: "core", role: "历史旧内核（已冻结，仅修线上故障，待 W7 切换后删除）", status: "frozen" },
];

const PKG_UNIT: Record<string, UnitName> = {
  "@ut/protocol": "protocol",
  "@ut/executors": "executors",
  "@ut/hub": "hub",
  "@ut/node": "node",
  "@ut/relay": "relay",
  "@ut/kb": "kb",
  "@sbot/protocol": "protocol",
  "@sbot/hub": "hub",
  "@sbot/node": "node",
  "@sbot/relay": "relay",
  "@sbot/kb": "kb",
};

const SKIP_DIRS = new Set([
  "node_modules", ".expo", "dist", "build", "out", ".git", "android", "ios",
  "release", "stage", ".ut-work", ".ut-wt",
]);

const CODE_EXT = /\.(m?[jt]sx?)$/;

function runGit(cwd: string, args: string[]): string {
  try {
    return execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
  } catch {
    return "";
  }
}

function isSkippedPath(relPosix: string): boolean {
  // clients/desktop/web is built Vite bundle copied into desktop stage
  if (relPosix === "clients/desktop/web" || relPosix.startsWith("clients/desktop/web/")) return true;
  if (relPosix.includes("/assets/")) return false;
  return false;
}

function* walkCode(root: string, dir: string): Generator<string> {
  let entries: string[];
  try {
    entries = readdirSync(dir);
  } catch {
    return;
  }
  entries.sort();
  for (const name of entries) {
    if (SKIP_DIRS.has(name)) continue;
    const full = join(dir, name);
    const relPosix = relative(root, full).split(sep).join("/");
    if (isSkippedPath(relPosix)) continue;
    let st;
    try {
      st = statSync(full);
    } catch {
      continue;
    }
    if (st.isDirectory()) yield* walkCode(root, full);
    else if (CODE_EXT.test(name)) yield full;
  }
}

function isTestFile(relPosix: string): boolean {
  return /(^|\/)test\//.test(relPosix) || /\.(test|spec)\.[cm]?[jt]sx?$/.test(relPosix);
}

function countLines(text: string): number {
  if (!text) return 0;
  let n = 1;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) n++;
  }
  if (text.endsWith("\n")) n--;
  return n;
}

function extractExports(src: string): string[] {
  const out: string[] = [];
  const re = /^export\s+(?:default\s+)?(?:async\s+)?(?:function|class|const)\s+([A-Za-z_][A-Za-z0-9_]*)/gm;
  for (let m; (m = re.exec(src)); ) {
    if (m[1] && !out.includes(m[1])) out.push(m[1]);
    if (out.length >= 12) break;
  }
  return out;
}

function classifyRouteDomain(path: string): string {
  if (path.startsWith("/node/v1/")) return "节点内部协议";
  if (/^\/api\/v1\/(threads|inputs|runs|stream|presence|reads|ease|devices\/self\/push|rooms|artifacts|projects)/.test(path)) return "对话与实时流";
  if (/^\/api\/v1\/(approvals|tasks|nodes|workspace-files)/.test(path)) return "办事、审批与节点";
  if (/^\/api\/v1\/(memory|sources|dream|kb\/|search)/.test(path)) return "记忆与联邦 KB";
  if (/^\/api\/v1\/(morning|matters|events|topics|tidy|timeline|notes|persons|relations|graph|imports|body|self|noticings|readings|crosschecks|disagreements|outlooks|reviews|lenses|lens|suggestions|dismissals)/.test(path)) return "五环账本与自我";
  if (/^\/api\/v1\/(learned|proposals)/.test(path)) return "自我改进 RSI";
  if (/^\/api\/v1\/(connectors|groups)/.test(path)) return "渠道与连接器";
  return "配置、模型与系统";
}

function normalizeRoutePath(raw: string, constMap: Map<string, string>): string {
  let out = raw;
  out = out.replace(/\$\{([A-Za-z0-9_]+)\}/g, (_m, k: string) => constMap.get(k) ?? `:${k.toLowerCase()}`);
  out = out
    .replace(/\(t\\d\{[^}]+\}\)/g, ":taskId")
    .replace(/\(\\d\{[^}]+\}\)/g, ":id")
    .replace(/\(\[0-9a-f\]\{[^}]+\}\)/g, ":sha")
    .replace(/\(\[A-Za-z0-9_:\-]+\{[^}]+\}\)/g, ":id")
    .replace(/\(\[A-Za-z0-9_\-]+\{[^}]+\}\)/g, ":id")
    .replace(/\(\[a-z\]\{[^}]+\}\)/g, ":tier")
    .replace(/\(\[\^\/\]\{[^}]+\}\)/g, ":id")
    .replace(/\([^)]+\)/g, ":param");
  return out;
}

function scanRoutes(codeDir: string): ApiRoute[] {
  const routes: ApiRoute[] = [];
  const targets = [
    join(codeDir, "hub/src/api"),
    join(codeDir, "hub/src/tasks/node-api.ts"),
    join(codeDir, "node/src"),
  ];
  const files: string[] = [];
  for (const t of targets) {
    if (!existsSync(t)) continue;
    const st = statSync(t);
    if (st.isDirectory()) {
      for (const f of walkCode(codeDir, t)) files.push(f);
    } else {
      files.push(t);
    }
  }
  const seen = new Set<string>();
  for (const f of files) {
    const rel = relative(codeDir, f).split(sep).join("/");
    if (isTestFile(rel)) continue;
    const src = readFileSync(f, "utf8");
    // Collect simple local string constants like `const T = "/api/v1/tasks/(t\\d{1,15})"`
    const constMap = new Map<string, string>();
    const constRe = /\bconst\s+([A-Z][A-Z0-9_]*)\s*=\s*["']([^"']+)["']/g;
    for (let cm; (cm = constRe.exec(src)); ) {
      if (cm[1] && cm[2]) constMap.set(cm[1], cm[2]);
    }
    const lines = src.split("\n");
    for (let idx = 0; idx < lines.length; idx++) {
      const line = lines[idx]!;
      const m =
        line.match(/\{\s*method:\s*"(GET|POST|PUT|PATCH|DELETE)"\s*,\s*path:\s*(?:"([^"]+)"|`([^`]+)`)/) ??
        line.match(/\br\(\s*"(GET|POST|PUT|PATCH|DELETE)"\s*,\s*(?:"([^"]+)"|`([^`]+)`)/);
      if (!m) continue;
      const method = m[1]!;
      const rawPath = (m[2] ?? m[3] ?? "").trim();
      const normalized = normalizeRoutePath(rawPath, constMap);
      if (!normalized.startsWith("/api/") && !normalized.startsWith("/node/")) continue;
      const key = `${method} ${normalized} ${rel}`;
      if (seen.has(key)) continue;
      seen.add(key);
      routes.push({
        method,
        path: normalized,
        rawPath,
        domain: classifyRouteDomain(normalized),
        file: rel,
        line: idx + 1,
      });
    }
  }
  routes.sort((a, b) => a.domain.localeCompare(b.domain, "zh-CN") || a.path.localeCompare(b.path) || a.method.localeCompare(b.method));
  return routes;
}

function classifyTableDomain(name: string, db: "hub" | "kb"): string {
  if (db === "kb") return "联邦知识库 KB";
  if (/^(inbox|runs|run_tokens|sessions|run_items|usage|requests|threads|projects|client_ops|change_log|kv|timers|config_changes|action_traces|rooms|room_participants|room_messages|artifacts)$/.test(name)) return "运行、会话与配置";
  if (/^(approvals|outbox|push_queue|reads|suggestions)$/.test(name)) return "审批、外发与推送";
  if (/^(tasks|task_deps|task_sessions|worktrees|task_prs|nodes|devices|device_invites|device_audit)$/.test(name)) return "任务、节点与设备";
  if (/^(messages|messages_fts|chat_cursors|chats|events|matters|matter_ops|matter_reviews|matter_kb|kb_claim_governance|persons|person_aliases|relations|graph_nodes|graph_edges|raw_sources|pages|pages_fts|imports)$/.test(name)) return "阅读、事项与图谱";
  return "参、觉、改与 RSI";
}

const FTS_OPT_RE = /^(content|content_rowid|tokenize|prefix|columnsize|detail)\s*=/i;

function scanSqlTables(codeDir: string): SqlTable[] {
  const tables: SqlTable[] = [];
  const sources: { file: string; db: "hub" | "kb" }[] = [];
  const hubDbDir = join(codeDir, "hub/src/db");
  if (existsSync(hubDbDir)) {
    const versioned = readdirSync(hubDbDir)
      .filter((f) => /^v\d+\.sql$/i.test(f))
      .sort((a, b) => Number(a.slice(1, -4)) - Number(b.slice(1, -4)));
    for (const f of versioned) sources.push({ file: `hub/src/db/${f}`, db: "hub" });
  }
  sources.push({ file: "kb/src/db.ts", db: "kb" });

  const seen = new Set<string>();
  for (const s of sources) {
    const abs = join(codeDir, s.file);
    if (!existsSync(abs)) continue;
    const text = readFileSync(abs, "utf8");
    const lines = text.split("\n");
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i]!;
      const reg = line.match(/CREATE\s+TABLE(?:\s+IF\s+NOT\s+EXISTS)?\s+([a-z_][a-z0-9_]*)\s*\(/i);
      const virt = !reg
        ? line.match(/CREATE\s+VIRTUAL\s+TABLE(?:\s+IF\s+NOT\s+EXISTS)?\s+([a-z_][a-z0-9_]*)\s+USING\s+fts5\s*\(/i)
        : null;
      const m = reg ?? virt;
      if (!m || !m[1]) continue;
      const name = m[1];
      const kind: SqlTable["kind"] = virt ? "fts5" : "table";
      const dedupeKey = `${s.db}:${name}`;
      if (seen.has(dedupeKey)) continue;
      seen.add(dedupeKey);

      // Count approximate column definitions until closing `);`
      let cols = 0;
      if (line.includes(");")) {
        const inner = line.slice(line.indexOf("(") + 1, line.lastIndexOf(")"));
        const parts = inner.split(",").map((p) => p.trim()).filter(Boolean);
        cols = Math.max(
          1,
          parts.filter((p) => !(kind === "fts5" && FTS_OPT_RE.test(p)) && !/^(PRIMARY|FOREIGN|UNIQUE|CHECK|CONSTRAINT)\b/i.test(p)).length,
        );
      } else {
        for (let j = i + 1; j < lines.length; j++) {
          const l = lines[j]!.trim();
          if (l.startsWith(")")) break;
          if (!l || l.startsWith("--") || /^(PRIMARY|FOREIGN|UNIQUE|CHECK|CONSTRAINT)\b/i.test(l)) continue;
          if (kind === "fts5" && FTS_OPT_RE.test(l)) continue;
          cols++;
        }
      }
      tables.push({
        name,
        db: s.db,
        kind,
        domain: classifyTableDomain(name, s.db),
        columns: cols,
        file: s.file,
        line: i + 1,
      });
    }
  }
  return tables;
}

function scanRuntime(codeDir: string): RuntimePiece[] {
  const out: RuntimePiece[] = [];
  const scanDir = (relDir: string, kind: RuntimePiece["kind"], extRe: RegExp) => {
    const abs = join(codeDir, relDir);
    if (!existsSync(abs)) return;
    for (const name of readdirSync(abs).sort()) {
      const full = join(abs, name);
      if (!statSync(full).isFile() || !extRe.test(name)) continue;
      const src = readFileSync(full, "utf8");
      out.push({
        kind,
        name: name.replace(/\.(ts|plist\.in)$/, ""),
        path: `${relDir}/${name}`,
        lines: countLines(src),
        exports: extRe.test(".ts") ? extractExports(src).slice(0, 6) : [],
      });
    }
  };
  scanDir("hub/src/runner", "runner", /\.ts$/);
  scanDir("node/src/adapters", "adapter", /\.ts$/);
  scanDir("deploy/macos", "launchd", /\.plist\.in$/);

  // Channels: top-level dirs + key files
  const chDir = join(codeDir, "hub/src/channels");
  if (existsSync(chDir)) {
    for (const name of readdirSync(chDir).sort()) {
      const full = join(chDir, name);
      const st = statSync(full);
      if (st.isDirectory()) {
        let lines = 0;
        let files = 0;
        for (const f of walkCode(codeDir, full)) {
          lines += countLines(readFileSync(f, "utf8"));
          files++;
        }
        out.push({ kind: "channel", name: `${name} (${files} 文件)`, path: `hub/src/channels/${name}`, lines, exports: [] });
      }
    }
  }
  const deployDir = join(codeDir, "deploy");
  if (existsSync(deployDir)) {
    for (const name of readdirSync(deployDir).sort()) {
      const full = join(deployDir, name);
      if (statSync(full).isDirectory() && name !== "macos") {
        const count = readdirSync(full).length;
        out.push({ kind: "deploy", name: `${name} (${count} 项)`, path: `deploy/${name}`, lines: 0, exports: [] });
      }
    }
  }
  return out;
}

function scanClientSurfaces(codeDir: string): ClientSurface[] {
  const out: ClientSurface[] = [];
  const groups: { area: ClientSurface["area"]; dir: string; maxDepth: number }[] = [
    { area: "web-view", dir: "clients/web/src/views", maxDepth: 2 },
    { area: "web-shell", dir: "clients/web/src/shell", maxDepth: 1 },
    { area: "web-component", dir: "clients/web/src/components", maxDepth: 2 },
    { area: "desktop", dir: "clients/desktop", maxDepth: 1 },
    { area: "app", dir: "clients/app/src", maxDepth: 2 },
  ];
  for (const g of groups) {
    const abs = join(codeDir, g.dir);
    if (!existsSync(abs)) continue;
    const visit = (dir: string, depth: number) => {
      for (const name of readdirSync(dir).sort()) {
        if (SKIP_DIRS.has(name) || name === "test" || name === "web") continue;
        const full = join(dir, name);
        const st = statSync(full);
        if (st.isDirectory()) {
          if (depth < g.maxDepth) visit(full, depth + 1);
          continue;
        }
        if (!CODE_EXT.test(name)) continue;
        const rel = relative(codeDir, full).split(sep).join("/");
        if (isTestFile(rel)) continue;
        const src = readFileSync(full, "utf8");
        const lines = countLines(src);
        if (g.area === "app" && lines < 80) continue; // keep app surface crisp on main modules
        out.push({
          area: g.area,
          name: basename(name).replace(/\.[cm]?[jt]sx?$/, ""),
          path: rel,
          lines,
          exports: extractExports(src).slice(0, 6),
        });
      }
    };
    visit(abs, 1);
  }
  out.sort((a, b) => a.area.localeCompare(b.area) || b.lines - a.lines);
  return out;
}

function loadNotes(codeDir: string, livingDir: string): ArchNoteChecked[] {
  const p = join(livingDir, "arch-notes.json");
  if (!existsSync(p)) return [];
  const raw = JSON.parse(readFileSync(p, "utf8")) as { notes?: ArchNote[] };
  const notes = Array.isArray(raw.notes) ? raw.notes : [];
  return notes.map((n) => ({
    ...n,
    missingFiles: (n.files ?? []).filter((f) => !existsSync(join(codeDir, f))),
  }));
}

export type ScanArchOptions = {
  branch?: string;
  codeDirLabel?: string;
};

export function scanArchitecture(codeDir: string, livingDir: string, opts?: ScanArchOptions): ArchSnapshot {
  const root = resolve(codeDir);
  const codeDirLabel = opts?.codeDirLabel ? resolve(opts.codeDirLabel) : root;
  const unitMap = new Map<UnitName, UnitSummary>();
  for (const u of UNITS) {
    unitMap.set(u.name, {
      name: u.name,
      role: u.role,
      status: u.status,
      srcFiles: 0,
      testFiles: 0,
      srcLines: 0,
      testLines: 0,
      totalBytes: 0,
    });
  }

  const edgeMap = new Map<string, number>();
  const allSrcFiles: HotspotFile[] = [];
  const hubModMap = new Map<string, { files: number; lines: number; items: { name: string; lines: number }[] }>();

  for (const u of UNITS) {
    const unitDir = join(root, u.name);
    if (!existsSync(unitDir)) continue;
    const summary = unitMap.get(u.name)!;
    for (const file of walkCode(root, unitDir)) {
      const rel = relative(root, file).split(sep).join("/");
      const src = readFileSync(file, "utf8");
      const lines = countLines(src);
      const bytes = Buffer.byteLength(src, "utf8");
      summary.totalBytes += bytes;
      const isTest = isTestFile(rel);
      if (isTest) {
        summary.testFiles++;
        summary.testLines += lines;
      } else {
        summary.srcFiles++;
        summary.srcLines += lines;
        allSrcFiles.push({ path: rel, unit: u.name, lines, bytes });

        // Hub module breakdown
        if (u.name === "hub" && rel.startsWith("hub/src/")) {
          const rest = rel.slice("hub/src/".length);
          const seg = rest.includes("/") ? rest.split("/")[0]! : "(root)";
          const entry = hubModMap.get(seg) ?? { files: 0, lines: 0, items: [] };
          entry.files++;
          entry.lines += lines;
          entry.items.push({ name: basename(rel), lines });
          hubModMap.set(seg, entry);
        }

        // Cross-unit dependency edges
        for (const spec of specifiers(src)) {
          let target: UnitName | null = null;
          if (spec.startsWith(".")) {
            const targetRel = relative(root, resolve(dirname(file), spec)).split(sep).join("/");
            const top = targetRel.split("/")[0] as UnitName;
            if (unitMap.has(top)) target = top;
          } else {
            const pkg = Object.keys(PKG_UNIT).find((p) => spec === p || spec.startsWith(p + "/"));
            if (pkg) target = PKG_UNIT[pkg]!;
          }
          if (target && target !== u.name) {
            const key = `${u.name}->${target}`;
            edgeMap.set(key, (edgeMap.get(key) ?? 0) + 1);
          }
        }
      }
    }
  }

  const edges: EdgeCount[] = [...edgeMap.entries()]
    .map(([k, count]) => {
      const [from, to] = k.split("->") as [UnitName, UnitName];
      return { from, to, count };
    })
    .sort((a, b) => b.count - a.count);

  allSrcFiles.sort((a, b) => b.lines - a.lines);
  const hotspots = allSrcFiles.slice(0, 18);

  const hubModules: HubModule[] = [...hubModMap.entries()]
    .map(([name, d]) => ({
      name,
      files: d.files,
      lines: d.lines,
      topFiles: d.items.sort((a, b) => b.lines - a.lines).slice(0, 4).map((x) => `${x.name} (${x.lines})`),
    }))
    .sort((a, b) => b.lines - a.lines);

  const importProblems = checkTree(root);
  const routes = scanRoutes(root);
  const tables = scanSqlTables(root);
  const runtime = scanRuntime(root);
  const clientSurfaces = scanClientSurfaces(root);
  const notes = loadNotes(root, livingDir);

  const units = UNITS.map((u) => unitMap.get(u.name)!);
  const activeUnits = units.filter((u) => u.status === "active");
  const frozenUnit = unitMap.get("core")!;
  const unitTests = new Map<UnitName, number>(units.map((u) => [u.name, u.testFiles]));
  const architecture = verifyArchModel(root, allSrcFiles, unitTests, routes, tables);

  const branch = opts?.branch || runGit(root, ["rev-parse", "--abbrev-ref", "HEAD"]) || "unknown";
  const sha = runGit(root, ["rev-parse", "HEAD"]) || "unknown";
  const shortSha = sha.slice(0, 7);
  const commitDate = runGit(root, ["show", "-s", "--format=%ci", "HEAD"]) || "";
  const commitSubject = runGit(root, ["show", "-s", "--format=%s", "HEAD"]) || "";
  const porcelain = runGit(root, ["status", "--porcelain"]);
  const dirtyCount = porcelain ? porcelain.split("\n").filter(Boolean).length : 0;
  const aheadRaw = runGit(root, ["rev-list", "--count", "origin/main..HEAD"]);
  const aheadOfMain = aheadRaw && /^\d+$/.test(aheadRaw) ? Number(aheadRaw) : null;

  return {
    generatedAt: new Date().toISOString(),
    codeDir: codeDirLabel,
    git: { branch, sha, shortSha, commitDate, commitSubject, dirtyCount, aheadOfMain },
    totals: {
      activeSrcFiles: activeUnits.reduce((s, u) => s + u.srcFiles, 0),
      activeSrcLines: activeUnits.reduce((s, u) => s + u.srcLines, 0),
      testFiles: units.reduce((s, u) => s + u.testFiles, 0),
      testLines: units.reduce((s, u) => s + u.testLines, 0),
      frozenLines: frozenUnit.srcLines + frozenUnit.testLines,
      apiRoutes: routes.length,
      sqlTables: tables.filter((t) => t.kind === "table").length,
      ftsTables: tables.filter((t) => t.kind === "fts5").length,
      importViolations: importProblems.length,
    },
    importProblems,
    units,
    edges,
    hotspots,
    hubModules,
    runtime,
    routes,
    tables,
    clientSurfaces,
    architecture,
    notes,
  };
}

function parseArgs(argv: string[]): { codeDir: string; livingDir: string } {
  let codeDir = ".";
  let livingDir = ".ut-work/living";
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--code-dir" && argv[i + 1]) codeDir = argv[++i]!;
    else if (argv[i] === "--living-dir" && argv[i + 1]) livingDir = argv[++i]!;
  }
  return { codeDir: resolve(codeDir), livingDir: resolve(livingDir) };
}

if (import.meta.main) {
  const { codeDir, livingDir } = parseArgs(process.argv.slice(2));
  mkdirSync(livingDir, { recursive: true });
  const snap = scanArchitecture(codeDir, livingDir);
  writeFileSync(join(livingDir, "arch-reality.json"), JSON.stringify(snap, null, 2) + "\n", "utf8");
  const html = renderArchHtml(snap);
  writeFileSync(join(livingDir, "arch.html"), html, "utf8");
  console.log(
    `arch-scan: ${snap.git.branch}@${snap.git.shortSha} | active ${snap.totals.activeSrcFiles} files (${snap.totals.activeSrcLines} LOC) | ` +
    `tests ${snap.totals.testFiles} | routes ${snap.totals.apiRoutes} | tables ${snap.totals.sqlTables} (+${snap.totals.ftsTables} fts5) | ` +
    `importViolations ${snap.totals.importViolations} | notes ${snap.notes.length} -> ${join(livingDir, "arch.html")}`,
  );
}
