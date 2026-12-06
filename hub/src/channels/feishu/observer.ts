// Reading groups as me (§读2.2, §触2.5), ported from core/src/observer.ts. Every 30 s: search the messages I can see
// since the cursor (2 min overlap, never more than 6 h back) and record them for triage. Runs in shadow mode too.
// Group switches and the first-run review are cards in the admin chat; their clicks come back through actions.ts.
import { parseDocument } from "yaml";
import type { FeishuGroupsSummary } from "../../../../protocol/api/itself.ts";
import { channelsConf, gateConf, groupsConf, parseText, sourcesConf, type Activation } from "../../config/load.ts";
import { widening } from "../../config/widening.ts";
import { readConfigFile, saveConfigText } from "../../config/write.ts";
import { all, db as ambientDb, kvGet, kvSet, one, run } from "../../db/ambient.ts";
import { recordTrace, recordTraceAmbient } from "../../audit/traces.ts";
import type { Db } from "../../db/db.ts";
import { markReplied, markRepliedByReaction, openFeishuEventMessages, setMessageThread, threadRootCandidates } from "../../ledgers/events.ts";
import { log } from "../../log.ts";
import { channel } from "../registry.ts";
import { button, buttons, card, md, type FeishuCard } from "./cards.ts";
import type { FeishuChannel } from "./plugin.ts";
import { ownerFeishu } from "./plugin.ts";
import { ownerDmChat } from "./state.ts";
import { userIdentityReady, type Lark } from "./user.ts";

const POLL_MS = Number(process.env.UT_OBSERVE_S ?? process.env.SBOT_OBSERVE_S ?? 30) * 1000;
// Feishu im.reactions.batch_query caps each request at 20 message IDs (and page_size_per_message at 10)
const REACTION_BATCH_SIZE = 20;
const REACTION_PAGE_SIZE = 10;
const MAX_REACTION_PAGES = 5;
const REACTION_LOOKBACK_DAYS = 14;
// S4: after a longer outage his own words are still fetched this far back (others' stay skipped past 6 h)
const GAP_OWNER_MS = 72 * 3600_000;
const REACTION_SCOPE_ERR_RE = /missing_scope|no_permission|im:message\.reactions:read|99991672|99991679/i;
export const ACT_LABEL: Record<Activation, string> = { always: "全部", when_mentioned: "只看@我", digest: "只出摘要", disabled: "关闭" };

/** set by approvals (W1d): a message or confirmation reaction from the user voids pending drafts (§触2.4, §读2.5) */
export const observerHooks: { ownerMessage: (chat: string, ts: number, msgId: string, opts?: { triggerOnly?: boolean }) => void } = { ownerMessage: () => {} };

type GroupsConfig = ReturnType<typeof groupsConf>;
type ChatRow = { chat_id: string; name?: string | null; external?: number | null; muted?: number | null };

/** default rules (§触2.5); `why` says which applied */
export function activationOf(chatId: string, name?: string, g: GroupsConfig = groupsConf(), chatRow?: ChatRow): { act: Activation; why: string } {
  const o = g.groups?.[chatId]?.activation;
  if (o) return { act: o, why: "手动设置" };
  const c = chatRow ?? (() => { try { return one("SELECT chat_id, name, external, muted FROM chats WHERE chat_id=?", chatId) as ChatRow | undefined; } catch { return undefined; } })();
  const n = String(name ?? c?.name ?? "").toLowerCase();
  const w = gateConf().sensitive_words.find((x) => n.includes(x.toLowerCase()));
  if (w) return { act: "disabled", why: `敏感词「${w}」` };
  if (c?.external) return { act: "digest", why: "外部群" };
  if (c?.muted) return { act: "digest", why: "免打扰" };
  return { act: g.default ?? "always", why: "默认" };
}

/** Live summary of discovered Feishu groups and the §触2.5 review gate, for desktop UI & system prompt. */
export function groupsReviewSummary(d?: Db): FeishuGroupsSummary {
  let g: GroupsConfig;
  try { g = groupsConf(); } catch { g = { reviewed: false, default: "always" }; }
  let rows: ChatRow[] = [];
  try {
    const conn = d ?? ambientDb();
    rows = conn.all<ChatRow>("SELECT chat_id, name, external, muted FROM chats");
  } catch {
    rows = [];
  }
  let always = 0, digest = 0, disabled = 0;
  for (const r of rows) {
    const { act } = activationOf(String(r.chat_id), r.name ?? undefined, g, r);
    if (act === "always") always++;
    else if (act === "digest") digest++;
    else if (act === "disabled") disabled++;
  }
  return {
    reviewed: Boolean(g.reviewed),
    default_act: (g.default ?? "always") as Activation,
    total: rows.length,
    always,
    digest,
    disabled,
  };
}

/**
 * Explicit owner confirmation of Feishu group observation (§触2.5): writes `reviewed: true` and `default`
 * to groups.yaml through saveConfigText(), initializes observer.cursor to now (never backfills history),
 * and immediately kicks the running FeishuChannel observer.
 */
export async function confirmGroupsReview(
  d: Db,
  defaultAct: "always" | "when_mentioned",
  actor = "client",
): Promise<FeishuGroupsSummary> {
  const mode: "always" | "when_mentioned" = defaultAct === "when_mentioned" ? "when_mentioned" : "always";
  const cur = readConfigFile("groups.yaml");
  const doc = parseDocument(cur.exists ? cur.text : "");
  if (!doc.contents || typeof doc.contents !== "object" || !("set" in doc.contents)) {
    doc.contents = doc.createNode({}) as unknown as typeof doc.contents;
  }
  const changed = doc.get("reviewed") !== true || doc.get("default") !== mode;
  if (changed) {
    doc.set("reviewed", true);
    doc.set("default", mode);
    const nextText = doc.toString();
    const before = cur.exists ? parseText("groups.yaml", cur.text) : {};
    const after = parseText("groups.yaml", nextText);
    const ack = widening("groups.yaml", before, after);
    await saveConfigText(d, "groups.yaml", nextText, cur.hash, {
      source: actor === "feishu" ? "card" : "console",
      actor,
      what: `群观察开始，默认 ${mode}`,
      ack,
    });
  }
  d.kvSet("observer.cursor", String(Date.now()));
  recordTrace(d, {
    trace_id: "triage:observer:review_gate",
    category: "triage",
    actor,
    stage: "observe",
    status: "done",
    summary: `已确认飞书群观察规则（默认 ${mode}）`,
    reason: "用户确认开启飞书群与私聊自动观察",
    detail: { mode },
  });
  const ch = channel("feishu") as (FeishuChannel & { kickObserver?: () => Promise<void> }) | undefined;
  if (ch?.kickObserver) void ch.kickObserver();
  return groupsReviewSummary(d);
}

/** full chat list → chats; returns ids not known before (empty on the very first fill) */
export async function refreshChats(lark: Lark): Promise<string[]> {
  const list = async (muted: boolean) => {
    const out = await lark(["im", "+chat-list", "--as", "user", "--page-all", "--page-size", "100", "--page-limit", "30", "--page-delay", "100",
      ...(muted ? ["--exclude-muted"] : []), "--json"], undefined, 180_000);
    return (JSON.parse(out).data?.chats ?? []) as any[];
  };
  const chats = await list(false);
  const unmuted = new Set((await list(true)).map((c) => c.chat_id));
  const known = new Set(all("SELECT chat_id FROM chats").map((r) => r.chat_id));
  const fresh: string[] = [];
  for (const c of chats) {
    if (!known.has(c.chat_id)) fresh.push(c.chat_id);
    run(`INSERT INTO chats(chat_id, name, external, muted, chat_mode, seen_at) VALUES(?,?,?,?,?,?) ON CONFLICT(chat_id) DO UPDATE SET
         name=excluded.name, external=excluded.external, muted=excluded.muted, chat_mode=excluded.chat_mode, seen_at=excluded.seen_at`,
      c.chat_id, c.name ?? "", c.external ? 1 : 0, unmuted.has(c.chat_id) ? 0 : 1, c.chat_mode ?? "", Date.now());
  }
  kvSet("observer.chats_at", String(Date.now()));
  log("observer", "chat list refreshed", { chats: chats.length, new: known.size ? fresh.length : 0 });
  return known.size ? fresh : [];
}

export function groupCard(chatIds: string[], title = "群开关"): FeishuCard {
  const els: unknown[] = [];
  for (const id of chatIds.slice(0, 8)) {
    const c = one("SELECT * FROM chats WHERE chat_id=?", id);
    const { act, why } = activationOf(id);
    els.push(md(`**${c?.name || "（无名群）"}**${c?.external ? " · 外部" : ""}\n<font color='grey'>现在：${ACT_LABEL[act]}（${why}）</font>`));
    els.push(buttons(...(Object.keys(ACT_LABEL) as Activation[]).map((a) =>
      button(ACT_LABEL[a], { k: "group", chat: id, a }, a === act ? "primary_filled" : "default"))));
  }
  if (!chatIds.length) els.push(md("没有匹配的群。"));
  return card({ title, color: "wathet", elements: els });
}

export function reviewCard(): FeishuCard {
  const rows = all("SELECT * FROM chats");
  const by: Record<Activation, string[]> = { always: [], when_mentioned: [], digest: [], disabled: [] };
  const why: Record<string, number> = {};
  for (const r of rows) { const a = activationOf(r.chat_id, r.name); by[a.act].push(r.name); why[a.why] = (why[a.why] ?? 0) + 1; }
  return card({
    title: "开始观察飞书群之前，先过一遍", color: "orange", elements: [
      md(`你在 **${rows.length}** 个群里。按默认规则：\n- 全部进分拣：${by.always.length}\n- 只出摘要：${by.digest.length}（外部群 ${why["外部群"] ?? 0}、免打扰 ${why["免打扰"] ?? 0}）\n- 关闭（群名有敏感词，连拉都不拉）：${by.disabled.length}`),
      ...(by.disabled.length ? [md(`关闭的：${by.disabled.slice(0, 40).join("、")}${by.disabled.length > 40 ? " …" : ""}`, true)] : []),
      md("群消息会送到第三方模型做分类。确认后才开始读；之后随时在管理群发 `/group 关键词` 改单个群。", true),
      buttons(button("按这个开始", { k: "review", d: "always" }, "primary_filled"), button("先只看 @我 的", { k: "review", d: "when_mentioned" })),
    ],
  });
}

/** search rows: "2026-11-17 08:08" in UTC+8, minute precision */
export function searchTime(v: unknown): number {
  const m = /^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2})(:\d{2})?$/.exec(String(v ?? ""));
  return m ? Date.parse(`${m[1]}T${m[2]}${m[3] ?? ":00"}+08:00`) : Number(v) || Date.now();
}

export interface ReactionItem {
  emoji: string;
  operatorId: string;
  operatorType?: string;
  actionTime: number;
}

/** Parse Feishu reaction timestamps (ms string/number, sec number, or YYYY-MM-DD HH:mm). */
export function parseReactionTime(v: unknown, fallback = Date.now()): number {
  if (typeof v === "number" && Number.isFinite(v) && v > 0) return v < 1e11 ? Math.floor(v * 1000) : Math.floor(v);
  const s = String(v ?? "").trim();
  if (!s) return fallback;
  if (/^\d+$/.test(s)) {
    const n = Number(s);
    if (Number.isFinite(n) && n > 0) return n < 1e11 ? Math.floor(n * 1000) : Math.floor(n);
  }
  const m = /^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2})(:\d{2})?$/.exec(s);
  if (m) return Date.parse(`${m[1]}T${m[2]}${m[3] ?? ":00"}+08:00`);
  const parsed = Date.parse(s);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : fallback;
}

const isObj = (v: unknown): v is Record<string, any> => !!v && typeof v === "object" && !Array.isArray(v);

/**
 * Normalize Feishu reaction records across API shapes:
 * - `im reactions batch_query`: `message_reaction_items[]` with `emoji_type`, `action_time`, `operator.{operator_id|open_id|id}`
 * - `+messages-search` / `+chat-messages-list` enrichment: `{ counts, details }` or a direct array of reaction items
 * - `im reactions list`: `items[]` with `reaction_type.emoji_type`
 */
export function extractReactionItems(raw: unknown): ReactionItem[] {
  const out: ReactionItem[] = [];
  const pushOne = (item: unknown) => {
    if (!isObj(item)) return;
    if (Array.isArray(item.message_reaction_items)) { for (const sub of item.message_reaction_items) pushOne(sub); return; }
    const emojiRaw = item.emoji_type ?? (isObj(item.reaction_type) ? item.reaction_type.emoji_type : item.reaction_type) ?? item.emoji;
    const emoji = typeof emojiRaw === "string" ? emojiRaw.trim() : "";
    if (!emoji) return;
    const baseTime = parseReactionTime(item.action_time ?? item.ts);
    if (Array.isArray(item.operators)) {
      for (const op of item.operators) {
        if (typeof op === "string" && op.trim()) {
          out.push({ emoji, operatorId: op.trim(), actionTime: baseTime });
        } else if (isObj(op)) {
          const operatorId = String(op.operator_id ?? op.open_id ?? op.id ?? "").trim();
          const operatorType = typeof op.operator_type === "string" ? op.operator_type : undefined;
          if (operatorId) out.push({ emoji, operatorId, operatorType, actionTime: parseReactionTime(op.action_time ?? op.ts, baseTime) });
        }
      }
      return;
    }
    const op = isObj(item.operator) ? item.operator : item;
    const operatorId = String(op.operator_id ?? op.open_id ?? op.id ?? item.operator_id ?? item.open_id ?? "").trim();
    const operatorType = typeof (op.operator_type ?? item.operator_type) === "string" ? String(op.operator_type ?? item.operator_type) : undefined;
    if (!operatorId) return;
    out.push({ emoji, operatorId, operatorType, actionTime: baseTime });
  };
  if (Array.isArray(raw)) {
    for (const item of raw) pushOne(item);
  } else if (isObj(raw)) {
    if (Array.isArray(raw.message_reaction_items)) for (const item of raw.message_reaction_items) pushOne(item);
    else if (Array.isArray(raw.items)) for (const item of raw.items) pushOne(item);
    else if (Array.isArray(raw.details)) for (const item of raw.details) pushOne(item);
    else pushOne(raw);
  }
  return out;
}

/** Return the earliest reaction added by `ownerId` whose emoji matches `emojis` (case-insensitive). */
export function findOwnerAckReaction(items: readonly ReactionItem[], ownerId: string | undefined, emojis: readonly string[]): ReactionItem | undefined {
  const owner = String(ownerId ?? "").trim();
  if (!owner || !emojis.length) return undefined;
  const allowed = new Set(emojis.map((e) => e.trim().toLowerCase()).filter(Boolean));
  if (!allowed.size) return undefined;
  const hits = items.filter((it) =>
    it.operatorId === owner && (!it.operatorType || it.operatorType === "user") && allowed.has(it.emoji.toLowerCase()),
  );
  if (!hits.length) return undefined;
  hits.sort((a, b) => a.actionTime - b.actionTime);
  return hits[0];
}

export class Observer {
  #timer?: NodeJS.Timeout;
  #busy = false;
  #warned = false;
  #reactionScopeWarned = false;
  #reviewTraceLogged = false;
  #tracedDisabled = new Set<string>();
  #threadsLooked = new Set<string>();
  #lark: Lark;
  #plugin: FeishuChannel;

  constructor(o: { lark: Lark; plugin: FeishuChannel }) { this.#lark = o.lark; this.#plugin = o.plugin; }

  start() { this.#timer = setInterval(() => void this.tick(), POLL_MS); void this.tick(); }
  stop() { clearInterval(this.#timer); }

  /**
   * S4: his word in a thread whose root we stored before the thread existed (a root only carries its thread id once
   * there are replies). Re-read the chat's open asks once per thread; the one that now has this thread id is the root.
   * A failed lookup only means the old behaviour: the word counts for nothing and the ask stays open.
   */
  async #findThreadRoot(chat: string, thread: string) {
    if (this.#threadsLooked.has(thread)) return;
    if (this.#threadsLooked.size >= 500) this.#threadsLooked.clear();
    this.#threadsLooked.add(thread);
    const ids = threadRootCandidates(chat);
    if (!ids.length) return;
    try {
      const d = JSON.parse(await this.#lark(["im", "+messages-mget", "--as", "user", "--message-ids", ids.join(","), "--no-reactions", "--json"], undefined, 60_000));
      const roots = ((d.data ?? d).messages ?? []).filter((x: any) => x?.thread_id === thread).map((x: any) => String(x.message_id));
      if (setMessageThread(roots, thread)) log("observer", "thread root found", { n: roots.length });
    } catch (e) {
      log("observer", "thread root lookup failed", { err: String((e as Error)?.message ?? e).slice(0, 200) });
    }
  }

  async tick() {
    if (this.#busy) return;
    this.#busy = true;
    try {
      if (!(await userIdentityReady(this.#lark))) {
        if (!this.#warned) {
          log("observer", "user identity not authorized on this host: observer idle");
          recordTraceAmbient({
            trace_id: "triage:observer:auth",
            category: "triage",
            actor: "feishu-observer",
            stage: "observe",
            status: "blocked",
            summary: "飞书观察器暂停：用户身份未授权",
            blocker_reason: "本机 lark-cli 飞书用户身份未登录或授权失效，无法拉取群与私聊消息",
            action_hint: "settings:connectors",
          });
        }
        this.#warned = true;
        return;
      }
      if (this.#warned) {
        log("observer", "user identity back: polling again");
        this.#warned = false;
        recordTraceAmbient({
          trace_id: "triage:observer:auth",
          category: "triage",
          actor: "feishu-observer",
          stage: "observe",
          status: "done",
          summary: "飞书用户身份已恢复，观察器恢复轮询",
        });
      }
      if (!groupsConf().reviewed) {
        if (!this.#reviewTraceLogged) {
          this.#reviewTraceLogged = true;
          recordTraceAmbient({
            trace_id: "triage:observer:review_gate",
            category: "triage",
            actor: "feishu-observer",
            stage: "observe",
            status: "blocked",
            summary: "飞书群观察等待确认",
            blocker_reason: "groups.yaml 尚未确认群观察规则（reviewed=false），新消息暂不进入分拣",
            action_hint: "settings:connectors",
          });
        }
        await this.#postReview();
        return;
      }
      this.#reviewTraceLogged = false;
      if (Date.now() - Number(kvGet("observer.chats_at") ?? 0) > 24 * 3600_000) await this.#newGroups(await refreshChats(this.#lark));
      await this.poll();
    } catch (e) {
      log("observer", "tick failed", { err: String((e as Error)?.message ?? e).slice(0, 300) });
    } finally { this.#busy = false; }
  }

  async #postReview() {
    // Always populate the chats table once a day even when admin_chat is unconfigured,
    // so the desktop client can show exact group counts for explicit owner confirmation (§触2.5).
    if (Date.now() - Number(kvGet("observer.chats_at") ?? 0) > 24 * 3600_000) await refreshChats(this.#lark);
    const target = channelsConf().feishu.admin_chat || ownerDmChat();
    if (!target || kvGet("observer.review_card")) return;
    const id = await this.#plugin.sendCardTo(target, reviewCard());
    if (id) kvSet("observer.review_card", id);
  }

  async #newGroups(ids: string[]) {
    const admin = channelsConf().feishu.admin_chat;
    if (!admin || !ids.length) return;
    const id = await this.#plugin.sendCardTo(admin, groupCard(ids, `新加入了 ${ids.length} 个群，按默认规则处理`));
    if (id) kvSet(`groupcard:${id}`, JSON.stringify(ids.slice(0, 8)));
  }

  #applyOwnerReaction(msgId: string, emoji: string, ts: number, fallbackChatId: string | null | undefined, levels: readonly string[]): number {
    const closed = markRepliedByReaction(msgId, emoji, ts, { levels });
    if (!closed.length) return 0;
    const voided = new Set<string>();
    for (const r of closed) {
      const chatId = r.placeId ?? fallbackChatId ?? "";
      for (const mId of r.msgIds) {
        const key = `${chatId}:${mId}`;
        if (voided.has(key)) continue;
        voided.add(key);
        observerHooks.ownerMessage(chatId, ts, mId, { triggerOnly: true });
      }
    }
    recordTraceAmbient({
      trace_id: `triage:reaction:${msgId}`,
      category: "triage",
      actor: "feishu-observer",
      stage: "reaction_close",
      status: "done",
      summary: `飞书表情回应「${emoji}」自动关闭 ${closed.length} 条待回事件`,
      reason: `检测到用户本人添加确认表情 ${emoji}，自动结案并作废关联待审批草稿`,
      refs: closed.map((r) => `event:${r.eventId}`),
      detail: { emoji, closed: closed.length },
    });
    return closed.length;
  }

  async poll() {
    const end = Date.now();
    const cursor = Number(kvGet("observer.cursor") ?? end);
    const from = cursor - 120_000;
    const start = Math.max(from, end - 6 * 3600_000);
    // the search API rejects fractional seconds
    const iso = (ms: number) => new Date(Math.floor(ms / 1000) * 1000).toISOString().replace(/\.\d{3}Z$/, "+00:00");
    // Keep --no-reactions so missing im:message.reactions:read never breaks core message polling; delayed and live
    // reactions are checked separately in pollOpenReactions() with graceful degradation (and inline m.reactions if present).
    const search = async (a: number, b: number, more: string[] = []) => JSON.parse(await this.#lark(["im", "+messages-search", "--as", "user", "--query", "",
      "--start", iso(a), "--end", iso(b), ...more, "--page-all", "--page-size", "50", "--page-limit", "40", "--no-reactions", "--json"], undefined, 120_000)).data?.messages ?? [];
    const owner = ownerFeishu();
    // S4: down (or asleep) longer than the window: others' old messages stay skipped, but his own words from the gap
    // still come in, so what he answered meanwhile is not reminded as 「要你回」 the next morning. Optional: a failure
    // here is logged and the normal window still runs.
    let gap: any[] = [];
    if (owner && from < start) {
      try { gap = (await search(Math.max(from, end - GAP_OWNER_MS), start, ["--sender", owner])).filter((m: any) => m.sender?.id === owner); }
      catch (e) { log("observer", "gap search for own words failed", { err: String((e as Error)?.message ?? e).slice(0, 200) }); }
    }
    const rows: any[] = [...gap, ...await search(start, end)];
    const { admin_chat, workbench_chat } = channelsConf().feishu;
    const src = sourcesConf(), dm = src.feishu.dm, ack = src.feishu.reaction_ack, botDm = ownerDmChat();
    let added = 0, unknownChat = false;
    for (const m of rows) {
      const p2p = m.chat_type === "p2p";
      if ((p2p && (!dm || m.chat_id === botDm)) || m.chat_id === admin_chat || m.chat_id === workbench_chat || m.deleted) continue;
      const s = m.sender ?? {};
      if (src.exclude.chats.includes(m.chat_id) || (s.id && src.exclude.persons.includes(s.id))) continue;   // Y5
      const reactionHit = ack.enabled && owner && m.reactions
        ? findOwnerAckReaction(extractReactionItems(m.reactions), owner, ack.emojis)
        : undefined;
      if (reactionHit) {
        this.#applyOwnerReaction(m.message_id, reactionHit.emoji, reactionHit.actionTime, m.chat_id, ack.levels);
      }
      const existing = one("SELECT raw_json FROM messages WHERE id=?", m.message_id);
      if (existing) {
        if (reactionHit) {
          try {
            const raw = JSON.parse(String(existing.raw_json ?? "{}"));
            if (!raw.owner_ack_reaction) {
              raw.owner_ack_reaction = { emoji: reactionHit.emoji, ts: reactionHit.actionTime };
              run("UPDATE messages SET raw_json=? WHERE id=?", JSON.stringify(raw), m.message_id);
            }
          } catch { /* keep existing raw_json */ }
        }
        continue;
      }
      const isOwner = !!owner && s.id === owner, isBot = s.sender_type && s.sender_type !== "user";
      // the chat list has no DMs: keep the peer's name from their own messages so the chat is never 「unknown」
      if (p2p) run(`INSERT INTO chats(chat_id, name, external, muted, chat_mode, seen_at) VALUES(?,?,0,0,'p2p',?) ON CONFLICT(chat_id) DO UPDATE SET
          name=CASE WHEN excluded.name<>'' THEN excluded.name ELSE chats.name END, seen_at=excluded.seen_at`, m.chat_id, isOwner || isBot ? "" : s.name ?? "", Date.now());
      else if (!one("SELECT 1 FROM chats WHERE chat_id=?", m.chat_id)) unknownChat = true;
      const chatName = p2p ? one("SELECT name FROM chats WHERE chat_id=?", m.chat_id)?.name || m.chat_name || "私聊" : m.chat_name;
      const { act, why } = activationOf(m.chat_id, chatName);
      if (act === "disabled") {
        if (!this.#tracedDisabled.has(m.message_id)) {
          if (this.#tracedDisabled.size >= 500) this.#tracedDisabled.clear();
          this.#tracedDisabled.add(m.message_id);
          recordTraceAmbient({
            trace_id: `triage:skip:${m.message_id}`,
            category: "triage",
            actor: "feishu-observer",
            stage: "skip",
            status: "done",
            summary: `飞书观察器跳过已关闭群消息（${why}）`,
            reason: `群规则为关闭：${why}`,
            refs: [`chat:${m.chat_id}`],
            detail: { why },
          });
        }
        continue;
      }
      const ours = !!one("SELECT 1 FROM outbox WHERE sent_msg_id=?", m.message_id);
      const status = isOwner ? "done" : isBot || ours ? "skipped" : act === "digest" ? "digest" : "pending";
      const ts = searchTime(m.create_time);
      const mentions = (m.mentions ?? []).map((x: any) => x.id);
      run(`INSERT OR IGNORE INTO messages(id, surface, chat_id, thread_id, sender_id, sender_kind, ts, text, raw_json, domain, triage_status)
           VALUES(?,?,?,?,?,?,?,?,?,?,?)`, m.message_id, p2p ? "feishu:p2p" : "feishu:group", m.chat_id, m.thread_id ?? null, s.id ?? null,
        isOwner ? "owner" : isBot ? "bot" : "other", ts, String(m.content ?? ""),
        JSON.stringify({ chat_name: chatName, sender_name: s.name, msg_type: m.msg_type, link: m.message_app_link, reply_to: m.reply_to,
          pos: Number(m.message_position) || undefined, mentions, names: (m.mentions ?? []).map((x: any) => x.name),
          ...(reactionHit ? { owner_ack_reaction: { emoji: reactionHit.emoji, ts: reactionHit.actionTime } } : {}) }),
        p2p ? null : "work", status);
      added++;
      if (isOwner) {
        observerHooks.ownerMessage(m.chat_id, ts, m.message_id);
        if (m.thread_id) await this.#findThreadRoot(m.chat_id, m.thread_id);
        markReplied(m.chat_id, ts, m.reply_to, { id: m.message_id, thread: m.thread_id, pos: Number(m.message_position) || undefined, mentions });
      }
    }
    kvSet("observer.cursor", String(end));
    if (added) log("observer", "polled", { rows: rows.length, added });
    await this.pollOpenReactions();
    if (unknownChat && Date.now() - Number(kvGet("observer.chats_at") ?? 0) > 10 * 60_000) await this.#newGroups(await refreshChats(this.#lark));
  }

  /**
   * Poll reactions for recent open Feishu events (§读2.5) so delayed confirmation reactions added minutes or hours
   * after the original message still auto-close the waiting ask. Degrades gracefully on missing scope or CLI error.
   */
  async pollOpenReactions(): Promise<number> {
    try {
      const src = sourcesConf();
      const ack = src.feishu.reaction_ack;
      if (!ack.enabled || !ack.emojis.length || !ack.levels.length) return 0;
      const owner = ownerFeishu();
      if (!owner) return 0;
      const { admin_chat, workbench_chat } = channelsConf().feishu;
      const excluded = new Set(src.exclude.chats);
      const targets = openFeishuEventMessages({ days: REACTION_LOOKBACK_DAYS, levels: ack.levels })
        .filter((t) => !t.chatId || (!excluded.has(t.chatId) && t.chatId !== admin_chat && t.chatId !== workbench_chat));
      if (!targets.length) return 0;

      const byMsg = new Map(targets.map((t) => [t.messageId, t]));
      let totalClosed = 0;

      for (let i = 0; i < targets.length; i += REACTION_BATCH_SIZE) {
        let queries: Array<{ message_id: string; page_token?: string }> = targets
          .slice(i, i + REACTION_BATCH_SIZE)
          .map((t) => ({ message_id: t.messageId }));

        for (let page = 0; page < MAX_REACTION_PAGES && queries.length; page++) {
          const out = await this.#lark(
            [
              "im", "reactions", "batch_query",
              "--as", "user",
              "--params", JSON.stringify({ user_id_type: "open_id" }),
              "--data", JSON.stringify({ queries, page_size_per_message: REACTION_PAGE_SIZE }),
              "--json",
            ],
            undefined,
            60_000,
          );
          const parsed = JSON.parse(out);
          const body = parsed?.data ?? parsed ?? {};
          const details: any[] = Array.isArray(body.success_msg_reaction_details) ? body.success_msg_reaction_details : [];
          const nextQueries: Array<{ message_id: string; page_token: string }> = [];

          for (const d of details) {
            const msgId = typeof d?.message_id === "string" ? d.message_id : "";
            if (!msgId) continue;
            const items = extractReactionItems(d.message_reaction_items ?? d.items);
            const hit = findOwnerAckReaction(items, owner, ack.emojis);
            if (hit) {
              const target = byMsg.get(msgId);
              totalClosed += this.#applyOwnerReaction(msgId, hit.emoji, hit.actionTime, target?.chatId, ack.levels);
            } else if (d.has_more === true && typeof d.page_token === "string" && d.page_token) {
              nextQueries.push({ message_id: msgId, page_token: d.page_token });
            }
          }
          queries = nextQueries;
        }
      }

      if (this.#reactionScopeWarned) {
        this.#reactionScopeWarned = false;
        log("observer", "reaction polling recovered");
        recordTraceAmbient({
          trace_id: "triage:observer:reactions_scope",
          category: "triage",
          actor: "feishu-observer",
          stage: "reaction_poll",
          status: "done",
          summary: "飞书表情回应轮询已恢复正常",
        });
      }
      if (totalClosed) log("observer", "reactions closed events", { checked: targets.length, closed: totalClosed });
      return totalClosed;
    } catch (e) {
      const msg = String((e as Error)?.message ?? e).slice(0, 300);
      if (REACTION_SCOPE_ERR_RE.test(msg)) {
        if (!this.#reactionScopeWarned) {
          this.#reactionScopeWarned = true;
          log("observer", "reaction polling skipped (missing permission; core message polling unaffected)", { err: msg });
          recordTraceAmbient({
            trace_id: "triage:observer:reactions_scope",
            category: "triage",
            actor: "feishu-observer",
            stage: "reaction_poll",
            status: "blocked",
            summary: "飞书表情回应轮询跳过：缺少读取权限",
            blocker_reason: "飞书用户授权缺少 im:message.reactions:read 权限，表情自动关闭已降级跳过（不影响核心消息拉取）",
            action_hint: "settings:connectors",
          });
        }
      } else {
        log("observer", "reaction polling failed (core message polling unaffected)", { err: msg });
      }
      return 0;
    }
  }
}
