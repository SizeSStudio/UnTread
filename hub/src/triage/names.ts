// S4: what a reminder calls a place and a person (§读2.4). Raw channel ids (oc_ / ou_ / om_ …) mean nothing to him,
// and a message that came in through the bot's event path carries no chat or sender name at all, so the name is looked
// up from what else we have: the chat list, the same chat's other messages, the same sender's other messages. When
// nothing has it, the place is 「未命名群聊」 (or 「私聊」), never the id. Pure lookups, no lark calls.
import { db, one } from "../db/ambient.ts";

export const UNNAMED_GROUP = "未命名群聊";
const ID_RE = /\b(?:oc|ou|on|om|omt|cli)_[0-9A-Za-z_]{4,}/g;
const HAS_ID = new RegExp(ID_RE.source);   // non-global: .test() keeps no state
type Row = Record<string, any>;

/** a usable display name: not empty, not an id, not the generic 「私聊」 placeholder */
const usable = (s: unknown): string | undefined => {
  const t = typeof s === "string" ? s.trim() : "";
  return t && t !== "私聊" && t !== "?" && !HAS_ID.test(t) ? t : undefined;
};
const safe = <T>(f: () => T): T | undefined => { try { return f(); } catch { return undefined; } };

/** the name of a chat (group name, or the peer's name for a DM); undefined when nothing we have knows it */
export function knownChatName(chatId: unknown, surface?: unknown): string | undefined {
  const id = String(chatId ?? "").trim();
  if (!id) return undefined;
  const fromList = usable(safe(() => one("SELECT name FROM chats WHERE chat_id=? OR chat_id=? LIMIT 1", id, `feishu:${id}`)?.name));
  if (fromList) return fromList;
  const fromMsgs = usable(safe(() => one(
    "SELECT json_extract(raw_json,'$.chat_name') n FROM messages WHERE chat_id=? AND json_extract(raw_json,'$.chat_name') IS NOT NULL AND json_extract(raw_json,'$.chat_name') NOT IN ('','私聊') ORDER BY ts DESC LIMIT 1", id)?.n));
  if (fromMsgs) return fromMsgs;
  const dm = surface === "feishu:p2p" || safe(() => one("SELECT 1 x FROM messages WHERE chat_id=? AND surface='feishu:p2p' LIMIT 1", id));
  if (dm) {
    return usable(safe(() => one(
      "SELECT json_extract(raw_json,'$.sender_name') n FROM messages WHERE chat_id=? AND sender_kind='other' AND json_extract(raw_json,'$.sender_name') IS NOT NULL ORDER BY ts DESC LIMIT 1", id)?.n));
  }
  return undefined;
}

/** what to call a place in anything he reads: a name, else 「私聊」 / 「未命名群聊」 / the source id; never a raw id */
export function placeName(chatId: unknown, surface?: unknown, given?: unknown): string {
  const g = usable(given);
  if (g) return g;
  const s = String(surface ?? "");
  if (s.startsWith("source:")) return s.slice(7) || "信息源";
  const known = knownChatName(chatId, surface);
  if (known) return known;
  return s === "feishu:p2p" ? "私聊" : UNNAMED_GROUP;
}

/** who said a message: its own sender name, else the name the same sender carries elsewhere; undefined if unknown */
export function senderName(r: Row | undefined): string | undefined {
  if (!r) return undefined;
  let raw: Row = {};
  try { raw = JSON.parse(r.raw_json ?? "{}"); } catch { /* keep {} */ }
  const own = usable(raw.sender_name);
  if (own) return own;
  return personName(r.sender_id);
}

// messages has no sender_id index, so a person's name is a table scan: remember answers (misses too) for a while,
// per database, at most PEOPLE_MAX ids (cleared when full) so it never grows with traffic
const PEOPLE_MAX = 500, PEOPLE_TTL_MS = 10 * 60_000;
const people = new WeakMap<object, Map<string, { name: string | undefined; at: number }>>();

/** a person id (ou_) → the name their messages carry */
export function personName(id: unknown): string | undefined {
  const s = String(id ?? "").trim();
  if (!s) return undefined;
  const handle = safe(() => db() as object);
  const memo = handle ? people.get(handle) ?? new Map() : undefined;
  if (handle && memo && !people.has(handle)) people.set(handle, memo);
  const hit = memo?.get(s);
  if (hit && Date.now() - hit.at < PEOPLE_TTL_MS) return hit.name;
  const name = usable(safe(() => one(
    "SELECT json_extract(raw_json,'$.sender_name') n FROM messages WHERE sender_id=? AND json_extract(raw_json,'$.sender_name') IS NOT NULL ORDER BY ts DESC LIMIT 1", s)?.n));
  if (memo) {
    if (memo.size >= PEOPLE_MAX) memo.clear();
    memo.set(s, { name, at: Date.now() });
  }
  return name;
}

/**
 * Text he will read (a model's summary can echo the id it saw): chat ids become the chat's name, person ids the
 * person's name or 「某人」, bot ids 「机器人」, message / thread ids go.
 */
export function scrubIds(text: unknown, o: { chat?: unknown; surface?: unknown } = {}): string {
  const s = String(text ?? "");
  if (!s) return s;
  return s.replace(ID_RE, (id) => {
    if (id.startsWith("oc_")) return id === o.chat ? placeName(id, o.surface) : placeName(id);
    if (id.startsWith("ou_") || id.startsWith("on_")) return personName(id) ?? "某人";
    if (id.startsWith("cli_")) return "机器人";
    return "";
  }).replace(/[ \t]{2,}/g, " ").trim();
}

/** true when the text still carries a raw channel id (the last check before something goes out) */
export const hasRawId = (text: unknown) => HAS_ID.test(String(text ?? ""));
