// Multi-Agent War Rooms on /api/v1 (v0.27, work domain 协同作战室).
// Rooms are strictly work-domain collaboration spaces: owner + main agent + specialists + node agents.
// Personal self/ files, birth charts, and private ledgers never enter room prompts or transcripts (§读5.1).
// All text is untrusted data rendered as text by clients (§触6.8).
import { z } from "zod";

const seq = z.number().int().nonnegative();
const ms = z.number().int();
const int = z.number().int();
const text = z.string();
const uint = z.string().regex(/^\d{1,15}$/);

export const RoomParticipantKind = z.enum(["main", "specialist", "node_agent"]);
export type RoomParticipantKind = z.infer<typeof RoomParticipantKind>;

export const RoomParticipantStatus = z.enum(["idle", "working", "waiting", "error"]);
export type RoomParticipantStatus = z.infer<typeof RoomParticipantStatus>;

export const RoomParticipant = z.object({
  agent_id: z.string(),
  kind: RoomParticipantKind,
  label: text,
  node_id: z.string().nullable().optional(),
  agent_type: z.string().nullable().optional(),
  specialist_id: z.string().nullable().optional(),
  session_ref: z.string().nullable().optional(),
  last_seq: int.nonnegative(),
  status: RoomParticipantStatus,
  joined_at: ms,
});
export type RoomParticipant = z.infer<typeof RoomParticipant>;

export const RoomStatus = z.enum(["active", "archived"]);
export type RoomStatus = z.infer<typeof RoomStatus>;

export const Room = z.object({
  id: z.string(),
  title: text,
  goal: text.nullable().optional(),
  matter_id: int.nullable().optional(),
  repo: z.string().nullable().optional(),
  node_id: z.string().nullable().optional(),
  steward_id: z.string(),
  status: RoomStatus,
  wake_budget: int.nonnegative(),
  created_at: ms,
  updated_at: ms,
  participants: z.array(RoomParticipant),
});
export type Room = z.infer<typeof Room>;

export const RoomMessageAuthorKind = z.enum(["owner", "agent", "system"]);
export type RoomMessageAuthorKind = z.infer<typeof RoomMessageAuthorKind>;

export const RoomMessageKind = z.enum(["message", "mention", "task_card", "decision", "steer"]);
export type RoomMessageKind = z.infer<typeof RoomMessageKind>;

export const RoomMessageStatus = z.enum(["queued", "working", "done", "error"]);
export type RoomMessageStatus = z.infer<typeof RoomMessageStatus>;

export const RoomMessage = z.object({
  id: z.string(),
  room_id: z.string(),
  seq: int.nonnegative(),
  author_kind: RoomMessageAuthorKind,
  author_id: z.string(),
  author_label: text,
  kind: RoomMessageKind,
  text,
  mentions: z.array(z.string()),
  reply_to_id: z.string().nullable().optional(),
  task_id: z.string().nullable().optional(),
  status: RoomMessageStatus,
  meta_json: text.nullable().optional(),
  ts: ms,
});
export type RoomMessage = z.infer<typeof RoomMessage>;

/** GET /api/v1/rooms?status=&matter_id= — list war rooms, newest updated first. */
export const RoomsQuery = z.object({
  status: z.enum(["active", "archived", "all"]).optional(),
  matter_id: uint.optional(),
});
export type RoomsQuery = z.infer<typeof RoomsQuery>;

export const RoomsRes = z.object({
  seq,
  rooms: z.array(Room),
});
export type RoomsRes = z.infer<typeof RoomsRes>;

export const RoomMemberInput = z.object({
  agent_id: z.string().trim().min(1).max(100),
  kind: RoomParticipantKind,
  label: z.string().trim().min(1).max(120),
  node_id: z.string().max(100).optional(),
  agent_type: z.string().max(100).optional(),
  specialist_id: z.string().regex(/^[a-z][a-z0-9_-]{1,31}$/).optional(),
});
export type RoomMemberInput = z.infer<typeof RoomMemberInput>;

/** POST /api/v1/rooms — create a work-domain war room with initial participants. */
export const RoomCreateReq = z.object({
  title: z.string().trim().min(1).max(200),
  goal: z.string().max(20_000).optional(),
  matter_id: int.positive().optional(),
  repo: z.string().max(1000).optional(),
  node_id: z.string().max(100).optional(),
  steward_id: z.string().trim().min(1).max(100).optional(),
  wake_budget: int.min(0).max(500).optional(),
  participants: z.array(RoomMemberInput).max(20).optional(),
});
export type RoomCreateReq = z.infer<typeof RoomCreateReq>;

export const RoomRes = z.object({
  seq: seq.optional(),
  room: Room,
});
export type RoomRes = z.infer<typeof RoomRes>;

/** GET /api/v1/rooms/:id — single room with participants and optional recent messages. */
export const RoomDetailRes = z.object({
  seq,
  room: Room,
  messages: z.array(RoomMessage).optional(),
});
export type RoomDetailRes = z.infer<typeof RoomDetailRes>;

/** PATCH /api/v1/rooms/:id — update room metadata, steward, wake budget, or archive/reopen. */
export const RoomPatchReq = z.object({
  title: z.string().trim().min(1).max(200).optional(),
  goal: z.string().max(20_000).nullable().optional(),
  matter_id: int.positive().nullable().optional(),
  repo: z.string().max(1000).nullable().optional(),
  node_id: z.string().max(100).nullable().optional(),
  steward_id: z.string().trim().min(1).max(100).optional(),
  status: RoomStatus.optional(),
  wake_budget: int.min(0).max(500).optional(),
});
export type RoomPatchReq = z.infer<typeof RoomPatchReq>;

/** POST /api/v1/rooms/:id/members — add or update a room participant. */
export const RoomMemberAddReq = RoomMemberInput;
export type RoomMemberAddReq = z.infer<typeof RoomMemberAddReq>;

export const RoomMemberRes = z.object({
  room: Room,
  participant: RoomParticipant,
});
export type RoomMemberRes = z.infer<typeof RoomMemberRes>;

/** DELETE /api/v1/rooms/:id/members/:agentId — remove a participant from a room. */
export const RoomMemberRemoveRes = z.object({
  room: Room,
  removed: z.string(),
});
export type RoomMemberRemoveRes = z.infer<typeof RoomMemberRemoveRes>;

/** GET /api/v1/rooms/:id/messages?after_seq=&before_seq=&limit= — ordered room transcript. */
export const RoomMessagesQuery = z.object({
  after_seq: uint.optional(),
  before_seq: uint.optional(),
  limit: uint.optional(),
});
export type RoomMessagesQuery = z.infer<typeof RoomMessagesQuery>;

export const RoomMessagesRes = z.object({
  seq,
  room_id: z.string(),
  messages: z.array(RoomMessage),
  next_before_seq: int.nonnegative().nullable().optional(),
});
export type RoomMessagesRes = z.infer<typeof RoomMessagesRes>;

export const RoomMessagePostMode = z.enum(["queue", "steer"]);
export type RoomMessagePostMode = z.infer<typeof RoomMessagePostMode>;

/**
 * POST /api/v1/rooms/:id/messages — post a room message, optionally @mentioning agents or steering an in-flight turn.
 * `mode: "steer"` injects into the active turn (optionally targeting `into_message_id`); `"queue"` appends normally.
 */
export const RoomMessageCreateReq = z.object({
  text: z.string().trim().min(1).max(20_000),
  kind: RoomMessageKind.optional(),
  mentions: z.array(z.string().trim().min(1).max(100)).max(20).optional(),
  mode: RoomMessagePostMode.optional(),
  into_message_id: z.string().min(1).max(100).optional(),
  reply_to_id: z.string().min(1).max(100).optional(),
  task_id: z.string().min(1).max(100).optional(),
  meta_json: z.string().max(20_000).optional(),
});
export type RoomMessageCreateReq = z.infer<typeof RoomMessageCreateReq>;

export const RoomMessageCreateRes = z.object({
  message: RoomMessage,
  woken: z.array(z.string()).optional(),
  queued: z.boolean().optional(),
  steered: z.boolean().optional(),
});
export type RoomMessageCreateRes = z.infer<typeof RoomMessageCreateRes>;
