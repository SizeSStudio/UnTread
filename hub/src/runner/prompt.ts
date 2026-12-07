// The system prompt (03 runner 「提示词」, R7): promptFiles() loads the agent-home files with their own limits; a file
// over its limit is cut and the prompt says so, never silently. VOICE.md and self/practice.md load only in a round I
// typed myself; self/practice.md not even then in a shared place (workbench, admin chat; turn.ts seesPersonal,
// §读5.1). Others' conversations and dream never get VOICE.md (§寸7); the seed ships its default. The assembly order is decided here, in systemPrompt(), and nowhere else. Recall snippets and
// "memory changed" notes go into the user message, not here.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { KbCapability } from "../../../protocol/node/kb.ts";
import { enabledSpecialists, executorsConf, peopleConf, sourcesConf } from "../config/load.ts";
import type { Db, Row } from "../db/db.ts";
import { ACT_LABEL, groupsReviewSummary } from "../channels/feishu/observer.ts";
import { formatTaskDuration } from "../tasks/engine-finish.ts";
import { redact } from "../tools/redact.ts";
import type { TaskNodeView } from "../tools/registry.ts";
import { isFeishuGroupOrSharedLane } from "../api/project-routes.ts";
import { seesPersonal, type Col, type TurnContext } from "../turn.ts";

export const LIMITS: Record<string, number> = {
  "AGENTS.md": 12_000, "SOUL.md": 6_000, "USER.md": 4_000, "MEMORY.md": 4_000, "VOICE.md": 3_000, "self/practice.md": 3_000,
};
const TYPED_ONLY = new Set(["VOICE.md", "self/practice.md"]);
const PERSONAL = new Set(["self/practice.md"]);

const WORK_EXCLUDED = new Set(["VOICE.md", "self/practice.md", "USER.md", "MEMORY.md"]);

export interface PromptFile { name: string; text: string; total: number; cut: boolean }

/** `lane` given: personal files stay out unless the lane may see personal content whole. `workOnly` excludes personal/VOICE/USER/MEMORY files for work-domain specialists. */
export function promptFiles(
  agentHome: string,
  col: Col,
  lane?: string,
  opts?: { workOnly?: boolean },
): PromptFile[] {
  const out: PromptFile[] = [];
  for (const [name, max] of Object.entries(LIMITS)) {
    if (TYPED_ONLY.has(name) && col !== "typed") continue;
    if (PERSONAL.has(name) && lane !== undefined && !seesPersonal(lane)) continue;
    if (opts?.workOnly && WORK_EXCLUDED.has(name)) continue;
    const f = join(agentHome, name);
    if (!existsSync(f)) continue;
    const full = readFileSync(f, "utf8");
    out.push({ name, text: full.slice(0, max), total: full.length, cut: full.length > max });
  }
  return out;
}

/** How the prompt names me: the name in people.yaml, else 「TA」. Never a title. */
export const ownerName = () => peopleConf().owner?.name?.trim() || "TA";

/**
 * Compact 4-6 line live inventory of connected sources, Feishu observer, and ut-kb status
 * injected into non-`others` runs so the main agent never hallucinates blindness.
 * Strictly zero secrets; obeys §读5.1 domain isolation.
 */
export function liveSourcesSection(
  db: Db,
  col: Col,
  lane?: string,
  opts?: { workOnly?: boolean },
): string | undefined {
  if (col === "others") return undefined;
  const workOnly = opts?.workOnly === true || col === "system" || (lane !== undefined && !seesPersonal(lane));
  const since = Date.now() - 7 * 86400_000;

  let enabledSources: { id: string; kind: string }[] = [];
  try { enabledSources = sourcesConf().sources.filter((s) => s.enabled !== false).map((s) => ({ id: s.id, kind: s.kind })); } catch { /* no sources.yaml */ }

  const srcSummary = enabledSources.length
    ? enabledSources.map((s) => {
        const raw = db.kvGet(`source.${s.id}.last`);
        if (!raw) return `${s.id}（待首次拉取）`;
        try {
          const l = JSON.parse(raw) as { ok?: boolean; n?: number };
          return l.ok ? `${s.id}（正常，最近 ${l.n ?? 0} 条）` : `${s.id}（上次失败）`;
        } catch { return s.id; }
      }).join("、")
    : "暂无已启用外部信息源";

  const evCount = Number(db.one<{ n: number }>(
    `SELECT COUNT(*) AS n FROM events WHERE ts >= ?${workOnly ? " AND domain = 'work'" : ""}`,
    since,
  )?.n ?? 0);

  const g = groupsReviewSummary(db);
  const feishuLine = g.reviewed
    ? `飞书群观察：监听中（默认 ${ACT_LABEL[g.default_act]}，已同步 ${g.total} 个群，敏感词关闭 ${g.disabled} 个）`
    : `飞书群观察：待用户确认开启（已发现 ${g.total} 个群）`;

  let kbLine = "ut-kb 联邦知识库：当前离线（可回落 memory_search / memory_read）";
  try {
    const nodes = db.all<Row>(
      `SELECT n.device_id, n.status, n.extra_json, d.name AS device_name
       FROM nodes n LEFT JOIN devices d ON d.id = n.device_id
       ORDER BY CASE WHEN n.device_id = 'local' THEN 0 ELSE 1 END, n.status_at DESC`,
    );
    for (const r of nodes) {
      if (String(r.status) !== "online" || !r.extra_json) continue;
      const extra = JSON.parse(String(r.extra_json)) as { kb?: unknown };
      const parsed = KbCapability.safeParse(extra?.kb);
      if (parsed.success && parsed.data.ready) {
        const kb = parsed.data;
        const name = String(r.device_id) === "local" ? "本机节点" : String(r.device_name ?? String(r.device_id).slice(0, 8));
        kbLine = `ut-kb 联邦知识库：在线（${name}，${kb.artifacts} 原件 / ${kb.entities} 实体 / ${kb.claims} 主张），可直接调 kb_overview / kb_recent / kb_timeline / kb_search`;
        break;
      }
    }
  } catch { /* ignore */ }

  return [
    "# 当前已接通的来源与知识库",
    `- 信息源：${srcSummary}；近 7 天已入库抓取事件 ${evCount} 条（含 fyi / seen${workOnly ? "，仅 work 域" : ""}）。`,
    `- ${feishuLine}。`,
    `- ${kbLine}。`,
    `- 核实规则：被问到邮件、飞书动态、项目进展或知识库资料时，先调用 events_query、timeline_query 或 kb_recent / kb_search 核实，不要凭记忆断言看不到。`,
  ].join("\n");
}

const TASK_STATUS_LABEL: Record<string, string> = {
  waiting: "等待用户处理",
  interrupted: "已中断（待续）",
  running: "运行中",
  queued: "排队中",
  waiting_node: "等待节点上线",
};

/**
 * Compact live inventory of online nodes/executors and active background tasks (PD-04, #186).
 * Mirrors `liveSourcesSection`: strictly zero secrets, returns empty string `""` for `others`,
 * excludes internal `lens` tasks, and hides personal-matter tasks in `system` turns (§读5.1).
 */
export function liveTasksSection(
  db: Db,
  nodes: TaskNodeView | undefined,
  col: Col,
  now = Date.now(),
  lane?: string,
): string {
  if (col === "others") return "";

  const nodeSummaries: string[] = [];
  try {
    const rows = db.all<Row>(
      `SELECT n.device_id, n.status, n.agents_json, d.name AS device_name
         FROM nodes n LEFT JOIN devices d ON d.id = n.device_id
        ORDER BY CASE WHEN n.device_id = 'local' THEN 0 ELSE 1 END, n.status_at DESC`,
    );
    for (const r of rows) {
      const id = String(r.device_id);
      const isOnline = nodes ? nodes.online(id) && nodes.acceptsWork(id) : String(r.status) === "online";
      if (!isOnline) continue;
      const hello = nodes?.helloOf(id);
      let kinds: string[] = [];
      if (hello?.agents?.length) {
        kinds = hello.agents.map((a) => String(a.kind)).filter(Boolean);
      } else if (typeof r.agents_json === "string" && r.agents_json) {
        try {
          const parsed = JSON.parse(r.agents_json) as Array<{ kind?: unknown }>;
          if (Array.isArray(parsed)) {
            kinds = parsed.map((a) => (typeof a?.kind === "string" ? a.kind : "")).filter(Boolean);
          }
        } catch { /* ignore malformed agents_json */ }
      }
      const uniqueKinds = [...new Set(kinds)];
      const name = id === "local"
        ? "local（本机）"
        : `${redact(String(r.device_name ?? nodes?.name(id) ?? id.slice(0, 8)))}（${id}）`;
      nodeSummaries.push(`${name}: ${uniqueKinds.length ? uniqueKinds.join(" / ") : "暂无就绪执行器"}`);
    }
  } catch { /* ignore */ }

  let defaultExecHint = "";
  try {
    const worker = executorsConf().worker;
    if (worker && worker !== "auto") defaultExecHint = `；默认执行器：${worker}`;
  } catch { /* ignore */ }

  const activeTasks: string[] = [];
  try {
    const personalMatterFilter = col === "system"
      ? " AND (tasks.matter_id IS NULL OR NOT EXISTS (SELECT 1 FROM matters m WHERE m.id = tasks.matter_id AND m.domain = 'personal'))"
      : "";
    const hidePersonalProject =
      col !== "typed"
      || (lane !== undefined && (!seesPersonal(lane) || isFeishuGroupOrSharedLane(lane)));
    const personalProjectFilter = hidePersonalProject
      ? " AND (tasks.project_id IS NULL OR NOT EXISTS (SELECT 1 FROM projects p WHERE p.id = tasks.project_id AND p.domain = 'personal'))"
      : "";
    const rows = db.all<Row>(
      `SELECT id, goal, status, node, agent, attempt, started, ts
         FROM tasks
        WHERE status IN ('queued','running','waiting','waiting_node','interrupted')
          AND NOT EXISTS (SELECT 1 FROM kv WHERE k = 'task.profile:' || tasks.id AND v = 'lens')${personalMatterFilter}${personalProjectFilter}
        ORDER BY
          CASE status
            WHEN 'waiting' THEN 0
            WHEN 'interrupted' THEN 1
            WHEN 'running' THEN 2
            WHEN 'queued' THEN 3
            ELSE 4
          END,
          COALESCE(started, ts) DESC
        LIMIT 10`,
    );
    for (const t of rows) {
      const id = String(t.id);
      const st = String(t.status);
      const nodeId = String(t.node ?? "local");
      const agent = t.agent ? String(t.agent) : "自动";
      const baseTs = t.started != null ? Number(t.started) : Number(t.ts ?? now);
      const elapsed = formatTaskDuration(Math.max(0, now - baseTs));
      const goal = redact(String(t.goal ?? "")).replace(/\s+/g, " ").slice(0, 80);
      let cardNote = "";
      if (st === "waiting") {
        const card = db.one<{ id: number }>(
          "SELECT id FROM approvals WHERE task_id = ? AND attempt = ? AND status = 'pending' AND kind IN ('glance','ask') ORDER BY id LIMIT 1",
          id,
          Number(t.attempt ?? 0),
        );
        if (card) cardNote = `（待用户处理卡片 #${card.id}）`;
      }
      activeTasks.push(`  - ${id} [${TASK_STATUS_LABEL[st] ?? st} · ${nodeId}/${agent} · 已耗时 ${elapsed}] ${goal}${cardNote}`);
    }
  } catch { /* ignore */ }

  const lines: string[] = [
    "# 当前节点与后台任务态势",
    `- 在线节点与就绪执行器：${nodeSummaries.length ? nodeSummaries.join("；") : "暂无在线节点（派活会先入队等待节点上线）"}${defaultExecHint}。`,
  ];
  if (activeTasks.length) {
    lines.push(`- 活跃后台任务（${activeTasks.length} 个）：`);
    lines.push(...activeTasks);
  } else {
    lines.push("- 活跃后台任务：当前无运行中或待处理的后台任务。");
  }
  try {
    const canPersonal = col === "typed" && (lane === undefined || seesPersonal(lane));
    const specs = enabledSpecialists().filter((s) => s.domain !== "personal" || canPersonal);
    if (specs.length > 0) {
      lines.push(`- 可点将专项幕僚（${specs.length} 位；task_start 传入 specialist 参数即可点将执行）：`);
      for (const s of specs) {
        const modeTag = s.readonly ? "只读" : "可写";
        const domainTag = s.domain === "personal" ? "私人域" : "工作域";
        const desc = redact(s.description).replace(/\s+/g, " ").slice(0, 120);
        lines.push(`  - \`${s.id}\`（${redact(s.name)} · ${modeTag} · ${domainTag}）：${desc}`);
      }
    }
  } catch { /* no specialists.yaml */ }
  return redact(lines.join("\n"));
}

export interface SpecialistPromptInfo {
  id: string;
  name: string;
  description: string;
  instructions: string;
  domain: "work" | "personal";
  readonly: boolean;
}

export function systemPrompt(o: {
  files: PromptFile[];
  turn: TurnContext;
  src: string;
  col: Col;
  now?: Date;
  lane?: string;
  matter?: string;
  learned?: string;
  sources?: string;
  tasks?: string;
  specialist?: SpecialistPromptInfo;
}): string {
  const get = (n: string) => {
    const f = o.files.find((x) => x.name === n);
    if (!f) return undefined;
    return f.cut ? `${f.text}\n\n（${n} 超了上限，只载入了前 ${f.text.length} / 共 ${f.total} 字；要看全文用 memory_read。）` : f.text;
  };
  const who = ownerName();
  const mine = o.col === "typed";
  const sp = o.specialist;
  const workSpecialist = sp?.domain === "work";
  const specialistBlock = sp
    ? [
        `# 专项幕僚角色：${sp.name}（${sp.id}）`,
        `- 定位与职责：${sp.description}`,
        `- 作用域：${workSpecialist ? "工作域（严格隔离 self/、命盘、私人 VOICE.md 与个人记忆，不读取也不污染主 Agent 私人记忆）" : "私人域（由用户显式授权）"}`,
        sp.readonly
          ? "- 权限硬约束（只读模式）：本会话严格只读，仅可阅读、检视、审校与输出建议，绝不修改或写入任何文件、绝不外发消息或执行有副作用的写操作。"
          : "- 权限模式：用户已显式允许非只读操作；仍须严守密钥只写不读与以用户名义对外发送必走审批卡红线。",
        "",
        "## 专项规范与审校清单",
        sp.instructions,
      ].join("\n")
    : undefined;
  const parts = [
    get("AGENTS.md"),
    !workSpecialist && get("SOUL.md"),
    !workSpecialist && get("USER.md") && `# 关于 ${who}（USER.md）\n${get("USER.md")}`,
    !workSpecialist && get("MEMORY.md") && `# 长期要点索引（MEMORY.md，细节用 memory_read 按需读）\n${get("MEMORY.md")}`,
    mine && !workSpecialist && get("VOICE.md") && `# 说话的方式（VOICE.md）\n${get("VOICE.md")}`,
    mine && !workSpecialist && get("self/practice.md") && `# 本月在修的（self/practice.md）\n${get("self/practice.md")}`,
    specialistBlock,
    o.matter,
    o.learned,
    o.sources,
    !sp && o.tasks,
    mine && !sp && [
      "# 大秘书与后台任务分工",
      "- 你的定位是用户的「陪伴者 + 大秘书 / Swarm 总控」，始终保持主对话轻快流畅，不长时间占住沟通通道。",
      "- 直接做：讨论、方案推演、任务拆解、陪伴交流，以及几秒内能完成的只读查询/核实（如 memory_search / kb_search / events_query / task_list），当场做完直接回复你。",
      "- 迅速派给后台 Worker：耗时执行活（写或改代码、改动多文件、跑测试或构建、深度调研、批处理、跨仓库/跨机操作，或可并行的多线任务），优先整理清晰的 goal 与完整 context（带上讨论结论、约束、仓库路径和验收标准），用 task_start 立刻派给后台 Worker（同一轮可并行调用多次）；若任务契合已配置的专项幕僚，可传入 specialist 参数直接点将执行（自动应用角色清单、只读保护与 MCP 白名单），派完马上用简洁人话告知用户派给了谁在做什么，绝不阻塞主对话。",
      "- 进度与收口：后台任务完工或失败后会自动回告本对话，收到后再消化汇总结论、对比多线结果或给出下一步；需要查进展、补充指令、叫停或取消时，用 task_list / task_steer / task_stop / task_cancel。任务弹出的权限卡与提问卡由用户本人处理，不可代答。",
    ].join("\n"),
    [
      "# 这一轮",
      `- 来源：${o.src}（渠道 ${o.turn.channel}，${o.turn.surface}）。${mine ? `是 ${who} 亲手发的。` : o.col === "system" ? "不是人打的字，是定时任务、审批、任务或系统事件，按内容处理，必要时告诉 " + who + "。" : `这是别人的对话，不是 ${who} 本人。`}`,
      ...(workSpecialist
        ? [`- 这是工作域专项幕僚直连会话：严禁读取、猜测或输出 self/、命盘、身体记录与私人生活内容（§读5.1）。`]
        : mine && o.lane !== undefined && !seesPersonal(o.lane)
          ? [`- 这里是共享的地方（工作台、管理群），不是私聊也不是客户端：生活、self/、身体记录、命盘最多提一两句，不整段讲。`] : []),
      `- 你的最终回答会自动发回来源；只有要先说一句再干活、或者要分几条发时才用 reply。`,
      `- 每条消息前的 [时:分] 是发送时间，几条连发的合在一起回一次。`,
      `- 以 ${who} 的名义发给别人的，一律用 send：先进审批卡片，批了才原样发出。`,
      `- 现在是 ${(o.now ?? new Date()).toISOString()}。`,
    ].join("\n"),
  ];
  return parts.filter(Boolean).join("\n\n");
}
