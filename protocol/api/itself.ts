// 它自己 on /api/v1 (W5; docs/tech/02 路由表, DESIGN §进 §办2 §底3, §触6.9 P5): what it learned, proposals, usage,
// config and secrets, models, sources, jobs, dream, memory, the request trace (链路). Writes are in write.ts WRITES.
//
// Secrets are write-only (CLAUDE.md 底线, §底3.6): nothing in this file, and nothing any /api/v1 route returns, carries
// a secret value — only the name, whether it is set, and who uses it. A secret write's client_ops row keeps neither
// the value nor a hash of it (02 「写操作和 client_ops」 ※).
import { z } from "zod";
import { ConfigChange, Item, Learned, Proposal, Run } from "./entities.ts";
import { FormFieldError, FormPayload } from "./config-form.ts";
import { Dismissal } from "./ledgers.ts";
import { KbCapability } from "../node/kb.ts";

const seq = z.number().int().nonnegative();
const ms = z.number().int();
const int = z.number().int();
const text = z.string();
const uint = z.string().regex(/^\d{1,15}$/);
const money = z.number();

// ── 学到的 (§进3.2) ─────────────────────────────────────────────────────────────────────────────────────────────

/**
 * GET /api/v1/learned?kind=&status= — 学到的 = learned_items ∪ proposals that are live or kept (a change that is on
 * now is also something it learned). Vetoing a proposal is rolling it back (POST /api/v1/proposals/:id/decide).
 */
export const LearnedQuery = z.object({ kind: z.string().max(20).optional(), status: z.string().max(20).optional() });
export const LearnedRes = z.object({ seq, items: z.array(Learned), live: z.array(Proposal) });
export type LearnedRes = z.infer<typeof LearnedRes>;
/**
 * POST /api/v1/learned/:id/veto — 否掉: memory_edit → forget into archive; example → off the example list; the rest
 * stop being cited. A dismissal (kind learned) blocks the same one; new evidence may raise it once more (§寸1).
 * Confirmed: it counts once the hub says so. 409 (with the item) when it isn't live.
 */
export const VetoReq = z.object({ reason: z.string().max(1000).optional() });
export const VetoRes = z.object({ learned: Learned, dismissal: Dismissal });

// ── proposals (§进2.4, §进3.1) ──────────────────────────────────────────────────────────────────────────────────

/** GET /api/v1/proposals?status= — status: one | open (proposed, held, approved, live; default) | all. */
export const ProposalsQuery = z.object({ status: z.string().max(20).optional() });
export const ProposalsRes = z.object({ seq, proposals: z.array(Proposal) });
export const ProposalRes = z.object({ seq, proposal: Proposal });
/**
 * POST /api/v1/proposals/:id/decide
 *   approve | reject — the same `decide` as its card (approvals), so the first answer from any end wins (409 after);
 *                      reject takes `note` as the reason and writes a dismissal (fingerprint target + problem)
 *   rollback         — a live / kept B change goes back to old_version (my click is the approval), a C change gets a
 *                      revert task; status rolled_back
 * held proposals are answered in the weekly / monthly review; approving one here also releases it ※.
 */
export const ProposalDecideReq = z.object({
  action: z.enum(["approve", "reject", "rollback"]),
  note: z.string().max(1000).optional(),
});
export const ProposalDecideRes = z.object({ proposal: Proposal, dismissal: Dismissal.optional() });

// ── usage (§办2.2, §底3.8) ──────────────────────────────────────────────────────────────────────────────────────

/** GET /api/v1/usage?days= (default 14, at most 92) */
export const UsageQuery = z.object({ days: uint.optional() });
const UsageSum = z.object({
  calls: int.nonnegative(),
  input_tokens: int.nonnegative(),
  output_tokens: int.nonnegative(),
  cache_read: int.nonnegative(),
  /** USD; node rows that couldn't say are left out and counted in `unpriced` */
  cost: money,
  unpriced: int.nonnegative(),
});
export const UsageRes = z.object({
  /** per local day and tier */
  days: z.array(UsageSum.extend({ date: z.string(), tier: z.string().nullable() })),
  /** proxy (through the LLM proxy) | node (agents on their own subscription, self-reported) */
  by_source: z.record(z.string(), UsageSum),
  by_model: z.record(z.string(), UsageSum),
  by_requester: z.record(z.string(), UsageSum),
  by_device: z.record(z.string(), UsageSum),
  /** today against the budgets in models.yaml */
  today: z.object({ cost: money, budget: money.nullable() }),
  /** what node agents report left of their subscriptions: {<node>: {<agent>: {left, resets_at}}} */
  quotas: z.unknown(),
});
export type UsageRes = z.infer<typeof UsageRes>;

/** GET /api/v1/runs/:id/requests — 链路: the model requests one run made, with tokens, cache and cost. */
export const RequestRow = z.object({
  id: z.string(), ts: ms, run_id: z.string().nullable(), tier: z.string().nullable(), model: z.string().nullable(),
  input_tokens: int.nullable(), output_tokens: int.nullable(), cache_read: int.nullable(), cache_write: int.nullable(),
  cost: money.nullable(), status: int.nullable(), ms: int.nullable(),
  /** prompt / tools / skills versions the request was built from */
  versions: z.record(z.string(), z.string()),
  /** the whole request, gzip in a blob (already redacted by the proxy) */
  body_ref: z.string().nullable(),
});
export const RunRequestsRes = z.object({ requests: z.array(RequestRow) });

/**
 * GET /api/v1/runs?lane=&before= — every lane's runs, newest first, at most 100 (the old 会话 › 流水). Lanes with a
 * thread are better read there; this also covers triage, draft, outlet and the other lanes without one.
 */
export const RunsQuery = z.object({ lane: z.string().max(200).optional(), before: z.string().max(100).optional() });
export const RunsRes = z.object({ seq, runs: z.array(Run), next_before: z.string().nullable() });
/** GET /api/v1/runs/:id — one run and its items. */
export const RunRes = z.object({ seq, run: Run, items: z.array(Item) });

/** GET /api/v1/overview — 它自己 › 状态: the tiles of the old status page, computed on read. */
export const OverviewRes = z.object({
  seq,
  today: z.object({
    cost: money, budget: money.nullable(), calls: int.nonnegative(),
    approvals_pending: int.nonnegative(),
    /** proactive messages today against the daily cap (§寸2) */
    proactive: int.nonnegative(), proactive_cap: int.nullable(),
  }),
  running: z.object({ runs: int.nonnegative(), tasks: int.nonnegative() }),
  /** channels, source plugins, relay, inbox / outbox, Sentinel: one line each */
  health: z.array(z.object({ name: z.string(), ok: z.boolean(), detail: text.nullable(), at: ms.nullable() })),
  /** 没发出去的 */
  undelivered: z.array(z.object({ id: z.string(), ts: ms, to: text.nullable(), error: text.nullable(), approval_id: z.string().nullable() })),
  /** 巡检在报: recent Sentinel alerts */
  alerts: z.array(z.object({ ts: ms, kind: z.string(), text })),
  memory: z.object({ pages: int.nonnegative(), last_commit: z.object({ sha: z.string(), at: ms, subject: text }).nullable() }),
});

// ── config (§触6.6, the old console's editor) ───────────────────────────────────────────────────────────────────

/** GET /api/v1/config — the files I can edit, and which have a form. */
export const ConfigFile = z.object({
  file: z.string(), title: text, exists: z.boolean(), hash: z.string().nullable(), form: z.boolean(), mtime: ms.nullable(),
  /** self.yaml: edited from 读 › 命盘 (GET /api/v1/self/profile), owner only */
  owner: z.boolean(),
});
export const ConfigListRes = z.object({ files: z.array(ConfigFile) });

/**
 * GET /api/v1/config/:file — the raw YAML. secrets.env is never one of these files: secrets are only listed by name
 * (GET /api/v1/secrets). A `secret:` reference inside a file is a name, not a value.
 */
export const ConfigRawRes = z.object({
  file: z.string(), yaml: text, hash: z.string(), exists: z.boolean(),
  history: z.array(z.object({ sha: z.string(), at: ms, subject: text })),
});
/**
 * PUT /api/v1/config/:file { yaml, hash, ack? } — locked by hash. Same checks as the form: 409 (ConfigRefused) when
 * the file changed since it was opened (`hash` = current) or when it widens a limit I haven't acknowledged
 * (`need_ack`; resend with `ack` = those keys); 422 with `errors` when it doesn't validate.
 */
export const ConfigPutReq = z.object({
  yaml: z.string().max(1_000_000),
  hash: z.string().min(1).max(100),
  ack: z.array(z.string().max(200)).max(100).optional(),
});
/** PUT /api/v1/config/:file/form { values, hash, ack? } — the form's save. POST …/form/preview takes { values, hash }. */
export const FormSaveReq = z.object({
  values: z.unknown(),
  hash: z.string().min(1).max(100),
  ack: z.array(z.string().max(200)).max(100).optional(),
});
export const FormPreviewReq = z.object({ values: z.unknown(), hash: z.string().min(1).max(100) });
/** 200 after a form save: the form as it is now, whether anything changed, which limits it widened (acknowledged). */
export const FormSaveRes = FormPayload.extend({ changed: z.boolean(), widened: z.array(z.string()) });
export const ConfigSaveRes = z.object({ file: z.string(), hash: z.string(), changed: z.boolean(), widened: z.array(z.string()) });
/** 409 / 422 body of a config write. */
export const ConfigRefused = z.object({
  error: z.string(),
  /** stale: the file as it is now */
  hash: z.string().optional(),
  /** widening not acknowledged yet: what it widens (the same keys go back in `ack`) */
  need_ack: z.array(z.string()).optional(),
  errors: z.array(FormFieldError).optional(),
});
/** POST /api/v1/config/:file/rollback { sha } — back to that version (a new commit; widening rules apply). */
export const ConfigRollbackReq = z.object({ sha: z.string().regex(/^[0-9a-f]{7,64}$/), ack: z.array(z.string().max(200)).max(100).optional() });
/** GET /api/v1/config/changes?file=&before= — newest first, at most 100. */
export const ConfigChangesQuery = z.object({ file: z.string().max(100).optional(), before: uint.optional() });
export const ConfigChangesRes = z.object({ seq, changes: z.array(ConfigChange), next_before: z.string().nullable() });

// ── secrets: write-only ─────────────────────────────────────────────────────────────────────────────────────────

/** A secret's name: what secrets.env and `secret:` references use. */
export const SECRET_NAME = z.string().regex(/^[A-Z][A-Z0-9_]{1,63}$/);
/** GET /api/v1/secrets — names only. */
export const SecretInfo = z.object({
  name: z.string(),
  set: z.boolean(),
  /** endpoints, source plugins, channels that reference it */
  used_by: z.array(z.string()),
  /** false: can't be set from a client (keys the link itself depends on); the hub's CLI only */
  settable: z.boolean(),
});
export const SecretsRes = z.object({ secrets: z.array(SecretInfo) });
/**
 * PUT /api/v1/secrets/:name { value } — one line, ≤ 8192 chars. Confirmed. The value goes to secrets.env and nowhere
 * else: not logs, not events, not client_ops, not the admin notice (that one says the name only).
 * DELETE /api/v1/secrets/:name — clear it.
 */
export const SecretPutReq = z.object({ value: z.string().min(1).max(8192).regex(/^[^\r\n\0]+$/) });
/** Both answer this: the name and whether it is set now. Never the value. */
export const SecretRes = z.object({
  name: z.string(),
  set: z.boolean(),
  /** PUT: true = it replaced an earlier value; DELETE: true = there was one to clear */
  replaced: z.boolean(),
});
export type SecretRes = z.infer<typeof SecretRes>;

// ── models (§办2) ───────────────────────────────────────────────────────────────────────────────────────────────

export const HarnessModelOption = z.object({
  id: z.string(),
  name: z.string(),
});
export type HarnessModelOption = z.infer<typeof HarnessModelOption>;

export const HarnessInfo = z.object({
  kind: z.enum(["pi", "agy-acp"]),
  binary: z.string().nullable(),
  model: z.string().nullable(),
  thought_level: z.enum(["low", "medium", "high", "xhigh"]).nullable(),
  tier_models: z.record(z.string(), z.string()).optional(),
  triage_via_harness: z.boolean(),
  triage_model: z.string().nullable(),
  sandbox: z.boolean(),
  include_default_customizations: z.boolean(),
  agy_available: z.boolean(),
  agy_version: z.string().nullable(),
  agy_models: z.array(HarnessModelOption),
});
export type HarnessInfo = z.infer<typeof HarnessInfo>;

export const ExecutorChoice = z.enum(["auto", "agy", "claude", "codex", "pi"]);
export type ExecutorChoice = z.infer<typeof ExecutorChoice>;

export const ExecutorsInfo = z.object({
  worker: ExecutorChoice,
  lens: ExecutorChoice,
});
export type ExecutorsInfo = z.infer<typeof ExecutorsInfo>;

/** GET /api/v1/models — tiers, endpoints (base_url masked, key by name only), budgets, optional harness & executors. Edit models.yaml via config. */
export const ModelsRes = z.object({
  tiers: z.array(z.object({
    name: z.string(), endpoint: z.string().nullable(), model: z.string().nullable(), price: z.unknown(), today: money,
  })),
  endpoints: z.array(z.object({
    name: z.string(), auth: z.string().nullable(), key_ref: z.string().nullable(), key_set: z.boolean(), base_url: z.string().nullable(),
  })),
  budgets: z.unknown(),
  hash: z.string(),
  harness: HarnessInfo.optional(),
  executors: ExecutorsInfo.optional(),
});
/** PUT /api/v1/models/:tier { model, hash } — switch one tier's model (a models.yaml write: hash-locked, 409 like config). */
export const TierModelReq = z.object({ model: z.string().regex(/^[\w./:@-]{2,120}$/), hash: z.string().min(1).max(100) });

/**
 * POST /api/v1/models/probe — read-only connectivity check and model catalog discovery against an upstream LLM
 * endpoint (either a saved endpoint from models.yaml or an unsaved draft). Ephemeral `api_key` is never logged, stored
 * or echoed; all errors are redacted.
 */
export const ModelProbeReq = z.object({
  endpoint: z.string().min(1).max(64).optional(),
  base_url: z.string().min(1).max(500).optional(),
  auth: z.enum(["bearer", "x-api-key"]).optional(),
  key_ref: SECRET_NAME.optional(),
  api_key: z.string().min(1).max(8192).regex(/^[^\r\n\0]+$/).optional(),
});
export type ModelProbeReq = z.infer<typeof ModelProbeReq>;
export const DiscoveredModel = z.object({
  id: z.string(),
  name: text.nullable().optional(),
  owned_by: text.nullable().optional(),
});
export type DiscoveredModel = z.infer<typeof DiscoveredModel>;
export const ModelProbeRes = z.object({
  ok: z.boolean(),
  status: int.nullable(),
  latency_ms: int.nonnegative(),
  path: z.string().nullable(),
  models: z.array(DiscoveredModel),
  error: text.nullable(),
});
export type ModelProbeRes = z.infer<typeof ModelProbeRes>;

// ── connectors: Feishu status & QR onboarding / lark-cli user auth ──────────────────────────────────────────────

/** Summary of discovered Feishu groups and observer review gate status. */
export const FeishuGroupsSummary = z.object({
  reviewed: z.boolean(),
  default_act: z.enum(["always", "when_mentioned", "digest", "disabled"]),
  total: int.nonnegative(),
  always: int.nonnegative(),
  digest: int.nonnegative(),
  disabled: int.nonnegative(),
});
export type FeishuGroupsSummary = z.infer<typeof FeishuGroupsSummary>;

/** GET /api/v1/connectors/feishu/status — live Feishu bot + lark-cli user identity readiness. */
export const FeishuConnectorStatusRes = z.object({
  app_configured: z.boolean(),
  bot_connected: z.boolean(),
  mode: z.enum(["live", "shadow", "off"]),
  lark_cli_installed: z.boolean(),
  lark_user_ready: z.boolean(),
  lark_hint: text.nullable().optional(),
  lark_bot_ready: z.boolean().optional(),
  lark_app_id_masked: z.string().nullable().optional(),
  lark_open_id: z.string().nullable().optional(),
  lark_user_name: z.string().nullable().optional(),
  lark_reused_host_home: z.boolean().optional(),
  groups: FeishuGroupsSummary.optional(),
});
export type FeishuConnectorStatusRes = z.infer<typeof FeishuConnectorStatusRes>;

/** POST /api/v1/connectors/feishu/groups/review — explicit owner confirmation to enable Feishu group observation. */
export const FeishuGroupsReviewReq = z.object({
  default: z.enum(["always", "when_mentioned"]),
});
export type FeishuGroupsReviewReq = z.infer<typeof FeishuGroupsReviewReq>;

export const FeishuGroupsReviewRes = z.object({
  ok: z.literal(true),
  groups: FeishuGroupsSummary,
});
export type FeishuGroupsReviewRes = z.infer<typeof FeishuGroupsReviewRes>;

/** POST /api/v1/connectors/feishu/sync-lark — sync existing lark-cli login (open_id + App ID) into hub config/secrets. */
export const FeishuSyncLarkReq = z.object({
  ack: z.array(z.string().min(1).max(400)).max(50).optional(),
});
export type FeishuSyncLarkReq = z.infer<typeof FeishuSyncLarkReq>;

export const FeishuSyncLarkRes = z.object({
  ok: z.literal(true),
  app_id_synced: z.boolean(),
  app_id_masked: z.string().nullable(),
  open_id_synced: z.boolean(),
  open_id: z.string().nullable(),
  needs_app_secret: z.boolean(),
});
export type FeishuSyncLarkRes = z.infer<typeof FeishuSyncLarkRes>;

export const FeishuQrMode = z.enum(["lark-login", "app-register"]);
export type FeishuQrMode = z.infer<typeof FeishuQrMode>;

/** POST /api/v1/connectors/feishu/qr/start — launch a short-TTL QR login / app-register flow on the hub. */
export const FeishuQrStartReq = z.object({
  mode: FeishuQrMode.optional(),
});
export type FeishuQrStartReq = z.infer<typeof FeishuQrStartReq>;

export const FeishuQrStartRes = z.object({
  flow_id: z.string().min(1).max(64),
  url: z.string().min(1).max(2000),
  expires_at: ms,
  mode: FeishuQrMode,
});
export type FeishuQrStartRes = z.infer<typeof FeishuQrStartRes>;

/** GET /api/v1/connectors/feishu/qr/:id — read-only poll; NEVER returns app_secret or raw tokens. */
export const FeishuQrPollRes = z.object({
  status: z.enum(["pending", "ready", "applied", "expired", "error"]),
  app_id_masked: text.nullable().optional(),
  open_id: text.nullable().optional(),
  error: text.nullable().optional(),
});
export type FeishuQrPollRes = z.infer<typeof FeishuQrPollRes>;

/** POST /api/v1/connectors/feishu/qr/:id/apply — user-confirmed persist with WidenAck + Feishu hot-reload. */
export const FeishuQrApplyReq = z.object({
  ack: z.array(z.string().min(1).max(400)).max(50).optional(),
});
export type FeishuQrApplyReq = z.infer<typeof FeishuQrApplyReq>;

export const FeishuQrApplyRes = z.object({
  ok: z.boolean(),
  applied: z.array(z.string()),
  mode: FeishuQrMode,
});
export type FeishuQrApplyRes = z.infer<typeof FeishuQrApplyRes>;

// ── sources, jobs, dream, health, groups ────────────────────────────────────────────────────────────────────────

const LastRun = z.object({ at: ms, ok: z.boolean(), n: int.nonnegative(), err: text.optional() });
/** GET /api/v1/sources — 信息源 and how each last ran. */
export const SourcesRes = z.object({
  sources: z.array(z.object({
    id: z.string(), kind: z.string(), title: text.nullable(), enabled: z.boolean(), every: z.string().nullable(),
    last: LastRun.nullable(), next: ms.nullable(),
    /** secrets it needs that aren't set (names) */
    missing: z.array(z.string()),
  })),
});
/** POST /api/v1/sources/:id/run — run it now. */
export const RunNowRes = z.object({ queued: z.boolean(), at: ms });

/** GET /api/v1/jobs — 定时任务 (jobs.yaml) with next and last. */
export const JobsRes = z.object({
  jobs: z.array(z.object({
    name: z.string(), when: z.string().nullable(), enabled: z.boolean(), next: ms.nullable(),
    /** err: why it failed (one line, redacted) */
    last: z.object({ at: ms, outcome: z.string(), err: text.optional() }).nullable(),
    /** the last run failed or the check skipped it */
    failing: z.boolean(),
  })),
});
/** POST /api/v1/jobs/:name/run — run it now (重跑). */

/**
 * GET /api/v1/dream — the three numbers (jobs.yaml dream row; loosening any of them is widening, edited through the
 * jobs.yaml form ※) and what the last dream did.
 */
export const DreamRes = z.object({
  limits: z.object({ max_delete: z.number(), max_add: int, archive_days: int }),
  last: z.object({
    at: ms,
    commits: z.array(z.object({ sha: z.string(), subject: text })),
    added: int.nonnegative(), deleted: int.nonnegative(), archived: int.nonnegative(),
    notes: z.array(text),
    /** it told me something about it (a push or a line in the brief) */
    sent: z.boolean(),
  }).nullable(),
});

/** GET /api/v1/health?weeks= (default 8) — the weekly 体检 numbers improve works from (§进2). */
export const HealthQuery = z.object({ weeks: uint.optional() });
export const HealthRes = z.object({
  metrics: z.array(z.object({ key: z.string(), label: text, better: z.enum(["up", "down"]).nullable() })),
  weeks: z.array(z.object({ week: z.string(), values: z.record(z.string(), z.number().nullable()) })),
});

/** GET /api/v1/groups — group chats on the channels and whether it listens (§触2.5). */
export const GroupsRes = z.object({
  groups: z.array(z.object({
    id: z.string(), channel: z.string(), name: text, mode: z.string(), external: z.boolean(), sensitive: z.boolean(),
    last_msg_at: ms.nullable(),
  })),
});
/**
 * POST /api/v1/groups/:id { mode, ack? } — off | mention | always. Listening more than before is widening: 409
 * ConfigRefused with need_ack until `ack: true`.
 */
export const GroupModeReq = z.object({ mode: z.enum(["off", "mention", "always"]), ack: z.boolean().optional() });
export const GroupModeRes = z.object({ id: z.string(), mode: z.string(), widened: z.boolean() });

// ── memory (§读1) ───────────────────────────────────────────────────────────────────────────────────────────────

/** GET /api/v1/memory/log?before= — agent-home commits, newest first. */
export const MemoryLogQuery = z.object({ before: z.string().max(64).optional() });
export const MemoryLogRes = z.object({
  commits: z.array(z.object({ sha: z.string(), at: ms, subject: text, files: z.array(z.string()), by: z.string().nullable() })),
  next_before: z.string().nullable(),
});
/** GET /api/v1/memory/pages?q= — pages, with visibility (owner | work | shared). self/ pages are owner. */
export const MemoryPagesQuery = z.object({ q: z.string().max(200).optional() });
export const MemoryPage = z.object({
  path: z.string(), title: text.nullable(), summary: text.nullable(), visibility: z.string().nullable(), mtime: ms.nullable(),
  bytes: int.nullable(),
});
export const MemoryPagesRes = z.object({ pages: z.array(MemoryPage) });
/** GET /api/v1/memory/page?path= */
export const MemoryPageQuery = z.object({ path: z.string().min(1).max(300) });
export const MemoryPageRes = z.object({ page: MemoryPage, text });
/** GET /api/v1/memory/search?q= */
export const MemorySearchQuery = z.object({ q: z.string().min(1).max(200) });
export const MemorySearchRes = z.object({ hits: z.array(z.object({ path: z.string(), title: text.nullable(), snippet: text })) });
/** GET /api/v1/memory/commits/:sha — one commit's diff (large ones as a blob). */
export const MemoryCommitRes = z.object({
  sha: z.string(), at: ms, subject: text, diff: text.nullable(), diff_ref: z.string().nullable(),
});
/** POST /api/v1/memory/rollback { sha } — undo that commit (a new revert commit). */
export const MemoryRollbackReq = z.object({ sha: z.string().regex(/^[0-9a-f]{7,64}$/) });
export const MemoryRollbackRes = z.object({ sha: z.string(), reverted: z.string() });
/** GET /api/v1/memory/kb-status — live status of the connected Knowledge Base node (from online nodes.extra_json). */
export const MemoryKbStatusRes = z.object({
  connected: z.boolean(),
  nodeId: z.string().nullable(),
  nodeName: text.nullable().optional(),
  kb: KbCapability.nullable(),
});
export type MemoryKbStatusRes = z.infer<typeof MemoryKbStatusRes>;

const qBool = z.enum(["0", "1", "true", "false"]);

/** GET /api/v1/memory/kb-query — owner-only live read query proxied to the online KB node (progressive search / claims / recent / outline). */
export const MemoryKbQueryQuery = z.object({
  tool: z.enum(["kb_overview", "kb_search", "kb_claims", "kb_recent", "kb_browse", "kb_people", "kb_read_chunk", "kb_outline"]),
  q: z.string().max(200).optional(),
  /** kb_read_chunk / kb_outline: which document (a timeline item's `kb:<artifact_id>` ref, #107) */
  artifact_id: z.string().max(240).optional(),
  status: z.enum(["active", "superseded", "disputed", "rejected", "all"]).optional(),
  domain: z.string().max(80).optional(),
  limit: z.coerce.number().int().min(1).max(30).optional(),
  chunk_id: z.coerce.number().int().positive().optional(),
  entity_id: z.string().max(240).optional(),
  include_legacy: z.union([z.boolean(), qBool]).optional(),
  include_superseded: z.union([z.boolean(), qBool]).optional(),
  include_drafts: z.union([z.boolean(), qBool]).optional(),
});
export const MemoryKbQueryRes = z.object({
  ok: z.boolean(),
  connected: z.boolean(),
  nodeId: z.string().nullable().optional(),
  hitCount: z.number().int().nonnegative().optional(),
  text: z.string().optional(),
  error: z.string().optional(),
});
export type MemoryKbQueryRes = z.infer<typeof MemoryKbQueryRes>;

// ── KB Claim Governance Kanban Board (v0.27) ────────────────────────────────────────────────────────────────────

export const KbGovernanceStage = z.enum(["inbox", "active", "disputed", "verified", "superseded", "rejected", "archived"]);
export type KbGovernanceStage = z.infer<typeof KbGovernanceStage>;

export const KbBoardClaim = z.object({
  claim_id: z.string(),
  entity_id: z.string().nullable().optional(),
  topic: text,
  text,
  kb_status: z.string(),
  stage: KbGovernanceStage,
  note: text.nullable().optional(),
  doc_date: z.string().nullable().optional(),
  superseded_by: text.nullable().optional(),
  updated_by: z.string().nullable().optional(),
  updated_at: ms.nullable().optional(),
});
export type KbBoardClaim = z.infer<typeof KbBoardClaim>;

/** GET /api/v1/memory/kb-board?entity_id=&stage=&q=&limit= — Kanban governance view over KB claims. */
export const KbBoardQuery = z.object({
  entity_id: z.string().max(240).optional(),
  stage: KbGovernanceStage.optional(),
  q: z.string().max(200).optional(),
  limit: z.coerce.number().int().min(1).max(200).optional(),
});
export type KbBoardQuery = z.infer<typeof KbBoardQuery>;

export const KbBoardRes = z.object({
  seq,
  connected: z.boolean(),
  error: text.nullable().optional(),
  stages: z.array(KbGovernanceStage),
  claims: z.array(KbBoardClaim),
  counts: z.record(z.string(), int.nonnegative()),
});
export type KbBoardRes = z.infer<typeof KbBoardRes>;

/** POST /api/v1/memory/kb-claim-stage — move a KB claim to a governance stage with optional owner note. */
export const KbClaimGovernanceReq = z.object({
  claim_id: z.string().trim().min(1).max(240),
  entity_id: z.string().trim().max(240).optional(),
  stage: KbGovernanceStage,
  note: z.string().max(2000).optional(),
});
export type KbClaimGovernanceReq = z.infer<typeof KbClaimGovernanceReq>;

export const KbClaimGovernanceRes = z.object({
  ok: z.boolean(),
  claim_id: z.string(),
  entity_id: z.string().nullable(),
  stage: KbGovernanceStage,
  note: text.nullable(),
  updated_by: z.string(),
  updated_at: ms,
});
export type KbClaimGovernanceRes = z.infer<typeof KbClaimGovernanceRes>;
