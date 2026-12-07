// The lens runner (DESIGN §参3, docs/tech/03 · 05): priority chain for deep contextual lens interpretation:
//   1. Local offline node (`agy` / `claude` / `offline: true` adapter) → `interpretation_mode: "offline_llm"`
//      (one task on the hub's own node "local", opened offline with only `lens_read` and `submit_reading`)
//   2. Local loopback Ollama / OpenAI-compatible endpoint (`models.yaml local_lens.enabled && base_url && model`)
//      → `interpretation_mode: "local_ollama"` (strict http:// loopback + DNS IP verification + redirect:"error")
//   3. Explicit opt-in anonymized-structure cloud synthesis (`self.yaml anonymized_cloud_deep_read === true`)
//      → `interpretation_mode: "anonymized_llm"` (abstract chart structure + redacted question ONLY, zero PII)
//   4. Otherwise `ready()` returns an honest reason and `mode: "auto"` falls back cleanly to synchronous `local_engine`.
import type { Db, Row } from "../db/db.ts";
import type { TaskEngine, TaskProfile } from "../tasks/engine.ts";
import type { NodeRegistry } from "../tasks/nodes.ts";
import type { Hello } from "../../../protocol/node/hello.ts";
import type { LensExecutorStatus } from "../../../protocol/api/ledgers.ts";
import type { ToolCall, ToolCallRes } from "../../../protocol/node/v1.ts";
import { executorsConf, harnessConf, localLensConf, peopleConf, selfLensConf, type ExecutorChoice, type HarnessKind } from "../config/load.ts";
import { ownerName } from "../ledgers/conf.ts";
import { log } from "../log.ts";
import { openaiChatUrl } from "../proxy.ts";
import { jsonOf, type TierCall } from "../triage/complete.ts";
import { chartFiles, kbFiles, skillFiles } from "./chart.ts";
import { getBuiltinLensGuide, type ChartData } from "./engines/index.ts";
import type { LensAnswer, LensJob, LensRunner } from "./lens.ts";
import { recordTrace } from "../audit/traces.ts";
import { anonymizeChartForCloud, redactQuestionForCloud, type AnonymizedLensPayload } from "./anonymize.ts";
import { assertLoopbackUrl, isLoopbackIp, loopbackUrlError, type LoopbackDnsLookup } from "./loopback.ts";

export { anonymizeChartForCloud, redactQuestionForCloud, assertLoopbackUrl, isLoopbackIp, loopbackUrlError };
export type { AnonymizedLensPayload, LoopbackDnsLookup };

export const LENS_NODE = "local";
/** Built-in adapters that guarantee restricted offline mode (for backwards compatibility with older nodes omitting `AgentInfo.offline`). */
const KNOWN_OFFLINE_AGENTS = new Set(["claude", "agy"]);
const TIMEOUT_MS = 20 * 60_000;
const LOCAL_OLLAMA_TIMEOUT_MS = 3 * 60_000;
const LOCAL_OLLAMA_MAX_BYTES = 4 * 1024 * 1024;
const READ_MAX = 60_000;
const LIVE = "('queued','running','waiting','waiting_node','interrupted')";

const TOOLS = [
  {
    name: "lens_read",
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

const JSON_CONTRACT_INSTRUCTION = [
  "请仅返回一个合法的 JSON 对象（不要输出多余说明），字段如下：",
  "{",
  '  "reading": "看法正文（写清楚排盘/卦象依据与生活对照提示，不打分、不说死、不下判词，至少 80 字）",',
  '  "notice": ["留意点 1", "留意点 2"],',
  '  "claims": [{ "claim": "可在约定日期回看的观察点", "revisit_at": "YYYY-MM-DD", "look_for": "到时留意什么现实信号" }]',
  "}",
].join("\n");

const DAILY_LIUYAO_FORMAT_HINT = [
  "这是【每日一卦 · 周易精读】，看法建议写到 800～1400 字（留意点 1～2 条，回看点 1 条），按 5 块展开：",
  "1. 卦象总览（本卦、之卦、互卦、动爻与三才层位）；",
  "2. 观象拆解（本卦、互卦、之卦的意象与过渡逻辑）；",
  "3. 原文辞句与白话精讲（引述本卦/之卦卦辞与关键动爻爻辞，讲清取辞依据）；",
  "4. 落到今天（工作、家庭、身体、心的具体留意）；",
  "5. 今日周易小课（挑 1 个与本卦直接相关的可迁移周易基础知识）。",
].join("\n");

interface Pending { reading: number; files: Record<string, string>; keep: Record<string, string>; ok: (a: LensAnswer) => void; bad: (e: Error) => void; timer: NodeJS.Timeout; done: boolean }

export interface LensRunnerDeps {
  db: Db;
  engine: Pick<TaskEngine, "start" | "cancel" | "registerProfile">;
  nodes: Pick<NodeRegistry, "online" | "acceptsWork" | "helloOf">;
  plugin?: string;
  timeoutMs?: number;
  localTimeoutMs?: number;
  /** tests: the scripts' part (default lens/chart.ts) */
  charts?: typeof chartFiles;
  /** Optional chat-tier completion for explicit opt-in anonymized cloud synthesis (`self.yaml anonymized_cloud_deep_read: true`). */
  cloudComplete?: TierCall;
  /** Optional fetch override for tests (loopback Ollama HTTP requests). */
  fetch?: typeof fetch;
  /** Optional dns.lookup override for tests (assertLoopbackUrl). */
  dnsLookup?: LoopbackDnsLookup;
}

const PREFACE = [
  "这是一次镜头解读的 session。你只有两个工具：lens_read（读这次的材料，只读）和 submit_reading（交回看法）。",
  "没有 shell、没有文件读写、没有网络，也不需要。排盘、起卦都已经由脚本做完，结果在材料里；不要自己排、自己算。",
  "skills/ 下是这门镜头的方法说明，按它的方法看。看完调用一次 submit_reading 就结束。",
  "",
].join("\n");

/** Determine whether a node-advertised agent supports restricted offline lens execution. */
function supportsOffline(a: { kind: string; offline?: boolean }): boolean {
  if (typeof a.offline === "boolean") return a.offline;
  return KNOWN_OFFLINE_AGENTS.has(a.kind);
}

function parseJsonAnswer(text: string): Record<string, unknown> {
  // Strip optional reasoning model <think>...</think> wrappers before extracting JSON
  const cleaned = text.replace(/<think>[\s\S]*?<\/think>/gi, "").trim();
  const parsed = jsonOf(cleaned);
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("模型返回不是合法的镜头 JSON 对象");
  }
  return parsed as Record<string, unknown>;
}

function normalizeLensAnswer(raw: unknown, mode: string, keepFiles?: Record<string, string>): LensAnswer {
  const obj = typeof raw === "string"
    ? parseJsonAnswer(raw)
    : (raw && typeof raw === "object" && !Array.isArray(raw) ? raw as Record<string, unknown> : null);
  if (!obj || typeof obj.reading !== "string" || obj.reading.trim().length < 20) {
    throw new Error("模型未交回有效的看法正文（reading 至少 20 字）");
  }
  const notice = Array.isArray(obj.notice) ? obj.notice.map(String).filter((x) => x.trim()) : [];
  const claims = Array.isArray(obj.claims)
    ? (obj.claims as unknown[])
        .filter((c): c is { claim: string; revisit_at?: string; look_for?: string } =>
          Boolean(c && typeof c === "object" && typeof (c as { claim?: unknown }).claim === "string"))
        .map((c) => ({
          claim: c.claim,
          ...(typeof c.revisit_at === "string" ? { revisit_at: c.revisit_at } : {}),
          ...(typeof c.look_for === "string" ? { look_for: c.look_for } : {}),
        }))
    : [];
  return {
    reading: obj.reading.trim(),
    notice,
    claims,
    ...(keepFiles && Object.keys(keepFiles).length ? { keep_files: keepFiles } : {}),
    interpretation_mode: mode,
  };
}

function parseStoredChartData(raw: unknown): ChartData | null {
  if (typeof raw !== "string" || !raw.trim()) return null;
  try {
    const parsed = JSON.parse(raw) as { kind?: unknown } | null;
    if (parsed && (parsed.kind === "bazi" || parsed.kind === "ziwei" || parsed.kind === "liuyao")) {
      return parsed as ChartData;
    }
  } catch { /* ignore */ }
  return null;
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
  const localTimeoutMs = d.localTimeoutMs ?? LOCAL_OLLAMA_TIMEOUT_MS;
  const charts = d.charts ?? chartFiles;
  const fetchFn = d.fetch ?? fetch;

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
      if (c.name === "lens_read") {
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
          interpretation_mode: "offline_llm",
        };
        finish(String(task.id), (x) => x.ok(a));
        return { text: "收到了，已经写进解读账本。这次就到这里，不用再做别的。" };
      }
      return { text: `error: 这个 session 没有 ${c.name}`, is_error: true };
    },
    // lens_read answers carry birth methods and charts: read-only, safe to run again, so no copy is kept in kv
    cache: (name: string) => name !== "lens_read",
    ended(task: Row, stop: string, error?: string) {
      finish(String(task.id), (p) => p.bad(new Error(error ? `镜头 session 断了：${error}` : `镜头 session 结束了，没交回看法（${stop}）`)));
    },
  };
  d.engine.registerProfile("lens", profile);

  const offlineNodeStatus = (): LensExecutorStatus => {
    const configured = executorsConf().lens;
    if (!d.nodes.online(LENS_NODE)) return { configured, active: null, ready: false, reason: "本机节点不在线" };
    if (!d.nodes.acceptsWork(LENS_NODE)) return { configured, active: null, ready: false, reason: "本机节点版本太旧，要先升级" };
    return resolveLensExecutor(d.nodes.helloOf(LENS_NODE));
  };

  /**
   * Priority chain:
   *   1. Local offline node (agy / claude) → offline_llm
   *   2. Local loopback Ollama/OpenAI-compatible endpoint → local_ollama
   *   3. Explicit opt-in anonymized-structure cloud synthesis → anonymized_llm
   *   4. Not ready (returns honest reason; mode="auto" falls back cleanly to local_engine)
   */
  const status = (): LensExecutorStatus => {
    const offline = offlineNodeStatus();
    if (offline.ready && offline.active) return offline;

    const ll = localLensConf();
    let localLensErr: string | null = null;
    if (ll.enabled) {
      if (!ll.base_url || !ll.model) {
        localLensErr = "已开启本地回环镜头模型，但尚未填全 base_url 与 model";
      } else {
        localLensErr = loopbackUrlError(ll.base_url);
        if (!localLensErr) {
          return { configured: offline.configured, active: "local_ollama", ready: true, reason: null };
        }
      }
    }

    if (selfLensConf().anonymized_cloud_deep_read === true && d.cloudComplete) {
      return { configured: offline.configured, active: "anonymized_llm", ready: true, reason: null };
    }

    const reason = localLensErr
      ? `${offline.reason ?? "本机断网执行器未就绪"}；${localLensErr}`
      : offline.reason;
    return { configured: offline.configured, active: null, ready: false, reason };
  };

  const ready = (): string | null => status().reason;

  async function runLocalOllama(job: LensJob, t0: number): Promise<LensAnswer> {
    const ll = localLensConf();
    if (!ll.enabled || !ll.base_url || !ll.model) {
      throw new Error("本地回环镜头模型未启用或未填全 base_url 与 model");
    }
    const validatedUrl = await assertLoopbackUrl(ll.base_url, { lookup: d.dnsLookup });
    const readingId = job.reading.id;
    const traceId = `lens:${readingId}`;

    const made = await charts(job, d.plugin ? { plugin: d.plugin, allowBuiltinFallback: true } : {});
    const guide = getBuiltinLensGuide(job.lens, job.method) ?? "";
    const sf = skillFiles(job.skills, d.plugin);
    const skillText = Object.entries(sf)
      .slice(0, 4)
      .map(([k, v]) => `### ${k}\n${v.slice(0, 8000)}`)
      .join("\n\n");

    const chartSections = Object.entries({ ...job.files, ...made.files })
      .filter(([k]) => k !== "lens-notes.md")
      .slice(0, 8)
      .map(([k, v]) => `### ${k}\n${v.slice(0, 16_000)}`)
      .join("\n\n");

    const systemPrompt = [
      guide,
      skillText,
      JSON_CONTRACT_INSTRUCTION,
    ].filter(Boolean).join("\n\n");

    const userPrompt = [
      job.prompt,
      chartSections ? `## 排盘与材料\n${chartSections}` : "",
      job.files["lens-notes.md"] ? `## 镜头历史笔记（lens-notes.md）\n${job.files["lens-notes.md"].slice(0, 8000)}` : "",
    ].filter(Boolean).join("\n\n");

    const chatUrl = openaiChatUrl(`${validatedUrl.origin}${validatedUrl.pathname}`);
    recordTrace(d.db, {
      trace_id: traceId,
      category: "lens",
      actor: "local_ollama",
      stage: "dispatch",
      status: "running",
      summary: `镜头解读 #${readingId} 已派发至本机回环模型 ${ll.model}`,
      duration_ms: Date.now() - t0,
      refs: [`reading:${readingId}`],
      detail: { model: ll.model, origin: validatedUrl.origin, loopback: true },
    });
    log("lens", "local_ollama", { reading: readingId, model: ll.model, origin: validatedUrl.origin });

    const res = await fetchFn(chatUrl, {
      method: "POST",
      redirect: "error",
      signal: AbortSignal.timeout(localTimeoutMs),
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: ll.model,
        stream: false,
        temperature: 0.4,
        messages: [
          { role: "system", content: systemPrompt },
          { role: "user", content: userPrompt },
        ],
      }),
    });
    if (!res.ok) throw new Error(`本地回环模型返回 HTTP ${res.status}`);
    const rawText = await res.text();
    if (rawText.length > LOCAL_OLLAMA_MAX_BYTES) throw new Error("本地回环模型返回内容过大");
    let body: { choices?: Array<{ message?: { content?: unknown } }> };
    try {
      body = JSON.parse(rawText) as { choices?: Array<{ message?: { content?: unknown } }> };
    } catch {
      throw new Error("本地回环模型未返回合法 JSON 响应");
    }
    const rawContent = body?.choices?.[0]?.message?.content;
    const content = typeof rawContent === "string"
      ? rawContent
      : Array.isArray(rawContent)
        ? rawContent.map((part: unknown) => {
            if (typeof part === "string") return part;
            if (part && typeof part === "object" && typeof (part as { text?: unknown }).text === "string") {
              return (part as { text: string }).text;
            }
            return "";
          }).join("\n")
        : "";
    if (!content.trim()) throw new Error("本地回环模型未返回正文内容");
    return normalizeLensAnswer(content, "local_ollama", made.charts);
  }

  async function runAnonymizedCloud(job: LensJob, t0: number): Promise<LensAnswer> {
    if (selfLensConf().anonymized_cloud_deep_read !== true || !d.cloudComplete) {
      throw new Error("脱敏盘面云端深度解读未开启或主模型不可用");
    }
    const readingId = job.reading.id;
    const traceId = `lens:${readingId}`;

    // Resolve structured ChartData purely locally; NEVER forward job.prompt, job.files, self.yaml, or lens-notes.md!
    let chartData = parseStoredChartData(job.reading.chart_data_json);
    let keepFiles: Record<string, string> | undefined;
    const needsBirthFreeze = job.lens === "bazi" || (job.lens === "ziwei" && job.method !== "zhanbu");
    const hasFrozen = Object.keys(job.files).some((k) => k.startsWith("charts/"));
    if (!chartData || (needsBirthFreeze && !hasFrozen)) {
      const made = await charts(job, d.plugin ? { plugin: d.plugin, allowBuiltinFallback: true } : {});
      if (Object.keys(made.charts).length) keepFiles = made.charts;
      if (!chartData) {
        const jsonCandidate = made.files["charts/chart.json"] ?? made.files["cast.json"] ?? made.files["event/chart.json"];
        chartData = parseStoredChartData(jsonCandidate);
      }
    }
    if (!chartData) {
      throw new Error("缺少结构化盘面数据，无法执行脱敏云端深度解读");
    }

    const ownerNames = [ownerName(), peopleConf().owner?.name]
      .filter((n): n is string => typeof n === "string" && n.trim().length >= 2 && n.trim() !== "我");
    const birthRaw = selfLensConf().birth as { place?: unknown; date?: unknown; time?: unknown } | null;
    const extraPlaces = typeof birthRaw?.place === "string" && birthRaw.place.trim() ? [birthRaw.place.trim()] : [];
    const extraDates = [birthRaw?.date, birthRaw?.time].filter((v): v is string => typeof v === "string" && v.trim().length >= 4);
    const anonymized = anonymizeChartForCloud(chartData, String(job.reading.question ?? ""), ownerNames, {
      places: extraPlaces,
      dates: extraDates,
    });

    const guide = getBuiltinLensGuide(job.lens, job.method) ?? "";
    const horizonFormat = job.reading.horizon === "day" && job.lens === "liuyao"
      ? DAILY_LIUYAO_FORMAT_HINT
      : job.reading.horizon === "day"
        ? "当日看法尽量凝练：看法 300 字以内，留意点 1 条，回看点最多 1 条。"
        : job.reading.horizon === "week"
          ? "本周看法控制在 600 字以内，留意点最多 2 条，回看点最多 2 条。"
          : "";

    const systemPrompt = [
      guide,
      "【隐私说明】下方仅提供已剥离生辰、出生地、姓名与自省笔记的纯抽象盘面结构，请仅据此做温和、平实、可对照生活的深度结构解读。",
      horizonFormat,
      JSON_CONTRACT_INSTRUCTION,
    ].filter(Boolean).join("\n\n");

    const userPrompt = [
      `镜头：${job.lens} · 方法：${job.method}`,
      "以下是脱敏后的抽象盘面结构与脱敏问题（JSON）：",
      JSON.stringify(anonymized, null, 2),
    ].join("\n\n");

    recordTrace(d.db, {
      trace_id: traceId,
      category: "lens",
      actor: "anonymized_llm",
      stage: "dispatch",
      status: "running",
      summary: `镜头解读 #${readingId} 已脱敏派发至主模型（chat 档）深度综合`,
      duration_ms: Date.now() - t0,
      refs: [`reading:${readingId}`],
      detail: { anonymized: true, tier: "chat", lens: job.lens, method: job.method },
    });
    log("lens", "anonymized_llm", { reading: readingId, lens: job.lens, method: job.method });

    const answer = await d.cloudComplete({
      tier: "chat",
      system: systemPrompt,
      user: userPrompt,
      maxTokens: 3000,
      json: true,
      requester: "lens:anonymized",
    });
    return normalizeLensAnswer(answer, "anonymized_llm", keepFiles);
  }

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

    if (st.active === "local_ollama") {
      return await runLocalOllama(job, t0);
    }
    if (st.active === "anonymized_llm") {
      return await runAnonymizedCloud(job, t0);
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
    // goal stays generic: the material (and any birth data) is only behind lens_read, never in the task row or lane
    const t = d.engine.start({
      goal: `镜头解读 #${job.reading.id}：先用 lens_read 读 job.md，按里面的要求看，最后用 submit_reading 交回。`,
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
