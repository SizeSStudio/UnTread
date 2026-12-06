// In-App HTML Artifacts & Inline Widgets API routes on /api/v1 (v0.27; protocol/api/artifacts.ts, write.ts WRITES).
import type { z } from "zod";
import {
  ArtifactBundleQuery,
  ArtifactCreateReq,
  ArtifactPatchReq,
  ArtifactsQuery,
  type ArtifactBundleRes,
  type ArtifactRes,
  type ArtifactsRes,
} from "../../../protocol/api/artifacts.ts";
import type { Req } from "../../../protocol/frames.ts";
import { ArtifactError, type ArtifactService } from "../artifacts/service.ts";
import type { Db } from "../db/db.ts";
import type { Caller } from "./authz.ts";
import { withOp, type Out } from "./ops.ts";
import { headSeq } from "./views.ts";

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface ArtifactRoute {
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
  if (e instanceof ArtifactError) return bad(e.message, e.status);
  throw e;
}

const ARTIFACT_ID = "([A-Za-z0-9_-]{1,100})";

export function artifactRoutes(d: { db: Db; artifacts: ArtifactService }): ArtifactRoute[] {
  const { db, artifacts } = d;
  const client = (fn: H): H => (req, c, m) =>
    c.role === "client" ? fn(req, c, m) : bad("only a client device", 403);

  return [
    {
      method: "GET",
      path: "/api/v1/artifacts",
      fn: client((req) => {
        const q = parse(ArtifactsQuery, req.query);
        if (!q) return bad("kind, thread_id, room_id, task_id, name, or limit is invalid");
        return db.tx(() => {
          const list = artifacts.list({
            kind: q.kind,
            thread_id: q.thread_id,
            room_id: q.room_id,
            task_id: q.task_id,
            name: q.name,
            ...(q.limit !== undefined ? { limit: Number(q.limit) } : {}),
          });
          const body: ArtifactsRes = { seq: headSeq(db), artifacts: list };
          return { status: 200, body };
        });
      }),
    },

    {
      method: "POST",
      path: "/api/v1/artifacts",
      fn: client((req, c) =>
        withOp(db, c, req, "artifact.publish", () => {
          const b = parse(ArtifactCreateReq, req.body);
          if (!b) return bad("body: { kind: site|widget|file, name, title?, entry?, html|content|data_b64|blob_sha|files, allow_network?, thread_id?, room_id?, task_id? }");
          try {
            const artifact = artifacts.publish(b);
            const body: ArtifactRes = { artifact };
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        }),
      ),
    },

    {
      method: "GET",
      path: `/api/v1/artifacts/${ARTIFACT_ID}`,
      fn: client((_req, _c, m) => {
        return db.tx(() => {
          const artifact = artifacts.get(m[1]!);
          if (!artifact) return bad(`没有这个产物：${m[1]!}`, 404);
          const body: ArtifactRes = { seq: headSeq(db), artifact };
          return { status: 200, body };
        });
      }),
    },

    {
      method: "PATCH",
      path: `/api/v1/artifacts/${ARTIFACT_ID}`,
      fn: client((req, c, m) =>
        withOp(db, c, req, "artifact.patch", () => {
          const b = parse(ArtifactPatchReq, req.body);
          if (!b || (b.allow_network === undefined && b.title === undefined)) {
            return bad("body: { allow_network?, title? }（至少提供一个字段）");
          }
          try {
            const artifact = artifacts.patch(m[1]!, b);
            const body: ArtifactRes = { artifact };
            return { status: 200, body };
          } catch (e) {
            return caught(e);
          }
        }),
      ),
    },

    {
      method: "GET",
      path: `/api/v1/artifacts/${ARTIFACT_ID}/bundle`,
      fn: client((req, _c, m) => {
        const q = parse(ArtifactBundleQuery, req.query);
        if (!q) return bad("file must be a valid relative path");
        try {
          const bundle: ArtifactBundleRes = artifacts.bundle(m[1]!, { file: q.file });
          return { status: 200, body: bundle };
        } catch (e) {
          return caught(e);
        }
      }),
    },
  ];
}
