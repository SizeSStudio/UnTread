import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { safeJsonObject, safeJsonStringArray } from "./query.ts";

interface DomainAggRow {
  domain: string;
  arts: number;
  public_arts: number;
  private_arts: number;
  ents: number;
  active_claims: number;
  view_cnt: number;
}

interface EntityRow {
  id: string;
  kind: string;
  domain: string;
  name: string;
  summary: string;
  aliases_json: string;
  meta_json: string;
  arts: number;
  private_arts: number;
  evs: number;
  cls: number;
  out_links: number;
}

interface StatusCountRow {
  status: string;
  n: number;
}

interface CountRow {
  n: number;
}

interface ArtPreviewRow {
  id?: string;
  title: string;
  kind: string;
  category: string;
  uri: string;
  mtime?: number;
}

interface ClaimViewRow {
  status?: string;
  topic: string;
  text: string;
  doc_date: string;
  superseded_by?: string | null;
  domain?: string;
  ent?: string | null;
  source_artifact?: string | null;
  human_locked?: number;
}

interface EventViewRow {
  ts: string;
  agent: string;
  kind: string;
  summary: string;
}

interface ViewRow {
  observer: string;
  topic: string;
  text: string;
  domain: string;
  source_artifact: string | null;
}

function safeSlug(s: string): string {
  return (
    s
      .toLowerCase()
      .replace(/^ent:(repo:|proj:|person:)?/, "")
      .replace(/[^a-z0-9\u4e00-\u9fff_-]+/g, "-")
      .replace(/^-|-$/g, "")
      .slice(0, 60) || "item"
  );
}

function runGit(cwd: string, args: string[]): string {
  try {
    return execFileSync("git", ["-C", cwd, ...args], {
      encoding: "utf8",
      timeout: 8000,
      stdio: ["ignore", "pipe", "pipe"],
    }).trim();
  } catch {
    return "";
  }
}

function domainTierRank(domain: string): number {
  if (domain.startsWith("work:")) return 0;
  if (domain.startsWith("study:")) return 1;
  if (domain === "ref:external") return 2;
  if (domain === "archive:legacy") return 3;
  return 4;
}

function domainPolicyNote(domain: string): string {
  if (domain === "ref:external") {
    return "> 外部参考仓库隔离区：非本人原创资产，仅作代码/方案只读查阅，不纳入本人主张（Claims）与协作者人物图谱（People）。";
  }
  if (domain === "archive:legacy") {
    return "> 历史归档区：旧版草稿与历史备份，检索默认降权，不抽取活跃主张。";
  }
  if (domain === "study:personal") {
    return "> 个人私密与生活域（`private_self`）：为防止私密内容写入 Git 明文，本页仅展示聚合计数，不输出任何明细、路径或摘要；请在本机控制台或 `owner` 作用域内查看。";
  }
  if (domain === "study:tradition") {
    return "> 个人研习域：与工作域隔离，主线 KB 与 `_reference` 他派资料严格分轨。";
  }
  return "";
}

function pruneStaleMarkdown(dir: string, keepNames: Set<string>): void {
  if (!existsSync(dir)) return;
  for (const fn of readdirSync(dir)) {
    if (fn.endsWith(".md") && !keepNames.has(fn)) {
      try {
        unlinkSync(join(dir, fn));
      } catch {
        // ignore
      }
    }
  }
}

/**
 * Generates human-readable & Git-versioned Markdown views of the 5-primitive Thin Core Ontology.
 * Never mutates source artifacts and NEVER writes `sensitivity = 'private_self'` rows (including `feishu_dm`
 * and `study:personal` details) into plain Git-tracked Markdown views.
 */
export function buildGitWikiView(
  db: DatabaseSync,
  viewDir: string,
): { pagesWritten: number; commitSha: string; changed: boolean } {
  mkdirSync(join(viewDir, "domains"), { recursive: true });
  mkdirSync(join(viewDir, "entities"), { recursive: true });
  mkdirSync(join(viewDir, "people"), { recursive: true });
  mkdirSync(join(viewDir, "claims"), { recursive: true });
  mkdirSync(join(viewDir, "views"), { recursive: true });

  let pagesWritten = 0;
  const writePage = (rel: string, content: string) => {
    writeFileSync(join(viewDir, rel), content.trimEnd() + "\n", "utf8");
    pagesWritten++;
  };

  const domains = (
    db
      .prepare(`
        SELECT domain,
          COUNT(*) AS arts,
          SUM(CASE WHEN sensitivity != 'private_self' AND kind != 'feishu_dm' THEN 1 ELSE 0 END) AS public_arts,
          SUM(CASE WHEN sensitivity = 'private_self' OR kind = 'feishu_dm' THEN 1 ELSE 0 END) AS private_arts,
          (SELECT COUNT(*) FROM entities e WHERE e.domain = a.domain AND e.kind != 'person') AS ents,
          (SELECT COUNT(*) FROM claims c WHERE c.domain = a.domain AND c.status = 'active' AND c.sensitivity != 'private_self') AS active_claims,
          (SELECT COUNT(*) FROM views v WHERE v.domain = a.domain AND v.sensitivity != 'private_self') AS view_cnt
        FROM artifacts a GROUP BY domain ORDER BY arts DESC
      `)
      .all() as unknown as DomainAggRow[]
  ).sort((a, b) => domainTierRank(a.domain) - domainTierRank(b.domain) || b.arts - a.arts);

  const entities = db
    .prepare(`
      SELECT e.*,
        (SELECT COUNT(*) FROM artifacts a WHERE a.entity_id = e.id AND a.sensitivity != 'private_self' AND a.kind != 'feishu_dm') AS arts,
        (SELECT COUNT(*) FROM artifacts a WHERE a.entity_id = e.id AND (a.sensitivity = 'private_self' OR a.kind = 'feishu_dm')) AS private_arts,
        (SELECT COUNT(*) FROM events ev WHERE ev.entity_id = e.id AND ev.sensitivity != 'private_self') AS evs,
        (SELECT COUNT(*) FROM claims c WHERE c.entity_id = e.id AND c.sensitivity != 'private_self') AS cls,
        (SELECT COUNT(*) FROM graph_edges g WHERE g.src = e.id) AS out_links
      FROM entities e
      ORDER BY
        CASE WHEN e.domain LIKE 'work:%' THEN 0 WHEN e.domain LIKE 'study:%' THEN 1 WHEN e.domain = 'ref:external' THEN 2 ELSE 3 END,
        arts DESC,
        name ASC
    `)
    .all() as unknown as EntityRow[];

  const people = entities
    .filter((e) => e.kind === "person" && e.domain !== "study:personal")
    .sort((a, b) => b.out_links - a.out_links || String(a.name).localeCompare(String(b.name)));
  const nonPeople = entities.filter((e) => e.kind !== "person" && e.domain !== "study:personal");

  const claimCounts = new Map<string, number>();
  for (const r of db
    .prepare("SELECT status, COUNT(*) AS n FROM claims WHERE sensitivity != 'private_self' GROUP BY status")
    .all() as unknown as StatusCountRow[]) {
    claimCounts.set(String(r.status), Number(r.n));
  }
  const activeCount = claimCounts.get("active") ?? 0;
  const disputedCount = claimCounts.get("disputed") ?? 0;
  const supersededCount = claimCounts.get("superseded") ?? 0;
  const rejectedCount = claimCounts.get("rejected") ?? 0;
  const hypothesisCount = claimCounts.get("hypothesis") ?? 0;
  const viewsTotal = Number(
    (
      db.prepare("SELECT COUNT(*) AS n FROM views WHERE sensitivity != 'private_self'").get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );
  const totalPrivateArts = Number(
    (
      db
        .prepare("SELECT COUNT(*) AS n FROM artifacts WHERE sensitivity = 'private_self' OR kind = 'feishu_dm'")
        .get() as unknown as CountRow | undefined
    )?.n ?? 0,
  );

  const formatDomainLine = (d: DomainAggRow): string => {
    const parts = [`${d.ents} 实体`];
    if (d.domain === "study:personal") {
      parts.push(`${d.private_arts} 私密原件（已隐藏明细）`);
    } else if (Number(d.private_arts) > 0) {
      parts.push(`${d.public_arts} 可见原件（另 ${d.private_arts} 私密已隐藏）`);
    } else {
      parts.push(`${d.public_arts} 原件`);
    }
    if (d.domain !== "ref:external" && d.domain !== "archive:legacy" && d.domain !== "study:personal") {
      parts.push(`${d.active_claims} 活跃主张`);
    }
    if (Number(d.view_cnt) > 0) parts.push(`${d.view_cnt} 隔离视角`);
    return `- [[domains/${safeSlug(d.domain)}|${d.domain}]] — ${parts.join(" · ")}`;
  };

  const workDomains = domains.filter((d) => d.domain.startsWith("work:"));
  const studyDomains = domains.filter((d) => d.domain.startsWith("study:"));
  const refDomains = domains.filter((d) => d.domain === "ref:external");
  const archiveDomains = domains.filter((d) => d.domain === "archive:legacy");
  const otherDomains = domains.filter(
    (d) =>
      !d.domain.startsWith("work:") &&
      !d.domain.startsWith("study:") &&
      d.domain !== "ref:external" &&
      d.domain !== "archive:legacy",
  );

  const indexLines = [
    "# UnTread KB — 可读核本体总目录（L0）",
    "",
    "> 由 `@ut/kb` 根据 5 原语 SQLite 自动编译生成并入 Git 追踪，供人类查阅、Obsidian 打开及 `git diff` 审计演进。",
    ...(totalPrivateArts > 0
      ? [
          `> 隐私保护：库内共有 ${totalPrivateArts} 份 \`private_self\` 原件（含私聊及个人私密记录），已自动从 Git 明文视图中过滤。`,
        ]
      : []),
    "",
    "## 主线工作域（Work）",
    ...(workDomains.length ? workDomains.map(formatDomainLine) : ["- （暂无）"]),
    "",
    "## 个人研究与修习域（Study）",
    ...(studyDomains.length ? studyDomains.map(formatDomainLine) : ["- （暂无）"]),
  ];

  if (refDomains.length) {
    indexLines.push(
      "",
      "## 外部参考仓库（External Reference — 非本人原创）",
      "> 仅作开源参照与技术查阅，不抽取 Claims 或协作者 People。",
      ...refDomains.map(formatDomainLine),
    );
  }
  if (archiveDomains.length) {
    indexLines.push("", "## 历史归档区（Archive — 默认降权）", ...archiveDomains.map(formatDomainLine));
  }
  if (otherDomains.length) {
    indexLines.push("", "## 其他域", ...otherDomains.map(formatDomainLine));
  }

  indexLines.push(
    "",
    "## 核心索引入口",
    `- [[people/index|人物图谱（${people.length} 人）]]`,
    `- [[claims/active|当前生效主张与决策（ACTIVE · ${activeCount} 条）]]`,
    `- [[claims/evolution|历史演进、否决与分歧（DISPUTED ${disputedCount} · SUPERSEDED ${supersededCount} · REJECTED ${rejectedCount} · HYPOTHESIS ${hypothesisCount}）]]`,
    `- [[views/isolated|隔离视角与他派参考（VIEWS · ${viewsTotal} 条 — 非主线事实）]]`,
  );
  writePage("index.md", indexLines.join("\n"));

  const keptDomainFiles = new Set<string>();
  for (const d of domains) {
    const policy = domainPolicyNote(d.domain);
    const fname = `${safeSlug(d.domain)}.md`;
    keptDomainFiles.add(fname);

    if (d.domain === "study:personal") {
      writePage(
        `domains/${fname}`,
        [
          `# 域目录：${d.domain}`,
          "",
          policy,
          "",
          `- 已纳管私密实体：${d.ents} 个 · 已屏蔽 \`private_self\` 原件：${d.private_arts} 份`,
          "- 明细（标题、路径、摘要、会话、事件）不写入 `wiki-view/`。",
        ].join("\n"),
      );
      continue;
    }

    const domEnts = nonPeople.filter((e) => e.domain === d.domain);
    const recentArts = db
      .prepare(`
        SELECT title, kind, category, uri
        FROM artifacts
        WHERE domain = ? AND sensitivity != 'private_self' AND kind != 'feishu_dm'
        ORDER BY mtime DESC LIMIT 20
      `)
      .all(d.domain) as unknown as ArtPreviewRow[];
    const lines = [
      `# 域目录：${d.domain}`,
      "",
      ...(policy ? [policy, ""] : []),
      ...(Number(d.private_arts) > 0
        ? [
            `> 隐私隔离：本域另有 ${d.private_arts} 份 \`private_self\` 原件（如私聊）已自动隐藏，不写入 Git 明文视图。`,
            "",
          ]
        : []),
      `- 实体数：${domEnts.length} · 可见原件数：${d.public_arts} · 活跃主张：${d.active_claims} · 隔离视角：${d.view_cnt}`,
      "",
      "## 下属实体与项目",
      ...(domEnts.length
        ? domEnts.map(
            (e) =>
              `- [[entities/${safeSlug(e.id)}|${e.name}]] (\`${e.kind}\`) — ${e.arts} 原件 · ${e.cls} 主张 · ${String(e.summary).slice(0, 70)}`,
          )
        : ["- （暂无独立实体）"]),
      "",
      "## 最近更新原件（前 20）",
      ...(recentArts.length
        ? recentArts.map((a) => `- [${a.category}/${a.kind}] **${a.title}** — \`${a.uri}\``)
        : ["- （暂无原件）"]),
    ];
    writePage(`domains/${fname}`, lines.join("\n"));
  }
  pruneStaleMarkdown(join(viewDir, "domains"), keptDomainFiles);

  const keptEntityFiles = new Set<string>();
  const getEntityArts = db.prepare(`
    SELECT id, title, kind, category, uri, mtime
    FROM artifacts
    WHERE entity_id = ? AND sensitivity != 'private_self' AND kind != 'feishu_dm'
    ORDER BY mtime DESC LIMIT 25
  `);
  const getEntityClaims = db.prepare(`
    SELECT status, topic, text, doc_date, superseded_by
    FROM claims
    WHERE entity_id = ? AND sensitivity != 'private_self'
    ORDER BY CASE status WHEN 'disputed' THEN 0 WHEN 'active' THEN 1 WHEN 'superseded' THEN 2 WHEN 'rejected' THEN 3 ELSE 4 END, doc_date DESC
    LIMIT 25
  `);
  const getEntityEvents = db.prepare(`
    SELECT ev.ts, ev.agent, ev.kind, ev.summary
    FROM events ev
    LEFT JOIN artifacts a ON a.id = ev.artifact_id
    WHERE ev.entity_id = ?
      AND ev.sensitivity != 'private_self'
      AND (a.id IS NULL OR (a.sensitivity != 'private_self' AND a.kind != 'feishu_dm'))
    ORDER BY ev.ts DESC LIMIT 15
  `);
  const countHiddenEvents = db.prepare(`
    SELECT COUNT(*) AS n
    FROM events ev
    LEFT JOIN artifacts a ON a.id = ev.artifact_id
    WHERE ev.entity_id = ?
      AND (ev.sensitivity = 'private_self' OR a.sensitivity = 'private_self' OR a.kind = 'feishu_dm')
  `);

  for (const e of nonPeople.slice(0, 60)) {
    const aliases = safeJsonStringArray(e.aliases_json);
    const arts = getEntityArts.all(e.id) as unknown as ArtPreviewRow[];
    const cls = getEntityClaims.all(e.id) as unknown as ClaimViewRow[];
    const evs = getEntityEvents.all(e.id) as unknown as EventViewRow[];
    const hiddenArtCount = Number(e.private_arts ?? 0);
    const hiddenEvCount = Number((countHiddenEvents.get(e.id) as unknown as CountRow | undefined)?.n ?? 0);
    const fname = `${safeSlug(e.id)}.md`;
    keptEntityFiles.add(fname);
    writePage(
      `entities/${fname}`,
      [
        `---`,
        `id: ${e.id}`,
        `kind: ${e.kind}`,
        `domain: ${e.domain}`,
        `aliases: [${aliases.map((a) => JSON.stringify(a)).join(", ")}]`,
        `---`,
        `# ${e.name}`,
        "",
        e.summary || "",
        "",
        `## 主张与演进（${cls.length}）`,
        ...(cls.length
          ? cls.map(
              (c) =>
                `- **[${String(c.status ?? "active").toUpperCase()}]** ${c.topic}（${c.doc_date || "-"}）：${c.text}${c.superseded_by ? ` → _${c.superseded_by}_` : ""}`,
            )
          : ["- （暂无已抽取结构化主张）"]),
        "",
        `## 联邦原件指针（前 ${arts.length} / 共 ${e.arts}${hiddenArtCount > 0 ? `，另有 ${hiddenArtCount} 份私密已隐藏` : ""}）`,
        ...(arts.length
          ? arts.map((a) => `- [${a.category}/${a.kind}] **${a.title}** — \`${a.uri}\``)
          : ["- （暂无可见原件）"]),
        "",
        `## 近期事件时间线（${evs.length}${hiddenEvCount > 0 ? `，另有 ${hiddenEvCount} 条私密已隐藏` : ""}）`,
        ...(evs.length
          ? evs.map((ev) => `- \`${ev.ts}\` [${ev.agent}/${ev.kind}] ${ev.summary}`)
          : ["- （无近期可见事件）"]),
      ].join("\n"),
    );
  }
  pruneStaleMarkdown(join(viewDir, "entities"), keptEntityFiles);

  writePage(
    "people/index.md",
    [
      `# 人物实体目录（${people.length} 人）`,
      "",
      "> 仅从本人参与/拥有的代码仓提交与协作渠道真实协作者中提取并合并规范身份；已自动过滤系统/机器人账号与 `ref:external` 外部仓上游作者。",
      "",
      ...(people.length
        ? people.map((p) => {
            const m = safeJsonObject(p.meta_json) as { sources?: unknown };
            const aliases = safeJsonStringArray(p.aliases_json).filter(
              (a) => a && a.toLowerCase() !== String(p.name).toLowerCase(),
            );
            const aliasPart = aliases.length ? ` · 别名: ${aliases.join(" / ")}` : "";
            const srcPart =
              Array.isArray(m.sources) && m.sources.length ? ` · 来源: ${m.sources.map(String).join(", ")}` : "";
            return `- **${p.name}** (\`${p.id}\`) · 域 \`${p.domain}\` · ${p.out_links} 关联${aliasPart} · ${p.summary}${srcPart}`;
          })
        : ["- （暂无人物实体）"]),
    ].join("\n"),
  );

  const activeClaims = db
    .prepare(`
      SELECT c.topic, c.text, c.doc_date, c.domain, e.name AS ent, c.source_artifact, c.human_locked
      FROM claims c LEFT JOIN entities e ON e.id = c.entity_id
      WHERE c.status = 'active' AND c.sensitivity != 'private_self'
      ORDER BY c.domain ASC, c.doc_date DESC, c.id DESC
      LIMIT 240
    `)
    .all() as unknown as ClaimViewRow[];

  const activeByDomain = new Map<string, ClaimViewRow[]>();
  for (const c of activeClaims) {
    const dom = String(c.domain ?? "");
    const arr = activeByDomain.get(dom) ?? [];
    arr.push(c);
    activeByDomain.set(dom, arr);
  }
  const activeLines = [
    `# 当前生效主张与决策（共 ${activeCount} 条${activeCount > activeClaims.length ? `，展示前 ${activeClaims.length} 条` : ""}）`,
    "",
    "> 仅从高信号设计/决策/原则文档中抽取；已排除会话元数据、聊天/私聊/邮件、外部参考仓、归档草稿与 `private_self` 内容。",
  ];
  const sortedActiveDoms = [...activeByDomain.keys()].sort(
    (a, b) => domainTierRank(a) - domainTierRank(b) || a.localeCompare(b),
  );
  if (sortedActiveDoms.length === 0) {
    activeLines.push("", "- （暂无活跃主张）");
  } else {
    for (const dom of sortedActiveDoms) {
      const list = activeByDomain.get(dom) ?? [];
      activeLines.push("", `## ${dom}（${list.length}）`);
      for (const c of list) {
        const lock = Number(c.human_locked) === 1 ? " [人工锁定]" : "";
        activeLines.push(
          `- **[${c.ent || c.domain}] ${c.topic}**（${c.doc_date || "-"}）${lock}：${c.text}  \n  _出处: \`${c.source_artifact || "-"}\`_`,
        );
      }
    }
  }
  writePage("claims/active.md", activeLines.join("\n"));

  const evoClaims = db
    .prepare(`
      SELECT c.status, c.topic, c.text, c.doc_date, c.superseded_by, c.domain, e.name AS ent, c.source_artifact
      FROM claims c LEFT JOIN entities e ON e.id = c.entity_id
      WHERE c.status != 'active' AND c.sensitivity != 'private_self'
      ORDER BY c.doc_date DESC, c.id DESC
      LIMIT 240
    `)
    .all() as unknown as ClaimViewRow[];

  const evoSections: { status: string; title: string; count: number }[] = [
    { status: "disputed", title: "存在立场分歧（DISPUTED — 跨文档冲突待人工裁决）", count: disputedCount },
    { status: "superseded", title: "已被新版替代（SUPERSEDED）", count: supersededCount },
    { status: "rejected", title: "已否决方案（REJECTED）", count: rejectedCount },
    { status: "hypothesis", title: "待确认与开放问题（HYPOTHESIS）", count: hypothesisCount },
  ];
  const evoLines = [
    `# 历史演进、否决与分歧主张（共 ${disputedCount + supersededCount + rejectedCount + hypothesisCount} 条）`,
    "",
    `- DISPUTED: ${disputedCount} · SUPERSEDED: ${supersededCount} · REJECTED: ${rejectedCount} · HYPOTHESIS: ${hypothesisCount}`,
  ];
  for (const sec of evoSections) {
    const items = evoClaims.filter((c) => c.status === sec.status);
    evoLines.push("", `## ${sec.title}（${sec.count}）`);
    if (!items.length) {
      evoLines.push("- （无）");
    } else {
      for (const c of items) {
        evoLines.push(
          `- **[${c.ent || c.domain}] ${c.topic}**（${c.doc_date || "-"}）：${c.text}${c.superseded_by ? ` → _${c.superseded_by}_` : ""}  \n  _出处: \`${c.source_artifact || "-"}\`_`,
        );
      }
    }
  }
  writePage("claims/evolution.md", evoLines.join("\n"));

  const allViews = db
    .prepare(
      "SELECT observer, topic, text, domain, source_artifact FROM views WHERE sensitivity != 'private_self' ORDER BY observer ASC, id DESC LIMIT 120",
    )
    .all() as unknown as ViewRow[];
  const viewsByObserver = new Map<string, ViewRow[]>();
  for (const v of allViews) {
    const obs = String(v.observer || "其他视角");
    const arr = viewsByObserver.get(obs) ?? [];
    arr.push(v);
    viewsByObserver.set(obs, arr);
  }
  const viewLines = [
    `# 隔离视角与他派参考（共 ${viewsTotal} 条）`,
    "",
    "> 认识论隔离区：仅收纳结构化隔离目录（`_reference/`、`blind-review/`、`other-school/`、`lens-readings/`）与显式盲审/他派对照/接续摘要文档；绝不误收主线设计文档或聊天/邮件，也不自动晋升为主线事实。",
  ];
  if (viewsByObserver.size === 0) {
    viewLines.push("", "- （当前无隔离视角文档）");
  } else {
    for (const [obs, list] of viewsByObserver.entries()) {
      viewLines.push("", `## ${obs}（${list.length}）`);
      for (const v of list) {
        viewLines.push(`- **${v.topic}**（\`${v.domain}\`）：${v.text}  \n  _出处: \`${v.source_artifact || "-"}\`_`);
      }
    }
  }
  writePage("views/isolated.md", viewLines.join("\n"));

  if (!existsSync(join(viewDir, ".git"))) {
    runGit(viewDir, ["init", "-q"]);
    runGit(viewDir, ["config", "user.name", "UnTread KB"]);
    runGit(viewDir, ["config", "user.email", "ut@localhost"]);
  }
  const status = runGit(viewDir, ["status", "--porcelain"]);
  let changed = false;
  if (status) {
    runGit(viewDir, ["add", "-A"]);
    runGit(viewDir, [
      "commit",
      "-q",
      "-m",
      `compile: ${pagesWritten} ontology views (${new Date().toISOString().slice(0, 16)})`,
    ]);
    changed = true;
  }
  const commitSha = runGit(viewDir, ["rev-parse", "--short", "HEAD"]) || "none";
  return { pagesWritten, commitSha, changed };
}
