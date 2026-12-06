// The lens runner (DESIGN §参3, docs/tech/03 · 05): one reading = one task on the hub's own node ("local"), opened
// offline (node adapters/offline.ts: no shell, no files, no web, nothing from the machine's settings) with exactly two
// tools, both answered here on the hub:
//   kb_read        the job's material, read-only: job.md, self.yaml (birth methods only), lens-notes.md, the charts the
//                  scripts made (lens/chart.ts), the skills' own text
//   submit_reading the answer → lens.ts books it (frozen; charts frozen per profile version from what the scripts made)
// It goes through the W4 task machinery (tasks/engine.ts TaskProfile "lens"), not a channel of its own. Local only ※:
// the material can hold birth data and must not leave the hub's machine. Supports every local executor that declares
// restricted offline support (`agy`, `claude`, or any node agent advertising `offline: true`), selected via
// `models.yaml executors.lens` (`auto | agy | claude | codex | pi`).
import type { Db, Row } from "../db/db.ts";
import type { TaskEngine, TaskProfile } from "../tasks/engine.ts";
import type { NodeRegistry } from "../tasks/nodes.ts";
import type { Hello } from "../../../protocol/node/hello.ts";
import type { LensExecutorStatus } from "../../../protocol/api/ledgers.ts";
import type { ToolCall, ToolCallRes } from "../../../protocol/node/v1.ts";
import { executorsConf, harnessConf, type ExecutorChoice, type HarnessKind } from "../config/load.ts";
import { log } from "../log.ts";
import { chartFiles, kbFiles, skillFiles } from "./chart.ts";
import { getBuiltinLensGuide } from "./engines/index.ts";
import type { LensAnswer, LensJob, LensRunner } from "./lens.ts";
import { recordTrace } from "../audit/traces.ts";

export const LENS_NODE = "local";
/** Built-in adapters that guarantee restricted offline mode (for backwards compatibility with older nodes omitting `AgentInfo.offline`). */
const KNOWN_OFFLINE_AGENTS = new Set(["claude", "agy"]);
const TIMEOUT_MS = 20 * 60_000;
const READ_MAX = 60_000;
const LIVE = "('queued','running','waiting','waiting_node','interrupted')";

const TOOLS = [
  {
    name: "kb_read",
    description: "读这次镜头的材料（只读）。不带 path：列出有哪些文件。带 path：读那个文件（长文件用 offset 接着读）。先读 job.md。",
    schema: { type: "object", properties: { path: { type: "string" }, offset: { type: "integer", minimum: 0 } }, additionalProperties: false },
  },
  {
    name: "submit_reading",
    description: "交回看法（只交一次，交了就结束）。reading：看法正文，写清楚依据；notice：留意点（最多 5 条）；claims：到时可以回看的说法，revisit_at 用 YYYY-MM-DD。",
    schema: {
      type: "object", required: ["reading"], additionalProperties: false,
      properties: {
        reading: { type: "string" },
        notice: { type: "array", items: { type: "string" } },
        claims: { type: "array", items: { type: "object", required: ["claim"], properties: { claim: { type: "string" }, revisit_at: { type: "string" }, look_for: { type: "string" } } } },
      },
    },
  },
];

interface Pending { reading: number; files: Record<string, string>; keep: Record<string, string>; ok: (a: LensAnswer) => void; bad: (e: Error) => void; timer: NodeJS.Timeout; done: boolean }

export interface LensRunnerDeps {
  db: Db;
  engine: Pick<TaskEngine, "start" | "cancel" | "registerProfile">;
  nodes: Pick<NodeRegistry, "online" | "acceptsWork" | "helloOf">;
  plugin?: string;
  timeoutMs?: number;
  /** tests: the scripts' part (default lens/chart.ts) */
  charts?: typeof chartFiles;
}

const PREFACE = [
  "这是一次镜头解读的 session。你只有两个工具：kb_read（读这次的材料，只读）和 submit_reading（交回看法）。",
  "没有 shell、没有文件读写、没有网络，也不需要。排盘、起卦都已经由脚本做完，结果在材料里；不要自己排、自己算。",
  "skills/ 下是这门镜头的方法说明，按它的方法看。看完调用一次 submit_reading 就结束。",
  "",
].join("\n");

/** Determine whether a node-advertised agent supports restricted offline lens execution. */
function supportsOffline(a: { kind: string; offline?: boolean }): boolean {
  if (typeof a.offline === "boolean") return a.offline;
  return KNOWN_OFFLINE_AGENTS.has(a.kind);
}

/**
 * Resolve which local offline-capable executor runs a lens session, or explain clearly why none can run
 * (including `agent_probes` reasons and actionable switch hints pointing to `设置 › 模型与路由`).
 */
export function resolveLensExecutor(
  hello: Hello | undefined,
  cfg?: { lens?: ExecutorChoice; harnessKind?: HarnessKind },
): LensExecutorStatus {
  const configured: ExecutorChoice = cfg?.lens ?? executorsConf().lens;
  const harnessKind: HarnessKind = cfg?.harnessKind ?? harnessConf().kind;
  const agents = hello?.agents ?? [];
  const probes = hello?.agent_probes ?? [];
  const probeByKind = new Map(probes.map((p) => [p.kind, p]));
  const allReady = new Set(agents.map((a) => a.kind));
  const offlineReady: string[] = [];
  for (const a of agents) {
    if (supportsOffline(a) && !offlineReady.includes(a.kind)) offlineReady.push(a.kind);
  }

  const switchHint = offlineReady.length > 0
    ? `本机当前可用于镜头的执行器：${offlineReady.join("、")}，可到「设置 › 模型与路由」切换为「自动」或 ${offlineReady[0]}。`
    : "请先在本机安装并登录 agy（推荐）或补齐 Claude Code SDK，再到「设置 › 模型与路由」检查执行器状态。";

  if (configured !== "auto") {
    if (offlineReady.includes(configured)) {
      return { configured, active: configured, ready: true, reason: null };
    }
    const probe = probeByKind.get(configured);
    const notOfflineCapable = probe?.offline === false || (allReady.has(configured) && !offlineReady.includes(configured)) || (configured !== "agy" && configured !== "claude" && probe?.offline !== true);
    if (notOfflineCapable) {
      return {
        configured,
        active: null,
        ready: false,
        reason: `当前镜头执行器设为 ${configured}，但 ${configured} 暂不支持断网受限镜头模式（仅支持 agy / claude）。${switchHint}`,
      };
    }
    const detail = probe?.reason
      ? `当前镜头执行器设为 ${configured}，但本机节点不可用：${probe.reason}。`
      : `当前镜头执行器设为 ${configured}，但本机节点上未检测到可用的 ${configured}。`;
    return { configured, active: null, ready: false, reason: `${detail}${switchHint}` };
  }

  // auto: prefer agy when main harness is agy-acp, otherwise prefer claude, falling back to any other offline-capable executor
  const order = harnessKind === "agy-acp" ? ["agy", "claude"] : ["claude", "agy"];
  const picked = order.find((k) => offlineReady.includes(k)) ?? offlineReady[0] ?? null;
  if (picked) return { configured, active: picked, ready: true, reason: null };

  const probeReasons = probes
    .filter((p) => !p.available && p.reason && (p.offline === true || KNOWN_OFFLINE_AGENTS.has(p.kind)))
    .map((p) => `${p.kind}：${p.reason}`);
  const detail = probeReasons.length
    ? `本机节点没有可用的受限断网执行器（支持 agy / claude）：${probeReasons.join("；")}。`
    : "本机节点没有可用的受限断网执行器（镜头需在断网受限的 agy 或 Claude Code session 中运行）。";
  return { configured, active: null, ready: false, reason: `${detail}${switchHint}` };
}

export function nodeLensRunner(d: LensRunnerDeps): {
  run: LensRunner;
  ready: () => string | null;
  status: () => LensExecutorStatus;
  profile: TaskProfile;
  recover: () => void;
} {
  const pending = new Map<string, Pending>();
  const timeoutMs = d.timeoutMs ?? TIMEOUT_MS;
  const charts = d.charts ?? chartFiles;

  const finish = (task: string, f: (p: Pending) => void) => {
    const p = pending.get(task);
    if (!p || p.done) return;
    p.done = true; clearTimeout(p.timer); pending.delete(task);
    f(p);
  };

  const profile: TaskProfile = {
    offline: true,
    tools: () => TOOLS,
    async call(task: Row, c: ToolCall): Promise<ToolCallRes> {
      const p = pending.get(String(task.id));
      if (!p || p.done) return { text: "error: 这次镜头已经结束了", is_error: true };
      const args = (c.args && typeof c.args === "object" ? c.args : {}) as Record<string, unknown>;
      if (c.name === "kb_read") {
        if (args.path == null || args.path === "") {
          return { text: Object.entries(p.files).map(([k, v]) => `${k}（${v.length} 字）`).join("\n") };
        }
        const key = String(args.path).replace(/^\.?\/+/, "");
        const text = p.files[key];
        if (text == null) return { text: `error: 没有 ${key}。不带 path 调用可以列出有哪些文件。`, is_error: true };
        const off = Math.max(0, Number(args.offset ?? 0) | 0);
        const part = text.slice(off, off + READ_MAX);
        return { text: off + READ_MAX < text.length ? `${part}\n\n（还有，offset=${off + READ_MAX} 接着读）` : part };
      }
      if (c.name === "submit_reading") {
        if (typeof args.reading !== "string" || args.reading.trim().length < 20) return { text: "error: reading 要写成段的看法（至少 20 字）", is_error: true };
        const a: LensAnswer = {
          reading: args.reading,
          notice: Array.isArray(args.notice) ? args.notice.map(String) : [],
          claims: Array.isArray(args.claims) ? args.claims as LensAnswer["claims"] : [],
          // only what the scripts made is frozen, never a file the model wrote
          ...(Object.keys(p.keep).length ? { keep_files: p.keep } : {}),
        };
        finish(String(task.id), (x) => x.ok(a));
        return { text: "收到了，已经写进解读账本。这次就到这里，不用再做别的。" };
      }
      return { text: `error: 这个 session 没有 ${c.name}`, is_error: true };
    },
    // kb_read answers carry birth methods and charts: read-only, safe to run again, so no copy is kept in kv
    cache: (name: string) => name !== "kb_read",
    ended(task: Row, stop: string, error?: string) {
      finish(String(task.id), (p) => p.bad(new Error(error ? `镜头 session 断了：${error}` : `镜头 session 结束了，没交回看法（${stop}）`)));
    },
  };
  d.engine.registerProfile("lens", profile);

  const status = (): LensExecutorStatus => {
    const configured = executorsConf().lens;
    if (!d.nodes.online(LENS_NODE)) return { configured, active: null, ready: false, reason: "本机节点不在线" };
    if (!d.nodes.acceptsWork(LENS_NODE)) return { configured, active: null, ready: false, reason: "本机节点版本太旧，要先升级" };
    return resolveLensExecutor(d.nodes.helloOf(LENS_NODE));
  };

  const ready = (): string | null => status().reason;

  const run: LensRunner = async (job: LensJob) => {
    const t0 = Date.now();
    const st = status();
    const readingId = job.reading.id;
    const traceId = `lens:${readingId}`;
    if (!st.ready || !st.active) {
      const reason = st.reason ?? "镜头执行器未就绪";
      recordTrace(d.db, {
        trace_id: traceId,
        category: "lens",
        actor: `lens:${st.configured}`,
        stage: "ready_check",
        status: "blocked",
        summary: `镜头解读 #${readingId} 阻塞：${reason.slice(0, 80)}`,
        blocker_reason: reason,
        action_hint: "settings:models",
        refs: [`reading:${readingId}`],
        detail: { configured: st.configured, active: st.active },
      });
      throw new Error(reason);
    }
    const chosen = st.active;
    const made = await charts(job, d.plugin ? { plugin: d.plugin, allowBuiltinFallback: true } : {});
    const sf = skillFiles(job.skills, d.plugin);
    const kf = kbFiles(job.lens, d.plugin);
    const builtinGuides: Record<string, string> = {};
    if (Object.keys(sf).length === 0 && Object.keys(kf).length === 0) {
      const guide = getBuiltinLensGuide(job.lens, job.method);
      if (guide) builtinGuides[`skills/${job.lens}-builtin/GUIDE.md`] = `${guide}\n`;
    }
    const files: Record<string, string> = {
      "job.md": PREFACE + job.prompt + "\n",
      ...job.files, ...made.files,
      ...sf,
      ...kf,
      ...builtinGuides,
    };
    // goal stays generic: the material (and any birth data) is only behind kb_read, never in the task row or lane
    const t = d.engine.start({
      goal: `镜头解读 #${job.reading.id}：先用 kb_read 读 job.md，按里面的要求看，最后用 submit_reading 交回。`,
      node: LENS_NODE, agent: chosen, profile: "lens",
    });
    const id = String(t.id);
    recordTrace(d.db, {
      trace_id: traceId,
      category: "lens",
      actor: chosen,
      stage: "dispatch",
      status: "running",
      summary: `镜头解读 #${readingId} 已派发至断网执行器 ${chosen}（任务 ${id}）`,
      duration_ms: Date.now() - t0,
      refs: [`reading:${readingId}`, `task:${id}`],
      detail: { configured: st.configured, active: chosen, task_id: id, offline: true },
    });
    log("lens", "session", { reading: job.reading.id, task: id, agent: chosen, configured: st.configured });
    return await new Promise<LensAnswer>((ok, bad) => {
      const timer = setTimeout(() => {
        finish(id, (p) => p.bad(new Error(`镜头 session 超过 ${Math.round(timeoutMs / 60_000)} 分钟没交回`)));
        void d.engine.cancel(id).catch(() => {});
      }, timeoutMs);
      timer.unref();
      pending.set(id, { reading: Number(job.reading.id), files, keep: made.charts, ok, bad, timer, done: false });
    });
  };

  /** at boot: lens tasks the last process left open have nobody waiting for them (their readings went back to the queue) */
  const recover = () => {
    for (const r of d.db.all<{ id: string }>(`SELECT t.id FROM tasks t JOIN kv ON kv.k = 'task.profile:' || t.id AND kv.v = 'lens' WHERE t.status IN ${LIVE}`)) {
      void d.engine.cancel(r.id).catch((e) => log("lens", "stale task cancel failed", { task: r.id, err: String((e as Error)?.message ?? e).slice(0, 120) }));
    }
  };

  return { run, ready, status, profile, recover };
}
