// 事件账本 (DESIGN §读2.5). Triage (Feishu groups, DMs, every source in sources.yaml) and imports write here; matters,
// the morning report, the console and the agent read it.
//
// An event is one meaningful moment, hung on a matter (事) or, until there is one, a loose topic (话头):
//   kind  = what happened:          ask · decision · commitment · progress · risk · deadline · info
//   level = what it asks of him:    fyi 知道就行 · watch 要盯 · reply 要你回 · decide 要你拍板
//   state = open (reply / decide, not handled yet) · seen (fyi / watch) · done · dropped
// The level is what separates "know it" from "answer it"; the kind is what makes a matter's timeline readable.
// Closing is done by code from his behaviour (he answered it there, the draft went out, he rejected it as 不用回)
// or by him (console, event_update), never guessed by a model. When unsure it stays open: an extra reminder is cheap,
// a silently closed ask is not.

import { sourcesConf } from "../config/load.ts";
import { all, emit, one, run, tx } from "../db/ambient.ts";
type Row = Record<string, any>;
import { log } from "../log.ts";
import { localStamp } from "../time.ts";
import { placeName, scrubIds } from "../triage/names.ts";
import { matterReviewConf } from "./conf.ts";
import { MAIN_OPEN, OPEN_MATTER, familyIds, inList, liveId, rootId } from "./matters.ts";

export const KINDS = ["ask", "decision", "commitment", "progress", "risk", "deadline", "info"] as const;
export const LEVELS = ["fyi", "watch", "reply", "decide"] as const;
export const STATES = ["open", "seen", "done", "dropped"] as const;
export const KIND_ZH: Record<string, string> = { ask: "找他", decision: "定了", commitment: "答应", progress: "进展", risk: "风险", deadline: "时间点", info: "信息" };
export const LEVEL_ZH: Record<string, string> = { fyi: "知道就行", watch: "要盯", reply: "要你回", decide: "要你拍板" };
const RANK: Record<string, number> = { fyi: 0, watch: 1, reply: 2, decide: 3 };
export const needsHim = (level: string) => level === "reply" || level === "decide";
export const isTrackableLevel = (level: string) => level === "watch" || level === "reply" || level === "decide";
export const maxLevel = (a: string, b: string) => ((RANK[a] ?? 0) >= (RANK[b] ?? 0) ? a : b);
const DAY = 86400_000;

export const BOT_ACTOR_RE = /(?:机器人|通知助手|监控助手|告警助手|日报助手|定时播报|bot|webhook|github\s*actions|gitlab\s*ci|jenkins|sentry|grafana|prometheus|dependabot|renovate)/i;
export const BROADCAST_SUMMARY_RE = /(?:^(?:【[^】]{1,16}】\s*)?(?:每日|每周|每小时|定时|自动|早间|晚间|晨间)?(?:数据|统计|汇总|战报|看板|大盘|监控|巡检|构建|部署|备份|打卡|考勤|工单量|告警)(?:播报|日报|周报|月报|通知|简报|报告|汇总)|流水线(?:构建)?(?:成功|通过)|build\s+(?:passed|succeeded)|daily\s+digest|weekly\s+report)/i;

/** a topic is a short label shared across places; keep it comparable (no quotes, no spaces, ≤ 24 chars) */
export function normTopic(t: unknown): string | null {
  const s = String(t ?? "").replace(/["'“”‘’「」『』《》【】\[\]()（）#]/g, "").replace(/\s+/g, "").trim().slice(0, 24);
  return s.length >= 2 ? s : null;
}

/** Deterministic fingerprints used to keep undone/dropped auto_tidy matters from resurfacing. */
export function autoTidyFingerprints(o: {
  topic?: string | null;
  title?: string | null;
  place_id?: string | null;
  actor?: string | null;
  summary?: string | null;
}): string[] {
  const fps: string[] = [];
  const nt = normTopic(o.topic);
  if (nt) fps.push(`topic:${nt}`);
  const nTitle = normTopic(o.title);
  if (nTitle) fps.push(`topic:${nTitle}`);
  if (o.place_id && o.actor && BOT_ACTOR_RE.test(o.actor)) {
    fps.push(`bot:${o.place_id}:${o.actor.trim().toLowerCase().slice(0, 40)}`);
  }
  if (!nt && o.summary) {
    const ns = normTopic(String(o.summary).slice(0, 18));
    if (ns && ns.length >= 4) fps.push(`sum:${ns}`);
  }
  return [...new Set(fps)];
}

/** Check if any fingerprint has an active or final auto_tidy dismissal. */
export function isMutedByDismissal(fps: readonly string[]): boolean {
  const list = [...new Set(fps.filter((x) => typeof x === "string" && x.length > 0))];
  if (!list.length) return false;
  return !!one(
    `SELECT 1 FROM dismissals WHERE kind='auto_tidy' AND status IN ('active','final') AND fp IN (${list.map(() => "?").join(",")}) LIMIT 1`,
    ...list,
  );
}

// S4: pleasantries — greetings, thanks, acknowledgements, laughter, stickers — made of nothing but these words
const SMALL_TALK_RE = /^(?:大家好|你好|您好|hello|hi|hey|嗨|哈喽|在吗|在么|在嘛|在不在|哈+|呵+|嘿+|嘻+|谢谢你|谢谢您|谢谢|谢啦|多谢|感谢|thx|thanks|thankyou|好的|好滴|好嘞|好哒|好|ok|okay|嗯+|恩+|噢+|哦+|喔+|收到|了解|明白|早上好|上午好|中午好|下午好|晚上好|早安|午安|晚安|早|辛苦|拜拜|再见|bye|了|啦|呀|啊|呢|吧|哒)+$/;
const PICTURE = () => /\[[^[\]\s]{1,8}\]|\p{Extended_Pictographic}/gu;

/**
 * True when a message is only small talk: 「你好」「在吗」「哈哈」「谢谢」「收到」「早」, an emoji or a sticker code like
 * 「[微笑]」 (mentions aside). Anything with content beyond that (「收到，下午三点评审」) is not.
 */
export function isSmallTalk(text: unknown): boolean {
  const s = String(text ?? "").replace(/@\S+/g, " ").trim();
  if (!s) return false;
  const hadPicture = PICTURE().test(s);
  const rest = s.replace(PICTURE(), "").replace(/[\p{P}\p{S}\p{Z}\s\uFE0F\u200D]/gu, "").toLowerCase();
  if (!rest) return hadPicture;
  return rest.length <= 20 && SMALL_TALK_RE.test(rest);
}

/** Deterministic broadcast noise guard: pure bot broadcasts & periodic digest/CI reports never become matters or tidy questions. */
export function isBroadcastNoiseEvent(e: {
  level?: string | null;
  kind?: string | null;
  actor?: string | null;
  summary?: string | null;
  topic?: string | null;
  msg_ids?: readonly string[] | null;
  msg_ids_json?: string | null;
  source?: string | null;
  ref?: string | null;
}): boolean {
  if (needsHim(String(e.level ?? ""))) return false;
  if (BOT_ACTOR_RE.test(String(e.actor ?? ""))) return true;

  const msgIds = new Set<string>();
  if (Array.isArray(e.msg_ids)) {
    for (const id of e.msg_ids) if (typeof id === "string" && id.trim()) msgIds.add(id.trim());
  }
  if (typeof e.msg_ids_json === "string" && e.msg_ids_json) {
    for (const id of parseMsgIds(e.msg_ids_json)) msgIds.add(id);
  }
  if (!msgIds.size && e.source === "feishu" && typeof e.ref === "string") {
    const base = e.ref.replace(/#\d+$/, "").trim();
    if (base.startsWith("om_")) msgIds.add(base);
  }
  if (msgIds.size) {
    const ids = [...msgIds];
    const rows = all(`SELECT sender_kind, text FROM messages WHERE id IN (${ids.map(() => "?").join(",")})`, ...ids);
    if (rows.length > 0 && rows.every((r) => r.sender_kind === "bot")) return true;
    // S4: an event made only of pleasantries is no matter and nothing to watch
    if (rows.length > 0 && rows.every((r) => isSmallTalk(r.text))) return true;
  }

  const kind = String(e.kind ?? "");
  if (kind === "info" || kind === "progress") {
    if (BROADCAST_SUMMARY_RE.test(String(e.summary ?? "")) || BROADCAST_SUMMARY_RE.test(String(e.topic ?? ""))) {
      return true;
    }
  }
  return false;
}

/** Emit matter change_log frames for matters owning these events (cl_events_u does not emit matter frames). */
export function touchEventMatters(eventIds: readonly number[]) {
  const ids = [...new Set(eventIds.filter((n) => Number.isInteger(n) && n > 0))];
  if (!ids.length) return;
  const rows = all(
    `SELECT DISTINCT matter_id FROM events WHERE id IN (${ids.map(() => "?").join(",")}) AND matter_id IS NOT NULL`,
    ...ids,
  );
  const touched = new Set<number>();
  for (const r of rows) {
    const mid = Number(r.matter_id);
    if (!Number.isInteger(mid) || mid <= 0) continue;
    touched.add(mid);
    const root = rootId(mid);
    if (root) touched.add(root);
  }
  for (const mid of touched) emit("matter", mid);
}

export interface EventIn {
  source: string; ref: string; ts: number; kind: string; level: string; summary: string;
  place?: string | null; place_id?: string | null; actor?: string | null; link?: string | null; domain?: string | null;
  matter_id?: number | null; topic?: string | null; state?: string; done_at?: number | null; done_by?: string | null; msg_ids?: string[];
}

/** Insert one event (idempotent on source + ref). Unknown kinds / levels fall back to info / fyi. Returns its id. */
export function recordEvent(e: EventIn): number {
  const kind = (KINDS as readonly string[]).includes(e.kind) ? e.kind : "info";
  const level = (LEVELS as readonly string[]).includes(e.level) ? e.level : "fyi";
  const live = e.matter_id ? liveId(e.matter_id) : null;   // a matter merged away: its events land on what it became
  const matter = live ? one("SELECT id, domain FROM matters WHERE id=?", live) : undefined;
  const defaultOpen = needsHim(level) || (level === "watch" && !isBroadcastNoiseEvent({ ...e, kind, level }));
  const state = e.state && (STATES as readonly string[]).includes(e.state) ? e.state : defaultOpen ? "open" : "seen";
  const r = run(`INSERT OR IGNORE INTO events(ts, source, ref, place, place_id, actor, kind, level, summary, link, domain, matter_id, topic, state,
      done_at, done_by, msg_ids_json, created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
    e.ts, e.source, e.ref, e.place ?? null, e.place_id ?? null, e.actor ?? null, kind, level, String(e.summary).trim().slice(0, 500), e.link ?? null,
    matter?.domain ?? e.domain ?? null, matter?.id ?? null, normTopic(e.topic), state, e.done_at ?? null, e.done_by ?? null,
    e.msg_ids?.length ? JSON.stringify(e.msg_ids) : null, Date.now());
  return r.changes ? Number(r.lastInsertRowid) : one("SELECT id FROM events WHERE source=? AND ref=?", e.source, e.ref)!.id as number;
}

/** one thing he said: a Feishu message or a source item marked from_me. `pos` orders a chat; Feishu times are per minute. */
export interface Word { id?: string; ts: number; pos?: number; replyTo?: string; thread?: string | null; mentions?: string[] }
interface Said { id?: string; ts: number; pos?: number; thread?: string | null; sender?: string | null; surface?: string; chat?: string }
type Timed = { ts: number; pos?: number };

const rawOf = (m: Row) => JSON.parse(m.raw_json ?? "{}");
const saidOf = (m: Row): Said => ({ id: m.id, ts: Number(m.ts), pos: rawOf(m).pos, thread: m.thread_id, sender: m.sender_id, surface: m.surface, chat: m.chat_id });
export const wordOf = (m: Row): Word => {
  const x = rawOf(m);
  const mentions = Array.isArray(x.mentions)
    ? x.mentions.map((v: unknown) => (typeof v === "string" ? v : v && typeof v === "object" ? String((v as any).open_id ?? (v as any).user_id ?? "") : "")).filter(Boolean)
    : undefined;
  return { id: m.id, ts: Number(m.ts), pos: x.pos, replyTo: x.reply_to, thread: m.thread_id, mentions };
};
const later = (a: Timed, b: Timed) => a.pos != null && b.pos != null ? a.pos > b.pos : a.ts >= b.ts;
/** a DM, or one named thing in a source (a ticket): anything he says there is about it. A source with no `where` is a feed. */
const oneConversation = (m: Said) => m.surface === "feishu:p2p" || (!!m.surface?.startsWith("source:") && m.chat !== `${m.surface.slice(7)}:${m.surface.slice(7)}`);
const eventSaid = (e: Row): Said[] => {
  const ids: string[] = JSON.parse(e.msg_ids_json ?? "[]");
  const rows = ids.length ? all(`SELECT * FROM messages WHERE id IN (${ids.map(() => "?").join(",")})`, ...ids) : [];
  return rows.length ? rows.map(saidOf) : [{ ts: Number(e.ts), chat: e.place_id }];   // imported events have no messages
};
/** in a group, a plain word only counts right after the ask: this many others talking in between means the talk moved on */
const MAX_BETWEEN = 3;

/**
 * Does this word respond to these messages? The one rule for "he responded" (§读2.5).
 * direct: he replied to one of them, or spoke in their thread. plain: an unaddressed word that follows them closely in
 * the same conversation, or one that @s whoever asked. Replying to something else, speaking in another thread, or
 * @-ing someone else is not a response.
 */
function answerKind(w: Word, said: Said[], chat: string): "direct" | "plain" | null {
  const conv = said.some(oneConversation);
  if (w.replyTo) {
    if (said.some((m) => m.id === w.replyTo)) return "direct";
    // S4: in a DM, quoting one of the peer's lines that is no ask ("在吗") is still his answer there; a quote of
    // another ask answers that one, and in a group a quote of something else never counts
    if (!conv || one("SELECT 1 FROM messages WHERE id=? AND event_id IS NOT NULL", w.replyTo)) return null;
  }
  const last = said.reduce((a, b) => (later(b, a) ? b : a));
  if (!later(w, last)) return null;
  if (w.thread) {
    if (said.some((m) => m.thread === w.thread || m.id === w.thread)) return "direct";
    return conv ? "plain" : null;   // S4: a DM thread is still the same one-to-one conversation
  }
  if (conv) return "plain";
  if (said.every((m) => m.thread)) return null;   // asked in a thread, he spoke in the main chat
  if (said.some((m) => m.surface?.startsWith("source:"))) return null;   // a feed: only reply_to / thread tie his word to an item
  if (w.mentions?.length) return said.some((m) => m.sender && w.mentions!.includes(m.sender)) ? "plain" : null;
  const mine = new Set(said.map((m) => m.id));
  const others = all("SELECT * FROM messages WHERE chat_id=? AND sender_kind='other' AND thread_id IS NULL AND ts>=? AND ts<=? LIMIT 50", chat, last.ts, w.ts)
    .map(saidOf).filter((m) => !mine.has(m.id) && later(m, last) && later(w, m));
  return others.length <= MAX_BETWEEN ? "plain" : null;
}

/**
 * S4: a Feishu message only carries its thread id once someone has replied in the thread, so an ask stored before
 * that has none and his word in the thread would answer nothing. Asks still open in this chat that might be the root
 * of a thread (no thread id yet); the observer looks them up and fills it in with `setMessageThread`.
 */
export function threadRootCandidates(chat: string, limit = 50): string[] {
  return all(`SELECT m.id FROM messages m JOIN events e ON e.id=m.event_id
      WHERE m.chat_id=? AND m.thread_id IS NULL AND m.id LIKE 'om_%' AND e.state='open' AND e.level IN ('reply','decide')
      ORDER BY m.ts DESC LIMIT ?`, chat, limit).map((r) => String(r.id));
}
export const setMessageThread = (ids: readonly string[], thread: string) =>
  ids.length ? Number(run(`UPDATE messages SET thread_id=? WHERE thread_id IS NULL AND id IN (${ids.map(() => "?").join(",")})`, thread, ...ids).changes) : 0;

const PLAIN_BURST_MS = 30 * 60_000;
/** #161: one person's split messages in a DM (「子账号」「抢机器」「让 X 去搞一下？」) are one turn; a quote of one closes them all */
export const DIRECT_BURST_MS = 3 * 60_000;

/**
 * He said something at `ts` in this place: close what it answers. A direct reply closes its own event; a plain word
 * closes the newest open ask it fits, plus any immediately preceding open asks in the same unanswered burst
 * (within 30 min with no owner reply in between, or same matter_id in a DM/single-thread conversation) so split
 * follow-up messages don't leave ghost open asks behind.
 * In a one-to-one conversation a direct reply also closes its siblings (#161): asks from the same person within
 * ±3 min of the quoted one, or on the same matter, said before the reply, with no word of his in between. Groups
 * keep the strict rule: a quote closes only what it quotes.
 * Only closes reply/decide events so open `watch` follow-ups stay tracked when the user says "好的".
 */
export function markReplied(placeId: string, ts: number, replyTo?: unknown, more: Omit<Word, "ts" | "replyTo"> = {}, only?: number[]): number {
  const closedIds: number[] = [];
  const close = (id: number) => {
    const ch = Number(run("UPDATE events SET state='done', done_at=?, done_by='replied' WHERE id=? AND state='open' AND level IN ('reply','decide')", ts, id).changes);
    if (ch) closedIds.push(id);
    return ch;
  };
  const hasOwnerBetween = (a: number, b: number) => {
    const [olderTs, newerTs] = a <= b ? [a, b] : [b, a];
    if (newerTs <= olderTs) return false;
    return !!one(
      "SELECT 1 FROM messages WHERE chat_id=? AND sender_kind='owner' AND thread_id IS NULL AND ts>? AND ts<? LIMIT 1",
      placeId,
      olderTs,
      newerTs,
    );
  };
  const reply = typeof replyTo === "string" && replyTo ? replyTo : undefined;
  const target = reply ? one("SELECT event_id FROM messages WHERE id=? AND event_id IS NOT NULL", reply)?.event_id : undefined;
  if (target) {
    let n = 0;
    if (!only || only.includes(target)) n += close(Number(target));   // a source reply can sit under another `where`
    const t = one("SELECT * FROM events WHERE id=?", target);
    if (t && eventSaid(t).some(oneConversation)) {
      const tTs = Number(t.ts), tMatter = t.matter_id != null ? Number(t.matter_id) : null, tActor = t.actor ? String(t.actor) : null;
      for (const e of all("SELECT * FROM events WHERE place_id=? AND id<>? AND state='open' AND level IN ('reply','decide') AND ts<=?", placeId, t.id, ts)) {
        if (only && !only.includes(Number(e.id))) continue;
        const eTs = Number(e.ts);
        const burst = !!tActor && e.actor === tActor && Math.abs(eTs - tTs) <= DIRECT_BURST_MS;
        const sameMatter = tMatter != null && e.matter_id != null && Number(e.matter_id) === tMatter;
        if ((burst || sameMatter) && !hasOwnerBetween(eTs, tTs)) n += close(Number(e.id));
      }
    }
    if (closedIds.length) touchEventMatters(closedIds);
    return n;
  }
  const w: Word = { ...more, ts, replyTo: reply };
  // re-weighing an earlier word for new events: if it already closed something here, find that anchor ask
  let n = 0;
  let plainAnchor: { ts: number; matterId: number | null; actor: string | null; oneConv: boolean } | undefined;
  if (only) {
    const prev = one(
      "SELECT ts, matter_id, actor, msg_ids_json, place_id FROM events WHERE place_id=? AND done_by='replied' AND done_at=? ORDER BY ts DESC, id DESC LIMIT 1",
      placeId,
      ts,
    );
    if (prev) {
      plainAnchor = {
        ts: Number(prev.ts),
        matterId: prev.matter_id != null ? Number(prev.matter_id) : null,
        actor: prev.actor ? String(prev.actor) : null,
        oneConv: eventSaid(prev).some(oneConversation),
      };
    }
  }
  for (const e of all("SELECT * FROM events WHERE place_id=? AND state='open' AND level IN ('reply','decide') ORDER BY ts DESC, id DESC", placeId)) {
    if (only && !only.includes(e.id)) continue;
    const said = eventSaid(e);
    const kind = answerKind(w, said, placeId);
    if (!kind) continue;
    if (kind === "plain") {
      const eTs = Number(e.ts);
      const eMatter = e.matter_id != null ? Number(e.matter_id) : null;
      const eActor = e.actor ? String(e.actor) : null;
      const isOneConv = said.some(oneConversation);
      if (!plainAnchor) {
        plainAnchor = { ts: eTs, matterId: eMatter, actor: eActor, oneConv: isOneConv };
      } else {
        const sameBurst =
          plainAnchor.ts >= eTs &&
          plainAnchor.ts - eTs <= PLAIN_BURST_MS &&
          (isOneConv || plainAnchor.oneConv || (!!plainAnchor.actor && plainAnchor.actor === eActor)) &&
          !hasOwnerBetween(eTs, plainAnchor.ts);
        const sameMatterInConv =
          (isOneConv || plainAnchor.oneConv) &&
          plainAnchor.matterId != null &&
          eMatter === plainAnchor.matterId &&
          !hasOwnerBetween(eTs, plainAnchor.ts);
        if (!sameBurst && !sameMatterInConv) continue;
      }
    }
    n += close(Number(e.id));
  }
  if (closedIds.length) touchEventMatters(closedIds);
  return n;
}

export interface ReactionCloseResult {
  eventId: number;
  matterId: number | null;
  placeId: string | null;
  level: string;
  emoji: string;
  reason: string;
  opId: number;
  msgIds: string[];
}

export interface OpenFeishuMessageTarget {
  messageId: string;
  chatId: string | null;
  eventIds: number[];
}

function parseMsgIds(raw: unknown): string[] {
  if (typeof raw !== "string" || !raw) return [];
  try {
    const arr = JSON.parse(raw);
    return Array.isArray(arr) ? [...new Set(arr.filter((x): x is string => typeof x === "string" && x.trim().length > 0))] : [];
  } catch {
    return [];
  }
}

function eventMsgIds(e: Row): string[] {
  const ids = new Set<string>(parseMsgIds(e.msg_ids_json));
  for (const r of all("SELECT id FROM messages WHERE event_id=?", e.id)) {
    if (typeof r.id === "string" && r.id) ids.add(r.id);
  }
  if (e.source === "feishu" && typeof e.ref === "string") {
    const base = e.ref.replace(/#\d+$/, "").trim();
    if (base.startsWith("om_")) ids.add(base);
  }
  return [...ids];
}

/** Recent open Feishu events' message IDs eligible for reaction-ack polling (§读2.5). */
export function openFeishuEventMessages(o: { days?: number; levels?: readonly string[]; limit?: number } = {}): OpenFeishuMessageTarget[] {
  const days = o.days ?? 14;
  const limit = o.limit ?? 200;
  const levels = [...new Set((o.levels ?? ["reply"]).filter((l) => (LEVELS as readonly string[]).includes(l)))];
  if (!levels.length) return [];
  const rows = all(
    `SELECT id, source, ref, place_id, msg_ids_json FROM events
     WHERE state='open' AND source='feishu' AND ts>=? AND level IN (${levels.map(() => "?").join(",")})
     ORDER BY ts DESC, id DESC LIMIT ?`,
    Date.now() - days * DAY, ...levels, limit,
  );
  const byMsg = new Map<string, OpenFeishuMessageTarget>();
  for (const e of rows) {
    for (const mid of eventMsgIds(e)) {
      if (!mid.startsWith("om_")) continue;
      const cur = byMsg.get(mid);
      if (cur) {
        if (!cur.eventIds.includes(Number(e.id))) cur.eventIds.push(Number(e.id));
        if (!cur.chatId && e.place_id) cur.chatId = String(e.place_id);
      } else {
        byMsg.set(mid, { messageId: mid, chatId: e.place_id ? String(e.place_id) : null, eventIds: [Number(e.id)] });
      }
    }
  }
  return [...byMsg.values()];
}

/**
 * The user reacted to `msgId` with an acknowledged confirmation emoji (§读2.5): close matching open events whose level
 * is allowed by config, record an undoable audit trail in `matter_ops`, and return the closed events so callers can
 * void any pending draft cards tied to those messages.
 */
export function markRepliedByReaction(msgId: string, emoji: string, ts: number, o: { levels?: readonly string[] } = {}): ReactionCloseResult[] {
  const cleanMsgId = String(msgId ?? "").trim();
  const cleanEmoji = String(emoji ?? "").trim();
  const levels = [...new Set((o.levels ?? ["reply"]).filter((l) => (LEVELS as readonly string[]).includes(l)))];
  if (!cleanMsgId || !cleanEmoji || !levels.length) return [];

  const candidates = new Map<number, Row>();
  const linked = one("SELECT event_id FROM messages WHERE id=? AND event_id IS NOT NULL", cleanMsgId);
  if (linked?.event_id != null) {
    const e = one("SELECT * FROM events WHERE id=? AND state='open'", linked.event_id);
    if (e && levels.includes(String(e.level))) candidates.set(Number(e.id), e);
  }
  for (const e of all(
    `SELECT * FROM events WHERE state='open' AND level IN (${levels.map(() => "?").join(",")}) AND (ref=? OR ref LIKE ? OR msg_ids_json LIKE ?) ORDER BY ts DESC, id DESC`,
    ...levels, cleanMsgId, `${cleanMsgId}#%`, `%"${cleanMsgId}"%`,
  )) {
    const ref = String(e.ref ?? "");
    const matches = ref === cleanMsgId || ref.startsWith(`${cleanMsgId}#`) || parseMsgIds(e.msg_ids_json).includes(cleanMsgId);
    if (matches) candidates.set(Number(e.id), e);
  }
  if (!candidates.size) return [];

  const doneAt = Number.isFinite(ts) && ts > 0 ? Math.floor(ts) : Date.now();
  const reason = `已由本人表情回应 ${cleanEmoji} 自动关闭`;
  const closed = tx(() => {
    const out: ReactionCloseResult[] = [];
    for (const e of candidates.values()) {
      const changed = Number(run("UPDATE events SET state='done', done_at=?, done_by='reaction' WHERE id=? AND state='open'", doneAt, e.id).changes);
      if (!changed) continue;
      const touches = e.matter_id != null ? [`e${e.id}`, `m${e.matter_id}`] : [`e${e.id}`];
      const undo = {
        id: Number(e.id), state: String(e.state), level: String(e.level),
        done_at: e.done_at ?? null, done_by: e.done_by ?? null,
        after: { state: "done", level: String(e.level) },
      };
      const opId = Number(run(
        "INSERT INTO matter_ops(ts, kind, summary, why, by, review_id, touches_json, undo_json) VALUES(?,?,?,?,?,?,?,?)",
        Date.now(), "event", `事件 #${e.id}：${reason}`.slice(0, 300), `${reason}（消息 ${cleanMsgId}）`.slice(0, 500),
        "reaction", null, JSON.stringify(touches), JSON.stringify(undo),
      ).lastInsertRowid);
      const msgIds = [...new Set([cleanMsgId, ...eventMsgIds(e)])];
      out.push({
        eventId: Number(e.id),
        matterId: e.matter_id != null ? Number(e.matter_id) : null,
        placeId: e.place_id ? String(e.place_id) : null,
        level: String(e.level),
        emoji: cleanEmoji,
        reason,
        opId,
        msgIds,
      });
    }
    return out;
  });
  if (closed.length) touchEventMatters(closed.map((r) => r.eventId));
  for (const r of closed) {
    log("events", "closed by reaction", { event_id: r.eventId, msg_id: cleanMsgId, emoji: r.emoji, level: r.level, op_id: r.opId, reason: r.reason });
  }
  return closed;
}

/**
 * When another party follows up with a new reply/decide or decision event on the same matter or (chat, topic),
 * automatically settle earlier open `watch` events as progressed, recording undoable auto_tidy matter_ops.
 */
export function settleProgressedWatches(chat: string, newEventIds: readonly number[]): number {
  const ids = [...new Set(newEventIds.filter((n) => Number.isInteger(n) && n > 0))];
  if (!ids.length) return 0;
  const idSet = new Set(ids);
  const fresh = all(`SELECT * FROM events WHERE id IN (${ids.map(() => "?").join(",")}) ORDER BY ts ASC, id ASC`, ...ids);
  const settledIds: number[] = [];
  tx(() => {
    for (const evNew of fresh) {
      if (!evNew.actor) continue;
      const progresses = needsHim(String(evNew.level)) || String(evNew.kind) === "decision";
      if (!progresses) continue;
      let candidates: Row[] = [];
      if (evNew.matter_id != null) {
        candidates = all(
          "SELECT * FROM events WHERE state='open' AND level='watch' AND matter_id=? AND ts<? ORDER BY ts ASC, id ASC",
          Number(evNew.matter_id), Number(evNew.ts),
        );
      } else if (evNew.topic != null) {
        const placeId = evNew.place_id ?? chat;
        if (placeId) {
          candidates = all(
            "SELECT * FROM events WHERE state='open' AND level='watch' AND place_id=? AND topic=? AND ts<? ORDER BY ts ASC, id ASC",
            String(placeId), String(evNew.topic), Number(evNew.ts),
          );
        }
      }
      for (const old of candidates) {
        const oldId = Number(old.id);
        if (idSet.has(oldId) || settledIds.includes(oldId)) continue;
        const ch = Number(run(
          "UPDATE events SET state='done', done_at=?, done_by='progressed' WHERE id=? AND state='open' AND level='watch'",
          Number(evNew.ts), oldId,
        ).changes);
        if (!ch) continue;
        const touches = old.matter_id != null ? [`e${oldId}`, `m${old.matter_id}`] : [`e${oldId}`];
        const undo = {
          id: oldId,
          state: String(old.state),
          level: String(old.level),
          done_at: old.done_at ?? null,
          done_by: old.done_by ?? null,
          after: { state: "done", level: String(old.level) },
        };
        run(
          "INSERT INTO matter_ops(ts, kind, summary, why, by, review_id, touches_json, undo_json) VALUES(?,?,?,?,?,?,?,?)",
          Date.now(),
          "event",
          `事件 #${oldId}：对方已有新进展（#${evNew.id}），自动收口要盯`.slice(0, 300),
          `对方新动态 #${evNew.id}：${String(evNew.summary ?? "").slice(0, 140)}`.slice(0, 500),
          "auto_tidy",
          null,
          JSON.stringify(touches),
          JSON.stringify(undo),
        );
        settledIds.push(oldId);
      }
    }
  });
  if (settledIds.length) touchEventMatters(settledIds);
  return settledIds.length;
}

/** Sweep recent window for any open `watch` events superseded by newer non-owner reply/decide/decision events. */
export function settleRecentProgressedWatches(windowDays = 14): number {
  const since = Date.now() - windowDays * DAY;
  const triggers = all(
    "SELECT id, place_id FROM events WHERE ts>=? AND actor IS NOT NULL AND state<>'dropped' AND (level IN ('reply','decide') OR kind='decision') ORDER BY ts ASC, id ASC LIMIT 300",
    since,
  );
  let total = 0;
  for (const r of triggers) {
    total += settleProgressedWatches(String(r.place_id ?? ""), [Number(r.id)]);
  }
  return total;
}

/** New events: weigh what the user already said or reacted with there (word/reaction can land before Triage gets to the ask). */
export function closeAnswered(placeId: string, ids: number[]): number {
  if (!ids.length) return 0;
  const from = Math.min(...ids.flatMap((id) => { const e = one("SELECT * FROM events WHERE id=?", id); return e ? eventSaid(e).map((m) => m.ts) : []; }));
  let n = 0;
  for (const m of all("SELECT * FROM messages WHERE chat_id=? AND sender_kind='owner' AND ts>=? ORDER BY ts, id", placeId, from)) {
    const { ts, replyTo, ...more } = wordOf(m);
    n += markReplied(placeId, ts, replyTo, more, ids);
  }
  const ack = sourcesConf().feishu.reaction_ack;
  if (ack.enabled && ack.emojis.length && ack.levels.length) {
    const allowed = new Set(ack.emojis.map((x) => x.trim().toLowerCase()).filter(Boolean));
    for (const id of ids) {
      const e = one("SELECT * FROM events WHERE id=? AND state='open'", id);
      if (!e || !ack.levels.includes(String(e.level) as "reply" | "decide")) continue;
      for (const mid of eventMsgIds(e)) {
        const m = one("SELECT raw_json FROM messages WHERE id=?", mid);
        const rx = m ? rawOf(m).owner_ack_reaction : undefined;
        const emoji = typeof rx?.emoji === "string" ? rx.emoji.trim() : "";
        if (emoji && allowed.has(emoji.toLowerCase())) {
          n += markRepliedByReaction(mid, emoji, Number(rx.ts) || Date.now(), { levels: ack.levels }).length;
          break;
        }
      }
    }
  }
  return n;
}

/**
 * Is a raised message no longer worth bringing to him? Returns why, or null if it still is. An ask follows its event:
 * every word he says is weighed once as it arrives (markReplied), so a word spent on another ask isn't reused here.
 */
export function responseTo(m: Row): string | null {
  const e = m.event_id ? one("SELECT * FROM events WHERE id=?", m.event_id) : undefined;
  if (e?.state === "done" || e?.state === "dropped") return e.done_by ?? e.state;
  if (e?.state === "open") return null;
  const said = e ? eventSaid(e) : [saidOf(m)];
  const from = Math.min(...said.map((s) => s.ts));
  for (const o of all("SELECT * FROM messages WHERE chat_id=? AND sender_kind='owner' AND ts>=? ORDER BY ts, id LIMIT 50", m.chat_id, from))
    if (answerKind(wordOf(o), said, m.chat_id)) return "replied";
  return null;
}

/** A draft voided because he spoke there, by words that didn't answer it: the ask goes back to being a reminder. Recent ones only, so old drafts don't resurface. */
export const requeueVoidedDrafts = () => Number(run(`UPDATE messages SET triage_action='notify' WHERE triage_action='draft' AND attn IS NULL
    AND event_id IN (SELECT id FROM events WHERE state='open')
    AND id IN (SELECT trigger_msg_id FROM approvals WHERE kind='send' AND status='invalidated' AND decided_at>=?)`, Date.now() - DAY).changes);

/** true while this message's event is an ask still waiting on him */
export const isOpenAsk = (m: Row) => !!m.event_id && !!one("SELECT 1 FROM events WHERE id=? AND state='open' AND level IN ('reply','decide')", m.event_id);

/** Notices held over the daily cap (§寸2), for the morning report; what he has since responded to is dropped. */
export function takeHeldNotices(): { ts: number; text: string }[] {
  const out = new Map<string, { ts: number; text: string }>();
  for (const m of all("SELECT * FROM messages WHERE attn='held' ORDER BY ts, id LIMIT 200")) {
    if (responseTo(m)) { run("UPDATE messages SET attn='answered' WHERE id=?", m.id); continue; }
    run("UPDATE messages SET attn=NULL, triage_action='notified' WHERE id=?", m.id);
    const e = m.event_id ? one("SELECT * FROM events WHERE id=?", m.event_id) : undefined;
    out.set(e ? `e${e.id}` : m.id, { ts: Number(m.ts), text: e ? eventLine(e, { date: false, tag: false }) : `「${rawOf(m).chat_name ?? "?"}」${m.triage_note || String(m.text).slice(0, 80)}` });
  }
  return [...out.values()];
}

/** Close asks whose draft he decided: sent in his name → done (only once outbox sent, or no outbox row); rejected → dropped. */
export function settleFromApprovals(): number {
  const now = Date.now();
  const approvedIds = all(`SELECT id FROM events WHERE state='open' AND EXISTS (
      SELECT 1 FROM messages m JOIN approvals a ON a.trigger_msg_id=m.id
       WHERE m.event_id=events.id AND a.kind='send' AND a.status='approved'
         AND (NOT EXISTS (SELECT 1 FROM outbox o WHERE o.approval_id=a.id)
              OR EXISTS (SELECT 1 FROM outbox o WHERE o.approval_id=a.id AND o.status='sent'))
    )`).map((r) => Number(r.id));
  const rejectedIds = all(`SELECT id FROM events WHERE state='open' AND EXISTS (
      SELECT 1 FROM messages m JOIN approvals a ON a.trigger_msg_id=m.id WHERE m.event_id=events.id AND a.kind='send' AND a.status='rejected')`)
    .map((r) => Number(r.id));
  const approved = approvedIds.length
    ? Number(run(`UPDATE events SET state='done', done_at=?, done_by='approved' WHERE state='open' AND id IN (${inList(approvedIds)})`, now, ...approvedIds).changes)
    : 0;
  const rejected = rejectedIds.length
    ? Number(run(`UPDATE events SET state='dropped', done_at=?, done_by='rejected' WHERE state='open' AND id IN (${inList(rejectedIds)})`, now, ...rejectedIds).changes)
    : 0;
  const touched = [...approvedIds, ...rejectedIds];
  if (touched.length) touchEventMatters(touched);
  return approved + rejected;
}

export function setEventState(id: number, state: string, by: string): Record<string, any> {
  if (!(STATES as readonly string[]).includes(state)) throw new Error(`state must be one of ${STATES.join(" / ")}`);
  const done = state === "done" || state === "dropped";
  if (!run("UPDATE events SET state=?, done_at=?, done_by=? WHERE id=?", state, done ? Date.now() : null, done ? by : null, id).changes) throw new Error(`no event #${id}`);
  touchEventMatters([id]);
  return one("SELECT * FROM events WHERE id=?", id)!;
}

/** his correction of what an event asks of him; an open/seen state follows the new level */
export function setEventLevel(id: number, level: string) {
  if (!(LEVELS as readonly string[]).includes(level)) throw new Error(`level must be one of ${LEVELS.join(" / ")}`);
  const e = one("SELECT * FROM events WHERE id=?", id);
  if (!e) throw new Error(`no event #${id}`);
  const state = e.state === "done" || e.state === "dropped" ? e.state : isTrackableLevel(level) ? "open" : "seen";
  run("UPDATE events SET level=?, state=? WHERE id=?", level, state, id);
  touchEventMatters([id]);
}

export const matterKeys = (id: number): string[] => JSON.parse(one("SELECT keys_json AS keys FROM matters WHERE id=?", id)?.keys ?? "[]");
export function addMatterKeys(id: number, keys: (string | null | undefined)[]) {
  const cur = matterKeys(id);
  const next = [...new Set([...cur, ...keys.map(normTopic).filter((k): k is string => !!k)])].slice(0, 40);
  if (next.length !== cur.length) run("UPDATE matters SET keys_json=? WHERE id=?", JSON.stringify(next), id);
  return next;
}

/** hang events on a matter: by id, or every event of a topic that has no matter yet (the topic becomes a key) */
export function linkEvents(o: { matterId: number; ids?: number[]; topic?: string }): number {
  const m = one("SELECT id, domain FROM matters WHERE id=?", liveId(o.matterId) ?? o.matterId);
  if (!m) throw new Error(`no matter #${o.matterId}`);
  return tx(() => {
    let n = 0;
    for (const id of o.ids ?? []) n += Number(run("UPDATE events SET matter_id=?, domain=COALESCE(domain, ?) WHERE id=?", m.id, m.domain, id).changes);
    const topic = normTopic(o.topic);
    if (topic) {
      n += Number(run("UPDATE events SET matter_id=?, domain=COALESCE(domain, ?) WHERE topic=? AND matter_id IS NULL", m.id, m.domain, topic).changes);
      addMatterKeys(m.id, [topic]);
    }
    return n;
  });
}

export function eventsQuery(o: { matter?: number; topic?: string; from?: number; to?: number; levels?: string[]; states?: string[]; q?: string; limit?: number }) {
  const where = ["ts>=?", "ts<=?"], args: any[] = [o.from ?? 0, o.to ?? Date.now() + DAY];
  if (o.matter) { const fam = familyIds(o.matter); where.push(`matter_id IN (${inList(fam) || "NULL"})`); args.push(...fam); }   // a 主线 shows its 子事 too
  const topic = normTopic(o.topic);
  if (topic) { where.push("topic=?"); args.push(topic); }
  if (o.levels?.length) { where.push(`level IN (${o.levels.map(() => "?").join(",")})`); args.push(...o.levels); }
  if (o.states?.length) { where.push(`state IN (${o.states.map(() => "?").join(",")})`); args.push(...o.states); }
  if (o.q) { where.push("(summary LIKE ? OR actor LIKE ? OR place LIKE ?)"); args.push(`%${o.q}%`, `%${o.q}%`, `%${o.q}%`); }
  return all(`SELECT * FROM events WHERE ${where.join(" AND ")} ORDER BY ts DESC, id DESC LIMIT ?`, ...args, Math.min(o.limit ?? 100, 500)).reverse();
}

const STATE_ZH: Record<string, string> = { open: "等他", seen: "", done: "已处理", dropped: "不用了" };
export function eventLine(e: Record<string, any>, o: { date?: boolean; tag?: boolean } = {}): string {
  // S4: an event stored with no place (the bot's event path) or a summary echoing an id still reads by name
  const place = e.place || String(e.place_id ?? "").startsWith("oc_") ? placeName(e.place_id, undefined, e.place) : "";
  const where = [place ? `「${place}」` : "", e.actor ? `${scrubIds(e.actor)}：` : ""].join("");
  const hang = e.matter_id ? `（事 #${e.matter_id}）` : e.topic ? `（话头：${e.topic}）` : "";
  const st = STATE_ZH[e.state] ? ` [${STATE_ZH[e.state]}]` : "";
  return `${o.date === false ? "" : `${localStamp(e.ts).slice(5, 16)} `}[${LEVEL_ZH[e.level] ?? e.level}·${KIND_ZH[e.kind] ?? e.kind}] ${where}${scrubIds(e.summary, { chat: e.place_id })}${hang}${st}${o.tag === false ? "" : ` ‹event:${e.id}›`}`;
}

/** asks still waiting on him (newest first), from the last `days` days (excludes asks on closed/dropped matters) */
export const openAsks = (days = 14, limit = 40) =>
  all(
    `SELECT * FROM events
      WHERE state='open' AND level IN ('reply','decide') AND ts>=?
        AND (matter_id IS NULL OR NOT EXISTS (SELECT 1 FROM matters m WHERE m.id = events.matter_id AND m.status IN ('done','dropped')))
      ORDER BY CASE level WHEN 'decide' THEN 0 ELSE 1 END, ts DESC LIMIT ?`,
    Date.now() - days * DAY,
    limit,
  );

/** the one open matter a topic names (a key or its title). Under one 主线 the 子事 that carries it wins; across 主线 it is ambiguous: null. */
export function matterByKey(topicIn: unknown): number | null {
  const t = normTopic(topicIn);
  if (!t) return null;
  const hits = all(`SELECT id, title, keys_json AS keys, parent_id FROM matters WHERE ${OPEN_MATTER}`)
    .filter((m) => normTopic(m.title) === t || (JSON.parse(m.keys ?? "[]") as string[]).includes(t));
  if (hits.length < 2) return hits.length ? Number(hits[0].id) : null;
  if (new Set(hits.map((m) => rootId(Number(m.id)))).size > 1) return null;
  const kids = hits.filter((m) => m.parent_id);
  return kids.length === 1 ? Number(kids[0].id) : rootId(Number(hits[0].id));
}

/**
 * Which matter a new event goes on (§读2.5). Triage names a 主线 by number; a topic that is the key of one of its 子事
 * narrows it. With no usable number, a topic that is a known key still finds its matter, so a key really does link.
 */
export function resolveEventMatter(matter: unknown, topic: unknown): number | null {
  const n = Number(matter);
  const picked = Number.isInteger(n) && n > 0 ? liveId(n) : null;
  const keyed = matterByKey(topic);
  if (picked && one(`SELECT 1 FROM matters WHERE id=? AND ${OPEN_MATTER}`, picked)) return keyed && rootId(keyed) === rootId(picked) ? keyed : picked;
  return keyed;
}

/** topics that keep coming up in more than one place without a matter: candidates for 起局. Excludes broadcast noise and muted topics. */
export function topicCandidates(days = 7, minEvents = 3, minPlaces = 2, limit = 6) {
  const rows = all(
    `SELECT * FROM events
      WHERE matter_id IS NULL AND topic IS NOT NULL AND ts>=? AND state<>'dropped'
      ORDER BY ts DESC, id DESC LIMIT 2000`,
    Date.now() - days * DAY,
  );
  const grouped = new Map<string, { topic: string; n: number; placeKeys: Set<string>; placeNames: Set<string>; last: number; asks: number }>();
  for (const e of rows) {
    if (isBroadcastNoiseEvent(e)) continue;
    const topic = String(e.topic ?? "");
    if (!topic) continue;
    if (isMutedByDismissal(autoTidyFingerprints(e))) continue;
    let g = grouped.get(topic);
    if (!g) {
      g = { topic, n: 0, placeKeys: new Set(), placeNames: new Set(), last: 0, asks: 0 };
      grouped.set(topic, g);
    }
    g.n++;
    const pKey = e.place_id ?? e.place;
    if (pKey) g.placeKeys.add(String(pKey));
    if (e.place) g.placeNames.add(String(e.place));
    const ts = Number(e.ts ?? 0);
    if (ts > g.last) g.last = ts;
    if (needsHim(String(e.level))) g.asks++;
  }
  return [...grouped.values()]
    .filter((g) => g.n >= minEvents && g.placeKeys.size >= minPlaces && !matterByKey(g.topic) && !isMutedByDismissal([`topic:${g.topic}`]))
    .sort((a, b) => b.n - a.n || b.last - a.last)
    .slice(0, limit)
    .map((g) => ({
      topic: g.topic,
      n: g.n,
      places: g.placeKeys.size,
      where_: [...g.placeNames].join(","),
      last: g.last,
      asks: g.asks,
    }));
}

/**
 * What Triage sees about his ongoing matters and recent topics, so the same thing said in different chats lands on
 * the same matter / topic. 主线 only, carrying the names of everything under them; titles, keys and place names, never
 * the matter pages. The most recently active come first, so a long list loses the quiet ones.
 */
export function triageMatterContext(): string {
  const last = (id: number) => { const f = familyIds(id); return Number(one(`SELECT MAX(ts) t FROM events WHERE matter_id IN (${inList(f)})`, ...f)?.t ?? 0); };
  const ms = all(`SELECT id, title, keys_json AS keys FROM matters WHERE ${MAIN_OPEN} ORDER BY id DESC`).map((m) => ({ ...m, last: last(m.id) }))
    .sort((a, b) => b.last - a.last || b.id - a.id).slice(0, 40);
  const lines = ms.map((m) => {
    const kids = all(`SELECT title, keys_json AS keys FROM matters WHERE parent_id=? AND ${OPEN_MATTER} ORDER BY id`, m.id);
    const keys = [...new Set([m.keys, ...kids.map((k) => k.keys)].flatMap((k) => JSON.parse(k ?? "[]") as string[]))];
    const fam = familyIds(m.id);
    const places = all(`SELECT place, MAX(ts) t FROM events WHERE matter_id IN (${inList(fam)}) AND place IS NOT NULL GROUP BY place ORDER BY t DESC LIMIT 4`, ...fam).map((r) => r.place);
    return `#${m.id} ${m.title}${keys.length ? `（又叫：${keys.slice(0, 8).join("、")}）` : ""}${kids.length ? `；包括：${kids.slice(0, 6).map((k) => k.title).join("、")}` : ""}${places.length ? `；最近在：${places.join("、")}` : ""}`;
  });
  const topics = all(`SELECT topic, COUNT(*) n, GROUP_CONCAT(DISTINCT place) where_ FROM events WHERE matter_id IS NULL AND topic IS NOT NULL AND ts>=?
    GROUP BY topic ORDER BY MAX(ts) DESC LIMIT 15`, Date.now() - 7 * DAY);
  return `他手上的事（matter 填这里的编号）：\n${lines.join("\n") || "（没有）"}\n\n最近的话头（还没归到事里；同一件事沿用这个说法）：\n${
    topics.map((t) => `- ${t.topic}（${t.n} 次${t.where_ ? `，${String(t.where_).split(",").slice(0, 3).join("、")}` : ""}）`).join("\n") || "（没有）"}`;
}

/** per matter, adding up its 子事: counts by level and the asks still open (console list, matter_list) */
export function matterEventStats(id: number) {
  const f = familyIds(id);
  return one(`SELECT COUNT(*) n, SUM(CASE WHEN state='open' AND level IN ('reply','decide') THEN 1 ELSE 0 END) open, MAX(ts) last FROM events WHERE matter_id IN (${inList(f) || "NULL"})`, ...f)!;
}

/** an imported ask nobody has confirmed is still live: old, or on a matter that is no longer open (§读3.2) */
export function isStaleImportAsk(e: Record<string, any>, days = matterReviewConf().ask_days): boolean {
  if (e.source !== "import" || e.state !== "open" || !needsHim(e.level)) return false;
  if (one("SELECT 1 FROM matter_reviews WHERE fp=? AND status='ok'", `ask:${e.id}`)) return false;   // he said it is still waiting on him
  if (Number(e.ts) < Date.now() - days * DAY) return true;
  return !!e.matter_id && !one(`SELECT 1 FROM matters WHERE id=? AND ${OPEN_MATTER}`, liveId(e.matter_id) ?? e.matter_id);
}

/** the morning report's event sections (facts only; the main agent writes the report) */
export function eventsMorningText(since: number): string {
  const list = (xs: string[]) => xs.length ? xs.map((x) => `- ${x}`).join("\n") : "（无）";
  const review = matterReviewConf().on;
  const all_ = openAsks(14, 40), doubtful = review ? all_.filter((e) => isStaleImportAsk(e)) : [];
  const asks = all_.filter((e) => !doubtful.includes(e)).slice(0, 15);
  // everything said about a 主线 or its 子事 reads as one line
  const groups = new Map<number, Record<string, any>[]>();
  for (const e of all("SELECT * FROM events WHERE ts>=? AND matter_id IS NOT NULL ORDER BY ts DESC", since)) {
    const r = rootId(e.matter_id);
    if (r) groups.set(r, [...(groups.get(r) ?? []), e]);
  }
  const rank = (e: Record<string, any>) =>
    e.state === "open" && needsHim(e.level) ? 0
      : e.state === "open" && e.level === "watch" ? 1
      : 2;
  const byMatter = [...groups].sort((a, b) => b[1].length - a[1].length).slice(0, 10).map(([id, es]) => ({
    id, title: one("SELECT title FROM matters WHERE id=?", id)?.title, n: es.length, asks: es.filter((e) => e.state === "open" && needsHim(e.level)).length,
    where_: [...new Set(es.map((e) => e.place).filter(Boolean))].join(","), latest: [...es].sort((a, b) => rank(a) - rank(b))[0],
  }));
  const topics = all(`SELECT topic, COUNT(*) n, GROUP_CONCAT(DISTINCT place) where_ FROM events WHERE matter_id IS NULL AND topic IS NOT NULL AND ts>=?
    GROUP BY topic HAVING n>=2 ORDER BY n DESC LIMIT 8`, since);
  const cands = review ? [] : topicCandidates();   // with the daily review on, these are asked there instead
  const places = (s: unknown) => String(s ?? "").split(",").filter(Boolean).slice(0, 3).join("、");
  const shown = review ? Number(one("SELECT COUNT(*) n FROM matter_reviews WHERE status='shown'")!.n) : 0;
  return `## 等你回 / 拍板（${asks.length}）
${list(asks.map((e) => `${eventLine(e, { tag: false })}（${localStamp(e.ts).slice(5, 10)}）`))}${doubtful.length ? `\n（另有 ${doubtful.length} 条是导入来的旧事项，可能已经过时，等他在整理里确认，不算在上面）` : ""}
## 按事：昨天以来
${list([...byMatter.map((m) => `#${m.id} ${m.title}：${m.n} 条${m.asks ? `（要你回/拍板 ${m.asks}）` : ""}，在 ${places(m.where_)}；${m.latest!.summary}`),
  ...topics.map((t) => `话头「${t.topic}」：${t.n} 条，在 ${places(t.where_)}`)])}
${review ? `## 事的整理\n${shown ? `今天挑了 ${shown} 条要他确认（私聊里的卡片，或控制台 生活 › 事）` : "今天没有要确认的"}` : `## 可能该起局的话头（一周里反复出现、跨好几处，还没有事）
${list(cands.map((t) => `「${t.topic}」：${t.n} 条，${t.places} 处（${places(t.where_)}）${t.asks ? `，其中要他回 ${t.asks}` : ""}`))}`}`;
}
