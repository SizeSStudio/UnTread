// The Feishu channel plugin (03 「channels」). Bot identity over the SDK backend (P9): long connection for messages and
// card clicks, REST for sends and CardKit. User identity (group polling, sending as me) over lark-cli (user.ts).
//
// channels.yaml `feishu.mode: shadow` (09 「测试 home 里的飞书」): no long connection, so no card callbacks either, and
// send() only logs; polling as the user still runs. That lets a test home sit next to the live instance without
// splitting its events (one app, one long connection) or speaking in its chats.
//
// Handlers only write the inbox (ChannelHost.ingest) and return: the SDK acks after the handler, inside Feishu's 3 s.
import { channelsConf, peopleConf, sourcesConf, cached } from "../../config/load.ts";
import { secret } from "../../secrets.ts";
import { kvSet, one, run } from "../../db/ambient.ts";
import { log } from "../../log.ts";
import type { Card, ChannelHost, ChannelPlugin, OutboxRow, SendResult, StreamHandle, TurnContext } from "../types.ts";
import type { SendCardMeta } from "../../approvals.ts";
import type { Backend, Incoming, IncomingMention, Toast } from "./backend.ts";
import { contentText, postContent, renderCard, renderSendApprovalCard, type FeishuCard } from "./cards.ts";
import { describeError, sayToLog, type Say } from "./logger.ts";
import { SdkBackend, parseMentions } from "./sdk.ts";
import { CardStream, closeOrphanCards } from "./stream.ts";
import { larkCli, sendAsUser, userSendBlocker, userSendBlockOfError, type Lark, type UserSendBlock } from "./user.ts";
import { Observer } from "./observer.ts";
import { OWNER_DM_KEY, OWNER_DM_LANE, ownerDmChat } from "./state.ts";
import { isQuiet, QuietViolation } from "../../import/quiet.ts";
import { recordTraceAmbient } from "../../audit/traces.ts";

export { OWNER_DM_KEY, OWNER_DM_LANE, ownerDmChat };

export const CARD_LANE = "card";

const USER_PROBE_MS = 10_000;

/** send-as-me can't go now (no / expired authorisation): the outbox parks it as awaiting_auth (types.ts SendResult) */
function awaitingAuth(o: OutboxRow, b: UserSendBlock): SendResult {
  log("feishu", "send as the user waits for authorisation", { outbox: o.id, code: b.code });
  return { ok: false, error: `awaiting_auth:${b.code}: ${b.detail}`, await_auth: true };
}

/**
 * 底线 check right before sending in my name: an approval id on the outbox row is not enough. The approval must be an
 * approved `send` as the user, not past its send_by, and what goes out — text, chat, and the message replied to — must
 * be exactly what I approved. Any mismatch throws and nothing is sent.
 */
function approvedAsSent(o: OutboxRow, chat: string | undefined, replyTo: string | undefined) {
  const a = one("SELECT kind, status, as_identity, channel, target_json, draft, final_text, expires_at FROM approvals WHERE id=?", o.approval_id!);
  const no = (why: string) => { throw new Error(`refusing to send as the user: approval #${o.approval_id} ${why}`); };
  if (!a) return no("not found");
  if (a.kind !== "send" || a.as_identity !== "user") return no("is not a send as the user");
  if (a.status !== "approved") return no(`is ${a.status}`);
  if (a.channel != null && a.channel !== "feishu") return no("is for another channel");
  if (a.expires_at != null && Number(a.expires_at) < Date.now()) return no("is past its send-by time");
  if (o.payload !== (a.final_text ?? a.draft)) return no("text differs from what was approved");
  let t: Record<string, unknown> = {};
  try { t = JSON.parse(String(a.target_json ?? "{}")); } catch { return no("has an unreadable target"); }
  const at = targetOf(t);
  if (!chat || at.chat !== chat) return no("is for another chat");
  if ((at.replyTo ?? null) !== (replyTo ?? null)) return no("replies to another message");
}

/**
 * Where a row goes. Targets come in three shapes: a TurnContext copy from replies and approvals (`chat`, `msg_id`,
 * `thread`), an outlet (`to`: `chat:admin`, `chat:workbench`, `chat:<oc_id>`, `dm`), and triage's (`chat_id`,
 * `message_id`, `in_thread`). `replace` = re-render that sent card.
 */
export function targetOf(t: Record<string, unknown>): { chat?: string; replyTo?: string; inThread: boolean; replace?: string } {
  const str = (v: unknown) => (typeof v === "string" && v ? v : undefined);
  let chat = str(t.chat_id) ?? str(t.chat);
  const to = str(t.to);
  if (!chat && to) {
    const f = channelsConf().feishu;
    // no admin chat bound yet: admin cards and notices go to my DM instead of failing silently (#105; observer.ts does the same)
    chat = to === "dm" ? ownerDmChat() : to === "chat:admin" ? f.admin_chat || ownerDmChat() : to === "chat:workbench" ? f.workbench_chat
      : to.startsWith("chat:oc_") ? to.slice(5) : undefined;
  }
  return { chat, replyTo: str(t.msg_id) ?? str(t.message_id), inThread: !!(t.in_thread ?? str(t.thread_id) ?? str(t.thread)), replace: str(t.replace) };
}

const STATUS_LINE: Record<string, [string, NonNullable<Card["tone"]>]> = {
  approved: ["已批", "green"], rejected: ["没批", "grey"], expired: ["过期了", "grey"], superseded: ["有新稿，这张作废", "grey"],
  invalidated: ["你已经回过了，这张作废", "grey"], cancelled: ["撤了", "grey"],
};

/**
 * An outbox card payload → a Feishu card. Approval cards (approvals.ts cardOf) click back as {k:"appr", id, v, o}:
 * `v` is the draft_version on the card, so a click on text that has since changed is refused (card-rows.ts).
 */
function cardFor(payload: string): FeishuCard {
  const c = JSON.parse(payload) as (Card & { approval_id?: number; kind?: string; status?: string; draft_version?: number; send_meta?: SendCardMeta }) | FeishuCard;
  if (c && typeof c === "object" && "schema" in c) return c;
  const x = c as Card & { approval_id?: number; kind?: string; status?: string; draft_version?: number; send_meta?: SendCardMeta };
  const done = x.status && x.status !== "pending" ? STATUS_LINE[x.status] ?? [x.status, "grey" as const] : undefined;
  if (x.kind === "send") {
    return renderSendApprovalCard({
      approval_id: x.approval_id,
      title: x.title,
      draft_version: x.draft_version,
      status: x.status,
      lines: x.lines ?? [],
      send_meta: x.send_meta,
      done,
    });
  }
  return renderCard({
    ...x, lines: x.lines ?? [], options: done ? [] : x.options ?? [], question: done ? undefined : x.question,
    ...(done ? { lines: [...(x.lines ?? []), `**${done[0]}**`], tone: done[1] } : {}),
    ...(x.approval_id != null && !done ? { value: { k: "appr", id: x.approval_id, ...(typeof x.draft_version === "number" ? { v: x.draft_version } : {}) } } : {}),
  });
}
/** commands answered by code, never by the model (§触6.6) */
const COMMAND = /^\/(stop|new|cancel|tasks|approvals|todo|pair|devices|model|usage|job|improve|group|help)\b\s*([\s\S]*)$/i;
/** what a workbench topic takes as a command (§触6.9 并行 F: stop and cancel in topics, and the lists); the rest is talk */
const TOPIC_COMMANDS = new Set(["stop", "new", "cancel", "tasks", "approvals", "todo", "help"]);

export const ownerFeishu = (): string | undefined => peopleConf().owner?.ids?.feishu;
/** registered only when channels.yaml has a feishu block */
export const feishuConfigured = () => {
  const c = cached("channels.yaml") as Record<string, unknown> | null | undefined;
  return !!c && typeof c === "object" && !!c.feishu;
};

const ROOT_FETCH_TIMEOUT_MS = 1500;
const ROOT_TEXT_MAX = 2000;
const ROOT_CHECKED_MAX = 500;

export interface MentionMeta {
  key: string;
  name?: string;
  open_id?: string;
  user_id?: string;
  union_id?: string;
  id_type?: string;
  tenant_key?: string;
  is_bot: boolean;
}

export interface TopicRootContext {
  message_id: string;
  text: string;
  message_type?: string;
  sender_type?: string;
  sender_id?: string;
  ts?: number;
  source: "local" | "api";
}

const escapeRegExp = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function stripToken(s: string, pattern: string): string {
  return s.replace(new RegExp(`[ \\t]*${pattern}[ \\t]*`, "g"), (seg, offset: number, full: string) => {
    const before = offset > 0 ? full[offset - 1] : "";
    const after = full[offset + seg.length] ?? "";
    if (!before || !after || before === "\n" || after === "\n") return "";
    return /[ \t]/.test(seg) ? " " : "";
  });
}

/**
 * Strip only mentions targeting this bot, replace non-bot `@_user_N` placeholders with `@<name>`,
 * and return structured mention metadata (with `is_bot` flag) for contact lookup & L2 drafting.
 * Falls back safely when `mentions` is omitted without deleting normal text.
 */
export function resolveMentions(
  rawText: string,
  mentions: readonly IncomingMention[] | undefined,
  bot: { openId?: string; appId?: string } = {},
  messageType?: string,
): { text: string; mentions: MentionMeta[] } {
  const list = Array.isArray(mentions) ? mentions : [];
  const meta: MentionMeta[] = list.map((m) => {
    const isBot = m.key !== "@_all" && Boolean(
      (bot.openId && m.openId === bot.openId) ||
      (bot.appId && m.openId === bot.appId),
    );
    return {
      key: m.key,
      ...(m.name !== undefined ? { name: m.name } : {}),
      ...(m.openId ? { open_id: m.openId } : {}),
      ...(m.userId ? { user_id: m.userId } : {}),
      ...(m.unionId ? { union_id: m.unionId } : {}),
      ...(m.idType ? { id_type: m.idType } : {}),
      ...(m.tenantKey ? { tenant_key: m.tenantKey } : {}),
      is_bot: isBot,
    };
  });

  if (!meta.length) {
    // Legacy/fallback path when Feishu omits `mentions`: only remove raw `@_user_N` placeholders, never prose.
    const cleaned = rawText.replace(/@_user_\d+[ \t]*/g, "").replace(/[ \t]{2,}/g, " ").trim();
    return { text: cleaned, mentions: [] };
  }

  let out = rawText;
  // Longest key first so `@_user_10` is matched before `@_user_1`.
  const ordered = [...meta].sort((a, b) => b.key.length - a.key.length);
  for (const m of ordered) {
    const keyPat = escapeRegExp(m.key) + (/\d$/.test(m.key) ? "(?!\\d)" : "");
    if (m.is_bot) {
      const before = out;
      out = stripToken(out, keyPat);
      // In `post` messages, `contentText` renders `tag: "at"` as `@<user_name>` rather than `@_user_N`.
      if (out === before && messageType === "post" && m.name) {
        out = stripToken(out, escapeRegExp(`@${m.name}`));
      }
      continue;
    }
    if (m.name) {
      out = out.replace(new RegExp(keyPat, "g"), `@${m.name}`);
    }
  }
  return { text: out.replace(/[ \t]{2,}/g, " ").trim(), mentions: meta };
}

async function withTimeout<T>(p: Promise<T>, ms: number, label: string): Promise<T> {
  if (!Number.isFinite(ms) || ms <= 0) return p;
  p.catch(() => {});   // avoid unhandled rejection if timeout settles first
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      p,
      new Promise<never>((_, rej) => {
        timer = setTimeout(() => rej(new Error(`${label}: timeout after ${ms}ms`)), ms);
        timer.unref?.();
      }),
    ]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

export interface FeishuOpts {
  backend?: (creds: { appId: string; appSecret: string }, say: Say) => Backend;
  lark?: Lark;
  /** run the user-identity observer (default true; tests turn it off) */
  observe?: boolean;
  say?: Say;
  /** optional pre-known bot open_id (tests or cached identity) */
  botOpenId?: string;
  /** bounded timeout for fetching a missing topic root message (default 1500 ms) */
  rootFetchTimeoutMs?: number;
  /** how long a user-identity probe is reused before sending as me (default 10 s; tests use 0) */
  userProbeMs?: number;
}

class NoStream implements StreamHandle {
  readonly started = false;
  readonly failed = true;
  update() {}
  async finish() {}
  async dispose() {}
}

export class FeishuChannel implements ChannelPlugin {
  readonly id = "feishu";
  readonly caps = { cards: true, streaming: true, userIdentityRead: true, mail: true, commands: true };
  #o: FeishuOpts;
  #host?: ChannelHost;
  #backend?: Backend;
  #creds?: { appId: string; appSecret: string };
  #observer?: Observer;
  #mode: "live" | "shadow" = "live";
  #stopped = false;
  #reloadChain: Promise<void> = Promise.resolve();
  #botOpenId?: string;
  #botInfoTried = false;
  #rootChecked = new Set<string>();
  #userProbe?: { at: number; block: UserSendBlock | null };
  readonly lark: Lark;

  constructor(o: FeishuOpts = {}) {
    this.#o = o;
    this.lark = o.lark ?? larkCli();
  }

  get mode() { return this.#mode; }
  get say(): Say { return this.#o.say ?? sayToLog; }
  state() { return this.#mode === "shadow" ? "shadow" : this.#backend?.state() ?? "no-bot"; }
  async kickObserver() { await this.#observer?.tick(); }

  async start(h: ChannelHost) {
    this.#stopped = false;
    this.#host = h;
    if (this.#o.observe !== false && !this.#observer) {
      this.#observer = new Observer({ lark: this.lark, plugin: this });
      this.#observer.start();
    }
    await this.#syncBackend(true);
  }

  /**
   * Hot-reload bot mode and credentials after channels.yaml or FEISHU_APP_ID/FEISHU_APP_SECRET changes.
   * Serialized so back-to-back writes (e.g. app id then app secret) never race or leak duplicate backends.
   */
  reload(): Promise<void> {
    const run = async () => {
      if (this.#stopped || !this.#host) return;
      await this.#syncBackend(false);
    };
    const next = this.#reloadChain.then(run, run);
    this.#reloadChain = next.catch(() => {});
    return next;
  }

  async #syncBackend(initial: boolean) {
    const nextMode = channelsConf().feishu.mode;
    const appId = secret("FEISHU_APP_ID"), appSecret = secret("FEISHU_APP_SECRET");
    this.#mode = nextMode;

    if (nextMode === "shadow" || !appId || !appSecret) {
      if (this.#backend) {
        const prev = this.#backend;
        this.#backend = undefined;
        this.#creds = undefined;
        this.#botOpenId = undefined;
        this.#botInfoTried = false;
        try { await prev.close(); } catch (e) { log("feishu", "closing backend during reload failed", { err: describeError(e).slice(0, 200) }); }
        log("feishu", nextMode === "shadow" ? "switched to shadow mode: bot identity off" : "credentials cleared: bot identity off");
      } else if (initial) {
        log("feishu", nextMode === "shadow"
          ? "shadow mode: no long connection, no card callbacks, sends are only logged"
          : "FEISHU_APP_ID / FEISHU_APP_SECRET not in secrets.env: bot identity off");
      }
      return;
    }

    if (this.#backend && this.#creds?.appId === appId && this.#creds?.appSecret === appSecret) return;

    if (this.#backend) {
      const prev = this.#backend;
      this.#backend = undefined;
      this.#creds = undefined;
      this.#botOpenId = undefined;
      this.#botInfoTried = false;
      try { await prev.close(); } catch (e) { log("feishu", "closing previous backend failed", { err: describeError(e).slice(0, 200) }); }
    }
    if (this.#stopped) return;

    const make = this.#o.backend ?? ((c, say) => new SdkBackend({ ...c, say }));
    const b = make({ appId, appSecret }, this.say);
    this.#backend = b;
    this.#creds = { appId, appSecret };
    try {
      await b.start((e) => this.onEvent(e), {
        ready: () => { log("feishu", "long connection ready"); void this.#afterConnect(); },
        reconnected: () => { log("feishu", "long connection back"); void this.catchUp(); },
        error: (msg) => log("feishu", "long connection error", { err: msg.slice(0, 300) }),
      });
      if (!initial) log("feishu", "bot identity reloaded");
    } catch (e) {
      if (this.#backend === b) { this.#backend = undefined; this.#creds = undefined; }
      throw e;
    }
  }

  async #afterConnect() {
    await this.#refreshBotInfo();
    try { await closeOrphanCards(this.api); } catch (e) { log("feishu", "closing orphan cards failed", { err: describeError(e) }); }
    await this.catchUp();
  }

  #currentBotOpenId(): string | undefined {
    return this.#botOpenId ?? this.#backend?.botOpenId?.() ?? this.#o.botOpenId;
  }

  async #refreshBotInfo(): Promise<string | undefined> {
    const known = this.#currentBotOpenId();
    if (known) return known;
    if (!this.#backend || this.#mode === "shadow") return undefined;
    this.#botInfoTried = true;
    try {
      const d = await withTimeout(this.api("GET", "/open-apis/bot/v3/info"), this.#o.rootFetchTimeoutMs ?? ROOT_FETCH_TIMEOUT_MS, "bot/v3/info");
      const openId = typeof d?.bot?.open_id === "string" ? d.bot.open_id : typeof d?.open_id === "string" ? d.open_id : undefined;
      if (openId) this.#botOpenId = openId;
      return openId;
    } catch (e) {
      log("feishu", "bot info lookup failed", { err: describeError(e).slice(0, 200) });
      return undefined;
    }
  }

  async stop() {
    this.#stopped = true;
    await this.#reloadChain;
    this.#observer?.stop();
    this.#observer = undefined;
    await this.#backend?.close();
    this.#backend = undefined;
    this.#creds = undefined;
    this.#botOpenId = undefined;
    this.#botInfoTried = false;
  }

  /** bot-identity REST; throws when the bot is off (shadow, or no credentials) */
  readonly api = (method: string, path: string, data?: unknown, params?: Record<string, string>): Promise<any> => {
    if (method !== "GET" && isQuiet()) return Promise.reject(new QuietViolation(`${method} ${path.slice(0, 60)}: 导入时只许读`));
    if (!this.#backend) return Promise.reject(new Error(this.#mode === "shadow" ? "feishu is in shadow mode" : "feishu bot identity is not configured"));
    return this.#backend.api(method, path, data, params);
  };

  // ---- receive ----

  onEvent(e: Incoming): Toast | void | Promise<void> {
    try {
      if (e.kind === "card") return this.onCard(e);
      if (this.#needsAsyncHydration(e)) {
        return this.handleMessage(e, "event").then(() => undefined, (err) => {
          // must not reject into the SDK: it would answer 500 and Feishu retries messages; the inbox key dedupes
          log("feishu", "event handling failed", { kind: e.kind, err: describeError(err).slice(0, 300) });
        });
      }
      this.onMessage(e, "event");
    } catch (err) {
      // must not throw into the SDK: it would answer 500 and Feishu retries messages (not clicks); the inbox key dedupes
      log("feishu", "event handling failed", { kind: e.kind, err: describeError(err).slice(0, 300) });
    }
  }

  /** a click: only mine count. One inbox row keyed by event_id; approvals (W1d) and actions.ts act on it. */
  onCard(e: Incoming): Toast {
    const owner = ownerFeishu();
    if (!owner || e.operatorId !== owner) {
      log("feishu", "card click from someone else ignored", { has_operator: !!e.operatorId });
      return { toast: { type: "warning", content: "这张卡片只有本人能操作" } };
    }
    if (!e.eventId) return { toast: { type: "error", content: "没收到事件 id，请再点一次" } };
    let v = e.value;
    if (typeof v === "string") { try { v = JSON.parse(v); } catch { /* keep the string */ } }
    // the card update token is not stored: cards are updated with the bot's own identity (PATCH), so it is never needed
    const r = this.#host!.ingest({
      lane: CARD_LANE, kind: "card", source: "feishu:card", source_msg_id: e.eventId,
      // checked above; operator goes along so approvals.decide can check it against people.yaml itself
      payload: { v: 1, value: v, msg: e.messageId, chat: e.chatId, ts: e.createTime ?? Date.now(), owner: true, operator: e.operatorId },
    });
    if (r.fresh) this.#host!.kick();
    if (v && typeof v === "object" && (v as Record<string, unknown>).k === "appr" && (v as Record<string, unknown>).o === "revise") {
      return { toast: { type: "info", content: "请直接在这张卡片下「回复话题」说明要怎么改" } };
    }
    return { toast: { type: "info", content: "收到" } };
  }

  #markRootChecked(lane: string, rootId: string) {
    const key = `${lane}:${rootId}`;
    this.#rootChecked.add(key);
    if (this.#rootChecked.size > ROOT_CHECKED_MAX) {
      const oldest = this.#rootChecked.values().next().value;
      if (oldest) this.#rootChecked.delete(oldest);
    }
  }

  #routeMessage(e: Incoming) {
    if (!e.messageId || !e.chatId || !e.operatorId) return null;
    if (e.senderType && e.senderType !== "user") return null;              // the bot's own (and other apps')
    const ex = sourcesConf().exclude;
    if (ex.chats.includes(e.chatId) || ex.persons.includes(e.operatorId)) return null;   // Y5: never reaches `messages`
    const owner = ownerFeishu(), isOwner = !!owner && e.operatorId === owner;
    const { admin_chat, workbench_chat } = channelsConf().feishu;
    const ts = e.createTime ?? Date.now();
    const resolved = resolveMentions(
      contentText(e.messageType, e.content),
      e.mentions,
      { openId: this.#currentBotOpenId(), appId: this.#creds?.appId },
      e.messageType,
    );
    const text = resolved.text;
    const mentions = resolved.mentions;
    const p2p = e.chatType === "p2p";
    const surface = p2p ? "feishu:dm" : e.chatId === admin_chat ? "feishu:console" : e.chatId === workbench_chat ? "feishu:workbench" : "feishu:group";

    let lane: string | undefined, kind: "user" | "command" = "user", turnThread: string | undefined;
    const cmd = COMMAND.exec(text);
    if (isOwner && p2p) { lane = OWNER_DM_LANE; if (cmd) kind = "command"; }
    else if (isOwner && surface === "feishu:workbench") {
      lane = `feishu:wb:${e.rootId || e.messageId}`; turnThread = e.threadId ?? e.rootId ?? e.messageId;
      if (cmd && TOPIC_COMMANDS.has(cmd[1]!.toLowerCase())) kind = "command";
    }
    // the admin chat: my lines there are commands (/group, 回滚 <sha>, 更新 seed) or thread replies to cards (改稿)
    else if (isOwner && surface === "feishu:console") { lane = "feishu:console"; kind = "command"; }

    return { isOwner, ts, text, mentions, surface, lane, kind, turnThread, cmd };
  }

  #needsRootContext(lane: string, rootId: string | undefined, messageId: string, kind: "user" | "command"): boolean {
    if (kind !== "user" || !rootId || rootId === messageId) return false;
    if (this.#rootChecked.has(`${lane}:${rootId}`)) return false;
    if (one("SELECT 1 FROM messages WHERE id = ? AND lane = ?", rootId, lane)) return false;
    if (one("SELECT 1 FROM inbox WHERE lane = ? AND (source_msg_id = ? OR json_extract(payload_json, '$.root_id') = ?)", lane, rootId, rootId)) return false;
    return true;
  }

  #localRootContext(rootId: string): TopicRootContext | undefined {
    const row = one("SELECT id, text, sender_id, sender_kind, ts, raw_json FROM messages WHERE id = ?", rootId);
    if (!row) return undefined;
    const text = String(row.text ?? "").trim();
    if (!text || text === "[interactive]") return undefined;
    let messageType: string | undefined;
    try {
      const r = JSON.parse(String(row.raw_json ?? "{}")) as { message_type?: unknown };
      if (typeof r.message_type === "string" && r.message_type) messageType = r.message_type;
    } catch { /* ignore malformed raw_json */ }
    return {
      message_id: rootId,
      text: text.slice(0, ROOT_TEXT_MAX),
      ...(messageType ? { message_type: messageType } : {}),
      ...(typeof row.sender_kind === "string" && row.sender_kind ? { sender_type: row.sender_kind } : {}),
      ...(typeof row.sender_id === "string" && row.sender_id ? { sender_id: row.sender_id } : {}),
      ...(Number(row.ts) ? { ts: Number(row.ts) } : {}),
      source: "local",
    };
  }

  #needsAsyncHydration(e: Incoming): boolean {
    if (!this.#backend || this.#mode === "shadow") return false;
    if (!this.#currentBotOpenId() && !this.#botInfoTried && !!e.mentions?.length) return true;
    const routed = this.#routeMessage(e);
    if (!routed?.lane || !e.rootId) return false;
    if (!this.#needsRootContext(routed.lane, e.rootId, e.messageId!, routed.kind)) return false;
    return !this.#localRootContext(e.rootId);
  }

  async #fetchRootContext(rootId: string, lane: string, surface: string, chatId: string, threadId?: string): Promise<TopicRootContext | undefined> {
    const local = this.#localRootContext(rootId);
    if (local) {
      this.#markRootChecked(lane, rootId);
      return local;
    }
    this.#markRootChecked(lane, rootId);
    if (!this.#backend || this.#mode === "shadow") return undefined;
    const timeoutMs = this.#o.rootFetchTimeoutMs ?? ROOT_FETCH_TIMEOUT_MS;
    try {
      const d = this.#backend.getMessage
        ? await withTimeout(this.#backend.getMessage(rootId, { timeoutMs }), timeoutMs, "feishu getMessage")
        : await withTimeout(this.api("GET", `/open-apis/im/v1/messages/${encodeURIComponent(rootId)}`), timeoutMs, "feishu getMessage");
      const item = Array.isArray(d?.items) ? d.items[0] : d;
      if (!item || typeof item !== "object" || item.deleted === true) return undefined;
      if (typeof item.chat_id === "string" && item.chat_id && item.chat_id !== chatId) return undefined;
      const msgType = typeof item.msg_type === "string" ? item.msg_type : undefined;
      const rawContent = typeof item.body?.content === "string" ? item.body.content
        : typeof item.content === "string" ? item.content : undefined;
      const parsed = resolveMentions(
        contentText(msgType, rawContent),
        parseMentions(item.mentions),
        { openId: this.#currentBotOpenId(), appId: this.#creds?.appId },
        msgType,
      );
      const text = parsed.text.slice(0, ROOT_TEXT_MAX).trim();
      if (!text) return undefined;
      const senderId = typeof item.sender?.id === "string" && item.sender.id ? item.sender.id : undefined;
      const senderType = typeof item.sender?.sender_type === "string" && item.sender.sender_type ? item.sender.sender_type : undefined;
      const ts = Number(item.create_time) || Date.now();
      const senderKind: "owner" | "other" | "bot" = senderType === "app" ? "bot" : senderId === ownerFeishu() ? "owner" : "other";
      const domain = lane === OWNER_DM_LANE ? "personal" : "work";
      const raw = {
        message_type: msgType,
        via: "root_fetch",
        ...(parsed.mentions.length ? { mentions: parsed.mentions } : {}),
      };
      // Cache the hydrated root message in `messages` under this lane with NULL triage_status so it never enters group triage.
      run(`INSERT OR IGNORE INTO messages(id, surface, chat_id, thread_id, sender_id, sender_kind, ts, text, raw_json, domain, lane, triage_status)
           VALUES(?,?,?,?,?,?,?,?,?,?,?,NULL)`,
        rootId, surface, chatId, item.thread_id ?? threadId ?? null, senderId ?? null, senderKind, ts, text, JSON.stringify(raw), domain, lane);
      return {
        message_id: rootId,
        text,
        ...(msgType ? { message_type: msgType } : {}),
        ...(senderType ? { sender_type: senderType } : {}),
        ...(senderId ? { sender_id: senderId } : {}),
        ts,
        source: "api",
      };
    } catch (err) {
      log("feishu", "root message fetch failed; continuing without root context", { root_id: rootId, err: describeError(err).slice(0, 200) });
      return undefined;
    }
  }

  /** Async message entry: resolves bot identity / missing topic root context (bounded timeout, silent fallback), then ingests. */
  async handleMessage(e: Incoming, via: "event" | "catchup" = "event"): Promise<boolean> {
    if (!this.#currentBotOpenId() && !this.#botInfoTried && !!e.mentions?.length && !!this.#backend && this.#mode !== "shadow") {
      await this.#refreshBotInfo();
    }
    const routed = this.#routeMessage(e);
    if (!routed) return false;
    let rootContext: TopicRootContext | undefined;
    if (routed.lane && e.rootId && this.#needsRootContext(routed.lane, e.rootId, e.messageId!, routed.kind)) {
      rootContext = await this.#fetchRootContext(e.rootId, routed.lane, routed.surface, e.chatId!, e.threadId);
    }
    return this.onMessage(e, via, rootContext);
  }

  /** returns true when it went into the inbox (a turn for the model or a command) */
  onMessage(e: Incoming, via: "event" | "catchup", preloadedRoot?: TopicRootContext): boolean {
    const routed = this.#routeMessage(e);
    if (!routed) return false;
    const { isOwner, ts, text, mentions, surface, lane, kind, turnThread, cmd } = routed;
    const raw: Record<string, unknown> = {
      message_type: e.messageType,
      root_id: e.rootId,
      via,
      ...(mentions.length ? { mentions } : {}),
    };
    const message = { id: e.messageId!, surface, chat_id: e.chatId!, thread_id: e.threadId, sender_id: e.operatorId!,
      sender_kind: (isOwner ? "owner" : "other") as "owner" | "other", ts, text, raw };

    if (!lane) {
      // everyone else, and my own lines in other chats: triage material only (the observer sees groups the bot isn't in)
      this.#host!.record({ ...message, lane: null, domain: "work" });
      return false;
    }
    let rootContext = preloadedRoot;
    if (!rootContext && e.rootId && this.#needsRootContext(lane, e.rootId, e.messageId!, kind)) {
      rootContext = this.#localRootContext(e.rootId);
      if (rootContext) this.#markRootChecked(lane, e.rootId);
    }
    if (lane === OWNER_DM_LANE && ownerDmChat() !== e.chatId) kvSet(OWNER_DM_KEY, e.chatId!);
    const turn: TurnContext = { channel: "feishu", lane, surface, chat: e.chatId, msg_id: e.messageId, thread: turnThread ?? e.threadId, src: `owner@${surface}` };
    const r = this.#host!.ingest({
      lane, kind, source: "feishu", source_msg_id: e.messageId!, turn,
      // W1d's ownerTyped reads this flag: only a message whose sender is my Feishu id may carry it
      // operator: a reply in an approval card's topic is a redraft, and approvals check who asked ※
      payload: { text, ts, message_type: e.messageType, root_id: e.rootId, ...(isOwner ? { owner: true } : {}),
        ...(isOwner && e.rootId ? { operator: e.operatorId } : {}),
        ...(mentions.length ? { mentions } : {}),
        ...(rootContext ? { root_context: rootContext } : {}),
        ...(cmd ? { cmd: cmd[1]!.toLowerCase(), arg: cmd[2]!.trim() } : {}) },
      message: { ...message, lane, domain: lane === OWNER_DM_LANE ? "personal" : "work" },
    });
    if (r.fresh && lane === OWNER_DM_LANE) {
      run(`INSERT INTO chat_cursors(chat_id, surface, last_msg_ts, last_msg_id, updated_at) VALUES(?,?,?,?,?)
           ON CONFLICT(chat_id, surface) DO UPDATE SET last_msg_ts=MAX(last_msg_ts, excluded.last_msg_ts),
           last_msg_id=CASE WHEN excluded.last_msg_ts >= last_msg_ts THEN excluded.last_msg_id ELSE last_msg_id END, updated_at=excluded.updated_at`,
        e.chatId!, "feishu:dm", ts, e.messageId!, Date.now());
    }
    if (r.fresh) this.#host!.kick();
    return r.fresh;
  }

  /**
   * After (re)connecting: list my DM with the bot since the cursor (2 min overlap, at most 24 h) and ingest what the
   * long connection missed; the inbox key drops what it already had. Clicks can't be recovered this way (08 P9).
   */
  async catchUp() {
    const chat = ownerDmChat();
    if (!chat || !this.#backend) return;
    const cur = one("SELECT last_msg_ts FROM chat_cursors WHERE chat_id=? AND surface='feishu:dm'", chat);
    const since = Math.max(Number(cur?.last_msg_ts ?? Date.now() - 3600_000) - 120_000, Date.now() - 24 * 3600_000);
    let n = 0, page: string | undefined;
    try {
      for (let i = 0; i < 20; i++) {
        const d = await this.api("GET", "/open-apis/im/v1/messages", undefined, {
          container_id_type: "chat", container_id: chat, start_time: String(Math.floor(since / 1000)),
          end_time: String(Math.floor(Date.now() / 1000) + 60), sort_type: "ByCreateTimeAsc", page_size: "50", ...(page ? { page_token: page } : {}),
        });
        for (const it of (d.items ?? []) as any[]) {
          // read by `sbot import` (the old core already answered it): the inbox has never seen it, so it would look new
          if (one("SELECT 1 FROM messages WHERE id=? AND json_extract(raw_json, '$.via')='import'", it.message_id)) continue;
          const mentions = parseMentions(it.mentions);
          if (await this.handleMessage({ kind: "message", eventId: "", messageId: it.message_id, chatId: it.chat_id ?? chat, chatType: "p2p",
            operatorId: it.sender?.id, senderType: it.sender?.sender_type, messageType: it.msg_type, content: it.body?.content,
            ...(mentions.length ? { mentions } : {}), threadId: it.thread_id, rootId: it.root_id, createTime: Number(it.create_time) || undefined }, "catchup")) n++;
        }
        if (!d.has_more || !d.page_token) break;
        page = d.page_token;
      }
      log("feishu", "catch-up done", { recovered: n });
    } catch (e) { log("feishu", "catch-up failed", { err: describeError(e).slice(0, 300) }); }
  }

  // ---- send ----

  /** one `lark-cli auth status` per USER_PROBE_MS at most: nine parked cards rechecked together cost one probe */
  async #userBlocker(): Promise<UserSendBlock | null> {
    const p = this.#userProbe;
    if (p && Date.now() - p.at < (this.#o.userProbeMs ?? USER_PROBE_MS)) return p.block;
    const block = await userSendBlocker(this.lark);
    this.#userProbe = { at: Date.now(), block };
    return block;
  }

  render(c: Card): FeishuCard { return renderCard(c); }

  async send(o: OutboxRow): Promise<SendResult> {
    const { chat, replyTo, inThread, replace } = targetOf(o.target);
    if (this.#mode === "shadow") {
      log("feishu", "shadow: not sent", { outbox: o.id, kind: o.kind, as: o.as_identity, chars: o.payload.length });
      return { ok: true, shadow: true };
    }
    if (o.as_identity === "user") {
      // 底线: anything in my name goes out only after its approval card was approved; a refusal is final, nothing sent
      try {
        if (o.approval_id == null) throw new Error("refusing to send as the user without an approval");
        if (o.kind !== "text") throw new Error("only text can be sent as the user");
        approvedAsSent(o, chat, replyTo);
      } catch (e) {
        log("feishu", "send as the user refused", { outbox: o.id, err: String((e as Error).message).slice(0, 200) });
        return { ok: false, error: String((e as Error).message), retry: false };
      }
      // no user identity: park the row instead of burning its attempts; nothing was sent, the outbox asks again later
      const blocked = await this.#userBlocker();
      if (blocked) return awaitingAuth(o, blocked);
      // a failure here is retried by the outbox; lark-cli gets the row's idempotency key, so a repeat is dropped
      try {
        return { ok: true, msg_id: (await sendAsUser(this.lark, { chat_id: chat, msg_id: replyTo, in_thread: inThread }, o.payload, o.idem_key)) ?? undefined };
      } catch (e) {
        const b = userSendBlockOfError(String((e as Error)?.message ?? e));
        if (!b) throw e;
        this.#userProbe = { at: Date.now(), block: b };   // don't trust a "ready" probe that the send just contradicted
        return awaitingAuth(o, b);
      }
    }
    if (o.kind === "card" && replace) {
      await this.patchCard(replace, cardFor(o.payload));
      return { ok: true, msg_id: replace };
    }
    if (!chat && !replyTo) return { ok: false, error: `no chat for target ${JSON.stringify(Object.keys(o.target))}`, retry: false };
    if (o.target.to === "chat:admin" && !channelsConf().feishu.admin_chat && chat && chat === ownerDmChat()) {
      const apprCard = /^approval:(\d+):card/.exec(o.idem_key);
      const pushHit = /^push:(\d+)/.exec(o.idem_key);
      recordTraceAmbient({
        trace_id: apprCard ? `approval:${apprCard[1]}` : pushHit ? `push:${pushHit[1]}` : `push:outbox:${o.id}`,
        category: apprCard ? "approval" : "push",
        actor: "feishu",
        stage: "route",
        status: "running",
        summary: "channels.yaml 未配置 admin_chat，已自动回退至用户飞书私聊投递",
        reason: "feishu.admin_chat 为空，回退使用已记录的用户私聊会话",
        action_hint: "settings:config:channels.yaml",
        refs: [`outbox:${o.id}`, ...(apprCard ? [`approval:${apprCard[1]}`] : [])],
      });
    }
    const msg_type = o.kind === "card" ? "interactive" : "post";
    const content = o.kind === "card" ? JSON.stringify(cardFor(o.payload)) : postContent(o.payload);
    const uuid = o.idem_key.slice(0, 50);
    const d = replyTo
      ? await this.api("POST", `/open-apis/im/v1/messages/${replyTo}/reply`, { msg_type, content, reply_in_thread: inThread, uuid })
      : await this.api("POST", "/open-apis/im/v1/messages", { receive_id: chat, msg_type, content, uuid }, { receive_id_type: "chat_id" });
    const msg_id: string | undefined = d.message_id ?? undefined;
    if (o.kind === "card" && msg_id) this.#noteApprovalCard(o.payload, chat, msg_id);
    return { ok: true, msg_id };
  }

  /** approvals.ts re-renders every card it sent (cards_json) when the state changes; we know where this one landed */
  #noteApprovalCard(payload: string, chat: string | undefined, msg_id: string) {
    let id: unknown;
    try { id = (JSON.parse(payload) as { approval_id?: unknown }).approval_id; } catch { return; }
    if (typeof id !== "number") return;
    run(`UPDATE approvals SET cards_json = json_insert(COALESCE(cards_json, '[]'), '$[#]', json(?)) WHERE id = ?`,
      JSON.stringify({ channel: "feishu", chat, msg_id }), id);
  }

  /** a bot card straight into a chat (the observer's switches in the admin chat); null in shadow mode */
  async sendCardTo(chat: string, c: FeishuCard): Promise<string | null> {
    if (this.#mode === "shadow") { log("feishu", "shadow: card not sent"); return null; }
    const d = await this.api("POST", "/open-apis/im/v1/messages", { receive_id: chat, msg_type: "interactive", content: JSON.stringify(c) }, { receive_id_type: "chat_id" });
    return d.message_id ?? null;
  }

  /** replace a sent card (group switches, approvals after a click); a no-op in shadow mode */
  async patchCard(messageId: string, c: FeishuCard | Card) {
    if (this.#mode === "shadow") { log("feishu", "shadow: card not patched"); return; }
    const json = "schema" in c ? c : renderCard(c as Card);
    await this.api("PATCH", `/open-apis/im/v1/messages/${messageId}`, { content: JSON.stringify(json) });
  }

  stream(ctx: { runId: string; lane: string; turn: TurnContext }): StreamHandle {
    if (this.#mode === "shadow" || !this.#backend) return new NoStream();   // caller falls back to send(), which logs
    return new CardStream(this.api, ctx);
  }
}
