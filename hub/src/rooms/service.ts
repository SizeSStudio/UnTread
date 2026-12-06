// Multi-Agent War Rooms Service (v0.27, work domain 协同作战室).
// Backed by v6.sql tables (`rooms`, `room_participants`, `room_messages`) with:
// - Parallel per-participant execution chains (`Map<string, Promise<void>>` keyed by `${roomId}:${agentId}`)
// - Pluggable participant executor (`onWakeParticipant`) for main / specialist / node_agent
// - Pure deterministic routing & watermark-locked delta briefings
// - `WAKE_BUDGET` anti-loop guard per root owner message (including cross-boundary task→room updates)
// - Anchored mid-turn steer (`into_message_id` / `mode: "steer"`)
// - Room ↔ Task bidirectional channel (Eta #1079): `roomContextForTask` + `postTaskUpdate`
//
// Security invariant (§读5.1): rooms are strictly work-domain; all stored/injected text is redacted.
import { randomBytes } from "node:crypto";
import type { Db, Row } from "../db/db.ts";
import type {
  Room,
  RoomCreateReq,
  RoomMemberInput,
  RoomMessage,
  RoomMessageAuthorKind,
  RoomMessageCreateReq,
  RoomMessageCreateRes,
  RoomMessageKind,
  RoomMessageStatus,
  RoomParticipant,
  RoomParticipantKind,
  RoomParticipantStatus,
  RoomPatchReq,
  RoomStatus,
} from "../../../protocol/api/rooms.ts";
import { redact } from "../tools/redact.ts";
import { log } from "../log.ts";
import {
  buildBriefing,
  type BriefingMessage,
  type BriefingResult,
} from "./briefing.ts";
import {
  DEFAULT_WAKE_BUDGET,
  judgeMention,
  parseMentions,
  resolveNamed,
  routeOwnerMessage,
  type BudgetVerdict,
  type RouteReason,
} from "./routing.ts";

export class RoomError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

export type RoomSteerHandler = (briefingText: string, steerMessage: RoomMessage) => Promise<boolean | void> | boolean | void;

export interface RoomWakeContext {
  room: Room;
  participant: RoomParticipant;
  trigger: RoomMessage;
  replyMessage: RoomMessage;
  briefing: BriefingResult;
  /** Register a live mid-turn steer handler while this participant's turn is running. */
  onSteer: (handler: RoomSteerHandler) => void;
  /** Signal aborted if the room is archived or the service shuts down. */
  signal: AbortSignal;
}

export interface RoomWakeResult {
  text: string;
  session_ref?: string;
  meta?: Record<string, unknown>;
}

export type ParticipantExecutor = (
  ctx: RoomWakeContext,
) => Promise<RoomWakeResult | string | void>;

export type ParticipantSteerExecutor = (ctx: {
  room: Room;
  participant: RoomParticipant;
  activeReply: RoomMessage;
  steerMessage: RoomMessage;
  briefing: BriefingResult;
}) => Promise<boolean>;

export interface RoomServiceOpts {
  db: Db;
  /** Pluggable executor callback for waking `main`, `specialist`, or `node_agent` participants. */
  onWakeParticipant?: ParticipantExecutor;
  /** Optional external mid-turn steer callback (alternative to calling `ctx.onSteer` inside executor). */
  onSteerParticipant?: ParticipantSteerExecutor;
  /** Optional clock override for deterministic tests. */
  now?: () => number;
}

export interface RoomPostOpts extends RoomMessageCreateReq {
  author_kind?: RoomMessageAuthorKind;
  author_id?: string;
  author_label?: string;
  /** Optional client idempotency key; deduplicates per (room_id, client_op_id) atomically inside tx. */
  client_op_id?: string;
}

export interface RoomPostResult extends RoomMessageCreateRes {
  route_reason: RouteReason;
  explanation?: string;
  unknown_mentions?: string[];
}

export interface RoomMentionInput {
  roomId: string;
  fromAgentId: string;
  targets: readonly string[];
  text: string;
  /** Optional explicit root owner message id for wake-budget tracking. */
  rootMessageId?: string;
}

export interface RoomMentionResult {
  ok: boolean;
  message?: RoomMessage;
  woken: string[];
  unknown: string[];
  verdict: BudgetVerdict;
  spent: number;
  budget: number;
  text: string;
}

export interface RoomTaskContext {
  room_id: string;
  title: string;
  goal: string | null;
  repo: string | null;
  steward_id: string;
  decisions: Array<{ id: string; seq: number; author_label: string; text: string; ts: number }>;
  members: Array<{
    agent_id: string;
    kind: RoomParticipantKind;
    label: string;
    specialist_id: string | null;
  }>;
  /** Read-only markdown context block ready for task prompt injection. */
  promptBlock: string;
}

export interface RoomTaskUpdateResult {
  message: RoomMessage;
  woken: string[];
  unknown: string[];
  verdict?: BudgetVerdict;
  spent?: number;
  budget?: number;
}

interface ActiveTurn {
  roomId: string;
  agentId: string;
  replyId: string;
  replyToId: string | null;
  rootMessageId: string;
  steerHandler?: RoomSteerHandler;
  abort: AbortController;
}

const chainKey = (roomId: string, agentId: string) => `${roomId}:${agentId}`;

const strOrNull = (v: unknown): string | null =>
  v === null || v === undefined ? null : String(v);

const intOrNull = (v: unknown): number | null =>
  v === null || v === undefined ? null : Number(v);

function parseJsonObj(raw: unknown): Record<string, unknown> {
  if (typeof raw !== "string" || !raw) return {};
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

function parseMentionsJson(raw: unknown): string[] {
  if (typeof raw !== "string" || !raw) return [];
  try {
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

function participantFromRow(r: Row): RoomParticipant {
  return {
    agent_id: String(r.agent_id),
    kind: String(r.kind) as RoomParticipantKind,
    label: String(r.label),
    node_id: strOrNull(r.node_id),
    agent_type: strOrNull(r.agent_type),
    specialist_id: strOrNull(r.specialist_id),
    session_ref: strOrNull(r.session_ref),
    last_seq: Number(r.last_seq ?? 0),
    status: String(r.status ?? "idle") as RoomParticipantStatus,
    joined_at: Number(r.joined_at),
  };
}

function messageFromRow(r: Row): RoomMessage {
  return {
    id: String(r.id),
    room_id: String(r.room_id),
    seq: Number(r.seq),
    author_kind: String(r.author_kind) as RoomMessageAuthorKind,
    author_id: String(r.author_id),
    author_label: String(r.author_label),
    kind: String(r.kind) as RoomMessageKind,
    text: String(r.text),
    mentions: parseMentionsJson(r.mentions_json),
    reply_to_id: strOrNull(r.reply_to_id),
    task_id: strOrNull(r.task_id),
    status: String(r.status ?? "done") as RoomMessageStatus,
    meta_json: strOrNull(r.meta_json),
    ts: Number(r.ts),
  };
}

function newMessageId(): string {
  return `rmsg_${Date.now().toString(36)}_${randomBytes(4).toString("hex")}`;
}

export class RoomService {
  readonly #db: Db;
  readonly #onWake?: ParticipantExecutor;
  readonly #onSteer?: ParticipantSteerExecutor;
  readonly #now: () => number;
  /** Per-participant execution chains keyed by `${roomId}:${agentId}`: serial per participant, parallel across participants. */
  readonly #chains = new Map<string, Promise<void>>();
  /** Currently running participant turns (for anchored mid-turn steering and root-message resolution). */
  readonly #running = new Map<string, ActiveTurn>();

  constructor(opts: RoomServiceOpts) {
    this.#db = opts.db;
    this.#onWake = opts.onWakeParticipant;
    this.#onSteer = opts.onSteerParticipant;
    this.#now = opts.now ?? Date.now;
  }

  // ── Room CRUD ───────────────────────────────────────────────────────────────────────────────────────────────

  createRoom(req: RoomCreateReq): Room {
    const title = redact(req.title.trim());
    if (!title) throw new RoomError(400, "房间标题不能为空");
    const goal = req.goal !== undefined ? redact(req.goal) : null;
    const stewardId = req.steward_id?.trim() || "main";
    const wakeBudget = req.wake_budget ?? DEFAULT_WAKE_BUDGET;
    const now = this.#now();

    const id = this.#db.tx(() => {
      const n = Number(this.#db.kvGet("room.seq") ?? "0") + 1;
      this.#db.kvSet("room.seq", String(n));
      const roomId = `rm_${n}`;
      this.#db.run(
        `INSERT INTO rooms(id, title, goal, matter_id, repo, node_id, steward_id, status, wake_budget, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, 'active', ?, ?, ?)`,
        roomId,
        title,
        goal,
        req.matter_id ?? null,
        req.repo ?? null,
        req.node_id ?? null,
        stewardId,
        wakeBudget,
        now,
        now,
      );
      if (req.participants?.length) {
        for (const p of req.participants) {
          this.#upsertParticipantInTx(roomId, p, now);
        }
      }
      this.#db.emit("room", roomId);
      return roomId;
    });
    return this.mustRoom(id);
  }

  getRoom(roomId: string): Room | undefined {
    const r = this.#db.one<Row>("SELECT * FROM rooms WHERE id = ?", roomId);
    if (!r) return undefined;
    return this.#hydrateRoom(r);
  }

  mustRoom(roomId: string): Room {
    const room = this.getRoom(roomId);
    if (!room) throw new RoomError(404, `没有这个作战室：${roomId}`);
    return room;
  }

  listRooms(query: { status?: "active" | "archived" | "all"; matter_id?: number } = {}): Room[] {
    const where: string[] = [];
    const params: (string | number)[] = [];
    const st = query.status ?? "active";
    if (st !== "all") {
      where.push("status = ?");
      params.push(st);
    }
    if (query.matter_id !== undefined) {
      where.push("matter_id = ?");
      params.push(query.matter_id);
    }
    const sql = `SELECT * FROM rooms ${where.length ? `WHERE ${where.join(" AND ")}` : ""} ORDER BY updated_at DESC, created_at DESC`;
    return this.#db.all<Row>(sql, ...params).map((r) => this.#hydrateRoom(r));
  }

  patchRoom(roomId: string, patch: RoomPatchReq): Room {
    const existing = this.mustRoom(roomId);
    const now = this.#now();
    const sets: string[] = ["updated_at = ?"];
    const params: (string | number | null)[] = [now];

    if (patch.title !== undefined) {
      const t = redact(patch.title.trim());
      if (!t) throw new RoomError(400, "房间标题不能为空");
      sets.push("title = ?");
      params.push(t);
    }
    if (patch.goal !== undefined) {
      sets.push("goal = ?");
      params.push(patch.goal === null ? null : redact(patch.goal));
    }
    if (patch.matter_id !== undefined) {
      sets.push("matter_id = ?");
      params.push(patch.matter_id);
    }
    if (patch.repo !== undefined) {
      sets.push("repo = ?");
      params.push(patch.repo);
    }
    if (patch.node_id !== undefined) {
      sets.push("node_id = ?");
      params.push(patch.node_id);
    }
    if (patch.steward_id !== undefined) {
      sets.push("steward_id = ?");
      params.push(patch.steward_id.trim());
    }
    if (patch.status !== undefined) {
      sets.push("status = ?");
      params.push(patch.status);
    }
    if (patch.wake_budget !== undefined) {
      sets.push("wake_budget = ?");
      params.push(patch.wake_budget);
    }

    this.#db.tx(() => {
      this.#db.run(`UPDATE rooms SET ${sets.join(", ")} WHERE id = ?`, ...params, existing.id);
      this.#db.emit("room", existing.id);
    });

    if (patch.status === "archived") {
      for (const turn of this.#running.values()) {
        if (turn.roomId === existing.id) turn.abort.abort();
      }
    }
    return this.mustRoom(existing.id);
  }

  addMember(roomId: string, member: RoomMemberInput): { room: Room; participant: RoomParticipant } {
    this.mustRoom(roomId);
    const now = this.#now();
    this.#db.tx(() => {
      this.#upsertParticipantInTx(roomId, member, now);
      this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
      this.#db.emit("room", roomId);
    });
    const room = this.mustRoom(roomId);
    const participant = room.participants.find((p) => p.agent_id === member.agent_id)!;
    return { room, participant };
  }

  removeMember(roomId: string, agentId: string): { room: Room; removed: string } {
    this.mustRoom(roomId);
    const now = this.#now();
    const res = this.#db.tx(() => {
      const r = this.#db.run("DELETE FROM room_participants WHERE room_id = ? AND agent_id = ?", roomId, agentId);
      this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
      this.#db.emit("room", roomId);
      return Number(r.changes);
    });
    if (res === 0) throw new RoomError(404, `成员 ${agentId} 不在作战室 ${roomId} 中`);
    const active = this.#running.get(chainKey(roomId, agentId));
    if (active) active.abort.abort();
    return { room: this.mustRoom(roomId), removed: agentId };
  }

  listMessages(
    roomId: string,
    query: { after_seq?: number; before_seq?: number; limit?: number } = {},
  ): { messages: RoomMessage[]; next_before_seq: number | null } {
    this.mustRoom(roomId);
    const limit = Math.max(1, Math.min(200, query.limit ?? 50));

    if (query.after_seq !== undefined) {
      const rows = this.#db.all<Row>(
        "SELECT * FROM room_messages WHERE room_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
        roomId,
        query.after_seq,
        limit,
      );
      return { messages: rows.map(messageFromRow), next_before_seq: null };
    }

    const before = query.before_seq ?? Number.MAX_SAFE_INTEGER;
    const rows = this.#db.all<Row>(
      "SELECT * FROM room_messages WHERE room_id = ? AND seq < ? ORDER BY seq DESC LIMIT ?",
      roomId,
      before,
      limit + 1,
    );
    const hasMore = rows.length > limit;
    const page = rows.slice(0, limit).reverse().map(messageFromRow);
    const oldestSeq = page[0]?.seq ?? null;
    return {
      messages: page,
      next_before_seq: hasMore && oldestSeq !== null ? oldestSeq : null,
    };
  }

  getMessage(messageId: string): RoomMessage | undefined {
    const r = this.#db.one<Row>("SELECT * FROM room_messages WHERE id = ?", messageId);
    return r ? messageFromRow(r) : undefined;
  }

  // ── Posting, Routing & Anchored Mid-Turn Steer ──────────────────────────────────────────────────────────────

  async postMessage(roomId: string, req: RoomPostOpts): Promise<RoomPostResult> {
    const room = this.mustRoom(roomId);
    const cleanText = redact(req.text.trim());
    if (!cleanText) throw new RoomError(400, "消息内容不能为空");

    const authorKind: RoomMessageAuthorKind = req.author_kind ?? "owner";
    const authorId = req.author_id ?? (authorKind === "owner" ? "owner" : "system");
    const authorLabel = redact(req.author_label ?? (authorKind === "owner" ? "Owner" : authorId));
    const kind: RoomMessageKind = req.kind ?? (req.mode === "steer" ? "steer" : "message");
    const extraMeta = parseJsonObj(req.meta_json);
    delete extraMeta.client_op_id;
    const clientOpId = typeof req.client_op_id === "string" && req.client_op_id.trim()
      ? req.client_op_id.trim()
      : undefined;

    if (clientOpId) {
      const existing = this.#findMessageByOpId(roomId, clientOpId);
      if (existing) return this.#dedupedPostResult(existing, authorId, cleanText);
    }

    if (room.status === "archived") {
      throw new RoomError(409, `作战室 ${roomId} 已归档，无法继续发言`);
    }

    // Combine explicit `req.mentions` and `@mentions` parsed from text (never auto-add strangers).
    const selfExclude = authorKind === "agent" ? authorId : undefined;
    const fromExplicit = req.mentions?.length
      ? resolveNamed(req.mentions, room.participants, selfExclude)
      : { ids: [], unknown: [] };
    const fromText = parseMentions(cleanText, room.participants, selfExclude);
    const combinedMentions = [...new Set([...fromExplicit.ids, ...fromText.ids])];
    const unknownMentions = [...new Set([...fromExplicit.unknown, ...fromText.unknown])];

    let effectiveMode: "queue" | "steer" = req.mode ?? "queue";
    let intoMessageId: string | undefined;
    let routeTargets: string[] = [];
    let routeNamed: string[] = combinedMentions;
    let routeReason: RouteReason = "no_route";
    let explanation: string | undefined;

    if (req.into_message_id) {
      const targetMsg = this.getMessage(req.into_message_id);
      if (!targetMsg || targetMsg.room_id !== roomId) {
        throw new RoomError(404, `作战室 ${roomId} 中找不到目标消息 ${req.into_message_id}`);
      }
      const answering = this.#answeringAgents(roomId, targetMsg.id);
      if (answering.length > 0) {
        intoMessageId = targetMsg.id;
        routeTargets = answering;
        routeNamed = answering;
        routeReason = "mentions";
        effectiveMode = "steer";
      } else {
        // Target already finished answering: fall back cleanly to queued routing.
        effectiveMode = "queue";
      }
    }

    if (intoMessageId === undefined) {
      if (kind === "decision" && combinedMentions.length === 0) {
        routeTargets = [];
        routeNamed = [];
        routeReason = "no_route";
      } else {
        const routed = routeOwnerMessage({
          members: room.participants.map((p) => p.agent_id),
          mentions: combinedMentions,
          steward: room.steward_id,
        });
        routeTargets = routed.targets;
        routeNamed = routed.named;
        routeReason = routed.reason;
        explanation = routed.explanation;
      }
    }

    const planned = routeTargets.map((agentId) => ({
      agentId,
      join: effectiveMode === "steer" && this.#canSteer(roomId, agentId),
    }));

    // For plain `mode: "steer"` without explicit `into_message_id`, anchor onto the active reply's trigger.
    if (intoMessageId === undefined && effectiveMode === "steer") {
      const firstJoin = planned.find((p) => p.join);
      if (firstJoin) {
        const active = this.#running.get(chainKey(roomId, firstJoin.agentId));
        if (active) intoMessageId = active.replyToId ?? active.replyId;
      }
    }

    const plannedWake = planned.filter((p) => !p.join).map((p) => p.agentId);
    const plannedJoin = planned.filter((p) => p.join).map((p) => p.agentId);
    const queuedBehindBusy = plannedWake.some((agentId) => this.#chains.has(chainKey(roomId, agentId)));

    const msgId = newMessageId();
    const now = this.#now();
    // Owner messages establish a fresh root for the wake budget.
    const rootMessageId = typeof extraMeta.root_message_id === "string" && authorKind !== "owner"
      ? extraMeta.root_message_id
      : msgId;

    const queuedReplies: RoomMessage[] = [];
    const txRes = this.#db.tx((): { dup: RoomMessage } | { row: RoomMessage } => {
      if (clientOpId) {
        const dup = this.#findMessageByOpId(roomId, clientOpId);
        if (dup) return { dup };
      }
      const meta: Record<string, unknown> = {
        ...extraMeta,
        ...(clientOpId ? { client_op_id: clientOpId } : {}),
        root_message_id: rootMessageId,
        woke: plannedWake,
        joined: plannedJoin,
        route_reason: routeReason,
        ...(intoMessageId ? { into_message_id: intoMessageId } : {}),
        ...(unknownMentions.length ? { unknown_mentions: unknownMentions } : {}),
      };
      const row = this.#insertMessageInTx({
        id: msgId,
        room_id: roomId,
        author_kind: authorKind,
        author_id: authorId,
        author_label: authorLabel,
        kind: plannedJoin.length > 0 ? "steer" : kind,
        text: cleanText,
        mentions: routeNamed,
        reply_to_id: req.reply_to_id ?? null,
        task_id: req.task_id ?? null,
        status: "done",
        meta,
        ts: now,
      });

      for (const agentId of plannedWake) {
        const participant = room.participants.find((p) => p.agent_id === agentId);
        if (!participant) continue;
        queuedReplies.push(
          this.#queueReplyInTx(roomId, participant, row.id, rootMessageId, now),
        );
      }

      this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
      this.#db.emit("room", roomId);
      return { row };
    });
    if ("dup" in txRes) {
      return this.#dedupedPostResult(txRes.dup, authorId, cleanText);
    }
    const message = txRes.row;

    // Deliver mid-turn steers directly into active running turns; fall back to queue if a turn ended in flight.
    const steeredIds: string[] = [];
    let fallbackQueued = false;
    for (const agentId of plannedJoin) {
      const ok = await this.#deliverSteer(roomId, agentId, message);
      if (ok) {
        steeredIds.push(agentId);
      } else {
        fallbackQueued = true;
        const participant = this.mustRoom(roomId).participants.find((p) => p.agent_id === agentId);
        if (participant) {
          const reply = this.#db.tx(() => {
            const r = this.#queueReplyInTx(roomId, participant, message.id, rootMessageId, this.#now());
            this.#db.emit("room", roomId);
            return r;
          });
          queuedReplies.push(reply);
        }
      }
    }

    if (fallbackQueued) {
      const wokeFinal = queuedReplies.map((r) => r.author_id);
      const updatedMeta = {
        ...parseJsonObj(message.meta_json),
        woke: wokeFinal,
        joined: steeredIds,
      };
      if (steeredIds.length === 0) delete (updatedMeta as Record<string, unknown>).into_message_id;
      this.#db.tx(() => {
        this.#db.run("UPDATE room_messages SET meta_json = ? WHERE id = ?", JSON.stringify(updatedMeta), message.id);
        this.#db.emit("room", roomId);
      });
    }

    for (const reply of queuedReplies) {
      this.#schedule(roomId, reply.author_id, reply.id);
    }

    const latestMessage = this.getMessage(message.id) ?? message;
    const woken = [...new Set([...queuedReplies.map((r) => r.author_id), ...steeredIds])];
    return {
      message: latestMessage,
      woken,
      queued: queuedBehindBusy || fallbackQueued,
      steered: steeredIds.length > 0,
      route_reason: routeReason,
      ...(explanation ? { explanation } : {}),
      ...(unknownMentions.length ? { unknown_mentions: unknownMentions } : {}),
    };
  }

  // ── Agent-to-Agent Mention & WAKE_BUDGET Anti-Loop Guard ────────────────────────────────────────────────────

  mention(input: RoomMentionInput): RoomMentionResult {
    const room = this.mustRoom(input.roomId);
    if (room.status === "archived") {
      throw new RoomError(409, `作战室 ${input.roomId} 已归档`);
    }
    const sender = room.participants.find((p) => p.agent_id === input.fromAgentId);
    const senderLabel = sender?.label ?? input.fromAgentId;
    const cleanText = redact(input.text.trim());
    if (!cleanText) throw new RoomError(400, "mention 内容不能为空");

    const { ids, unknown } = resolveNamed(input.targets, room.participants, input.fromAgentId);
    if (ids.length === 0) {
      const others = room.participants
        .filter((p) => p.agent_id !== input.fromAgentId)
        .map((p) => `${p.label} (${p.agent_id})`);
      return {
        ok: false,
        woken: [],
        unknown,
        verdict: "capped",
        spent: 0,
        budget: room.wake_budget,
        text: `未唤醒任何成员：${unknown.join("、") || "无有效目标"} 不是房间成员（不可自动拉陌生人入房）。当前可选成员：${others.join("、") || "无"}。`,
      };
    }

    const active = this.#running.get(chainKey(input.roomId, input.fromAgentId));
    const rootMessageId =
      input.rootMessageId ??
      active?.rootMessageId ??
      this.#latestOwnerRootId(input.roomId) ??
      "room:root";

    const now = this.#now();
    let verdict: BudgetVerdict = "capped";
    let spent = 0;
    const queuedReplies: RoomMessage[] = [];

    const message = this.#db.tx(() => {
      const priorSpent = this.#countBudgetWakesInTx(input.roomId, rootMessageId);
      spent = priorSpent + 1;
      verdict = judgeMention(spent, room.wake_budget);

      const meta: Record<string, unknown> = {
        root_message_id: rootMessageId,
        counts_budget: 1,
        budget_spent: spent,
        budget_limit: room.wake_budget,
        woke: verdict === "capped" ? [] : ids,
        ...(verdict === "capped" ? { budget_capped: true } : {}),
        ...(verdict === "wake_last" ? { budget_final: true } : {}),
        ...(unknown.length ? { unknown_mentions: unknown } : {}),
      };

      const msg = this.#insertMessageInTx({
        id: newMessageId(),
        room_id: input.roomId,
        author_kind: "agent",
        author_id: input.fromAgentId,
        author_label: senderLabel,
        kind: "mention",
        text: cleanText,
        mentions: ids,
        reply_to_id: active?.replyId ?? null,
        task_id: null,
        status: "done",
        meta,
        ts: now,
      });

      if (verdict !== "capped") {
        for (const targetId of ids) {
          const target = room.participants.find((p) => p.agent_id === targetId);
          if (!target) continue;
          queuedReplies.push(
            this.#queueReplyInTx(input.roomId, target, msg.id, rootMessageId, now),
          );
        }
        if (verdict === "wake_last") {
          this.#insertMessageInTx({
            id: newMessageId(),
            room_id: input.roomId,
            author_kind: "system",
            author_id: "system",
            author_label: "System",
            kind: "message",
            text: `本轮自动协作唤醒预算已达上限（${spent}/${room.wake_budget}，最后一次唤醒）。后续智能体间 @mention 仍会记录在时间线中，但在用户再次发言前不会再自动唤醒其他成员。`,
            mentions: [],
            reply_to_id: msg.id,
            task_id: null,
            status: "done",
            meta: {
              event: "wake_budget_final",
              root_message_id: rootMessageId,
              counts_budget: 0,
              spent,
              budget: room.wake_budget,
            },
            ts: now,
          });
        }
      }

      this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, input.roomId);
      this.#db.emit("room", input.roomId);
      return msg;
    });

    for (const reply of queuedReplies) {
      this.#schedule(input.roomId, reply.author_id, reply.id);
    }

    const woken = queuedReplies.map((r) => r.author_id);
    const targetNames = ids.map((id) => room.participants.find((p) => p.agent_id === id)?.label ?? id).join("、");
    if (verdict === "capped") {
      return {
        ok: true,
        message,
        woken: [],
        unknown,
        verdict,
        spent,
        budget: room.wake_budget,
        text: `消息已写入作战室时间线，但未唤醒 ${targetNames}：本轮自动唤醒预算（${room.wake_budget} 次）已耗尽，等待用户再次发言后重置。`,
      };
    }
    const unknownNote = unknown.length ? `（忽略非房间成员：${unknown.join("、")}）` : "";
    const finalNote =
      verdict === "wake_last"
        ? `（警告：这是本轮第 ${spent}/${room.wake_budget} 次、也是最后一次自动唤醒，后续 @mention 将不再唤醒其他成员。）`
        : "";
    return {
      ok: true,
      message,
      woken,
      unknown,
      verdict,
      spent,
      budget: room.wake_budget,
      text: `已唤醒 ${targetNames} 在作战室中回复。${unknownNote}${finalNote}`,
    };
  }

  // ── Decisions & Escalations ─────────────────────────────────────────────────────────────────────────────────

  recordDecision(
    roomId: string,
    author: { author_kind?: RoomMessageAuthorKind; author_id: string; author_label?: string },
    text: string,
    meta: Record<string, unknown> = {},
  ): RoomMessage {
    const room = this.mustRoom(roomId);
    const cleanText = redact(text.trim());
    if (!cleanText) throw new RoomError(400, "决策内容不能为空");
    const participant = room.participants.find((p) => p.agent_id === author.author_id);
    const authorLabel = redact(author.author_label ?? participant?.label ?? author.author_id);
    const now = this.#now();

    return this.#db.tx(() => {
      const msg = this.#insertMessageInTx({
        id: newMessageId(),
        room_id: roomId,
        author_kind: author.author_kind ?? (participant ? "agent" : "system"),
        author_id: author.author_id,
        author_label: authorLabel,
        kind: "decision",
        text: cleanText,
        mentions: [],
        reply_to_id: null,
        task_id: typeof meta.task_id === "string" ? meta.task_id : null,
        status: "done",
        meta: { ...meta, counts_budget: 0 },
        ts: now,
      });
      this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
      this.#db.emit("room", roomId);
      return msg;
    });
  }

  escalate(
    roomId: string,
    fromAgentId: string,
    summary: string,
    opts: { reason?: string; urgency?: "normal" | "high"; task_id?: string } = {},
  ): RoomMessage {
    const room = this.mustRoom(roomId);
    const cleanSummary = redact(summary.trim());
    if (!cleanSummary) throw new RoomError(400, "升级汇报摘要不能为空");
    const participant = room.participants.find((p) => p.agent_id === fromAgentId);
    const label = participant?.label ?? fromAgentId;
    const urgency = opts.urgency ?? "normal";
    const reason = opts.reason ? redact(opts.reason.trim()) : undefined;
    const body = `[升级请示${urgency === "high" ? " · 紧急" : ""}] ${cleanSummary}${reason ? `\n原因：${reason}` : ""}`;
    const now = this.#now();

    return this.#db.tx(() => {
      const msg = this.#insertMessageInTx({
        id: newMessageId(),
        room_id: roomId,
        author_kind: participant ? "agent" : "system",
        author_id: fromAgentId,
        author_label: label,
        kind: "message",
        text: body,
        mentions: ["owner"],
        reply_to_id: null,
        task_id: opts.task_id ?? null,
        status: "done",
        meta: {
          event: "escalation",
          urgency,
          ...(reason ? { reason } : {}),
          counts_budget: 0,
        },
        ts: now,
      });
      this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
      this.#db.emit("room", roomId);
      return msg;
    });
  }

  // ── Room ↔ Task Bidirectional Channel (Eta #1079) ───────────────────────────────────────────────────────────

  /**
   * Read-only snapshot of work-domain room context (title, goal, recorded decisions, and member list)
   * ready for injection into a spawned task's prompt. Never includes personal/self data (§读5.1).
   */
  roomContextForTask(roomId: string): RoomTaskContext | undefined {
    const room = this.getRoom(roomId);
    if (!room) return undefined;

    const decisionRows = this.#db.all<Row>(
      `SELECT id, seq, author_label, text, ts FROM room_messages
       WHERE room_id = ? AND kind = 'decision'
       ORDER BY seq DESC LIMIT 50`,
      roomId,
    ).reverse();

    const decisions = decisionRows.map((r) => ({
      id: String(r.id),
      seq: Number(r.seq),
      author_label: redact(String(r.author_label)),
      text: redact(String(r.text)),
      ts: Number(r.ts),
    }));

    const members = room.participants.map((p) => ({
      agent_id: p.agent_id,
      kind: p.kind,
      label: p.label,
      specialist_id: p.specialist_id ?? null,
    }));

    const lines: string[] = [
      `## War Room Context (Read-Only): ${room.title} (${room.id})`,
      ...(room.goal ? [`- Goal: ${room.goal}`] : []),
      ...(room.repo ? [`- Repo: ${room.repo}`] : []),
      `- Steward: ${room.steward_id}`,
      `- Members: ${members.length ? members.map((m) => `${m.label} (${m.agent_id}, ${m.kind})`).join(", ") : "(none)"}`,
    ];
    if (decisions.length > 0) {
      lines.push("- Decisions:");
      for (const d of decisions) {
        lines.push(`  - [#${d.seq} ${d.author_label}] ${d.text}`);
      }
    }

    return {
      room_id: room.id,
      title: room.title,
      goal: room.goal ?? null,
      repo: room.repo ?? null,
      steward_id: room.steward_id,
      decisions,
      members,
      promptBlock: redact(lines.join("\n")),
    };
  }

  /**
   * Post a task completion/failure/escalation update back into a war room and optionally wake mentioned
   * room participants under the room's cross-boundary `WAKE_BUDGET` guard.
   */
  postTaskUpdate(
    roomId: string,
    taskId: string,
    text: string,
    mentions: readonly string[] = [],
  ): RoomTaskUpdateResult {
    const room = this.mustRoom(roomId);
    const cleanText = redact(text.trim());
    if (!cleanText) throw new RoomError(400, "任务回告内容不能为空");

    const { ids, unknown } = mentions.length > 0
      ? resolveNamed(mentions, room.participants)
      : { ids: [], unknown: [] };

    const shouldAttemptWake = ids.length > 0 && room.status === "active";
    const rootMessageId = this.#latestOwnerRootId(roomId) ?? `task:${taskId}`;
    const now = this.#now();

    let verdict: BudgetVerdict | undefined;
    let spent: number | undefined;
    const queuedReplies: RoomMessage[] = [];

    const message = this.#db.tx(() => {
      if (shouldAttemptWake) {
        const priorSpent = this.#countBudgetWakesInTx(roomId, rootMessageId);
        spent = priorSpent + 1;
        verdict = judgeMention(spent, room.wake_budget);
      }

      const wokeIds = shouldAttemptWake && verdict !== "capped" ? ids : [];
      const meta: Record<string, unknown> = {
        root_message_id: rootMessageId,
        counts_budget: shouldAttemptWake ? 1 : 0,
        task_id: taskId,
        woke: wokeIds,
        ...(spent !== undefined ? { budget_spent: spent, budget_limit: room.wake_budget } : {}),
        ...(verdict === "capped" ? { budget_capped: true } : {}),
        ...(verdict === "wake_last" ? { budget_final: true } : {}),
        ...(unknown.length ? { unknown_mentions: unknown } : {}),
      };

      const msg = this.#insertMessageInTx({
        id: newMessageId(),
        room_id: roomId,
        author_kind: "system",
        author_id: `task:${taskId}`,
        author_label: `Task ${taskId}`,
        kind: "task_card",
        text: cleanText,
        mentions: ids,
        reply_to_id: null,
        task_id: taskId,
        status: "done",
        meta,
        ts: now,
      });

      for (const targetId of wokeIds) {
        const target = room.participants.find((p) => p.agent_id === targetId);
        if (!target) continue;
        queuedReplies.push(
          this.#queueReplyInTx(roomId, target, msg.id, rootMessageId, now),
        );
      }

      if (verdict === "wake_last") {
        this.#insertMessageInTx({
          id: newMessageId(),
          room_id: roomId,
          author_kind: "system",
          author_id: "system",
          author_label: "System",
          kind: "message",
          text: `本轮跨房间/任务自动唤醒预算已达上限（${spent}/${room.wake_budget}，最后一次唤醒）。后续任务回告仍会写入时间线，但在用户再次发言前不会再自动唤醒成员。`,
          mentions: [],
          reply_to_id: msg.id,
          task_id: taskId,
          status: "done",
          meta: {
            event: "wake_budget_final",
            root_message_id: rootMessageId,
            counts_budget: 0,
            spent,
            budget: room.wake_budget,
          },
          ts: now,
        });
      }

      this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
      this.#db.emit("room", roomId);
      return msg;
    });

    for (const reply of queuedReplies) {
      this.#schedule(roomId, reply.author_id, reply.id);
    }

    return {
      message,
      woken: queuedReplies.map((r) => r.author_id),
      unknown,
      ...(verdict !== undefined ? { verdict } : {}),
      ...(spent !== undefined ? { spent, budget: room.wake_budget } : {}),
    };
  }

  // ── Runtime Introspection & Lifecycle ───────────────────────────────────────────────────────────────────────

  isBusy(roomId: string, agentId: string): boolean {
    const key = chainKey(roomId, agentId);
    return this.#running.has(key) || this.#chains.has(key);
  }

  /** Wait until all in-flight and queued per-participant chains across all rooms settle. */
  async idle(): Promise<void> {
    while (this.#chains.size > 0) {
      await Promise.allSettled([...this.#chains.values()]);
    }
  }

  /**
   * Reconcile war room rows left in-flight by a previous Hub crash:
   * - Move orphaned `queued`/`working` room_messages to `error` so peer briefing watermarks never stay pinned forever.
   * - Reset orphaned `working` room_participants back to `idle`.
   * - Emit `room` change_log notifications for affected rooms.
   */
  recover(): { messages: number; participants: number; rooms: number } {
    const now = this.#now();
    const activeReplyIds = new Set([...this.#running.values()].map((t) => t.replyId));
    const activeKeys = new Set(this.#running.keys());

    const out = this.#db.tx(() => {
      const affectedRooms = new Set<string>();
      let messages = 0;
      let participants = 0;

      const stuckMsgs = this.#db.all<Row>(
        "SELECT id, room_id, status, text, meta_json FROM room_messages WHERE status IN ('queued', 'working') ORDER BY seq ASC",
      );
      for (const r of stuckMsgs) {
        const id = String(r.id);
        if (activeReplyIds.has(id)) continue;
        const roomId = String(r.room_id);
        const priorStatus = String(r.status);
        const existingText = String(r.text ?? "").trim();
        const nextText = existingText || "[已中断] Hub 重启，上一轮回复未完成";
        const meta = {
          ...parseJsonObj(r.meta_json),
          interrupted: true,
          recovered_from: priorStatus,
          recovered_at: now,
        };
        this.#db.run(
          "UPDATE room_messages SET status = 'error', text = ?, meta_json = ? WHERE id = ?",
          nextText,
          JSON.stringify(meta),
          id,
        );
        affectedRooms.add(roomId);
        messages++;
      }

      const stuckParts = this.#db.all<Row>(
        "SELECT room_id, agent_id FROM room_participants WHERE status = 'working'",
      );
      for (const p of stuckParts) {
        const roomId = String(p.room_id);
        const agentId = String(p.agent_id);
        if (activeKeys.has(chainKey(roomId, agentId))) continue;
        const res = this.#db.run(
          "UPDATE room_participants SET status = 'idle' WHERE room_id = ? AND agent_id = ? AND status = 'working'",
          roomId,
          agentId,
        );
        if (Number(res.changes) > 0) {
          affectedRooms.add(roomId);
          participants++;
        }
      }

      for (const roomId of affectedRooms) {
        this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
        this.#db.emit("room", roomId);
      }

      return { messages, participants, rooms: affectedRooms.size };
    });

    if (out.messages || out.participants) {
      log("rooms", "recovered", out);
    }
    return out;
  }

  // ── Internal Execution Chains & Helpers ─────────────────────────────────────────────────────────────────────

  #findMessageByOpId(roomId: string, clientOpId: string): RoomMessage | undefined {
    const row = this.#db.one<Row>(
      `SELECT * FROM room_messages
       WHERE room_id = ?
         AND json_extract(meta_json, '$.client_op_id') = ?
       ORDER BY seq ASC
       LIMIT 1`,
      roomId,
      clientOpId,
    );
    return row ? messageFromRow(row) : undefined;
  }

  #dedupedPostResult(existing: RoomMessage, authorId: string, cleanText: string): RoomPostResult {
    if (existing.author_id !== authorId || existing.text !== cleanText) {
      throw new RoomError(409, "这个 client_op_id 已经用在另一条消息上了");
    }
    const meta = parseJsonObj(existing.meta_json);
    const woke = Array.isArray(meta.woke) ? meta.woke.filter((x): x is string => typeof x === "string") : [];
    const joined = Array.isArray(meta.joined) ? meta.joined.filter((x): x is string => typeof x === "string") : [];
    const woken = [...new Set([...woke, ...joined])];
    const routeReason = typeof meta.route_reason === "string" ? (meta.route_reason as RouteReason) : "no_route";
    const unknownMentions = Array.isArray(meta.unknown_mentions)
      ? meta.unknown_mentions.filter((x): x is string => typeof x === "string")
      : [];
    return {
      message: existing,
      woken,
      queued: false,
      steered: joined.length > 0,
      route_reason: routeReason,
      ...(unknownMentions.length ? { unknown_mentions: unknownMentions } : {}),
    };
  }

  #hydrateRoom(r: Row): Room {
    const participants = this.#db
      .all<Row>(
        "SELECT * FROM room_participants WHERE room_id = ? ORDER BY joined_at ASC, agent_id ASC",
        String(r.id),
      )
      .map(participantFromRow);
    return {
      id: String(r.id),
      title: String(r.title),
      goal: strOrNull(r.goal),
      matter_id: intOrNull(r.matter_id),
      repo: strOrNull(r.repo),
      node_id: strOrNull(r.node_id),
      steward_id: String(r.steward_id),
      status: String(r.status) as RoomStatus,
      wake_budget: Number(r.wake_budget),
      created_at: Number(r.created_at),
      updated_at: Number(r.updated_at),
      participants,
    };
  }

  #upsertParticipantInTx(roomId: string, member: RoomMemberInput, now: number): void {
    const label = redact(member.label.trim());
    this.#db.run(
      `INSERT INTO room_participants(room_id, agent_id, kind, label, node_id, agent_type, specialist_id, session_ref, last_seq, status, joined_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, NULL, 0, 'idle', ?)
       ON CONFLICT(room_id, agent_id) DO UPDATE SET
         kind = excluded.kind,
         label = excluded.label,
         node_id = excluded.node_id,
         agent_type = excluded.agent_type,
         specialist_id = excluded.specialist_id`,
      roomId,
      member.agent_id,
      member.kind,
      label,
      member.node_id ?? null,
      member.agent_type ?? null,
      member.specialist_id ?? null,
      now,
    );
  }

  #nextSeqInTx(roomId: string): number {
    const row = this.#db.one<{ m: number | null }>(
      "SELECT MAX(seq) AS m FROM room_messages WHERE room_id = ?",
      roomId,
    );
    return Number(row?.m ?? 0) + 1;
  }

  #insertMessageInTx(spec: {
    id: string;
    room_id: string;
    author_kind: RoomMessageAuthorKind;
    author_id: string;
    author_label: string;
    kind: RoomMessageKind;
    text: string;
    mentions: readonly string[];
    reply_to_id: string | null;
    task_id: string | null;
    status: RoomMessageStatus;
    meta?: Record<string, unknown>;
    ts: number;
  }): RoomMessage {
    const seq = this.#nextSeqInTx(spec.room_id);
    const metaJson = spec.meta ? JSON.stringify(spec.meta) : null;
    const mentionsJson = JSON.stringify([...spec.mentions]);
    this.#db.run(
      `INSERT INTO room_messages(id, room_id, seq, author_kind, author_id, author_label, kind, text, mentions_json, reply_to_id, task_id, status, meta_json, ts)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      spec.id,
      spec.room_id,
      seq,
      spec.author_kind,
      spec.author_id,
      spec.author_label,
      spec.kind,
      spec.text,
      mentionsJson,
      spec.reply_to_id,
      spec.task_id,
      spec.status,
      metaJson,
      spec.ts,
    );
    return {
      id: spec.id,
      room_id: spec.room_id,
      seq,
      author_kind: spec.author_kind,
      author_id: spec.author_id,
      author_label: spec.author_label,
      kind: spec.kind,
      text: spec.text,
      mentions: [...spec.mentions],
      reply_to_id: spec.reply_to_id,
      task_id: spec.task_id,
      status: spec.status,
      meta_json: metaJson,
      ts: spec.ts,
    };
  }

  #queueReplyInTx(
    roomId: string,
    participant: RoomParticipant,
    triggerId: string,
    rootMessageId: string,
    now: number,
  ): RoomMessage {
    return this.#insertMessageInTx({
      id: newMessageId(),
      room_id: roomId,
      author_kind: "agent",
      author_id: participant.agent_id,
      author_label: participant.label,
      kind: "message",
      text: "",
      mentions: [],
      reply_to_id: triggerId,
      task_id: null,
      status: "queued",
      meta: { root_message_id: rootMessageId },
      ts: now,
    });
  }

  #latestOwnerRootId(roomId: string): string | undefined {
    const row = this.#db.one<{ id: string }>(
      "SELECT id FROM room_messages WHERE room_id = ? AND author_kind = 'owner' ORDER BY seq DESC LIMIT 1",
      roomId,
    );
    return row?.id;
  }

  #countBudgetWakesInTx(roomId: string, rootMessageId: string): number {
    const row = this.#db.one<{ n: number }>(
      `SELECT COUNT(*) AS n FROM room_messages
       WHERE room_id = ?
         AND kind IN ('mention', 'task_card')
         AND json_extract(meta_json, '$.root_message_id') = ?
         AND COALESCE(json_extract(meta_json, '$.counts_budget'), 1) = 1`,
      roomId,
      rootMessageId,
    );
    return Number(row?.n ?? 0);
  }

  #canSteer(roomId: string, agentId: string): boolean {
    const turn = this.#running.get(chainKey(roomId, agentId));
    if (!turn || turn.abort.signal.aborted) return false;
    return Boolean(turn.steerHandler || this.#onSteer);
  }

  #answeringAgents(roomId: string, targetMessageId: string): string[] {
    const out: string[] = [];
    for (const turn of this.#running.values()) {
      if (turn.roomId !== roomId || turn.abort.signal.aborted) continue;
      if (
        turn.replyId === targetMessageId ||
        turn.replyToId === targetMessageId ||
        turn.rootMessageId === targetMessageId
      ) {
        if (turn.steerHandler || this.#onSteer) out.push(turn.agentId);
      }
    }
    return out;
  }

  #buildBriefingFor(
    room: Room,
    participant: RoomParticipant,
    trigger: RoomMessage,
  ): BriefingResult {
    const rows = this.#db
      .all<Row>(
        "SELECT * FROM room_messages WHERE room_id = ? AND seq > ? ORDER BY seq ASC",
        room.id,
        participant.last_seq,
      )
      .map(messageFromRow) as BriefingMessage[];

    const labelById = new Map(room.participants.map((p) => [p.agent_id, p.label]));
    const decisions = participant.last_seq === 0
      ? this.#db
          .all<{ text: string }>(
            "SELECT text FROM room_messages WHERE room_id = ? AND kind = 'decision' ORDER BY seq DESC LIMIT 20",
            room.id,
          )
          .reverse()
          .map((d) => d.text)
      : undefined;

    return buildBriefing({
      roomTitle: room.title,
      roomGoal: room.goal ?? null,
      me: participant.agent_id,
      lastSeq: participant.last_seq,
      rows,
      trigger,
      agentLabel: (id) => labelById.get(id) ?? id,
      members: room.participants.map((p) => ({
        agent_id: p.agent_id,
        label: p.label,
        kind: p.kind,
      })),
      decisions,
    });
  }

  async #deliverSteer(roomId: string, agentId: string, steerMessage: RoomMessage): Promise<boolean> {
    const key = chainKey(roomId, agentId);
    const active = this.#running.get(key);
    if (!active || active.abort.signal.aborted) return false;

    const room = this.getRoom(roomId);
    const participant = room?.participants.find((p) => p.agent_id === agentId);
    const activeReply = this.getMessage(active.replyId);
    if (!room || !participant || !activeReply) return false;

    const briefing = this.#buildBriefingFor(room, participant, steerMessage);

    try {
      if (active.steerHandler) {
        const accepted = await active.steerHandler(briefing.text, steerMessage);
        if (accepted === false) return false;
      } else if (this.#onSteer) {
        const accepted = await this.#onSteer({
          room,
          participant,
          activeReply,
          steerMessage,
          briefing,
        });
        if (!accepted) return false;
      } else {
        return false;
      }
      // Advance watermark safely (still honoring watermark lock if an earlier peer reply is IN_FLIGHT).
      if (briefing.seen > participant.last_seq) {
        this.#db.tx(() => {
          this.#db.run(
            "UPDATE room_participants SET last_seq = MAX(last_seq, ?) WHERE room_id = ? AND agent_id = ?",
            briefing.seen,
            roomId,
            agentId,
          );
        });
      }
      return true;
    } catch (err) {
      log("rooms", "steer failed, falling back to queue", {
        room: roomId,
        agent: agentId,
        err: String((err as Error)?.message ?? err).slice(0, 200),
      });
      return false;
    }
  }

  #schedule(roomId: string, agentId: string, replyId: string): void {
    const key = chainKey(roomId, agentId);
    const prev = this.#chains.get(key) ?? Promise.resolve();
    const next = prev
      .then(() => this.#executeReply(roomId, agentId, replyId))
      .catch((err: unknown) => {
        log("rooms", "participant execution failed", {
          room: roomId,
          agent: agentId,
          reply: replyId,
          err: String((err as Error)?.message ?? err).slice(0, 200),
        });
      });
    this.#chains.set(key, next);
    void next.finally(() => {
      if (this.#chains.get(key) === next) this.#chains.delete(key);
    });
  }

  async #executeReply(roomId: string, agentId: string, replyId: string): Promise<void> {
    const reply = this.getMessage(replyId);
    if (!reply || reply.status !== "queued") return;

    const room = this.getRoom(roomId);
    const participant = room?.participants.find((p) => p.agent_id === agentId);
    const trigger = reply.reply_to_id ? this.getMessage(reply.reply_to_id) : undefined;
    if (!room || room.status === "archived" || !participant || !trigger) {
      this.#db.tx(() => {
        this.#db.run("UPDATE room_messages SET status = 'error', text = ? WHERE id = ?", "无法执行回复（房间已归档或成员已离开）", replyId);
        this.#db.emit("room", roomId);
      });
      return;
    }

    const replyMeta = parseJsonObj(reply.meta_json);
    const rootMessageId = typeof replyMeta.root_message_id === "string"
      ? replyMeta.root_message_id
      : trigger.id;

    // Transition to working BEFORE computing briefing so peers immediately see IN_FLIGHT status.
    this.#db.tx(() => {
      this.#db.run("UPDATE room_messages SET status = 'working' WHERE id = ?", replyId);
      this.#db.run(
        "UPDATE room_participants SET status = 'working' WHERE room_id = ? AND agent_id = ?",
        roomId,
        agentId,
      );
      this.#db.emit("room", roomId);
    });

    const freshRoom = this.mustRoom(roomId);
    const freshParticipant = freshRoom.participants.find((p) => p.agent_id === agentId)!;
    const freshReply = this.getMessage(replyId)!;
    const briefing = this.#buildBriefingFor(freshRoom, freshParticipant, trigger);

    // Advance watermark immediately to `briefing.seen` (locked if any earlier peer reply is IN_FLIGHT)
    // so any mid-turn steer builds its delta starting from what this turn already saw.
    if (briefing.seen > freshParticipant.last_seq) {
      this.#db.tx(() => {
        this.#db.run(
          "UPDATE room_participants SET last_seq = MAX(last_seq, ?) WHERE room_id = ? AND agent_id = ?",
          briefing.seen,
          roomId,
          agentId,
        );
      });
    }

    const key = chainKey(roomId, agentId);
    const active: ActiveTurn = {
      roomId,
      agentId,
      replyId,
      replyToId: trigger.id,
      rootMessageId,
      abort: new AbortController(),
    };
    this.#running.set(key, active);

    try {
      if (!this.#onWake) {
        throw new Error("未配置作战室参与者执行器（onWakeParticipant）");
      }
      const rawOut = await this.#onWake({
        room: freshRoom,
        participant: { ...freshParticipant, last_seq: Math.max(freshParticipant.last_seq, briefing.seen) },
        trigger,
        replyMessage: freshReply,
        briefing,
        onSteer: (handler) => {
          active.steerHandler = handler;
        },
        signal: active.abort.signal,
      });

      const outText = typeof rawOut === "string"
        ? rawOut
        : rawOut && typeof rawOut === "object" && typeof rawOut.text === "string"
          ? rawOut.text
          : "";
      const outSessionRef = rawOut && typeof rawOut === "object" ? rawOut.session_ref : undefined;
      const outMeta = rawOut && typeof rawOut === "object" ? rawOut.meta : undefined;
      const finalMeta = { ...replyMeta, ...(outMeta ?? {}) };
      const now = this.#now();

      this.#db.tx(() => {
        this.#db.run(
          "UPDATE room_messages SET text = ?, status = 'done', meta_json = ?, ts = ? WHERE id = ?",
          redact(outText),
          JSON.stringify(finalMeta),
          now,
          replyId,
        );
        this.#db.run(
          `UPDATE room_participants
           SET status = 'idle',
               session_ref = COALESCE(?, session_ref)
           WHERE room_id = ? AND agent_id = ?`,
          outSessionRef ?? null,
          roomId,
          agentId,
        );
        this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
        this.#db.emit("room", roomId);
      });
    } catch (err) {
      const errMsg = redact(String((err as Error)?.message ?? err)).slice(0, 1000);
      const now = this.#now();
      this.#db.tx(() => {
        this.#db.run(
          "UPDATE room_messages SET text = ?, status = 'error', meta_json = ? WHERE id = ?",
          `[执行出错] ${errMsg}`,
          JSON.stringify({ ...replyMeta, error: errMsg }),
          replyId,
        );
        this.#db.run(
          "UPDATE room_participants SET status = 'error' WHERE room_id = ? AND agent_id = ?",
          roomId,
          agentId,
        );
        this.#db.run("UPDATE rooms SET updated_at = ? WHERE id = ?", now, roomId);
        this.#db.emit("room", roomId);
      });
    } finally {
      if (this.#running.get(key) === active) {
        this.#running.delete(key);
      }
    }
  }
}
