// KB Claim Governance Kanban Board routes on /api/v1 (v0.27; protocol/api/itself.ts, write.ts WRITES).
// Merges live KB claims (from local/federated KbNodeTransport) with Hub `kb_claim_governance` overrides
// into Kanban stages (`inbox`, `active`, `disputed`, `verified`, `superseded`, `rejected`, `archived`).
import type { z } from "zod";
import {
  KbBoardQuery,
  KbClaimGovernanceReq,
  type KbBoardClaim,
  type KbBoardRes,
  type KbClaimGovernanceRes,
  type KbGovernanceStage,
} from "../../../protocol/api/itself.ts";
import type { Req } from "../../../protocol/frames.ts";
import type { Db, Row } from "../db/db.ts";
import { redact } from "../tools/redact.ts";
import type { KbNodeTransport } from "../tools/registry.ts";
import type { Caller } from "./authz.ts";
import { kbRows } from "./matter-timeline.ts";
import { withOp, type Out } from "./ops.ts";
import { headSeq } from "./views.ts";

export const KB_GOVERNANCE_STAGES: readonly KbGovernanceStage[] = [
  "inbox",
  "active",
  "disputed",
  "verified",
  "superseded",
  "rejected",
  "archived",
];

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface KbGovernanceRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

const bad = (error: string, status = 400): Out => ({ status, body: { error } });

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

const strOrNull = (v: unknown): string | null =>
  v === null || v === undefined || v === "" ? null : String(v);

const who = (c: Caller): string => (c.device_id === "cli" ? "owner@cli" : "owner@client");

function defaultStageForKbStatus(status: string): KbGovernanceStage {
  const lower = status.toLowerCase();
  if (lower === "disputed") return "disputed";
  if (lower === "superseded") return "superseded";
  if (lower === "rejected") return "rejected";
  if (lower === "verified") return "verified";
  if (lower === "archived") return "archived";
  if (lower === "active") return "active";
  return "inbox";
}

function isStage(v: unknown): v is KbGovernanceStage {
  return typeof v === "string" && (KB_GOVERNANCE_STAGES as readonly string[]).includes(v);
}

function clip(raw: unknown, max: number): string {
  const clean = redact(String(raw ?? "")).replace(/\s+/g, " ").trim();
  return clean.length > max ? `${clean.slice(0, max - 1)}…` : clean;
}

export function kbGovernanceRoutes(d: { db: Db; kbNodes?: KbNodeTransport }): KbGovernanceRoute[] {
  const { db, kbNodes } = d;
  const client = (fn: H): H => (req, c, m) =>
    c.role === "client" ? fn(req, c, m) : bad("only a client device", 403);

  return [
    {
      method: "GET",
      path: "/api/v1/memory/kb-board",
      fn: client(async (req) => {
        const q = parse(KbBoardQuery, req.query);
        if (!q) return bad("entity_id, stage, q, or limit is invalid");
        const limit = q.limit ?? 120;

        // Omit `status` (passing status="all" translates into `WHERE c.status = 'all'` -> 0 rows)
        // and pass `include_rejected: true` + `topic` to load every governance status accurately.
        const kbAns = await kbRows(kbNodes, "kb_claims", {
          include_rejected: true,
          ...(q.entity_id ? { entity_id: q.entity_id } : {}),
          ...(q.q ? { topic: q.q } : {}),
          limit: q.stage ? 200 : Math.min(limit, 200),
        });

        const { seq, govRows } = db.tx(() => ({
          seq: headSeq(db),
          govRows: db.all<Row>("SELECT * FROM kb_claim_governance ORDER BY updated_at DESC"),
        }));

        const govByClaim = new Map<string, Row>();
        for (const r of govRows) {
          govByClaim.set(String(r.claim_id), r);
        }

        const merged: KbBoardClaim[] = [];
        const seenClaimIds = new Set<string>();
        const entityNameByClaim = new Map<string, string>();

        for (const raw of kbAns.rows) {
          const claimId = String(raw.id ?? "").trim();
          if (!claimId || seenClaimIds.has(claimId)) continue;
          seenClaimIds.add(claimId);
          if (typeof raw.entity_name === "string" && raw.entity_name.trim()) {
            entityNameByClaim.set(claimId, raw.entity_name.trim());
          }

          const gov = govByClaim.get(claimId);
          const kbStatus = String(raw.status ?? "active");
          const stage: KbGovernanceStage =
            gov && isStage(gov.stage) ? gov.stage : defaultStageForKbStatus(kbStatus);

          merged.push({
            claim_id: claimId,
            entity_id: strOrNull(raw.entity_id) ?? strOrNull(gov?.entity_id),
            topic: clip(raw.topic ?? claimId, 200),
            text: clip(raw.text ?? "", 800),
            kb_status: kbStatus,
            stage,
            note: gov?.note == null ? null : redact(String(gov.note)),
            doc_date: strOrNull(raw.doc_date),
            superseded_by: raw.superseded_by == null ? null : clip(raw.superseded_by, 200),
            updated_by: strOrNull(gov?.updated_by),
            updated_at: gov?.updated_at != null ? Number(gov.updated_at) : null,
          });
        }

        // Include persisted governance records not present in the live KB batch (e.g. offline KB or manual overrides).
        for (const gov of govRows) {
          const claimId = String(gov.claim_id);
          if (seenClaimIds.has(claimId)) continue;
          const entityId = strOrNull(gov.entity_id);
          if (q.entity_id && entityId !== q.entity_id) continue;
          const stage: KbGovernanceStage = isStage(gov.stage) ? gov.stage : "active";
          merged.push({
            claim_id: claimId,
            entity_id: entityId,
            topic: clip(claimId, 200),
            text: gov.note == null ? "" : redact(String(gov.note)),
            kb_status: "governed",
            stage,
            note: gov.note == null ? null : redact(String(gov.note)),
            doc_date: null,
            superseded_by: null,
            updated_by: strOrNull(gov.updated_by),
            updated_at: gov.updated_at != null ? Number(gov.updated_at) : null,
          });
        }

        const needle = q.q?.trim().toLowerCase();
        const filteredByQuery = merged.filter((c) => {
          if (q.entity_id && c.entity_id !== q.entity_id) return false;
          if (!needle) return true;
          const entityName = entityNameByClaim.get(c.claim_id) ?? "";
          return `${c.claim_id}\n${c.entity_id ?? ""}\n${entityName}\n${c.topic}\n${c.text}\n${c.note ?? ""}`
            .toLowerCase()
            .includes(needle);
        });

        const counts: Record<string, number> = Object.fromEntries(
          KB_GOVERNANCE_STAGES.map((st) => [st, 0]),
        );
        for (const c of filteredByQuery) {
          counts[c.stage] = (counts[c.stage] ?? 0) + 1;
        }

        const finalClaims = (q.stage ? filteredByQuery.filter((c) => c.stage === q.stage) : filteredByQuery).slice(
          0,
          limit,
        );

        const body: KbBoardRes = {
          seq,
          connected: kbAns.connected,
          error: kbAns.error,
          stages: [...KB_GOVERNANCE_STAGES],
          claims: finalClaims,
          counts,
        };
        return { status: 200, body };
      }),
    },

    {
      method: "POST",
      path: "/api/v1/memory/kb-claim-stage",
      fn: client((req, c) =>
        withOp(db, c, req, "kb.claim_stage", () => {
          const b = parse(KbClaimGovernanceReq, req.body);
          if (!b) return bad("body: { claim_id, entity_id?, stage, note? }");
          const now = Date.now();
          const actor = who(c);
          const hasNote = b.note !== undefined;
          const cleanNote = hasNote ? redact(b.note!.trim()) || null : null;
          const entityId = b.entity_id?.trim() || null;

          db.run(
            `INSERT INTO kb_claim_governance(claim_id, entity_id, stage, note, updated_by, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(claim_id) DO UPDATE SET
               entity_id = COALESCE(excluded.entity_id, kb_claim_governance.entity_id),
               stage = excluded.stage,
               note = CASE WHEN ? = 1 THEN excluded.note ELSE kb_claim_governance.note END,
               updated_by = excluded.updated_by,
               updated_at = excluded.updated_at`,
            b.claim_id,
            entityId,
            b.stage,
            cleanNote,
            actor,
            now,
            hasNote ? 1 : 0,
          );

          const saved = db.one<Row>("SELECT * FROM kb_claim_governance WHERE claim_id = ?", b.claim_id)!;
          const body: KbClaimGovernanceRes = {
            ok: true,
            claim_id: String(saved.claim_id),
            entity_id: strOrNull(saved.entity_id),
            stage: String(saved.stage) as KbGovernanceStage,
            note: strOrNull(saved.note),
            updated_by: String(saved.updated_by),
            updated_at: Number(saved.updated_at),
          };
          return { status: 200, body };
        }),
      ),
    },
  ];
}
