// Layer 1 Entity Wiki HTTP/Noise routes on /api/v1/wiki/{entities,entity,curate,compile} (Wave 2-B, Rev 3 §3.1/§3.2).
// - All IDs are passed strictly via query params or JSON body (never path params -> zero 403 from hub/src/link/roles.ts).
// - All kb.sqlite reads are strictly read-only via LocalKbTransport.withLocalDb.
// - Writes run inside withOpAsync, commit via repoQueue(agentHome), and synchronously emit `wiki_entity` signals before seq capture.
import type { DatabaseSync } from "node:sqlite";
import type { z } from "zod";
import type { AccessScope } from "../../../kb/src/types.ts";
import type { EntityEvidenceBundle } from "../../../kb/src/query.ts";
import {
  WikiCompileReq,
  WikiCurateReq,
  WikiEntitiesQuery,
  WikiEntityQuery,
  type WikiCompileRes,
  type WikiCurateRes,
  type WikiEntitiesRes,
  type WikiEntityRes,
} from "../../../protocol/api/wiki.ts";
import type { Req } from "../../../protocol/frames.ts";
import type { Db } from "../db/db.ts";
import {
  LocalKbRecoveryNeeded,
  type LocalKbTransport,
} from "../kb/local-transport.ts";
import {
  compileEntityWiki,
  curateEntityZoneA,
  inspectWikiEntity,
  listWikiEntitiesFromDb,
  loadKbEntityById,
  loadKbEntitySnapshot,
  resolveWikiTarget,
  runScheduledWikiCompile,
  WikiBudgetExceededError,
  WikiCompileInProgressError,
  WikiForbiddenTargetError,
  WikiHashConflictError,
  WikiInvalidContentError,
  WikiNotFoundError,
} from "../memory/wiki-compiler.ts";
import type { KbNodeTransport } from "../tools/registry.ts";
import type { TierCall } from "../triage/complete.ts";
import type { Caller } from "./authz.ts";
import { withOpAsync, type Out } from "./ops.ts";
import { headSeq } from "./views.ts";

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface WikiRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

export interface WikiRouteOps {
  /** Optional override for unit tests (production uses `kb/src/query.ts:getEntityEvidenceBundle`). */
  getBundle?: (kbDb: DatabaseSync, entityId: string, scope: AccessScope) => EntityEvidenceBundle;
  /** Optional override for owner-client check on `studies/*` pages (defaults to caller.role === "client"). */
  isOwnerClient?: (caller: Caller) => boolean;
  now?: () => number;
}

export interface WikiRouteDeps {
  db: Db;
  kbNodes?: KbNodeTransport;
  agentHome: () => string | undefined;
  wikiComplete?: TierCall;
  ops?: WikiRouteOps;
}

const errOut = (status: number, error: string, code: string, extra?: Record<string, unknown>): Out => ({
  status,
  body: { error, code, ...(extra ?? {}) },
});

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

function parseQBool(v: string | undefined): boolean | undefined {
  if (v === undefined) return undefined;
  return v === "1" || v === "true";
}

function asLocalKbTransport(kbNodes?: KbNodeTransport): LocalKbTransport | undefined {
  if (!kbNodes) return undefined;
  const cand = kbNodes as Partial<LocalKbTransport>;
  if (typeof cand.withLocalDb === "function" && typeof cand.loadedConfig === "function") {
    return cand as LocalKbTransport;
  }
  return undefined;
}

function mapWikiError(err: unknown): Out {
  if (err instanceof LocalKbRecoveryNeeded) {
    return errOut(503, err.message, "kb_busy");
  }
  if (err instanceof WikiInvalidContentError) {
    return errOut(400, err.message, err.code);
  }
  if (err instanceof WikiForbiddenTargetError) {
    return errOut(403, err.message, err.code);
  }
  if (err instanceof WikiNotFoundError) {
    return errOut(404, err.message, err.code);
  }
  if (err instanceof WikiHashConflictError) {
    return errOut(409, err.message, err.code, { hash: err.currentHash });
  }
  if (err instanceof WikiCompileInProgressError) {
    return errOut(409, err.message, err.code);
  }
  if (err instanceof WikiBudgetExceededError) {
    return errOut(429, err.message, err.code);
  }
  throw err;
}

export function wikiRoutes(d: WikiRouteDeps): WikiRoute[] {
  const { db } = d;
  const isOwnerClientFn = d.ops?.isOwnerClient ?? ((c: Caller) => c.role === "client");
  const actorOf = (c: Caller) => (c.device_id === "cli" ? "owner@cli" : "owner@client");

  return [
    {
      method: "GET",
      path: "/api/v1/wiki/entities",
      fn: (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        const q = parse(WikiEntitiesQuery, req.query);
        if (!q) return errOut(400, "invalid wiki entities query parameters", "invalid_request");

        const localKb = asLocalKbTransport(d.kbNodes);
        const agentHome = d.agentHome();
        if (!localKb || !agentHome) {
          const empty: WikiEntitiesRes = { seq: headSeq(db), entities: [], inbox_pending: 0 };
          return { status: 200, body: empty };
        }

        const isOwner = isOwnerClientFn(c);
        const requestedStudies = parseQBool(q.include_studies);
        const includeStudies = isOwner && requestedStudies !== false;

        try {
          const listed = localKb.withLocalDb((kbDb) =>
            listWikiEntitiesFromDb({
              db,
              kbDb,
              agentHome,
              domain: q.domain,
              kind: q.kind,
              includeStudies,
              q: q.q,
            }),
          );
          if (!listed) {
            const empty: WikiEntitiesRes = { seq: headSeq(db), entities: [], inbox_pending: 0 };
            return { status: 200, body: empty };
          }
          const body: WikiEntitiesRes = {
            seq: headSeq(db),
            entities: listed.entities,
            inbox_pending: listed.inboxPending,
          };
          return { status: 200, body };
        } catch (err) {
          return mapWikiError(err);
        }
      },
    },

    {
      method: "GET",
      path: "/api/v1/wiki/entity",
      fn: async (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        const q = parse(WikiEntityQuery, req.query);
        if (!q) return errOut(400, "entity_id is required (1..240 chars)", "invalid_request");

        const localKb = asLocalKbTransport(d.kbNodes);
        const agentHome = d.agentHome();
        if (!localKb || !agentHome) {
          return errOut(404, "本机知识库或记忆库未就绪", "not_found");
        }

        const isOwner = isOwnerClientFn(c);
        try {
          // Capture entity metadata & doc counts synchronously inside short-lived RO kb.sqlite handle, then inspect git/files outside.
          const snapshot = localKb.withLocalDb((kbDb) => loadKbEntitySnapshot(kbDb, q.entity_id));
          if (snapshot === undefined) return errOut(404, "本机知识库未就绪", "not_found");
          if (snapshot === null) return errOut(404, `未找到实体：${q.entity_id}`, "not_found");

          const inspected = await inspectWikiEntity({
            db,
            snapshot,
            agentHome,
            allowStudies: isOwner,
          });

          const body: WikiEntityRes = {
            seq: headSeq(db),
            entity: inspected.card,
            path: inspected.card.path,
            exists: inspected.parsed.exists,
            zone_a: inspected.parsed.zoneA,
            zone_b: inspected.parsed.zoneB,
            raw_md: inspected.parsed.rawMd,
            hash: inspected.parsed.hash,
            commit_sha: inspected.commitSha,
            compiled_at: inspected.compiledAt,
            matters: inspected.matters,
            doc_counts: inspected.docCounts,
          };
          return { status: 200, body };
        } catch (err) {
          return mapWikiError(err);
        }
      },
    },

    {
      method: "POST",
      path: "/api/v1/wiki/curate",
      fn: (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        return withOpAsync(db, c, req, "wiki.curate", async () => {
          const parsed = parse(WikiCurateReq, req.body);
          if (!parsed) return errOut(400, "invalid wiki curate payload", "invalid_request");

          const localKb = asLocalKbTransport(d.kbNodes);
          const agentHome = d.agentHome();
          if (!localKb || !agentHome) {
            return errOut(404, "本机知识库或记忆库未就绪", "not_found");
          }

          try {
            const ent = localKb.withLocalDb((kbDb) => loadKbEntityById(kbDb, parsed.entity_id));
            if (ent === undefined || ent === null) {
              return errOut(404, `未找到实体：${parsed.entity_id}`, "not_found");
            }
            const targetRes = resolveWikiTarget(ent);
            if (!targetRes.ok) {
              return errOut(403, targetRes.reason, "forbidden_scope");
            }
            if (targetRes.target.visibility === "owner" && !isOwnerClientFn(c)) {
              return errOut(403, "无权编辑个人研习 Wiki 页", "forbidden_scope");
            }

            const saved = await curateEntityZoneA({
              db,
              agentHome,
              entity: {
                id: ent.id,
                kind: ent.kind,
                domain: ent.domain,
                name: ent.name,
                summary: ent.summary,
              },
              zoneA: parsed.zone_a,
              mode: "replace",
              expectedHash: parsed.hash,
              reason: parsed.reason,
              actor: actorOf(c),
              now: d.ops?.now,
            });

            const body: WikiCurateRes = {
              ok: true,
              seq: headSeq(db),
              path: saved.path,
              hash: saved.hash,
              commit_sha: saved.commit_sha,
            };
            return { status: 200, body };
          } catch (err) {
            return mapWikiError(err);
          }
        });
      },
    },

    {
      method: "POST",
      path: "/api/v1/wiki/compile",
      fn: (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        return withOpAsync(db, c, req, "wiki.compile", async () => {
          const parsed = parse(WikiCompileReq, req.body ?? {});
          if (!parsed) return errOut(400, "invalid wiki compile payload", "invalid_request");

          const localKb = asLocalKbTransport(d.kbNodes);
          const agentHome = d.agentHome();
          if (!localKb || !agentHome) {
            return errOut(404, "本机知识库或记忆库未就绪", "not_found");
          }
          if (!d.wikiComplete) {
            return errOut(503, "Wiki 编译模型通道尚未就绪", "wiki_compiler_unavailable");
          }

          try {
            if (parsed.entity_id) {
              const ent = localKb.withLocalDb((kbDb) => loadKbEntityById(kbDb, parsed.entity_id!));
              if (ent === undefined || ent === null) {
                return errOut(404, `未找到实体：${parsed.entity_id}`, "not_found");
              }
              const targetRes = resolveWikiTarget(ent);
              if (!targetRes.ok) {
                return errOut(403, targetRes.reason, "forbidden_scope");
              }
              if (targetRes.target.visibility === "owner" && !isOwnerClientFn(c)) {
                return errOut(403, "无权编译个人研习 Wiki 页", "forbidden_scope");
              }

              const res = await compileEntityWiki({
                db,
                agentHome,
                localKb,
                complete: d.wikiComplete,
                entityId: parsed.entity_id,
                mode: "owner_manual",
                force: parsed.force,
                now: d.ops?.now,
                getBundle: d.ops?.getBundle,
              });

              const body: WikiCompileRes = {
                ok: true,
                seq: headSeq(db),
                compiled: [
                  {
                    entity_id: res.entity_id,
                    path: res.path,
                    commit_sha: res.commit_sha,
                    ...(res.skipped_reason ? { skipped_reason: res.skipped_reason } : {}),
                  },
                ],
                budget_used_tokens: res.tokens_used,
              };
              return { status: 200, body };
            }

            // Batch compile without explicit entity_id: hard-clamped to work:* only (never compiles studies/* automatically)
            const batch = await runScheduledWikiCompile({
              db,
              agentHome,
              localKb,
              complete: d.wikiComplete,
              now: d.ops?.now,
              getBundle: d.ops?.getBundle,
            });
            if (!batch.ok && batch.error) {
              return errOut(503, batch.error, "wiki_compile_failed");
            }
            if (batch.budget_exhausted && batch.compiled.length === 0) {
              return errOut(429, "今日实体 Wiki 编译额度已用尽", "budget_exceeded");
            }
            const body: WikiCompileRes = {
              ok: true,
              seq: headSeq(db),
              compiled: batch.compiled,
              budget_used_tokens: batch.budget_used_tokens,
            };
            return { status: 200, body };
          } catch (err) {
            return mapWikiError(err);
          }
        });
      },
    },
  ];
}
