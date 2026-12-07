// zod schemas for the config repo files (DESIGN §触5.3; key changes Y11 in docs/tech/03 「配置键变化」). Every save is
// validated against these before it is written. Unknown keys pass through, so a newer file never breaks an older hub.
// Changing a key = change this file, form-specs.ts and widening.ts in the same PR; hub/test/config.test.ts fails when
// the schema and the form drift apart in either direction.
import { isIP } from "node:net";
import { z } from "zod";
import { birthIssues } from "./birth.ts";
import { SPECIALIST_DOMAINS, SPECIALIST_ID_RE, SPECIALIST_TIERS, validateSpecialistInstructions } from "./specialists.ts";

/** Synchronous loopback-only http:// check for models.yaml local_lens.base_url (zero external egress, §参3). */
function localLensUrlError(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  let u: URL;
  try { u = new URL(trimmed); } catch { return "本地回环端点 URL 格式无效"; }
  if (u.protocol !== "http:") return "本地回环端点仅允许 http:// 回环地址（禁止 https 或其他协议）";
  if (u.username || u.password) return "本地回环端点 URL 严禁包含用户名或密码";
  const bare = u.hostname.toLowerCase().replace(/^\[|\]$/g, "");
  if (bare === "localhost" || bare === "::1" || (isIP(bare) === 4 && bare.startsWith("127."))) return null;
  return "本地回环端点仅允许 localhost、127.x.x.x 或 [::1]，禁止外网或局域网地址";
}

const price = z.object({ in: z.number().min(0), out: z.number().min(0), cache_read: z.number().min(0).optional(), cache_write: z.number().min(0).optional() });
const tier = z.object({
  endpoint: z.string().min(1), model: z.string().min(1), price: price.optional(),
  context: z.number().int().positive().optional(), max_tokens: z.number().int().positive().optional(),
  // a reasoning model left unbounded can spend the whole output thinking (08 「W6 导入演练」); set, the proxy caps it
  thinking_budget: z.number().int().positive().optional(),
  // R7: a per-day alert line in calls; reaching it alerts and the tier keeps working (03 proxy 「预算只告警」)
  daily_alert: z.number().int().min(0).optional(),
}).passthrough();
const activation = z.enum(["always", "when_mentioned", "digest", "disabled"]);
const hhmm = z.string().regex(/^([01]?\d|2[0-3]):[0-5]\d$/, "HH:MM");
const waitMin = z.number().min(0).max(1440);   // past a day the morning report has already told me
const secretName = z.string().regex(/^[A-Z][A-Z0-9_]*$/);

/** §触1.1 route-table categories (04 push_queue.cat) plus the two night_allow names the design uses (07-touch 「push」) */
export const PUSH_CATS = [
  "ask", "approval", "owner_followup", "agent_followup", "alert_security", "alert_ops", "notice", "task_end", "morning",
  "tidy", "fyi", "suggestion", "reflect", "task", "due_ask",
] as const;
export const DEFAULT_SENSITIVE_WORDS = ["HR", "人事", "薪酬", "绩效", "财务", "法务", "董事会"];
export const DEFAULT_REACTION_ACK_EMOJIS = ["OK", "Get", "THUMBSUP", "DONE", "APPLAUSE", "CHECK", "JIAYI", "ROGER"];
export const REACTION_ACK_LEVELS = ["reply", "decide"] as const;
export const EXECUTOR_CHOICES = ["auto", "agy", "claude", "codex", "pi"] as const;
export const MCP_GROUPS = ["calendar", "mail", "docs", "code", "knowledge", "custom"] as const;
export const MCP_TRANSPORTS = ["stdio", "http"] as const;
export const MCP_ENGINES = ["agy", "claude", "codex", "pi", "acp"] as const;
export const MCP_CONFLICT_POLICIES = ["untread", "native"] as const;
/** Reserved built-in bridge names that user entries must not shadow (case-insensitive) */
export const RESERVED_MCP_IDS = new Set(["untread", "ut", "sbot", "untread-kb", "ut-kb", "sbot-kb"]);
/** Core link/channel secrets statically refused at schema time (runtime also enforces full ownSecrets() incl. model key_refs) */
export const FORBIDDEN_MCP_SECRETS = new Set(["RELAY_TOKEN", "RELAY_REMOTE_TOKEN", "FEISHU_APP_ID", "FEISHU_APP_SECRET", "FCM_PRIVATE_KEY"]);
export const MCP_ID_RE = /^[a-z0-9][a-z0-9_-]{0,47}$/i;

const envVarName = z.string().regex(/^[A-Za-z_][A-Za-z0-9_]{0,63}$/, "合法环境变量名（字母或下划线开头）");
const SENSITIVE_KEY_RE = /(?:SECRET|TOKEN|PASSWORD|PASSWD|API_KEY|PRIVATE_KEY|AUTHORIZATION|COOKIE)/i;
const INLINE_SECRET_VAL_RE = /^(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{16,}|xox[abposr]-[A-Za-z0-9-]{10,}|Bearer\s+\S+)/i;

/**
 * Defaults as the code reads them; never wider than what ran before (docs/tech 「底线」: entries and permissions off).
 * #94 (my call, 「先能力，后受控」): agy's owner turns default to `controlled` and load the machine's own agy
 * customizations; what that lets through is classified per request in runner/agy-acp.ts.
 */
export const DEFAULTS = {
  gate: {
    sensitive_words: DEFAULT_SENSITIVE_WORDS, approval_ttl_hours: 12, send_by_hours: 2, proactive_daily_cap: 6,
    improve_alert_usd: 3, attention: { wait_minutes: 30, escalate_wait_minutes: 0 },
    // §底3.4 稳住对方: fixed lines (never model text) the other side gets when a reply waits for my approval, and when it times out ※
    hold_text: "收到～这个我得先确认一下，晚点回你。", hold_timeout_text: "不好意思，这个我晚点亲自回你。",
    push: {
      quiet_minutes: 5, max_delay_minutes: 30, night: { from: "22:30", to: "08:00", awake_minutes: 30 },
      night_allow: ["owner_followup", "task", "due_ask", "alert_security"] as string[],
      presence: { enabled: true, away_seconds: 180 }, snooze_tonight: "20:00", suggestions: { agent_daily: 3, expire_days: 7 },
    },
  },
  models: {
    run_output_tokens: 60000,
    expert_daily_alert: 20,
    harness: {
      kind: "pi" as "pi" | "agy-acp",
      binary: "agy",
      model: "gemini-4-neon",
      thought_level: "high" as "low" | "medium" | "high" | "xhigh",
      triage_via_harness: true,
      triage_model: "gemini-4-hydrogen-low",
      sandbox: false,
      include_default_customizations: true,
      // #94 / PD-01: bold = 用户亲手轮次默认放手干活（仅显式配置的 review_patterns 弹审批卡）；controlled / strict 为可选保守档
      permission_mode: "bold" as "bold" | "controlled" | "strict",
      review_patterns: [] as string[],
    },
    executors: {
      worker: "auto" as (typeof EXECUTOR_CHOICES)[number],
      lens: "auto" as (typeof EXECUTOR_CHOICES)[number],
      // #295: the user chose workspace-auto as the local worker default (reads, edits and ordinary commands inside the
      // task's directory run without a card; red lines and dangerous ops still ask). strict stays one switch away.
      worker_permission: "workspace-auto" as "strict" | "workspace-auto",
    },
    local_lens: {
      enabled: false,
      base_url: "",
      model: "",
    },
  },
  dream: { max_delete: 0.2, max_add: 6, archive_days: 90 },
  measure: {
    fade_days: 180, see_off_after: 3, restore_after: 2,
    settle: { matter_quiet_days: 90, topic_days: 14, followup_days: 90, ledger_days: 90 },
    ease_flip: 2, infer_min_convs: 2, dismiss_window: 50, breaker: 3, stuck_minutes: 20, tidy_wait_minutes: 30,
  },
  console: { relay: { enabled: false }, mcp_open: false, mcp_local: false, fcm: { enabled: false } },
  sources: {
    feishu: {
      dm: false,
      draft: {
        group: true,
        dm: true,
      },
      reaction_ack: {
        enabled: true,
        emojis: DEFAULT_REACTION_ACK_EMOJIS,
        levels: ["reply"] as ("reply" | "decide")[],
      },
    },
  },
  channels: { outlets: { main: ["client", "feishu:dm"], admin: ["client", "feishu:chat:admin"] } },
  mcp: {
    inject_untread: true,
    conflict_policy: "untread" as (typeof MCP_CONFLICT_POLICIES)[number],
    soft_tool_limit: 40,
    servers: [] as unknown[],
  },
  specialists: {
    specialists: [] as unknown[],
  },
};

const pushSchema = z.object({
  quiet_minutes: z.number().min(0).optional(),
  max_delay_minutes: z.number().min(0).optional(),
  night: z.object({ from: hhmm.optional(), to: hhmm.optional(), awake_minutes: z.number().min(0).optional() }).passthrough().optional(),
  night_allow: z.array(z.enum(PUSH_CATS)).optional(),
  presence: z.object({ enabled: z.boolean().optional(), away_seconds: z.number().int().min(0).optional() }).passthrough().optional(),
  snooze_tonight: hhmm.optional(),
  suggestions: z.object({ agent_daily: z.number().int().min(0).optional(), expire_days: z.number().int().min(1).optional() }).passthrough().optional(),
}).passthrough();

const settle = z.object({
  matter_quiet_days: z.number().int().min(1).optional(), topic_days: z.number().int().min(1).optional(),
  followup_days: z.number().int().min(1).optional(), ledger_days: z.number().int().min(1).optional(),
}).passthrough();
// ranges kept from the old top-level keys; the new knobs only need to make sense (no upper limits nobody asked for)
const fadeDays = z.number().int().min(30).max(3650), seeOff = z.number().int().min(2).max(10), restore = z.number().int().min(1).max(10);
const measure = z.object({
  fade_days: fadeDays.optional(), see_off_after: seeOff.optional(), restore_after: restore.optional(), settle: settle.optional(),
  ease_flip: z.number().int().min(1).optional(), infer_min_convs: z.number().int().min(1).optional(),
  dismiss_window: z.number().int().min(1).optional(), breaker: z.number().int().min(1).optional(),
  stuck_minutes: z.number().min(1).optional(), tidy_wait_minutes: z.number().min(0).optional(),
}).passthrough();

// wss:// to a host; plain ws:// only to loopback (a relay on the same machine, tests and smoke) ※
const relayHubUrl = z.string().regex(/^(wss:\/\/[^\s/]+|ws:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?)\/\S*\/hub$/, "wss://主机名/…/v1/hub");
const outlet = z.string().regex(/^(client|[a-z][a-z0-9_-]*(:[A-Za-z0-9_:.-]+)?)$/, "client 或 渠道[:目标]，比如 feishu:dm");

export const SCHEMAS: Record<string, z.ZodType> = {
  "models.yaml": z.object({
    harness: z.object({
      kind: z.enum(["pi", "agy-acp"]).optional(),
      binary: z.string().min(1).optional(),
      model: z.string().min(1).optional(),
      thought_level: z.enum(["low", "medium", "high", "xhigh"]).optional(),
      tier_models: z.object({
        chat: z.string().min(1).optional(),
        work: z.string().min(1).optional(),
        light: z.string().min(1).optional(),
        expert: z.string().min(1).optional(),
        bulk: z.string().min(1).optional(),
      }).passthrough().optional(),
      triage_via_harness: z.boolean().optional(),
      triage_model: z.string().min(1).optional(),
      sandbox: z.boolean().optional(),
      include_default_customizations: z.boolean().optional(),
      permission_mode: z.enum(["bold", "controlled", "strict"]).optional(),
      review_patterns: z.array(z.string().min(1)).optional(),
    }).passthrough().optional(),
    executors: z.object({
      worker: z.enum(EXECUTOR_CHOICES).optional(),
      lens: z.enum(EXECUTOR_CHOICES).optional(),
      worker_permission: z.enum(["strict", "workspace-auto"]).optional(),
    }).passthrough().optional(),
    local_lens: z.object({
      enabled: z.boolean().optional(),
      base_url: z.string().optional(),
      model: z.string().optional(),
    }).passthrough().superRefine((ll, ctx) => {
      if (ll.base_url) {
        const err = localLensUrlError(ll.base_url);
        if (err) ctx.addIssue({ code: "custom", path: ["base_url"], message: err });
      }
    }).optional(),
    endpoints: z.record(z.string(), z.object({ base_url: z.string().min(1), auth: z.enum(["bearer", "x-api-key"]), key_ref: secretName }).passthrough()).optional(),
    tiers: z.object({ chat: tier.optional(), work: tier.optional(), light: tier.optional(), expert: tier.optional(), bulk: tier.optional() }).passthrough().optional(),
    // R7: both are alert lines now; nothing is refused when they are reached
    budgets: z.object({ run_output_tokens: z.number().int().positive().optional(), daily_cost: z.number().positive().optional() }).passthrough().optional(),
    // 09 `ut import`: run refuses when plan's estimate is over max_usd (unless --accept-cost); the rates make the estimate
    import: z.object({
      max_usd: z.number().min(0).optional(), per_message_usd: z.number().min(0).optional(),
      per_event_usd: z.number().min(0).optional(), per_raw_import_usd: z.number().min(0).optional(),
    }).passthrough().optional(),
  }).passthrough().superRefine((m, ctx) => {
    const isAgy = m.harness?.kind === "agy-acp";
    if (!isAgy) {
      if (!m.endpoints) ctx.addIssue({ code: "custom", path: ["endpoints"], message: "使用内置 Pi 时必须配置 endpoints" });
      if (!m.tiers) ctx.addIssue({ code: "custom", path: ["tiers"], message: "使用内置 Pi 时必须配置 tiers" });
      for (const reqTier of ["chat", "work", "light"] as const) {
        if (!m.tiers?.[reqTier]) ctx.addIssue({ code: "custom", path: ["tiers", reqTier], message: `缺少 ${reqTier} 档模型配置` });
      }
    }
    for (const [name, t] of Object.entries(m.tiers ?? {}) as [string, { endpoint?: string } | undefined][])
      if (t?.endpoint && !m.endpoints?.[t.endpoint]) ctx.addIssue({ code: "custom", path: ["tiers", name, "endpoint"], message: `no endpoint named ${t.endpoint}` });
  }),
  "people.yaml": z.object({
    // which channel IDs are me. Feishu is one channel among others (§触6.6), so no ID is required; none = nobody is me there
    owner: z.object({ name: z.string().optional(), ids: z.object({ feishu: z.string().regex(/^ou_/).optional(), wechat: z.string().optional() }).passthrough().optional() }).passthrough().optional(),
  }).passthrough(),
  "groups.yaml": z.object({
    reviewed: z.boolean().optional(), default: activation.optional(),
    groups: z.record(z.string().regex(/^oc_/), z.object({ name: z.string().optional(), activation: activation.optional(), reply: z.string().optional() }).passthrough()).nullable().optional(),
  }).passthrough(),
  "gate.yaml": z.object({
    sensitive_words: z.array(z.string().min(1)).optional(), approval_ttl_hours: z.number().positive().optional(), send_by_hours: z.number().positive().optional(),
    proactive_daily_cap: z.number().int().min(0).optional(),
    hold_text: z.string().min(1).max(500).optional(), hold_timeout_text: z.string().min(1).max(500).optional(),   // §底3.4
    improve_alert_usd: z.number().min(0).optional(),   // R7: replay alert line; the replay always finishes
    // §读2.4: how long a raised message waits for me to respond by myself; places: chat_id | source id | source:where | feishu_dm
    attention: z.object({ wait_minutes: waitMin.optional(), escalate_wait_minutes: waitMin.optional(), places: z.record(z.string().min(1), waitMin).nullable().optional() }).passthrough().nullable().optional(),
    push: pushSchema.optional(),   // §触1.1
    // still accepted (LEGACY below): improve_budget_usd → improve_alert_usd; expert_daily_limit → models tiers.expert.daily_alert;
    // daily_budget_usd → merged into models budgets.daily_cost (the smaller alert wins)
    improve_budget_usd: z.number().min(0).optional(),
    expert_daily_limit: z.number().int().min(0).optional(),
    daily_budget_usd: z.number().positive().optional(),
  }).passthrough(),
  "jobs.yaml": z.record(z.string().regex(/^[a-z][a-z0-9_]*$/), z.object({
    every: z.enum(["day", "week", "month"]), at: hhmm, weekday: z.number().int().min(0).max(6).optional(), day: z.number().int().min(1).max(31).optional(),
    do: z.string().min(1), lane: z.string().optional(), text: z.string().optional(), quota: z.boolean().optional(),
    enabled: z.boolean().optional(), retry_hours: z.number().positive().optional(),
    // 03 timers 「check 契约」: run on the local node first; exit 0 with no output = nothing to do, skip the model
    check: z.string().min(1).optional(),
    // dream (§读1.3): share of lines one night may delete, net lines it may add, days .archive/ keeps
    max_delete: z.number().min(0).max(1).optional(), max_add: z.number().int().min(0).optional(), archive_days: z.number().int().min(0).optional(),
  }).passthrough()).nullable(),
  "repos.yaml": z.record(z.string(), z.object({ url: z.string().min(1), branch: z.string().optional() }).passthrough()).nullable(),
  // 06 「开关」: every switch here opens something to the outside, so all default off and turning one on is a widening
  "console.yaml": z.object({
    relay: z.object({
      enabled: z.boolean().optional(), url: relayHubUrl.optional(),
      // S7-M2: a second relay the hub also registers with (a VPS one for the phone while `url` is the loopback one);
      // its own switch, own token (RELAY_REMOTE_TOKEN), off by default. Turning it on is a widening.
      remote: z.object({ enabled: z.boolean().optional(), url: relayHubUrl.optional() }).passthrough().optional(),
    }).passthrough().optional(),
    mcp_open: z.boolean().optional(),
    // #94: only the node on the hub's own machine may call the MCP ad hoc (system column, like a task); remote nodes still need mcp_open
    mcp_local: z.boolean().optional(),
    fcm: z.object({ enabled: z.boolean().optional() }).passthrough().optional(),
  }).passthrough(),
  // 03 「outbox 和出口组」: replaces feishu.yaml. Chat ids are instance data and live only on the server.
  "channels.yaml": z.object({
    outlets: z.object({ main: z.array(outlet).optional(), admin: z.array(outlet).optional() }).catchall(z.array(outlet)).optional(),
    feishu: z.object({
      admin_chat: z.string().regex(/^oc_/).optional(), workbench_chat: z.string().regex(/^oc_/).optional(),
      // 09 「测试 home 里的飞书」: shadow = no long connection, no card callbacks, send() only logs
      mode: z.enum(["live", "shadow"]).optional(),
      // #94: the workbench is a group only I am in; its topics then see personal things like my DM (turn.ts)
      workbench_private: z.boolean().optional(),
      // S7-M3 (§触6.3): urgent cards carry an 「在 App 里打开」 untread://item/<entity>:<id> button; off unless I turn it on
      app_links: z.boolean().optional(),
    }).passthrough().nullable().optional(),
  }).passthrough(),
  // 03 backup: who can read the nightly backup (an age public key; the private key never touches the hub)
  "backup.yaml": z.object({
    recipient: z.string().regex(/^age1[0-9a-z]{58,}$/, "age 公钥，age1 开头").optional(),   // X25519 (62 chars) or the longer hybrid kind
    to_nodes: z.array(z.string().min(1)).optional(),
  }).passthrough(),
  // §读5.1, §寸3, §寸4, §寸8: birth data for the lenses and the measure defaults. Only I change these.
  "self.yaml": z.object({
    month: z.enum(["gregorian", "solar_term"]).optional(),
    measure: measure.optional(),
    // old top-level keys, still accepted (LEGACY); measure.* wins when both are set
    see_off_after: seeOff.optional(), restore_after: restore.optional(), fade_days: fadeDays.optional(),
    birth: z.object({}).passthrough().superRefine((b, ctx) => {
      for (const i of birthIssues(b)) ctx.addIssue({ code: "custom", path: [i.path], message: i.message });
    }).optional(),
    lenses: z.record(z.string(), z.object({
      enabled: z.boolean().optional(),
      profile: z.object({ cast: z.enum(["dayan", "coins", "time", "random"]).optional(), notes: z.string().max(500).optional() }).passthrough().optional(),
    }).passthrough()).optional(),
    // §参3 / §读5.1: explicit opt-in to send strictly anonymized chart structures to hub's chat tier (default OFF; flipping to true is a widening)
    anonymized_cloud_deep_read: z.boolean().default(false).optional(),
  }).passthrough().nullable(),
  // §读2.1 信息源
  "sources.yaml": z.object({
    feishu: z.object({
      dm: z.boolean().optional(),
      draft: z.object({
        group: z.boolean().optional(),
        dm: z.boolean().optional(),
      }).passthrough().nullable().optional(),
      reaction_ack: z.object({
        enabled: z.boolean().optional(),
        emojis: z.array(z.string().min(1)).optional(),
        levels: z.array(z.enum(REACTION_ACK_LEVELS)).optional(),
      }).passthrough().nullable().optional(),
    }).passthrough().nullable().optional(),
    sources: z.array(z.object({
      id: z.string().regex(/^[a-z][a-z0-9_-]{1,31}$/, "小写字母开头，字母数字 _ -，2～32 个字符"), kind: z.enum(["git", "fetch", "command", "feishu-mail"]),
      every: z.string().regex(/^\d+[mhd]$/, "像 15m、2h、1d").optional(), domain: z.enum(["work", "personal"]).optional(), enabled: z.boolean().optional(),
      repo: z.string().optional(), url: z.string().regex(/^https?:\/\//, "http(s) 地址").optional(),
      run: z.string().regex(/^[a-z0-9][a-z0-9_-]*$/, "插件目录名：小写字母数字 _ -").optional(),
      env: z.array(secretName).max(8).optional(), args: z.record(z.string(), z.any()).optional(),
    }).passthrough().superRefine((s, ctx) => {
      const need: Record<string, string> = { git: "repo", fetch: "url", command: "run" };
      const k = need[s.kind];
      if (k && !(s as Record<string, unknown>)[k]) ctx.addIssue({ code: "custom", path: [k], message: `${s.kind} 要写 ${k}` });
    })).nullable().optional(),
    // Y5: never read these, whatever else says so. Adding narrows; removing an entry is a widening
    exclude: z.object({ chats: z.array(z.string().min(1)).optional(), persons: z.array(z.string().min(1)).optional(), mails: z.array(z.string().min(1)).optional() }).passthrough().nullable().optional(),
  }).passthrough().nullable().superRefine((c, ctx) => {
    const ids = (c?.sources ?? []).map((s) => s.id);
    const dup = ids.find((id, i) => ids.indexOf(id) !== i);
    if (dup) ctx.addIssue({ code: "custom", path: ["sources"], message: `id 重复：${dup}` });
  }),
  // #145 (AR-05): single-source-of-truth external MCP registry dispatched across engines
  "mcp.yaml": z.object({
    /** 默认向外部引擎注入 UnTread 上下文与受控只读 KB 桥接（主对话 untread shim / 节点任务 sbot MCP） */
    inject_untread: z.boolean().optional(),
    /** 与各引擎本机原装同名 MCP 冲突时的优先级：untread（默认，以本清单为准）| native（保留本机原装） */
    conflict_policy: z.enum(MCP_CONFLICT_POLICIES).optional(),
    /** 单轮活跃工具数软提醒线（默认 40，仅记提醒与 trace，不阻断运行） */
    soft_tool_limit: z.number().int().min(5).max(500).optional(),
    servers: z.array(z.object({
      id: z.string().regex(/^[a-z][a-z0-9_-]{1,31}$/, "小写字母开头，字母数字 _ -，2～32 个字符"),
      enabled: z.boolean().optional(),
      group: z.enum(MCP_GROUPS).optional(),
      transport: z.enum(MCP_TRANSPORTS).optional(),
      // stdio fields
      command: z.string().min(1).max(500).regex(/^[^\r\n\0]+$/).optional(),
      args: z.array(z.string().min(1).max(1000)).max(32).optional(),
      env: z.record(envVarName, z.string().max(1000)).optional(),
      // streamable http fields
      url: z.string().regex(/^https?:\/\/[^\s]+$/, "http(s) 地址").max(1000).optional(),
      headers: z.record(z.string().min(1).max(100), z.string().max(1000)).optional(),
      bearer_secret: secretName.optional(),
      // Hub-local secret references (names in secrets.env ONLY, never plaintext, NEVER sent across /node/v1)
      secret_env: z.array(secretName).max(16).optional(),
      secret_env_map: z.record(envVarName, secretName).optional(),
      // Node-local host environment variable name allowlist (resolved from node's own childEnv() at spawn time)
      host_env_refs: z.array(envVarName).max(12).optional(),
      // governance & routing
      write_capable: z.boolean().optional(),
      allow_in_jobs: z.boolean().optional(),
      engines: z.array(z.enum(MCP_ENGINES)).optional(),
      estimated_tools: z.number().int().min(1).max(200).optional(),
    }).passthrough().superRefine((s, ctx) => {
      if (RESERVED_MCP_IDS.has(s.id.toLowerCase())) {
        ctx.addIssue({ code: "custom", path: ["id"], message: `${s.id} 是内置上下文/知识库保留名，请换用其他名称` });
      }
      const tr = s.transport ?? "stdio";
      if (tr === "stdio" && !s.command?.trim()) {
        ctx.addIssue({ code: "custom", path: ["command"], message: "stdio 要写 command" });
      }
      if (tr === "http") {
        if (!s.url?.trim()) ctx.addIssue({ code: "custom", path: ["url"], message: "http 要写 url" });
        else {
          try {
            const u = new URL(s.url);
            if (u.username || u.password) {
              ctx.addIssue({ code: "custom", path: ["url"], message: "url 中严禁内嵌账号密码，请改用 bearer_secret" });
            }
          } catch {
            ctx.addIssue({ code: "custom", path: ["url"], message: "合法的 http(s) URL" });
          }
        }
      }
      for (const [k, v] of Object.entries(s.env ?? {})) {
        if (SENSITIVE_KEY_RE.test(k) || INLINE_SECRET_VAL_RE.test(v)) {
          ctx.addIssue({ code: "custom", path: ["env", k], message: "机密凭证严禁明文写入 env，请存入「模型与密钥」并在 secret_env 中按名称引用" });
        }
      }
      for (const [k, v] of Object.entries(s.headers ?? {})) {
        if (/^(?:authorization|x-api-key|proxy-authorization|cookie)$/i.test(k) || INLINE_SECRET_VAL_RE.test(v)) {
          ctx.addIssue({ code: "custom", path: ["headers", k], message: "鉴权头严禁明文写入 headers，请存入「模型与密钥」并在 bearer_secret 中按名称引用" });
        }
      }
      const allRefs = [...(s.secret_env ?? []), ...Object.values(s.secret_env_map ?? {}), ...(s.bearer_secret ? [s.bearer_secret] : [])];
      for (const ref of allRefs) {
        if (FORBIDDEN_MCP_SECRETS.has(ref) || /^FCM_/.test(ref)) {
          ctx.addIssue({ code: "custom", path: ["secret_env"], message: `${ref} 是系统核心通信密钥，不能授权给外部 MCP` });
        }
      }
      for (const ref of s.host_env_refs ?? []) {
        if (FORBIDDEN_MCP_SECRETS.has(ref) || /^FCM_/.test(ref) || /^(?:UT|SBOT)_/.test(ref)) {
          ctx.addIssue({ code: "custom", path: ["host_env_refs"], message: `${ref} 是系统保留环境变量，不能写入 host_env_refs` });
        }
      }
    })).nullable().optional(),
  }).passthrough().superRefine((c, ctx) => {
    const ids = (c?.servers ?? []).map((s) => s.id.toLowerCase());
    const dup = ids.find((id, i) => ids.indexOf(id) !== i);
    if (dup) ctx.addIssue({ code: "custom", path: ["servers"], message: `id 重复：${dup}` });
  }),
  // #189 (PD-05): declarative lightweight Specialist Profiles (usable via task_start(specialist) and direct sidebar chat)
  "specialists.yaml": z.object({
    specialists: z.array(z.object({
      id: z.string().regex(SPECIALIST_ID_RE, "小写字母开头，字母数字 _ -，2～32 个字符"),
      name: z.string().trim().min(1).max(60),
      description: z.string().trim().min(1).max(300),
      instructions: z.string().trim().min(1).max(20_000),
      domain: z.enum(SPECIALIST_DOMAINS).optional(),
      readonly: z.boolean().optional(),
      agent: z.enum(EXECUTOR_CHOICES).optional(),
      tier: z.enum(SPECIALIST_TIERS).optional(),
      mcp_servers: z.array(z.string().regex(MCP_ID_RE, "合法的 MCP 服务名")).max(32).optional(),
      enabled: z.boolean().optional(),
    }).passthrough().superRefine((sp, ctx) => {
      const err = validateSpecialistInstructions(sp.instructions);
      if (err) ctx.addIssue({ code: "custom", path: ["instructions"], message: err });
    })).nullable().optional(),
  }).passthrough().nullable().superRefine((c, ctx) => {
    const ids = (c?.specialists ?? []).map((s) => s.id.toLowerCase());
    const dup = ids.find((id, i) => ids.indexOf(id) !== i);
    if (dup) ctx.addIssue({ code: "custom", path: ["specialists"], message: `id 重复：${dup}` });
  }),
};

export const CONFIG_FILES = Object.keys(SCHEMAS);
/** files whose root may be empty (a map of entries) */
export const NULLABLE_ROOT = new Set(["jobs.yaml", "repos.yaml"]);

/** Old keys the schema still accepts so an old file keeps parsing; the form leaves them out (form test skips them). */
export const LEGACY: Record<string, Record<string, string>> = {
  "gate.yaml": { improve_budget_usd: "改叫 improve_alert_usd", expert_daily_limit: "读成 models.yaml tiers.expert.daily_alert", daily_budget_usd: "并进 models.yaml budgets.daily_cost，取小的" },
  "self.yaml": { see_off_after: "改到 measure", restore_after: "改到 measure", fade_days: "改到 measure" },
};
/** Keys the schema names that have their own page instead of the generic form. */
export const OWN_PAGE: Record<string, Record<string, string>> = {
  "self.yaml": { birth: "生活 › 出生信息", lenses: "镜头设置", anonymized_cloud_deep_read: "生活 › 出生信息与镜头" },
};

export function parseConfig(file: string, value: unknown) {
  const s = SCHEMAS[file];
  if (!s) throw new Error(`unknown config file ${file}`);
  return s.safeParse(value ?? (NULLABLE_ROOT.has(file) ? null : {}));
}
