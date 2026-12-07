// Approvals (§底3.2, §底3.3, §办3.3; 03 approvals). Only I decide: a client device, or a channel callback whose operator
// is my id in people.yaml. A decision is one transaction: check state and draft_version → set state → decided_by →
// what follows (send → one outbox row with the approved text; plan → an `approval` event back in the lane;
// glance/ask → answer_json and a row in the task's lane `task:<id>`, which tasks/engine.ts carries back to the
// session: durable, so an answer given while the node is away still arrives when it is back).
import type { Db, Row } from "./db/db.ts";
import { gateConf, jobsConf, peopleConf } from "./config/load.ts";
import { awaitAuthCode, enqueue, toOutlet, type OutboxRow, type OutletGroup, type Settled } from "./outbox.ts";
import { enqueue as pushEnqueue } from "./push/queue.ts";
import { ingest } from "./inbox.ts";
import { localStamp, wallTime } from "./time.ts";
import { redact, redactDeep } from "./tools/redact.ts";
import { log } from "./log.ts";
import { assertLoud } from "./import/quiet.ts";
import { recordTrace } from "./audit/traces.ts";
import { touchThread } from "./api/threads.ts";
import { itemStart } from "./items.ts";
import { channel as channelOf } from "./channels/registry.ts";
import { OWNER_DM_KEY, OWNER_DM_LANE } from "./channels/feishu/state.ts";

export type ApprovalKind = "send" | "plan" | "glance" | "ask" | "proposal" | "rollback";

export interface SendCardMeta {
  place?: string;
  sender_name?: string;
  trigger_text?: string;
  recent_lines?: string[];
  link?: string;
  to_label?: string;
  as_identity?: "user" | "bot";
  draft?: string;
  checks_hits?: string[];
  revise_notes?: string;
  after_lines?: string[];
  expires_at?: number | null;
  can_redraft?: boolean;
  revise_hint?: boolean;
}

/** Channel-neutral card (03): clients draw it, channel plugins render it their way. */
export interface Card {
  approval_id: number; kind: ApprovalKind; title: string; lines: string[]; question: string;
  /** what a click must match (decide's optimistic lock); channels carry it back with the click */
  draft_version: number;
  options: { id: string; label: string; recommended?: boolean; cost?: string }[];
  detail?: { kind: "cmd" | "path" | "args" | "diff"; text: string; folded: boolean };
  status?: string;
  /** Structured metadata for channel-native rich layouts (e.g. Feishu Card JSON 2.0 send approval card, #164). */
  send_meta?: SendCardMeta;
}

export interface ApprovalSpec {
  kind: ApprovalKind; title: string; draft?: string; origin_lane?: string; run_id?: string; requester?: string;
  channel?: string; target?: Record<string, unknown>; as_identity?: "bot" | "user";
  request?: Record<string, unknown>; options?: { id: string; label: string; kind?: string }[]; context?: Record<string, unknown>;
  task_id?: string; attempt?: number; session_ref?: string; tool_use_id?: string;
  trigger?: { chat?: string; msg_id?: string; ts?: number };
  /** §底3.4 commitment check result, shown on the card */
  checks?: { hits: string[] };
  /** which outlet group shows the card (default admin; improve sends review / outlook proposals to main, §进2.4) */
  outlet?: OutletGroup;
  /** when submitting a redraft of an existing card, reject insertion if that card already left pending */
  redraft_of?: number;
}

/** What follows when a card of this kind leaves `pending` (decided, expired, superseded, invalidated), inside the same tx. */
export type CardClosed = (db: Db, a: Row, status: string) => void;
const closedHooks = new Map<string, Set<CardClosed>>();
/** Register a listener for card closure (returns unsubscribe fn). improve/proposals.ts and runner/agy-acp.ts register here. */
export function onCardClosed(kind: ApprovalKind, fn: CardClosed): () => void {
  let set = closedHooks.get(kind);
  if (!set) {
    set = new Set();
    closedHooks.set(kind, set);
  }
  set.add(fn);
  return () => {
    set.delete(fn);
    if (set.size === 0) closedHooks.delete(kind);
  };
}
const closed = (db: Db, a: Row, status: string) => {
  const set = closedHooks.get(String(a.kind));
  if (!set || set.size === 0) return;
  for (const fn of [...set]) fn(db, a, status);
};

const HOUR = 3600_000;

/** §底3.3 expiry: send = send_by_hours; plan and the rest = approval_ttl_hours; glance/ask wait without a timeout. */
function expiresAt(kind: ApprovalKind, now: number): number | null {
  const g = gateConf();
  if (kind === "glance" || kind === "ask") return null;
  if (kind === "send") return now + g.send_by_hours * HOUR;
  if (kind === "proposal") return now + 72 * HOUR;
  return now + g.approval_ttl_hours * HOUR;
}

const OPTIONS: Record<string, Card["options"]> = {
  send: [{ id: "approve", label: "发", recommended: true }, { id: "reject", label: "不发" }],
  plan: [{ id: "approve", label: "可以", recommended: true }, { id: "reject", label: "不要" }],
  proposal: [{ id: "approve", label: "批" }, { id: "reject", label: "不批" }],
  rollback: [{ id: "approve", label: "回滚" }, { id: "reject", label: "不回滚" }],
};

/**
 * Text a runner, guard or the hub writes when a run failed or was blocked. It is never a draft to send in the user's
 * name (#105: an intercept notice once became a draft for a project group).
 */
const NOT_A_DRAFT = [
  /安全边界拦截/,
  /这一轮(?:有操作(?:被|没放行)|出错了)/,
  /拒绝：(?:这条命令或路径碰到了|只读排查\s*UnTread)/,
  /只有用户亲手发的一轮能用原生工具/,
  /他人会话与外部群起草不可使用原生工具/,
  /本轮未返回文本内容/,
  /^Antigravity\s*\(agy acp\)\s*启动失败/i,
  /^error:/i,
  /^agy acp /i,
  /^（(?:已停下|已分条发出)）$/,
];

/** Why this text can't be a send draft, or undefined when it can. */
export function draftProblem(draft: string | null | undefined): string | undefined {
  const t = (draft ?? "").trim();
  if (!t) return "草稿是空的";
  if (NOT_A_DRAFT.some((re) => re.test(t))) return "起草那一轮出错或被拦下了，产出的是系统提示，不是要发的话";
  return undefined;
}

/** A send whose draft is unusable becomes a reminder: the context and the link, no send button (#105). */
function asReminder(s: ApprovalSpec, why: string): ApprovalSpec {
  const { draft: _d, checks: _c, as_identity: _i, ...rest } = s;
  return { ...rest, kind: "glance", title: `要你自己回 · ${s.title.replace(/^回复\s*·\s*/, "")}`, options: [{ id: "ok", label: "知道了" }],
    context: { ...(s.context ?? {}), not_drafted: why } };
}

/** What a triage card (and the like) carries in context_json; all optional, all shown as data. */
interface CardContext {
  chat_name?: string; chat_mode?: string; sender_name?: string; trigger_text?: string; context_text?: string; in_thread?: boolean; link?: string;
  hold?: boolean; matter?: string; not_drafted?: string;
}

const OPAQUE_ID_RE = /^(?:oc|ou|om|on|cli)_[a-zA-Z0-9_-]{6,}$/;

function placeLabelOf(name: string, chatMode?: string, inThread?: boolean): string {
  const clean = clip(name, 40);
  if (chatMode === "p2p") return `私聊「${clean}」`;
  return `群「${clean}」${inThread ? "（话题内）" : ""}`;
}

function lookupChatInfo(db: Db, channel: string | undefined, rawTo: string): { name?: string; chatMode?: string } {
  const id = rawTo.trim();
  if (!id) return {};
  const prefixed = channel ? `${channel}:${id}` : id;
  try {
    const row = db.one<{ name: string | null; chat_mode: string | null }>(
      "SELECT name, chat_mode FROM chats WHERE chat_id = ? OR chat_id = ? LIMIT 1",
      id,
      prefixed,
    );
    const name = row?.name?.trim();
    if (name) return { name, chatMode: row?.chat_mode?.trim() || undefined };
  } catch { /* chats table optional in minimal test DBs */ }
  try {
    const msg = db.one<{ surface: string | null; raw_json: string | null }>(
      "SELECT surface, raw_json FROM messages WHERE chat_id = ? ORDER BY ts DESC LIMIT 1",
      id,
    );
    if (msg?.raw_json) {
      const raw = JSON.parse(msg.raw_json) as { chat_name?: unknown; sender_name?: unknown };
      const name = typeof raw.chat_name === "string" && raw.chat_name.trim() && raw.chat_name.trim() !== "私聊"
        ? raw.chat_name.trim()
        : undefined;
      if (name) return { name, chatMode: msg.surface === "feishu:p2p" ? "p2p" : "group" };
    }
  } catch { /* ignore */ }
  if (id.startsWith("ou_")) {
    try {
      const msg = db.one<{ raw_json: string | null }>(
        "SELECT raw_json FROM messages WHERE sender_id = ? AND raw_json IS NOT NULL ORDER BY ts DESC LIMIT 1",
        id,
      );
      if (msg?.raw_json) {
        const raw = JSON.parse(msg.raw_json) as { sender_name?: unknown };
        const name = typeof raw.sender_name === "string" ? raw.sender_name.trim() : "";
        if (name) return { name, chatMode: "p2p" };
      }
    } catch { /* ignore */ }
  }
  return {};
}

/** Resolve raw channel IDs (e.g. `oc_...`, `ou_...`) into business-readable chat/person names before storing or pushing an approval. */
function humanizeSendApproval(db: Db, s: ApprovalSpec): ApprovalSpec {
  const target = s.target ?? {};
  const rawTo = String(target.to ?? target.chat ?? target.chat_id ?? "").trim();
  const ctx = (s.context ?? {}) as CardContext & Record<string, unknown>;
  const existingName = typeof ctx.chat_name === "string" && ctx.chat_name.trim()
    ? ctx.chat_name.trim()
    : typeof target.name === "string" && target.name.trim()
      ? target.name.trim()
      : undefined;
  const looked = rawTo ? lookupChatInfo(db, s.channel, rawTo) : {};
  const chatName = existingName ?? looked.name;
  const chatMode = (typeof ctx.chat_mode === "string" && ctx.chat_mode.trim() ? ctx.chat_mode.trim() : undefined)
    ?? looked.chatMode
    ?? (String(target.surface ?? "").includes("p2p") ? "p2p" : undefined);

  let title = String(s.title ?? "").trim();
  const rawIsOpaque = OPAQUE_ID_RE.test(rawTo);
  if (chatName) {
    const readableTitle = chatMode === "p2p" ? `发给 ${clip(chatName, 40)}（私聊）` : `发到群「${clip(chatName, 40)}」`;
    if (!title || (rawTo && (title === `发给 ${rawTo}` || title === rawTo))) {
      title = readableTitle;
    } else if (rawIsOpaque && title.includes(rawTo)) {
      title = title.replaceAll(rawTo, placeLabelOf(chatName, chatMode));
    }
  } else if (rawIsOpaque && (!title || title === `发给 ${rawTo}` || title.includes(rawTo))) {
    const ch = channelDisplayName(s.channel);
    title = title && title !== `发给 ${rawTo}` && title !== rawTo
      ? title.replaceAll(rawTo, `${ch}会话`)
      : `发到${ch}会话（未收录群名）`;
  }

  const nextContext: Record<string, unknown> = {
    ...ctx,
    ...(chatName ? { chat_name: chatName } : {}),
    ...(chatMode ? { chat_mode: chatMode } : {}),
  };
  const nextTarget = chatName && !target.name ? { ...target, name: chatName } : s.target;
  return {
    ...s,
    title,
    ...(nextTarget ? { target: nextTarget } : {}),
    ...(Object.keys(nextContext).length ? { context: nextContext } : {}),
  };
}

const clip = (s: unknown, n: number) => {
  const t = String(s ?? "").replace(/\s+/g, " ").trim();
  return t.length > n ? `${t.slice(0, n)}…` : t;
};

function contextOf(a: Row): CardContext {
  try { return a.context_json ? (JSON.parse(String(a.context_json)) as CardContext) : {}; } catch { return {}; }
}

/** 【上下文】 who said what where, the last few lines around it, the link to the original message. */
function contextSection(c: CardContext): string | undefined {
  const out: string[] = [];
  const place = c.chat_name ? placeLabelOf(c.chat_name, c.chat_mode, c.in_thread) : "";
  if (place || c.sender_name) out.push(`来源：${[place, c.sender_name ? clip(c.sender_name, 30) : ""].filter(Boolean).join(" · ")}`);
  if (c.trigger_text) out.push(`原话：${clip(c.trigger_text, 300)}`);
  const recent = String(c.context_text ?? "").split("\n").map((l) => l.trim()).filter(Boolean).slice(-3);
  if (recent.length) out.push("近期：", ...recent.map((l) => `· ${clip(l, 160)}`));
  if (c.link) out.push(`原消息：${c.link}`);
  return out.length ? ["【上下文】", ...out].join("\n") : undefined;
}

/** 【回完做啥】 what approving (or not) leads to, as the code actually does it. */
function afterSection(a: Row, c: CardContext): string {
  const out: string[] = [];
  if (a.kind === "send") {
    if (c.trigger_text || a.origin_lane === "triage") {
      out.push(`批了：${a.as_identity === "user" ? "用你的身份" : ""}${c.in_thread ? "在原话题里" : ""}回到原处，这条「要你回」随之关闭${c.matter ? `，继续挂在「${clip(c.matter, 40)}」上跟踪` : ""}；对方再说话会重新分拣。`);
    } else out.push("批了：原样发出，只发一次。");
    const by = a.expires_at != null ? `${localStamp(Number(a.expires_at)).slice(5, 16)} 前` : "到时";
    out.push(c.hold ? `不批或${by}没批：不发这稿，给对方发固定的超时说明。` : `不批或${by}没批：不发，这张卡作废。`);
    if (a.origin_lane && !String(a.origin_lane).startsWith("draft:")) out.push("要改：直接改字，或回一句让它重写。");
  } else {
    out.push("你在原处回了，这张自动作废；点「知道了」收起。");
  }
  return ["【回完做啥】", ...out].join("\n");
}

/** The one push line for a card (DM, phone): what it is, who said what, what's drafted, and where it came from. */
function pushText(a: Row): string {
  const c = contextOf(a);
  const head = c.not_drafted ? String(a.title ?? "") : `等你${a.kind === "send" ? "过目" : "拍板"}：${String(a.title ?? "")}`;
  const lines = [head];
  if (c.trigger_text) lines.push(`${c.sender_name ? `${clip(c.sender_name, 20)}：` : ""}${clip(c.trigger_text, 60)}`);
  if (a.kind === "send" && a.draft) lines.push(`拟回：${clip(a.draft, 60)}`);
  if (c.not_drafted) lines.push(`没起草成：${c.not_drafted}`);
  if (c.link) lines.push(`原消息：${c.link}`);
  return redact(lines.join("\n"));
}

/** The work matter a triage trigger hangs on, for 【回完做啥】; a personal one is never named on a shared card (§读5.1). */
function matterOfTrigger(db: Db, msgId: string | undefined): string | undefined {
  if (!msgId) return undefined;
  try {
    const m = db.one<{ title: string | null; domain: string | null }>(
      `SELECT mt.title, mt.domain FROM messages g JOIN events e ON e.id = g.event_id JOIN matters mt ON mt.id = e.matter_id WHERE g.id = ?`, msgId);
    return m?.title && m.domain !== "personal" ? m.title : undefined;
  } catch { return undefined; }
}

export function cardOf(a: Row): Card {
  const kind = a.kind as ApprovalKind;
  const req = a.request_json ? JSON.parse(String(a.request_json)) : undefined;
  const opts = a.options_json ? (JSON.parse(String(a.options_json)) as { id: string; label: string }[]) : OPTIONS[kind] ?? OPTIONS.plan!;
  const target = a.target_json ? JSON.parse(String(a.target_json)) : undefined;
  const c = contextOf(a);
  const ctxText = contextSection(c);
  const lines: string[] = [];
  if (ctxText) lines.push(ctxText);
  let toLabel: string | undefined;
  if (kind === "send" && target) {
    const rawTarget = String(target.name ?? target.to ?? target.chat ?? "").trim();
    const to = c.chat_name
      ? placeLabelOf(c.chat_name, c.chat_mode, c.in_thread)
      : OPAQUE_ID_RE.test(rawTarget)
        ? `${channelDisplayName(String(a.channel ?? ""))}会话（未收录群名）`
        : `${a.channel ? `${channelDisplayName(String(a.channel))} ` : ""}${rawTarget}`.trim();
    toLabel = to;
    lines.push(`【准备回啥】发到：${to}${a.as_identity === "user" ? "（用我的身份）" : ""}`);
  } else if (c.not_drafted) lines.push(`【准备回啥】这次没有稿：${c.not_drafted}。不替你发，你自己回。`);
  if (a.draft) lines.push(String(a.draft));
  const checks = a.checks_json ? (JSON.parse(String(a.checks_json)) as { hits?: string[] }) : undefined;
  if (checks?.hits?.length) lines.push(`⚠️ 承诺检测：${checks.hits.join("；")}`);
  if (a.revise_notes && a.status === "pending") lines.push(`✏️ 在改稿：${String(a.revise_notes)}`);
  const afterText = kind === "send" || c.not_drafted ? afterSection(a, c) : undefined;
  if (afterText) lines.push(afterText);
  const detailText = req ? String(req.command ?? req.path ?? JSON.stringify(req, null, 1)) : undefined;
  const recentLines = String(c.context_text ?? "").split("\n").map((l) => l.trim()).filter(Boolean).slice(-3).map((l) => clip(l, 160));
  const place = c.chat_name ? placeLabelOf(c.chat_name, c.chat_mode, c.in_thread) : undefined;
  const send_meta: SendCardMeta | undefined = kind === "send" ? {
    ...(place ? { place } : {}),
    ...(c.sender_name ? { sender_name: clip(c.sender_name, 30) } : {}),
    ...(c.trigger_text ? { trigger_text: clip(c.trigger_text, 400) } : {}),
    ...(recentLines.length ? { recent_lines: recentLines } : {}),
    ...(typeof c.link === "string" && c.link ? { link: c.link } : {}),
    ...(toLabel ? { to_label: toLabel } : {}),
    as_identity: a.as_identity === "user" ? "user" : "bot",
    ...(a.draft != null ? { draft: String(a.draft) } : {}),
    ...(checks?.hits?.length ? { checks_hits: checks.hits } : {}),
    ...(a.revise_notes && a.status === "pending" ? { revise_notes: String(a.revise_notes) } : {}),
    ...(afterText ? { after_lines: afterText.split("\n").slice(1) } : {}),
    expires_at: a.expires_at != null ? Number(a.expires_at) : null,
    can_redraft: Boolean(a.origin_lane && !String(a.origin_lane).startsWith("draft:")),
  } : undefined;
  return redactDeep({
    approval_id: Number(a.id), kind, title: String(a.title ?? ""), lines, draft_version: Number(a.draft_version ?? 1),
    question: kind === "send" ? "原样发出去吗？" : kind === "ask" ? "怎么答？" : "可以吗？",
    options: opts.map((o) => ({ id: o.id, label: o.label, ...("recommended" in o ? { recommended: (o as { recommended?: boolean }).recommended } : {}) })),
    ...(detailText ? { detail: { kind: req?.command ? "cmd" : req?.path ? "path" : "args", text: detailText, folded: detailText.length > 400 } as Card["detail"] } : {}),
    status: String(a.status),
    ...(send_meta ? { send_meta } : {}),
  } satisfies Card);
}

const targetAddressOf = (t: Record<string, unknown> | undefined): string =>
  String(t?.chat_id ?? t?.chat ?? t?.to ?? t?.email ?? "").trim();

/**
 * Resolve the parent approval id for a `via === "lane"` redraft run when the L2 tool only passes `run_id` /
 * `origin_lane` (without an explicit `redraft_of`), so `submitApproval` enforces the same atomic `pending`
 * guard and supersession as `via === "triage"`.
 */
function resolveLaneRedraftOf(db: Db, spec: ApprovalSpec): number | undefined {
  if (spec.redraft_of != null) return spec.redraft_of;
  if (!spec.run_id) return undefined;
  let rows: Array<{ redraft_of: number | null; approval_id: number | null }>;
  try {
    rows = db.all<{ redraft_of: number | null; approval_id: number | null }>(
      `SELECT
         CAST(json_extract(payload_json, '$.redraft_of') AS INTEGER) AS redraft_of,
         CAST(json_extract(payload_json, '$.approval_id') AS INTEGER) AS approval_id
       FROM inbox
       WHERE run_id = ?
         AND source = 'approval'
         AND kind = 'approval'
         AND (json_extract(payload_json, '$.redraft_of') IS NOT NULL OR json_extract(payload_json, '$.redraft') = 1)
       ORDER BY id DESC`,
      spec.run_id,
    );
  } catch {
    return undefined;
  }
  const specTarget = targetAddressOf(spec.target);
  for (const r of rows) {
    const cid = r.redraft_of ?? r.approval_id;
    if (cid == null || !Number.isInteger(cid) || cid <= 0) continue;
    const parent = db.one<{
      kind: string;
      origin_lane: string | null;
      channel: string | null;
      trigger_msg_id: string | null;
      target_json: string | null;
    }>(
      "SELECT kind, origin_lane, channel, trigger_msg_id, target_json FROM approvals WHERE id = ?",
      cid,
    );
    if (!parent) return cid;
    if (parent.kind !== spec.kind) continue;
    if (spec.origin_lane && parent.origin_lane && parent.origin_lane !== spec.origin_lane) continue;
    if (spec.channel && parent.channel && parent.channel !== spec.channel) continue;
    if (spec.trigger?.msg_id && parent.trigger_msg_id && parent.trigger_msg_id !== spec.trigger.msg_id) continue;
    if (specTarget && parent.target_json) {
      try {
        const parentTarget = targetAddressOf(JSON.parse(parent.target_json) as Record<string, unknown>);
        if (parentTarget && parentTarget !== specTarget) continue;
      } catch { /* ignore malformed target_json */ }
    }
    return cid;
  }
  return undefined;
}

/**
 * Write a pending approval and put its card on the admin outlets whose channel can show cards. Clients see it from
 * the approvals table itself, so no client row. Returns the id (「已提交审批 #N」).
 * The draft is redacted before it is stored: what the card shows is exactly what approving sends (03 tools: anything
 * leaving the process is redacted).
 */
export function submitApproval(db: Db, spec: ApprovalSpec): number {
  assertLoud("approval", spec.run_id, spec.requester, spec.origin_lane);   // no cards from `sbot import` (import/quiet.ts)
  const now = Date.now();
  let s = spec;
  let downgradeReason: string | undefined;
  if (s.kind === "send") {
    s = humanizeSendApproval(db, s);
    // an empty draft or a system / error text is never a send card: a reminder with the context instead (#105)
    const bad = draftProblem(s.draft);
    if (bad) {
      log("approvals", "unusable draft, filed as a reminder", { run: s.run_id, why: bad });
      downgradeReason = bad;
      s = asReminder(s, bad);
    }
    const matter = s.context && !s.context.matter ? matterOfTrigger(db, s.trigger?.msg_id) : undefined;
    if (matter) s = { ...s, context: { ...s.context, matter } };
  }
  const result = db.tx((): { id: number; dropped: boolean } => {
    const redraftOf = resolveLaneRedraftOf(db, { ...s, kind: spec.kind });
    if (redraftOf != null) {
      const orig = db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", redraftOf);
      if (!orig || orig.status !== "pending") {
        const origStatus = orig ? String(orig.status) : "missing";
        recordTrace(db, {
          trace_id: `approval:${redraftOf}`,
          category: "approval",
          actor: s.requester ?? "approvals",
          stage: "redraft",
          status: "blocked",
          summary: `改稿提交已丢弃：原审批 #${redraftOf} 已离开待批态（${origStatus}）`,
          blocker_reason: `竞态保护：原审批 #${redraftOf} 当前状态为 ${origStatus}，禁止为同一触发消息重复生成待批审批卡`,
          refs: [`approval:${redraftOf}`, ...(s.run_id ? [`run:${s.run_id}`] : [])],
          detail: { redraft_of: redraftOf, orig_status: origStatus, kind: s.kind },
          ts: now,
        });
        log("approvals", "redraft dropped: original no longer pending", { redraft_of: redraftOf, status: origStatus });
        return { id: redraftOf, dropped: true };
      }
    }
    const id = Number(db.run(
      `INSERT INTO approvals(kind, origin_lane, run_id, task_id, attempt, session_ref, tool_use_id, requester, channel, target_json, as_identity,
         title, draft, request_json, options_json, context_json, checks_json, trigger_chat, trigger_msg_id, trigger_ts, expires_at, ts)
       VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
      s.kind, s.origin_lane ?? null, s.run_id ?? null, s.task_id ?? null, s.attempt ?? null, s.session_ref ?? null, s.tool_use_id ?? null,
      s.requester ?? null, s.channel ?? null, s.target ? JSON.stringify(s.target) : null, s.as_identity ?? null,
      redact(s.title), s.draft != null ? redact(s.draft) : null, s.request ? JSON.stringify(s.request) : null, s.options ? JSON.stringify(s.options) : null,
      s.context ? JSON.stringify(s.context) : null, s.checks ? JSON.stringify(s.checks) : null, s.trigger?.chat ?? null, s.trigger?.msg_id ?? null, s.trigger?.ts ?? null, expiresAt(s.kind, now), now,
    ).lastInsertRowid);
    const a = db.one("SELECT * FROM approvals WHERE id = ?", id)!;
    const cardOutboxIds = toOutlet(db, s.outlet ?? "admin", JSON.stringify(cardOf(a)), { kind: "card", lane: s.origin_lane, run_id: s.run_id, idem: `approval:${id}:card`, cardsOnly: true, noClient: true });
    // the card goes to the admin outlet above; push tells me where I am (DM, phone) by the route table (§触1.1)
    pushEnqueue(db, {
      cat: s.kind === "ask" ? "ask" : "approval", ref: `approval:${id}`, lane: s.origin_lane ?? null, domain: approvalDomain(db, a),
      text: pushText(a), expires_at: a.expires_at != null ? Number(a.expires_at) : null,
    }, now);
    const traceRefs = [
      `approval:${id}`,
      ...(s.run_id ? [`run:${s.run_id}`] : []),
      ...(s.task_id ? [`task:${s.task_id}`] : []),
      ...cardOutboxIds.map((oid) => `outbox:${oid}`),
    ];
    if (downgradeReason) {
      recordTrace(db, {
        trace_id: `approval:${id}`,
        category: "approval",
        actor: s.requester ?? "approvals",
        stage: "validate",
        status: "blocked",
        summary: `审批 #${id} 草稿校验未通过，已降级为提醒卡`,
        blocker_reason: downgradeReason,
        refs: traceRefs,
        ts: now,
      });
    }
    recordTrace(db, {
      trace_id: `approval:${id}`,
      category: "approval",
      actor: s.requester ?? "approvals",
      stage: "draft",
      status: "queued",
      summary: `已提交审批 #${id}（${s.kind}）：${clip(s.title, 80)}`,
      blocker_reason: cardOutboxIds.length
        ? `审批 #${id} 已排入外部卡片队列并同步客户端，等待用户确认`
        : `审批 #${id} 等待用户在客户端确认（当前无外部卡片渠道在线）`,
      ...(cardOutboxIds.length === 0 ? { action_hint: "settings:connectors" } : {}),
      refs: traceRefs,
      detail: { kind: s.kind, channel: s.channel ?? null, outlet: s.outlet ?? "admin", card_outbox_count: cardOutboxIds.length },
      ts: now,
    });
    if (redraftOf != null) {
      supersede(db, redraftOf, id);
    }
    // 改稿 (requestRedraft): the new draft from the same place replaces the card that asked for it ※ — same lane,
    // kind and trigger message, so a triage card for another chat never replaces it
    if (s.origin_lane) {
      const old = db.all<{ id: number }>(
        `SELECT id FROM approvals WHERE status = 'pending' AND revise_notes IS NOT NULL AND id != ? AND kind = ? AND origin_lane = ?
           AND COALESCE(trigger_msg_id, '') = ?`, id, s.kind, s.origin_lane, s.trigger?.msg_id ?? "");
      for (const o of old) supersede(db, o.id, id);
    }
    return { id, dropped: false };
  });
  if (!result.dropped) log("approvals", "submitted", { id: result.id, kind: s.kind });
  return result.id;
}

export type Decider =
  | { kind: "device"; device_id: string; role?: "client" | "node" }
  | { kind: "channel"; channel: string; operator: string }
  | { kind: "code"; reason: string };

/** 03 「只认我答」: a client device (the CLI counts as one), or my own id on that channel. Never a node, never an agent. */
export function isMe(db: Db, by: Decider): boolean {
  if (by.kind === "device") {
    if (by.role === "node") return false;
    // `cli` is hub-admin.sock (only the hub's own account can connect). No paired device may ever get this id:
    // W2's pairing must never hand it out (03 link)
    if (by.device_id === "cli") return true;
    const d = db.one<{ role: string; removed_at: number | null }>("SELECT role, removed_at FROM devices WHERE id = ?", by.device_id);
    return !!d && d.role === "client" && d.removed_at == null;
  }
  if (by.kind === "channel") {
    const ids = (peopleConf().owner?.ids ?? {}) as Record<string, string | undefined>;
    const mine = ids[by.channel];
    return typeof mine === "string" && mine !== "" && mine === by.operator;
  }
  return false;
}

const byText = (by: Decider) => (by.kind === "device" ? `device:${by.device_id}` : by.kind === "channel" ? by.channel : `code:${by.reason}`);

export interface Decision {
  decision: "approve" | "reject"; by: Decider; draft_version?: number; final_text?: string; note?: string;
  /** glance / ask; `answers` is AskUserQuestion's question → answer (W4) */
  answer?: { option_id?: string; text?: string; answers?: Record<string, string> };
}
/**
 * Why a write on a card didn't happen, for the API's status codes (02): not_me 403, missing 404, bad 400,
 * decided / stale 409 (another end got there first, or the draft moved), gone 410 (expired, superseded, invalidated).
 */
export type Refusal = "not_me" | "missing" | "bad" | "decided" | "stale" | "gone";
export type Refused = { ok: false; code: Refusal; error: string };
export type DecideResult = { ok: true; status: string; outbox_id?: number } | Refused;
const GONE = new Set(["expired", "superseded", "invalidated"]);
const no = (code: Refusal, error: string): Refused => ({ ok: false, code, error });

/** A card that can still be acted on, or why not (inside the caller's tx). Expires it if its time is up. */
function pendingCard(db: Db, id: number, now = Date.now()): Row | Refused {
  const a = db.one("SELECT * FROM approvals WHERE id = ?", id);
  if (!a) return no("missing", `没有审批 #${id}`);
  if (a.status !== "pending") return no(GONE.has(String(a.status)) ? "gone" : "decided", `这张卡已经是 ${a.status}`);   // first decision wins
  if (a.expires_at != null && Number(a.expires_at) < now) {
    expire(db, a, now);
    return no("gone", "已过期");
  }
  return a;
}
const refused = (x: Row | Refused): x is Refused => x.ok === false && typeof x.code === "string";

/** Close any open push_queue row for this approval when it leaves `pending` (04 §2 push_queue). */
function closePush(db: Db, id: number, state: "done" | "void", now: number) {
  db.run("UPDATE push_queue SET state = ?, closed_at = ? WHERE ref = ? AND state IN ('wait','night','counted','sent')",
    state, now, `approval:${id}`);
}

/** Drop queued lane redraft inbox rows once this approval leaves `pending`, preventing stale redraft runs. */
function dropPendingRedrafts(db: Db, id: number) {
  db.run(
    "UPDATE inbox SET status = 'dropped' WHERE source = 'approval' AND source_msg_id LIKE ? AND status = 'received'",
    `${id}:redraft:%`,
  );
}

/** The options a card offers: the agent's (glance, ask) or the kind's defaults. */
export function optionsOf(a: Row): { id: string; label: string; kind?: string }[] {
  if (a.options_json) { try { return JSON.parse(String(a.options_json)); } catch { return []; } }
  return OPTIONS[String(a.kind)] ?? OPTIONS.plan!;
}

type CardOption = { id: string; label: string; kind?: string };
/** An option's `kind` says which way (ACP allow_* / reject_*); without one only `reject` / `deny` reject. */
export function optionRejects(o: CardOption): boolean {
  const k = String(o.kind ?? "");
  return k ? /^(reject|deny)/.test(k) : o.id === "reject" || o.id === "deny";
}
/**
 * The option a bare 批准 / 拒绝 stands for (#295): the one-time choice first (allow_once / reject_once), then one that
 * isn't an "always" / task-wide rule, so a bare click doesn't widen more than once; else the first going that way.
 */
export function pickOption(opts: CardOption[], action: "approve" | "reject"): CardOption | undefined {
  const way = opts.filter((o) => optionRejects(o) === (action === "reject"));
  const once = action === "approve" ? "allow_once" : "reject_once";
  return way.find((o) => (o.kind ?? o.id) === once) ?? way.find((o) => !/always|task/.test(o.kind ?? o.id)) ?? way[0];
}

/**
 * One mapping from what was clicked or sent to a decision, for every end (client decide, Feishu buttons, …) ※:
 *   send | plan | proposal | rollback — approve | reject (an option id `approve` / `reject` means the same)
 *   glance — an option id; the option's `kind` says which way (ACP: allow_* / reject_*); no kind: `reject` / `deny`
 *            reject, anything else approves. A bare approve / reject (#295) means pickOption's option
 *   ask    — an option id, or a free text answer
 */
export function choose(a: Row, x: { action?: "approve" | "reject" | "answer"; option_id?: string; text?: string; answers?: Record<string, string> }): { decision: "approve" | "reject"; answer?: Decision["answer"] } | Refused {
  const kind = String(a.kind);
  if (kind === "glance" || kind === "ask") {
    if (x.action === "approve" || x.action === "reject") {
      // #295: an end that only has 批准 / 拒绝 buttons (old web card) sends a bare action; map it onto the card's own
      // options instead of refusing, which left the worker waiting forever. An option_id given too must agree.
      const opts = optionsOf(a);
      if (x.option_id) {
        const o = opts.find((v) => v.id === x.option_id);
        if (!o) return no("bad", `这张卡没有选项 ${x.option_id}`);
        if (optionRejects(o) !== (x.action === "reject")) return no("bad", `选项 ${o.id} 和 ${x.action} 方向不一致`);
        return { decision: x.action, answer: { option_id: o.id } };
      }
      const o = pickOption(opts, x.action);
      if (x.action === "approve" && !o) return no("bad", kind === "ask" ? "问我的卡要回答，不能只点批准" : "这张卡没有可批准的选项");
      return { decision: x.action, ...(o ? { answer: { option_id: o.id } } : {}) };
    }
    if (x.action && x.action !== "answer") return no("bad", "看一眼、问我的卡要 action answer 加 option_id");
    // ask: AskUserQuestion's question → answer map rides along (only on ask cards; a glance has no questions)
    const answers = kind === "ask" && x.answers && Object.keys(x.answers).length ? { answers: redactDeep(x.answers) as Record<string, string> } : {};
    if (kind === "ask" && (x.text || answers.answers) && !x.option_id) return { decision: "approve", answer: { ...(x.text ? { text: x.text } : {}), ...answers } };
    const opt = optionsOf(a).find((o) => o.id === x.option_id);
    if (!opt) return no("bad", `这张卡没有选项 ${x.option_id ?? "（没给）"}`);
    const rejects = optionRejects(opt);
    return { decision: rejects ? "reject" : "approve", answer: { option_id: opt.id, ...(rejects ? {} : answers) } };
  }
  const d = x.action === "answer" ? x.option_id : x.action ?? x.option_id;
  if (d !== "approve" && d !== "reject") return no("bad", "这种卡只有 approve 或 reject");
  return { decision: d };
}

export function decide(db: Db, id: number, d: Decision): DecideResult {
  if (!isMe(db, d.by)) {
    log("approvals", "decision refused: not the owner", { id, by: d.by.kind });
    recordTrace(db, {
      trace_id: `approval:${id}`,
      category: "approval",
      actor: byText(d.by),
      stage: "decide",
      status: "blocked",
      summary: `审批 #${id} 决定被拒绝：非本人身份`,
      blocker_reason: "安全红线：只有本人已配对客户端设备或渠道身份可决定审批卡",
      refs: [`approval:${id}`],
    });
    return no("not_me", "只有本人能决定这张卡");
  }
  const res = db.tx((): DecideResult => {
    const a = pendingCard(db, id);
    if (refused(a)) return a;
    if (d.draft_version != null && d.draft_version !== Number(a.draft_version)) return no("stale", "草稿改过了，按最新的再决定");
    const now = Date.now();
    const status = d.decision === "approve" ? "approved" : "rejected";
    const final = d.decision === "approve" ? redact(d.final_text ?? (a.draft as string | null) ?? "") : null;
    const note = d.note ? redact(d.note) : null;
    const answer = d.answer ? (d.answer.text ? { ...d.answer, text: redact(d.answer.text) } : d.answer) : null;
    db.run("UPDATE approvals SET status = ?, decided_by = ?, decided_at = ?, decide_note = ?, final_text = ?, answer_json = ? WHERE id = ?",
      status, byText(d.by), now, note, final, answer ? JSON.stringify(answer) : null, id);
    closePush(db, id, "done", now);
    dropPendingRedrafts(db, id);
    let outbox_id: number | undefined;
    if (a.kind === "send" && status === "approved") {
      // exactly what was approved, once (approval_id is UNIQUE), by the approval's own send_by
      outbox_id = enqueue(db, {
        channel: String(a.channel), target: JSON.parse(String(a.target_json ?? "{}")), payload: String(final ?? ""),
        lane: (a.origin_lane as string | null) ?? null, run_id: (a.run_id as string | null) ?? null, approval_id: id,
        as_identity: a.as_identity === "user" ? "user" : "bot", send_by: (a.expires_at as number | null) ?? null, idem_key: `approval:${id}`,
      });
    }
    if ((a.kind === "plan" || a.kind === "proposal" || a.kind === "rollback") && a.origin_lane) {
      ingest(db, {
        lane: String(a.origin_lane), kind: "approval", source: "approval", source_msg_id: `${id}:${d.decision}`,
        payload: { text: `（审批结果）#${id}「${a.title}」${status === "approved" ? "批了" : "没批"}${note ? `：${note}` : ""}`, approval_id: id, decision: d.decision },
      });
    }
    // glance / ask of a task: the engine (tasks/engine.ts) carries the answer to the node; which option the node
    // gets follows `status`, never the clicked id alone (answerFor, fail closed)
    if ((a.kind === "glance" || a.kind === "ask") && a.task_id) {
      ingest(db, {
        lane: `task:${a.task_id}`, kind: "approval", source: "approval", source_msg_id: `${id}:answer`,
        payload: { approval_id: id, decision: status, ts: Date.now() },
      });
    }
    const after = db.one("SELECT * FROM approvals WHERE id = ?", id)!;
    closed(db, after, status);
    refreshCards(db, after, status);
    const waitingDeliver = a.kind === "send" && status === "approved" && outbox_id != null;
    recordTrace(db, {
      trace_id: `approval:${id}`,
      category: "approval",
      actor: byText(d.by),
      stage: "decide",
      status: waitingDeliver ? "running" : "done",
      summary: waitingDeliver
        ? `审批 #${id} 已批准，已入发件箱 #${outbox_id} 等待发出`
        : `审批 #${id} 已${status === "approved" ? "批准" : "拒绝"}`,
      reason: note ?? (status === "approved" ? "用户批准执行" : "用户拒绝执行"),
      duration_ms: Math.max(0, now - Number(a.ts)),
      refs: [
        `approval:${id}`,
        ...(outbox_id != null ? [`outbox:${outbox_id}`] : []),
        ...(a.task_id ? [`task:${String(a.task_id)}`] : []),
      ],
      detail: { kind: String(a.kind), decision: status, by: byText(d.by) },
      ts: now,
    });
    return { ok: true, status, ...(outbox_id ? { outbox_id } : {}) };
  });
  if (res.ok) log("approvals", "decided", { id, status: res.status });
  return res;
}

/**
 * Re-render every card that went out (cards_json, filled by the plugins) with the new state ※. A still-pending card
 * is re-rendered when its draft changes (new text, new draft_version on the buttons) or a redraft is asked for.
 */
function refreshCards(db: Db, a: Row, status: string) {
  const cards = a.cards_json ? (JSON.parse(String(a.cards_json)) as { channel: string; chat?: string; msg_id?: string }[]) : [];
  const card = cardOf({ ...a, status });
  const step = status === "pending" ? `:v${a.draft_version}:${a.revise_notes ? String(a.revise_notes).length : 0}` : "";
  for (const c of cards) {
    if (!c.msg_id) continue;
    enqueue(db, { channel: c.channel, kind: "card", target: { chat: c.chat, replace: c.msg_id }, payload: JSON.stringify(card), lane: (a.origin_lane as string | null) ?? null, idem_key: `approval:${a.id}:card:${status}${step}:${c.msg_id}` });
  }
}

const EDITABLE = new Set(["send", "plan"]);

/**
 * I rewrite the draft myself (PUT /api/v1/approvals/:id/draft). draft_version + 1, so a click on a card that still
 * shows the old text is refused (stale) and the cards are re-rendered with the new text. Approving afterwards sends
 * exactly this text (decide copies the draft into final_text; the Feishu send checks it again, approvedAsSent).
 */
export function editDraft(db: Db, id: number, e: { text: string; draft_version: number; by: Decider }): { ok: true } | Refused {
  if (!isMe(db, e.by)) return no("not_me", "只有本人能改这张卡");
  return db.tx(() => {
    const a = pendingCard(db, id);
    if (refused(a)) return a;
    if (!EDITABLE.has(String(a.kind))) return no("bad", "这种卡没有可改的稿");
    if (e.draft_version !== Number(a.draft_version)) return no("stale", "草稿改过了，按最新的再改");
    db.run("UPDATE approvals SET draft = ?, draft_version = draft_version + 1 WHERE id = ?", redact(e.text), id);
    refreshCards(db, db.one("SELECT * FROM approvals WHERE id = ?", id)!, "pending");
    log("approvals", "draft edited", { id });
    return { ok: true };
  });
}

/**
 * 「改一下」(POST …/redraft, or a reply in the card's Feishu topic): the note goes to whoever drafted it; the card
 * stays pending until the new draft arrives and replaces it (submitApproval supersedes it), so if the redraft never
 * comes I can still decide on this one. `via`: lane = an input in origin_lane (the next round there redrafts);
 * triage = the caller asks triage to draft again (it has no lane to talk to). `draft_version` is checked when given.
 */
export function requestRedraft(db: Db, id: number, r: { note: string; draft_version?: number; by: Decider; triage?: boolean }): { ok: true; via: "lane" | "triage" } | Refused {
  if (!isMe(db, r.by)) return no("not_me", "只有本人能让它改稿");
  return db.tx(() => {
    const a = pendingCard(db, id);
    if (refused(a)) return a;
    if (!EDITABLE.has(String(a.kind))) return no("bad", "这种卡没有可改的稿");
    if (r.draft_version != null && r.draft_version !== Number(a.draft_version)) return no("stale", "草稿改过了，按最新的再说");
    const lane = (a.origin_lane as string | null) ?? "";
    const via = lane === "triage" ? "triage" : "lane";
    if (via === "triage" ? !r.triage : !lane || lane.startsWith("draft:")) return no("bad", "这张卡没有能改稿的地方，直接改字吧");
    const note = redact(r.note).slice(0, 4000);
    const notes = [a.revise_notes, note].filter(Boolean).join("；");
    db.run("UPDATE approvals SET revise_notes = ? WHERE id = ?", notes, id);
    if (via === "lane") {
      ingest(db, {
        lane, kind: "approval", source: "approval", source_msg_id: `${id}:redraft:${a.draft_version}:${notes.length}`,
        payload: {
          text: `（改稿）审批 #${id}「${a.title}」我要你改：${note}\n原稿：\n${a.draft ?? ""}\n按这个改完，用原来的工具重新提交（新卡会替掉这张）。`,
          approval_id: id, redraft: true, redraft_of: id,
        },
      });
    }
    refreshCards(db, db.one("SELECT * FROM approvals WHERE id = ?", id)!, "pending");
    log("approvals", "redraft asked", { id, via });
    return { ok: true, via };
  });
}

/** The approval whose card is this sent message (a reply in its Feishu topic), if any. */
export function approvalOfCard(db: Db, channel: string, msgId: string): number | undefined {
  const r = db.one<{ id: number }>(
    `SELECT a.id FROM approvals a, json_each(COALESCE(a.cards_json, '[]')) c
      WHERE json_extract(c.value, '$.channel') = ? AND json_extract(c.value, '$.msg_id') = ? ORDER BY a.id DESC LIMIT 1`, channel, msgId);
  return r?.id;
}

function parseHHMM(s: string | undefined, fallback: [number, number]): [number, number] {
  const m = typeof s === "string" ? /^(\d{1,2}):(\d{2})$/.exec(s.trim()) : null;
  return m ? [Number(m[1]), Number(m[2])] : fallback;
}

function approvalDomain(db: Db, a: Row): "work" | "personal" {
  if (a.matter_id != null) {
    const m = db.one<{ domain: string | null }>("SELECT domain FROM matters WHERE id = ?", Number(a.matter_id));
    if (m?.domain === "personal") return "personal";
  }
  const lane = typeof a.origin_lane === "string" ? a.origin_lane : "";
  if (lane === "console:main" || lane === "feishu:dm:owner") return "personal";
  if (lane) {
    const t = db.one<{ domain: string }>("SELECT domain FROM threads WHERE lane = ?", lane);
    if (t?.domain === "personal") return "personal";
  }
  return "work";
}

export type SnoozeUntil = "tonight" | "morning" | "monday";

/**
 * 暂缓 (POST /api/v1/approvals/:id/snooze, §触1.1, 04 §2 push_queue):
 *   tonight — today at gate.yaml push.snooze_tonight (refused once past that time; state `wait`, quota 1)
 *   morning — tomorrow at the morning job's time (fallback push.night.to; state `night`, quota 0)
 *   monday  — next Monday at the morning time (state `night`, quota 0)
 * Refused (400) if later than the card's send_by (`expires_at`). Emits `approval` explicitly in the same tx so other
 * devices fold the card away (04 §2).
 */
export function snoozeApproval(
  db: Db, id: number, s: { until: SnoozeUntil; by: Decider; now?: number },
): { ok: true; until_ts: number } | Refused {
  if (!isMe(db, s.by)) return no("not_me", "只有本人能暂缓这张卡");
  const now = s.now ?? Date.now();
  return db.tx(() => {
    const a = pendingCard(db, id, now);
    if (refused(a)) return a;
    const stamp = localStamp(now);
    const y = Number(stamp.slice(0, 4)), mo = Number(stamp.slice(5, 7)), d = Number(stamp.slice(8, 10));
    const push = gateConf().push;
    const morningJob = Object.values(jobsConf()).find((j) => j.do === "morning");
    const [mh, mmi] = parseHHMM(morningJob?.at ?? push.night.to, [8, 0]);
    let until_ts: number;
    if (s.until === "tonight") {
      const [th, tmi] = parseHHMM(push.snooze_tonight, [20, 0]);
      until_ts = wallTime(y, mo, d, th, tmi);
      if (until_ts <= now) return no("bad", "已经过了今晚提醒的时间，选明早或下周一吧");
    } else if (s.until === "morning") {
      until_ts = wallTime(y, mo, d + 1, mh, mmi);
    } else {
      const wd = new Date(Date.UTC(y, mo - 1, d)).getUTCDay();
      const delta = ((8 - wd) % 7) || 7;
      until_ts = wallTime(y, mo, d + delta, mh, mmi);
    }
    if (a.expires_at != null && until_ts > Number(a.expires_at)) {
      return no("bad", "暂缓的时间晚于这张卡的过期时间");
    }
    assertLoud("push");
    const cat = String(a.kind) === "ask" ? "ask" : "approval";
    const state = s.until === "tonight" ? "wait" : "night";
    const quota = s.until === "tonight" ? 1 : 0;
    db.run(
      `INSERT INTO push_queue(cat, ref, lane, domain, urgent, quota, text, state, not_before, deadline, snooze, expires_at, enq_at)
       VALUES (?,?,?,?,0,?,?,?,?,NULL,?,?,?)
       ON CONFLICT(cat, ref) DO UPDATE SET
         state = excluded.state, quota = excluded.quota, not_before = excluded.not_before,
         deadline = NULL, snooze = excluded.snooze, expires_at = excluded.expires_at, closed_at = NULL`,
      cat, `approval:${id}`, (a.origin_lane as string | null) ?? null, approvalDomain(db, a), quota,
      pushText(a), state, until_ts, s.until, a.expires_at != null ? Number(a.expires_at) : null, now,
    );
    db.emit("approval", id);
    log("approvals", "snoozed", { id, until: s.until, until_ts });
    return { ok: true, until_ts };
  });
}

/**
 * pending → expired. A held reply in someone else's conversation (context.hold, reply.ts) also sends gate.yaml's
 * fixed hold_timeout_text to that conversation, once (§底3.4).
 */
function expire(db: Db, a: Row, now: number) {
  db.run("UPDATE approvals SET status = 'expired', decided_by = 'code:expired', decided_at = ? WHERE id = ? AND status = 'pending'", now, Number(a.id));
  closePush(db, Number(a.id), "void", now);
  dropPendingRedrafts(db, Number(a.id));
  closed(db, a, "expired");
  refreshCards(db, a, "expired");
  recordTrace(db, {
    trace_id: `approval:${Number(a.id)}`,
    category: "approval",
    actor: "code:expired",
    stage: "close",
    status: "failed",
    summary: `审批 #${Number(a.id)} 已超时过期`,
    blocker_reason: "审批卡超过有效期未处理，已自动过期作废",
    duration_ms: Math.max(0, now - Number(a.ts ?? now)),
    refs: [`approval:${Number(a.id)}`],
    ts: now,
  });
  const ctx = a.context_json ? (JSON.parse(String(a.context_json)) as { hold?: boolean }) : {};
  if (a.kind === "send" && ctx.hold && a.channel) {
    enqueue(db, {
      channel: String(a.channel), target: JSON.parse(String(a.target_json ?? "{}")), payload: gateConf().hold_timeout_text,
      lane: (a.origin_lane as string | null) ?? null, run_id: (a.run_id as string | null) ?? null,
      send_by: now + gateConf().send_by_hours * HOUR, idem_key: `approval:${a.id}:hold-timeout`,
    });
  }
}

/** Expiry sweep: pending past expires_at → expired (glance/ask have none). */
export function sweepApprovals(db: Db, now = Date.now()): number {
  return db.tx(() => {
    const rows = db.all("SELECT * FROM approvals WHERE status = 'pending' AND expires_at IS NOT NULL AND expires_at < ?", now);
    for (const a of rows) expire(db, a, now);
    return rows.length;
  });
}

/** A new draft for the same trigger replaces the old card. */
export function supersede(db: Db, oldId: number, newId: number) {
  db.tx(() => {
    const a = db.one("SELECT * FROM approvals WHERE id = ? AND status = 'pending'", oldId);
    if (!a) return;
    const now = Date.now();
    db.run("UPDATE approvals SET status = 'superseded', superseded_by = ?, decided_by = 'code:superseded', decided_at = ? WHERE id = ?", newId, now, oldId);
    closePush(db, oldId, "void", now);
    dropPendingRedrafts(db, oldId);
    closed(db, a, "superseded");
    refreshCards(db, a, "superseded");
    recordTrace(db, {
      trace_id: `approval:${oldId}`,
      category: "approval",
      actor: "code:superseded",
      stage: "close",
      status: "done",
      summary: `审批 #${oldId} 已被新稿 #${newId} 替代`,
      reason: `改稿生成新审批 #${newId}，旧卡自动作废`,
      refs: [`approval:${oldId}`, `approval:${newId}`],
      ts: now,
    });
  });
}

/**
 * I answered in the place that triggered a pending card, after the trigger: the draft is moot (03 作废). Same for a
 * withdrawn trigger message (pass its id). Returns how many cards were invalidated.
 */
export function invalidateForOwnerMessage(db: Db, o: { chat?: string; after_ts?: number; trigger_msg_id?: string }): number {
  return db.tx(() => {
    const rows = o.trigger_msg_id
      ? db.all("SELECT * FROM approvals WHERE status = 'pending' AND trigger_msg_id = ?", o.trigger_msg_id)
      : db.all("SELECT * FROM approvals WHERE status = 'pending' AND trigger_chat = ? AND COALESCE(trigger_ts, 0) < ?", o.chat ?? "", o.after_ts ?? Date.now());
    const now = Date.now();
    for (const a of rows) {
      const aid = Number(a.id);
      db.run("UPDATE approvals SET status = 'invalidated', decided_by = 'owner_message', decided_at = ? WHERE id = ?", now, aid);
      closePush(db, aid, "void", now);
      dropPendingRedrafts(db, aid);
      const after = db.one("SELECT * FROM approvals WHERE id = ?", aid) ?? a;
      closed(db, after, "invalidated");
      refreshCards(db, after, "invalidated");
      recordTrace(db, {
        trace_id: `approval:${aid}`,
        category: "approval",
        actor: "owner_message",
        stage: "close",
        status: "done",
        summary: `审批 #${aid} 已作废：用户已在原处回应`,
        reason: "检测到用户本人已在触发会话回复或确认",
        refs: [`approval:${aid}`],
        ts: now,
      });
    }
    return rows.length;
  });
}

/** One pending glance card nobody is waiting on any more (#94: the agy turn ended or gave up waiting). */
export function voidCard(db: Db, id: number, o: { status: "invalidated" | "expired"; by: string }): boolean {
  return db.tx(() => {
    const now = Date.now();
    const n = Number(db.run("UPDATE approvals SET status = ?, decided_by = ?, decided_at = ? WHERE id = ? AND status = 'pending'", o.status, o.by, now, id).changes);
    if (!n) return false;
    closePush(db, id, "void", now);
    dropPendingRedrafts(db, id);
    const after = db.one("SELECT * FROM approvals WHERE id = ?", id)!;
    closed(db, after, o.status);
    refreshCards(db, after, o.status);
    recordTrace(db, {
      trace_id: `approval:${id}`,
      category: "approval",
      actor: o.by,
      stage: "close",
      status: o.status === "expired" ? "failed" : "done",
      summary: `审批 #${id} 已${o.status === "expired" ? "超时过期" : "作废"}`,
      ...(o.status === "expired" ? { blocker_reason: `审批 #${id} 等待超时未获回复（${o.by}）` } : { reason: `等待方已结束（${o.by}）` }),
      refs: [`approval:${id}`],
      ts: now,
    });
    return true;
  });
}

/**
 * A task's open glance / ask cards are moot (§办3.3): the node or agent restarted (`invalidated`), the task moved or
 * was cancelled, or I typed into the task while it waited (`rejected` by owner_message, §办3.4: refuse it first).
 * `attempt` limits it to cards of that attempt. Returns the rows as they were, for the caller to tell the node.
 */
export function voidTaskCards(db: Db, task_id: string, o: { attempt?: number; status: "invalidated" | "rejected"; by: string }): Row[] {
  return db.tx(() => {
    const rows = o.attempt === undefined
      ? db.all("SELECT * FROM approvals WHERE task_id = ? AND status = 'pending' AND kind IN ('glance','ask')", task_id)
      : db.all("SELECT * FROM approvals WHERE task_id = ? AND attempt = ? AND status = 'pending' AND kind IN ('glance','ask')", task_id, o.attempt);
    for (const a of rows) {
      const now = Date.now();
      const aid = Number(a.id);
      db.run("UPDATE approvals SET status = ?, decided_by = ?, decided_at = ? WHERE id = ? AND status = 'pending'", o.status, o.by, now, aid);
      closePush(db, aid, "void", now);
      const after = db.one("SELECT * FROM approvals WHERE id = ?", aid)!;
      closed(db, after, o.status);
      refreshCards(db, after, o.status);
      recordTrace(db, {
        trace_id: `approval:${aid}`,
        category: "approval",
        actor: o.by,
        stage: "close",
        status: "done",
        summary: `任务审批 #${aid} 已${o.status === "rejected" ? "自动拒绝" : "作废"}（${o.by}）`,
        reason: `任务 ${task_id} 状态变更（${o.by}）`,
        refs: [`approval:${aid}`, `task:${task_id}`],
        ts: now,
      });
    }
    return rows;
  });
}

const CHANNEL_NAMES: Record<string, string> = {
  feishu: "飞书",
  mail: "邮件",
  email: "邮件",
  wechat: "微信",
  client: "客户端",
};

function channelDisplayName(ch: string | null | undefined): string {
  const k = String(ch ?? "").trim().toLowerCase();
  if (!k) return "外部渠道";
  return CHANNEL_NAMES[k] ?? k;
}

/** awaiting_auth codes (channels/feishu/user.ts UserSendBlockCode) → what I read on the card */
const AWAIT_AUTH_REASONS: Record<string, string> = {
  lark_cli_missing: "主节点未安装 lark-cli，个人身份发送不可用",
  user_auth_missing: "个人身份未授权",
  user_auth_expired: "个人身份授权已过期",
  user_scope_missing: "个人身份缺少发消息权限，需要重新授权",
};

/** Human-readable Chinese reason for outbox delivery failures (shared semantics with desktop UI). */
export function humanizeDeliveryError(channel: string | null | undefined, status: string, error?: string | null): string {
  const name = channelDisplayName(channel);
  const raw = String(error ?? "").trim();
  const authCode = awaitAuthCode(raw);
  if (status === "awaiting_auth" || authCode) {
    const why = AWAIT_AUTH_REASONS[authCode ?? ""] ?? "个人身份未授权";
    return `${name}${why}，${status === "expired" ? "授权没在发送时限内恢复，已作废" : "已留置，授权后自动发出"}`;
  }
  if (status === "unrouted" || /no channel plugin/i.test(raw)) {
    return `未启用或未连接「${name}」通道插件`;
  }
  if (/未安装 lark-cli|ENOENT/i.test(raw)) {
    return "主节点未安装或未配置 lark-cli，个人身份发信不可用";
  }
  if (/scope|permission|99991672|lack of|insufficient/i.test(raw)) {
    return `缺少「${name}」发消息权限，请在「设置 › 外部连接」检查授权权限`;
  }
  if (/auth|token|login|99991663|99991668|unauthorized|expired/i.test(raw)) {
    return `「${name}」登录凭证已失效或未授权，请重新扫码或更新凭证`;
  }
  if (/feishu bot identity is not configured/i.test(raw)) {
    return "飞书机器人凭证（FEISHU_APP_ID / FEISHU_APP_SECRET）未配置";
  }
  if (/no chat for target/i.test(raw)) {
    return "找不到目标会话 ID，无法投递到原处";
  }
  const safe = raw ? redact(raw).replace(/\s+/g, " ").slice(0, 200) : "投递返回异常";
  return `${name}通道返回异常：${safe}`;
}

/** What a client shows about one approved send's delivery (protocol Delivery's optional fields). */
export interface DeliveryInfo {
  /** null when there is nothing to explain (queued, sending, sent) */
  reason: string | null;
  /** awaiting_auth code, `unrouted`, or null */
  reason_code: string | null;
  /** where to fix it: `settings:connectors` for auth and connection problems */
  action_hint: string | null;
  /** POST /approvals/:id/retry would take it: approved but not out, and not possibly out (unknown) or past send_by */
  retryable: boolean;
}

/** Retry takes these delivery states (retryApproval); awaiting_auth: "ask again now" on top of the automatic recheck. */
const RETRYABLE = new Set(["failed", "unrouted", "awaiting_auth"]);

export function deliveryInfo(channel: string | null | undefined, status: string, error?: string | null): DeliveryInfo {
  const code = awaitAuthCode(error);
  const explain = status === "failed" || status === "unrouted" || status === "unknown" || status === "awaiting_auth" || (status === "expired" && !!code);
  return {
    reason: explain ? humanizeDeliveryError(channel, status, error) : null,
    reason_code: code ?? (status === "unrouted" ? "unrouted" : null),
    action_hint: code || status === "unrouted" || (status === "failed" && /scope|permission|auth|token|login|lark-cli|bot identity/i.test(String(error ?? "")))
      ? "settings:connectors" : null,
    retryable: RETRYABLE.has(status),
  };
}

/**
 * Re-queue an approved `send` card whose outbox delivery ended in `failed` or `unrouted` (§底3.3), or ask a card
 * parked in `awaiting_auth` again right now (it is also rechecked on its own every 30 s).
 * Never inserts a second outbox row (preserves `id`, `approval_id`, `idem_key`), never mutates approved text or target,
 * and strictly refuses `unknown`, `sent`, `sending`, `streaming`, `queued`, `expired`, and non-`approved`/non-`send` cards.
 */
export function retryApproval(
  db: Db,
  id: number,
  r: { by: Decider; now?: number },
): { ok: true; outbox_id: number } | Refused {
  const now = r.now ?? Date.now();
  if (!isMe(db, r.by)) {
    log("approvals", "retry refused: not the owner", { id, by: r.by.kind });
    recordTrace(db, {
      trace_id: `approval:${id}`,
      category: "approval",
      actor: byText(r.by),
      stage: "retry",
      status: "blocked",
      summary: `审批 #${id} 重试发送被拒绝：非本人身份`,
      blocker_reason: "只有本人能重试发送这张卡",
      refs: [`approval:${id}`],
      ts: now,
    });
    return no("not_me", "只有本人能重试发送这张卡");
  }
  return db.tx((): { ok: true; outbox_id: number } | Refused => {
    const a = db.one<Row>("SELECT * FROM approvals WHERE id = ?", id);
    if (!a) return no("missing", `没有审批 #${id}`);
    if (String(a.kind) !== "send") return no("bad", "只有对外发消息的审批卡支持重试发送");
    const st = String(a.status);
    if (st === "pending") return no("decided", "这张审批卡还没批准，请先点批准通过");
    if (st === "rejected") return no("decided", "这张审批卡已拒绝，不能重试发送");
    if (GONE.has(st)) return no("gone", "这张审批卡已过期或作废，不能重试发送");
    if (st !== "approved") return no("decided", `这张审批卡当前状态为 ${st}，不能重试发送`);

    const ob = db.one<Row>("SELECT * FROM outbox WHERE approval_id = ?", id);
    if (!ob) return no("decided", "未找到关联的发件箱记录，无法重试");
    const obId = Number(ob.id);
    const prevStatus = String(ob.status);

    const blockRetry = (code: Refusal, reason: string): Refused => {
      recordTrace(db, {
        trace_id: `approval:${id}`,
        category: "approval",
        actor: byText(r.by),
        stage: "retry",
        status: "blocked",
        summary: `审批 #${id} 重试发送被拒绝（当前投递态：${prevStatus}）`,
        blocker_reason: reason,
        refs: [`approval:${id}`, `outbox:${obId}`],
        detail: { prev_status: prevStatus, channel: String(a.channel ?? "") },
        ts: now,
      });
      return no(code, reason);
    };

    if (prevStatus === "unknown") {
      return blockRetry("decided", "上次发送回执不明（消息可能已发出），为防重复发两条禁止重试，请先到原渠道确认");
    }
    if (prevStatus === "sent") {
      return blockRetry("decided", "这条消息已经成功发出，无需重试");
    }
    if (prevStatus === "queued" || prevStatus === "sending" || prevStatus === "streaming") {
      return blockRetry("decided", "这条消息正在排队或发送中，请勿重复提交");
    }
    if (prevStatus === "expired") {
      return blockRetry("gone", "这条消息已超过发送时限作废，请复制原文手动处理");
    }
    if (!RETRYABLE.has(prevStatus)) {
      return blockRetry("decided", `当前发件箱状态为 ${prevStatus}，不能重试发送`);
    }

    // Read-only snapshot integrity check: approved text and outbox payload must match verbatim.
    const approvedText = String(a.final_text ?? a.draft ?? "");
    if (approvedText.length === 0 || String(ob.payload) !== approvedText) {
      return blockRetry("bad", "已批准正文与发件箱快照不一致，拒绝重试发送");
    }

    // Extend send window when expired or < 15 min remaining so user-initiated retry won't immediately expire.
    const minWindow = now + 15 * 60_000;
    const origExp = a.expires_at != null ? Number(a.expires_at) : null;
    const nextSendBy = origExp != null
      ? (origExp < minWindow ? now + gateConf().send_by_hours * HOUR : origExp)
      : null;
    const cycleTs = Math.max(now, Number(ob.ts ?? 0) + 1);

    db.run("UPDATE approvals SET result = NULL, expires_at = ? WHERE id = ?", nextSendBy, id);
    const updated = Number(db.run(
      `UPDATE outbox
          SET status = 'queued',
              attempts = 0,
              next_try = NULL,
              error = NULL,
              send_by = ?,
              ts = ?
        WHERE id = ? AND approval_id = ? AND status IN ('failed', 'unrouted', 'awaiting_auth')`,
      nextSendBy, cycleTs, obId, id,
    ).changes);
    if (updated !== 1) return no("decided", "发件箱状态已变化，请刷新后重试");

    recordTrace(db, {
      trace_id: `approval:${id}`,
      category: "approval",
      actor: byText(r.by),
      stage: "retry",
      status: "queued",
      summary: `用户手动重试发送审批 #${id}`,
      blocker_reason: `已重新排入发件箱 #${obId} 等待投递（上次状态：${prevStatus}）`,
      refs: [`approval:${id}`, `outbox:${obId}`],
      detail: { prev_status: prevStatus, channel: String(a.channel ?? ""), as_identity: String(a.as_identity ?? "bot") },
      ts: now,
    });
    log("approvals", "retry queued", { id, outbox_id: obId, prev: prevStatus });
    return { ok: true, outbox_id: obId };
  });
}

// ───────── a batch of approved sends: summary and 「全部重试」 (S3) ─────────

/** at most this many cards in one batch (the GET's ids and the POST's ids are capped the same) */
const BATCH_MAX = 200;
const IN_FLIGHT = new Set(["queued", "sending", "streaming"]);

export interface DeliveryBatch { ids?: number[]; since?: number; now?: number }
export interface DeliveryItem { approval_id: string; title: string; status: string; reason: string | null; reason_code: string | null; action_hint: string | null; retryable: boolean }
export interface DeliverySummary {
  sent: number; in_flight: number; stuck: number; retryable: number;
  reasons: { reason: string; reason_code: string | null; action_hint: string | null; count: number }[];
  items: DeliveryItem[];
}

/** approved sends with their outbox row: the given ids, or those approved since `since` (default 24 h) */
function batchRows(db: Db, b: DeliveryBatch): Row[] {
  const sql = `SELECT a.id, a.title, a.channel, o.status AS ob_status, o.error AS ob_error
                 FROM approvals a JOIN outbox o ON o.approval_id = a.id
                WHERE a.kind = 'send' AND a.status = 'approved'`;
  if (b.ids) {
    const ids = [...new Set(b.ids)].slice(0, BATCH_MAX);
    if (!ids.length) return [];
    return db.all<Row>(`${sql} AND a.id IN (${ids.map(() => "?").join(",")}) ORDER BY a.id`, ...ids);
  }
  const since = b.since ?? (b.now ?? Date.now()) - 24 * HOUR;
  return db.all<Row>(`${sql} AND COALESCE(a.decided_at, a.ts) >= ? ORDER BY a.id LIMIT ?`, since, BATCH_MAX);
}

/** "已发 N，卡住 M" and why, for the cards a client shows together (GET /api/v1/approvals/delivery) */
export function deliverySummary(db: Db, b: DeliveryBatch = {}): DeliverySummary {
  const out: DeliverySummary = { sent: 0, in_flight: 0, stuck: 0, retryable: 0, reasons: [], items: [] };
  const groups = new Map<string, DeliverySummary["reasons"][number]>();
  for (const r of batchRows(db, b)) {
    const status = String(r.ob_status);
    const info = deliveryInfo(r.channel as string | null, status, r.ob_error as string | null);
    out.items.push({ approval_id: String(r.id), title: clip(String(r.title ?? ""), 80), status, ...info });
    if (status === "sent") { out.sent++; continue; }
    if (IN_FLIGHT.has(status)) { out.in_flight++; continue; }
    out.stuck++;
    if (info.retryable) out.retryable++;
    const reason = info.reason ?? humanizeDeliveryError(r.channel as string | null, status, r.ob_error as string | null);
    const g = groups.get(reason);
    if (g) g.count++;
    else groups.set(reason, { reason, reason_code: info.reason_code, action_hint: info.action_hint, count: 1 });
  }
  out.reasons = [...groups.values()].sort((x, y) => y.count - x.count);
  return out;
}

/**
 * 「全部重试」: retryApproval card by card, only for approved sends that are not out and may be retried (failed,
 * unrouted, awaiting_auth). Each card keeps its own approval, text, target and idem_key; nothing is approved here,
 * and unknown (may have gone out), expired and sent cards are reported as skipped, never re-queued.
 */
export function retryStuck(
  db: Db,
  r: DeliveryBatch & { by: Decider },
): { ok: true; retried: string[]; skipped: { id: string; error: string }[]; summary: DeliverySummary } | Refused {
  if (!isMe(db, r.by)) return no("not_me", "只有本人能重试发送");
  return db.tx(() => {
    const retried: string[] = [], skipped: { id: string; error: string }[] = [];
    for (const row of batchRows(db, r)) {
      const status = String(row.ob_status);
      if (status === "sent" || IN_FLIGHT.has(status)) continue;
      const id = Number(row.id);
      if (!RETRYABLE.has(status)) {
        skipped.push({ id: String(id), error: status === "unknown" ? "回执不明，可能已发出，不重试" : status === "expired" ? "已过发送时限作废" : `投递态 ${status} 不能重试` });
        continue;
      }
      const res = retryApproval(db, id, { by: r.by, now: r.now });
      if (res.ok) retried.push(String(id));
      else skipped.push({ id: String(id), error: res.error });
    }
    if (retried.length) log("approvals", "batch retry queued", { n: retried.length, skipped: skipped.length });
    return { ok: true as const, retried, skipped, summary: deliverySummary(db, r) };
  });
}

function targetDescription(a: Row, row: OutboxRow): string {
  const ch = channelDisplayName(String(a.channel ?? row.channel ?? ""));
  const ctx = contextOf(a);
  const t = row.target ?? {};
  const fallback = String(t.name ?? t.title ?? t.chat_id ?? t.chat ?? t.to ?? t.email ?? a.title ?? "指定会话").trim();
  const to = ctx.chat_name
    ? placeLabelOf(ctx.chat_name, ctx.chat_mode, ctx.in_thread)
    : OPAQUE_ID_RE.test(fallback)
      ? `${ch}会话`
      : fallback;
  const idLabel = String(a.as_identity ?? row.as_identity) === "user" ? "用你的身份" : "用机器人身份";
  return `${ch} · ${to}（${idLabel}）`;
}

/** at most one owner DM about cards waiting for authorisation per this window: a batch of nine is one nudge, not nine */
const AWAIT_AUTH_DM_WINDOW = 30 * 60_000;
const AWAIT_AUTH_DM_KEY = "outbox.await_auth.dm_at";

/**
 * Outbox settled listener: when an approved `send` ends in `failed`, `unrouted`, or `unknown`, is parked in
 * `awaiting_auth`, or expires while parked, write an immediate local `run_items` receipt (safe client thread or
 * `console:main` fallback, never external group) and optionally enqueue a best-effort Feishu owner DM fallback with
 * 4-layer anti-loop guards (awaiting_auth DMs are also throttled to one per AWAIT_AUTH_DM_WINDOW).
 */
export function handleApprovalDeliverySettled(
  db: Db,
  blobs: string,
  row: OutboxRow,
  status: Parameters<Settled>[1],
  detail?: string,
): void {
  // Guard 1: source isolation — only approved `send` text rows, never delivery notices themselves.
  if (row.approval_id == null || row.kind !== "text") return;
  if (row.idem_key.startsWith("delivery-notice:")) return;
  if (status === "sent") return;

  const a = db.one<Row>("SELECT * FROM approvals WHERE id = ?", row.approval_id);
  if (!a || String(a.kind) !== "send") return;

  const ob = db.one<{ ts: number | null; error: string | null }>("SELECT ts, error FROM outbox WHERE id = ?", row.id);
  const cycleTs = Number(ob?.ts ?? 0);
  const rawErr = detail ?? (ob?.error ? String(ob.error) : null);
  // expired: only when it ran out while waiting for authorisation (an ordinary send_by expiry stays quiet, as before)
  const authExpired = status === "expired" && awaitAuthCode(ob?.error) != null;
  if (status === "expired" && !authExpired) return;
  const waiting = status === "awaiting_auth";
  const noticeName = waiting ? "approval_delivery_awaiting_auth" : "approval_delivery_failed";

  // Safe client lane resolution: only personal/work client threads (`general`, `matter`, `task`), never external chats.
  let clientLane = "console:main";
  if (typeof a.origin_lane === "string" && a.origin_lane.trim()) {
    const t = db.one<{ id: string; lane: string; kind: string }>("SELECT id, lane, kind FROM threads WHERE lane = ?", a.origin_lane);
    if (t && (t.kind === "general" || t.kind === "matter" || t.kind === "task")) {
      clientLane = String(t.lane);
    }
  }

  // Guard 2: per-cycle idempotency lock (prevents duplicate notices within one delivery cycle).
  const approvalId = Number(a.id);
  const dup = db.one(
    `SELECT 1 FROM run_items
      WHERE lane = ? AND kind = 'notice' AND name = ?
        AND json_extract(body_json, '$.approval_id') = ?
        AND json_extract(body_json, '$.cycle_ts') = ?
      LIMIT 1`,
    clientLane, noticeName, approvalId, cycleTs,
  );
  if (dup) return;

  const title = clip(a.title || `审批 #${approvalId}`, 80);
  const channelId = String(a.channel ?? row.channel ?? "");
  const reasonDesc = humanizeDeliveryError(channelId, status, rawErr);
  const targetDesc = targetDescription(a, row);
  const approvedText = redact(String(a.final_text ?? a.draft ?? ""));
  const receiptText = waiting
    ? [
        `⏸ 对外发送等授权：审批 #${approvalId}「${title}」`,
        `原因：${reasonDesc}`,
        `目标：${targetDesc}`,
        "",
        "这条消息还没发出，也没有算作失败。到客户端「设置 › 外部连接」完成授权后会自动发出一次（同一条不会发两遍）；也可以在卡上点「重试发送」立即再试。",
      ].join("\n")
    : authExpired
    ? [
        `⚠️ 对外发送已作废：审批 #${approvalId}「${title}」`,
        `原因：${reasonDesc}`,
        `目标：${targetDesc}`,
        "",
        "这条消息没有发出。若仍需发送，请复制下方已批准原文手动发出：",
        "—— 已批准原文 ——",
        approvedText,
      ].join("\n")
    : status === "unknown"
    ? [
        `⚠️ 对外发送回执不明：审批 #${approvalId}「${title}」`,
        `原因：${reasonDesc}`,
        `目标：${targetDesc}`,
        "",
        "这条消息可能已经发出。为防止重复发两条，系统不会自动重发，也已关闭重试入口。请先到原渠道确认对方是否已收到；若确认未发出，可复制下方已批准原文手动补发：",
        "—— 已批准原文 ——",
        approvedText,
      ].join("\n")
    : [
        `⚠️ 对外发送未成功：审批 #${approvalId}「${title}」`,
        `原因：${reasonDesc}`,
        `目标：${targetDesc}`,
        "",
        "这条消息没有发出。你可以在客户端「办事 → 等你点头」修复连接或权限后点「重试发送」，或直接复制下方已批准原文手动发出：",
        "—— 已批准原文 ——",
        approvedText,
      ].join("\n");

  const now = Date.now();
  // Guard 3: zero-network local SQLite persistence into `run_items` (never goes through outbox).
  db.tx(() => {
    touchThread(db, clientLane, now);
    itemStart(db, blobs, {
      lane: clientLane,
      run_id: a.run_id ? String(a.run_id) : `approval:${approvalId}`,
      kind: "notice",
      name: noticeName,
      body: {
        text: receiptText,
        ref: `approval:${approvalId}`,
        approval_id: approvalId,
        delivery_status: status,
        approved_text: approvedText,
        cycle_ts: cycleTs,
      },
      status: waiting ? "done" : "error",
    });
  });

  // Guard 4: optional owner-only Feishu DM fallback (short-circuits on channel-wide outage or self-DM target).
  const dmChat = db.kvGet(OWNER_DM_KEY);
  const feishuReady = Boolean(channelOf("feishu")) && Boolean(dmChat);
  const feishuBroken = status === "unrouted" || Boolean(rawErr && /feishu bot identity is not configured/i.test(rawErr));
  const rowTargetChat = typeof row.target?.chat_id === "string"
    ? row.target.chat_id
    : (typeof row.target?.chat === "string" ? row.target.chat : undefined);
  const isSelfDmTarget = Boolean(
    dmChat && (rowTargetChat === dmChat || (row.channel === "feishu" && row.target?.to === "dm")),
  );
  if (feishuReady && dmChat && !feishuBroken && !isSelfDmTarget) {
    let noticeIdemKey = `delivery-notice:approval:${approvalId}:cycle:${cycleTs}`;
    let dmText = receiptText;
    if (waiting) {
      const last = Number(db.kvGet(AWAIT_AUTH_DM_KEY) ?? 0);
      if (now - last < AWAIT_AUTH_DM_WINDOW) return;
      db.kvSet(AWAIT_AUTH_DM_KEY, String(now));
      noticeIdemKey = `delivery-notice:await-auth:${now}`;
      dmText = `有外发卡在等飞书个人身份授权（审批 #${approvalId}「${title}」等），还没发出。到客户端「设置 › 外部连接」授权后会自动发出，不用逐张重试。`;
    }
    try {
      enqueue(db, {
        channel: "feishu",
        kind: "text",
        as_identity: "bot",
        approval_id: null,
        target: { to: "dm", chat: dmChat, surface: "feishu:dm" },
        payload: dmText,
        lane: OWNER_DM_LANE,
        idem_key: noticeIdemKey,
      });
    } catch (e) {
      log("approvals", "feishu failure receipt enqueue skipped", { id: approvalId, err: String((e as Error)?.message ?? e).slice(0, 200) });
    }
  }
}
