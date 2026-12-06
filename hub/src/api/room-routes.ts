// Multi-Agent War Rooms API routes on /api/v1 (v0.27; protocol/api/rooms.ts, write.ts WRITES).
// Work-domain collaboration rooms backed by RoomService (`hub/src/rooms/service.ts`).
// Every write route goes through `withOp` / `withOpAsync` so retries with the same `client_op_id` replay cleanly.
import type { z } from "zod";
import {
  RoomCreateReq,
  RoomMemberAddReq,
  RoomMessageCreateReq,
  RoomMessagesQuery,
  RoomPatchReq,
  RoomsQuery,
  type RoomDetailRes,
  type RoomMemberRemoveRes,
  type RoomMemberRes,
  type RoomMessageCreateRes,
  type RoomMessagesRes,
  type RoomRes,
  type RoomsRes,
} from "../../../protocol/api/rooms.ts";
import type { Req } from "../../../protocol/frames.ts";
import type { Db } from "../db/db.ts";
import { RoomError, type RoomService } from "../rooms/service.ts";
import type { Caller } from "./authz.ts";
import { withOp, withOpAsync, type Out } from "./ops.ts";
import { headSeq } from "./views.ts";

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface RoomRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

const bad = (error: string, status = 400): Out => ({ status, body: { error } });

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

function caught(e: unknown): Out {
  if (e instanceof RoomError) return bad(e.message, e.status);
  throw e;
}

const ROOM_ID = "([A-Za-z0-9_-]{1,100})";
const AGENT_ID = "([^/]{1,120})";

export function roomRoutes(d: { db: Db; rooms: RoomService }): RoomRoute[] {
  const { db, rooms } = d;
  const client = (fn: H): H => (req, c, m) =>
    c.role === "client" ? fn(req, c, m) : bad("only a client device", 403);

  return [
    {
      method: "GET",
      path: "/api/v1/rooms",
      fn: client((req) => {
        const q = parse(RoomsQuery, req.query);
        if (!q) return bad("status is active, archived or all; matter_id is a positive integer");
        return db.tx(() => {
          const list = rooms.listRooms({
            status: q.status,
            ...(q.matter_id !== undefined ? { matter_id: Number(q.matter_id) } : {}),
          });
          const body: RoomsRes = { seq: headSeq(db), rooms: list };
          return { status: 200, body };
        });
      }),
    },

    {
      method: "POST",
      path: "/api/v1/rooms",
      fn: client((req, c) =>
        withOp(db, c, req, "room.create", () => {
          const b = parse(RoomCreateReq, req.body);
          if (!b) return bad("body: { title, goal?, matter_id?, repo?, node_id?, steward_id?, wake_budget?, participants? }");
          try {
            const room = rooms.createRoom(b);
            const body: RoomRes = { room };
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        }),
      ),
    },

    {
      method: "GET",
      path: `/api/v1/rooms/${ROOM_ID}`,
      fn: client((_req, _c, m) => {
        const roomId = m[1]!;
        return db.tx(() => {
          const room = rooms.getRoom(roomId);
          if (!room) return bad(`没有这个作战室：${roomId}`, 404);
          const page = rooms.listMessages(roomId, { limit: 50 });
          const body: RoomDetailRes = { seq: headSeq(db), room, messages: page.messages };
          return { status: 200, body };
        });
      }),
    },

    {
      method: "PATCH",
      path: `/api/v1/rooms/${ROOM_ID}`,
      fn: client((req, c, m) =>
        withOp(db, c, req, "room.patch", () => {
          const b = parse(RoomPatchReq, req.body);
          if (!b) return bad("body: { title?, goal?, matter_id?, repo?, node_id?, steward_id?, status?, wake_budget? }");
          try {
            const room = rooms.patchRoom(m[1]!, b);
            const body: RoomRes = { room };
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        }),
      ),
    },

    {
      method: "POST",
      path: `/api/v1/rooms/${ROOM_ID}/members`,
      fn: client((req, c, m) =>
        withOp(db, c, req, "room.member.add", () => {
          const b = parse(RoomMemberAddReq, req.body);
          if (!b) return bad("body: { agent_id, kind: main|specialist|node_agent, label, node_id?, agent_type?, specialist_id? }");
          try {
            const res = rooms.addMember(m[1]!, b);
            const body: RoomMemberRes = res;
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        }),
      ),
    },

    {
      method: "DELETE",
      path: `/api/v1/rooms/${ROOM_ID}/members/${AGENT_ID}`,
      fn: client((req, c, m) =>
        withOp(db, c, req, "room.member.remove", () => {
          try {
            const res = rooms.removeMember(m[1]!, m[2]!);
            const body: RoomMemberRemoveRes = res;
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        }),
      ),
    },

    {
      method: "GET",
      path: `/api/v1/rooms/${ROOM_ID}/messages`,
      fn: client((req, _c, m) => {
        const q = parse(RoomMessagesQuery, req.query);
        if (!q) return bad("after_seq, before_seq and limit must be non-negative integers");
        const roomId = m[1]!;
        return db.tx(() => {
          try {
            const page = rooms.listMessages(roomId, {
              ...(q.after_seq !== undefined ? { after_seq: Number(q.after_seq) } : {}),
              ...(q.before_seq !== undefined ? { before_seq: Number(q.before_seq) } : {}),
              ...(q.limit !== undefined ? { limit: Number(q.limit) } : {}),
            });
            const body: RoomMessagesRes = {
              seq: headSeq(db),
              room_id: roomId,
              messages: page.messages,
              next_before_seq: page.next_before_seq,
            };
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        });
      }),
    },

    {
      method: "POST",
      path: `/api/v1/rooms/${ROOM_ID}/messages`,
      fn: client((req, c, m) =>
        withOpAsync(db, c, req, "room.message.post", async () => {
          const b = parse(RoomMessageCreateReq, req.body);
          if (!b) return bad("body: { text, kind?, mentions?, mode?: queue|steer, into_message_id?, reply_to_id?, task_id?, meta_json? }");
          try {
            const posted = await rooms.postMessage(m[1]!, {
              ...b,
              ...(typeof req.client_op_id === "string" ? { client_op_id: req.client_op_id } : {}),
              author_kind: "owner",
              author_id: c.device_id === "cli" ? "owner@cli" : `device:${c.device_id}`,
              author_label: "Owner",
            });
            const body: RoomMessageCreateRes = {
              message: posted.message,
              ...(posted.woken !== undefined ? { woken: posted.woken } : {}),
              ...(posted.queued !== undefined ? { queued: posted.queued } : {}),
              ...(posted.steered !== undefined ? { steered: posted.steered } : {}),
            };
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        }),
      ),
    },
  ];
}
