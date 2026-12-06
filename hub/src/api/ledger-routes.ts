// 读参觉改 on /api/v1 (W5a; protocol/api/ledgers.ts, write.ts WRITES). Reads carry `seq`; every write runs inside
// withOp (withOpAsync when it waits on git or files), so a retry with the same client_op_id gets the stored answer.
// The caller is already a client device or the CLI (authz.ts: a node gets 403 on all of /api/v1), i.e. me — which is
// why owner-level data (self/, body, readings…) is answered whole here (§读5.1, §触6.7). The wall for everything
// else is the pump (views.ts visibleTo) and R1 in the tool layer (memory/self-guard.ts).
// A ledger refusal (no such row, already decided, sync off…) is a 4xx with its message; the business write is undone
// with it (a savepoint inside the client_ops transaction), so a refusal never leaves half a change behind.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import type { z } from "zod";
import {
  BodyConfirmReq, BodyNoteReq, BodyQuery, BodySyncDaysReq, BodySyncReq, BodyUploadReq, CitiesQuery, CrosscheckCreateReq, CrosscheckRevisitReq, CrosschecksQuery,
  DismissalsQuery, DismissReq, EventPatchReq, EventsQuery, GraphPathQuery, GraphQuery, ImportApplyReq, ImportPreviewReq, LensPreviewReq,
  MatterCreateReq, MatterRegroupReq, MatterReviewReq, MattersQuery, MatterStageReq, MirrorFeedbackReq, MorningQuery, NoteReq, OutlooksQuery, PersonMergeReq, PersonPatchReq, PersonSplitReq,
  PersonsQuery, ReadingAskReq, ReadingsQuery, RelationActReq, RelationReq, ReviewsQuery, RevisitReq, SelfItemCreateReq,
  SelfItemPatchReq, SelfItemsQuery, SelfMarkReq, SelfPagePutReq, SelfPageQuery, SelfPageRollbackReq, SuggestionActReq, SuggestionsQuery,
  TidyActReq, TidyRunReq, TimelineQuery, TopicLinkReq, TopicQuery, TopicsQuery,
  type GraphEdge as GraphEdgeS, type GraphNode as GraphNodeS, type ImportRow as ImportRowS, type MirrorHypothesis, type Person, type Relation,
} from "../../../protocol/api/ledgers.ts";
import { FormSaveReq } from "../../../protocol/api/itself.ts";
import type { Req } from "../../../protocol/frames.ts";
import type { Db, Row } from "../db/db.ts";
import { SHICHEN_OPTIONS, birthIssues, birthReady, resolveCity, resolveShichen, searchCities, type Birth } from "../config/birth.ts";
import { selfLensConf } from "../config/load.ts";
import { ConfigError, NeedAck } from "../config/write.ts";
import { home } from "../home.ts";
import { kickInbox } from "../inbox.ts";
import { BodyError, addBodyNote, bodyList, bodySync, confirmBody, deleteBody, setBodySync, syncDays, uploadChunk } from "../ledgers/body.ts";
import { CrosscheckError, createSideBySideCrosscheck, crosschecksList, disagreements, revisitCrosscheck } from "../ledgers/crosscheck.ts";
import { eventsQuery, normTopic, topicCandidates } from "../ledgers/events.ts";
import { addRelation, circleView, egoView, mergePersons, pathBetween, peopleList, personDetail, rebuildGraph, setPerson, setRelation, splitAlias } from "../ledgers/graph.ts";
import { applyImport, importsList, previewImport, promptText, undoImport } from "../ledgers/imports.ts";
import {
  addNote, createSelfItem, dateMs, deleteSelfItem, editSelfItem, listSelfItems, markSelfItem, renderSelf, revisitOutlook, submitReview, timeline, today,
} from "../ledgers/life.ts";
import { attachMatters, closeMatter, createMainline, createMatter, detachMatter, eventAction, mergeMatters, pauseMatter, renameMatter, resumeMatter, topicToMatter, undoOp, type Actor } from "../ledgers/matter-ops.ts";
import { OPEN_MATTER, familyIds } from "../ledgers/matters.ts";
import { morningView } from "../ledgers/morning.ts";
import { openReviews, queueMatterReview } from "../ledgers/reflect.ts";
import {
  PageConflict, profileForm, rollbackProfile, rollbackSelfPage, saveProfileForm, selfCharts, selfPage, selfPageHistory, selfPages, writeSelfPage,
} from "../ledgers/self.ts";
import { SuggestError, actOnSuggestion, dismiss, dismissalView, dismissalsList, liftDismissal, suggestionsList } from "../ledgers/suggest.ts";
import { TidyError, actOnTidy, runTidy, tidyWaiting, undoTidy } from "../ledgers/tidy.ts";
import { ChartError, computeLensChart } from "../lens/chart.ts";
import { buildBaziChart, buildFirstImpressionMirror, buildMirrorGuidance, buildZiweiChart, interpretChart, type ChartData, type MirrorFeedbackInput } from "../lens/engines/index.ts";
import { CAST_METHODS, LENSES, LensRefused, kickLens, lensExecutorStatus, lensList, periodFor, requestReading, revisitReading } from "../lens/lens.ts";
import type { Caller } from "./authz.ts";
import {
  bodyView, crosscheckView, eventView, matterOpView, matterView, noteView, outlookView, readingView, reviewView,
  selfItemView, suggestionView, tidyView,
} from "./ledger-views.ts";
import { withOp, withOpAsync, type Done, type Out } from "./ops.ts";
import { headSeq, proposalView } from "./views.ts";

type GraphEdge = z.infer<typeof GraphEdgeS>;
type GraphNode = z.infer<typeof GraphNodeS>;
type ImportRow = z.infer<typeof ImportRowS>;
type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface LedgerRoute { method: Req["method"]; path: string; fn: H }

const bad = (error: string, status = 400): Out => ({ status, body: { error } });
function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}
/** how the ledgers name me as the actor: an owner@ label, so R1 and the journal see my own hand (turn.ts colOf) */
const who = (c: Caller) => (c.device_id === "cli" ? "owner@cli" : "owner@client");
const via = (c: Caller) => (c.device_id === "cli" ? "cli" : `device:${c.device_id}`);
const idOf = (m: RegExpExecArray) => Number(m[1]);
const ID = "(\\d{1,15})";
const str = (v: unknown): string | null => (v === null || v === undefined ? null : String(v));
const int = (v: unknown): number | null => (v === null || v === undefined || v === "" ? null : Number(v));

const CODED = [TidyError, BodyError, CrosscheckError, SuggestError, ConfigError];

/** A ledger's refusal as an answer; undefined = not a refusal (a bug: the dispatcher's 500). */
function refusal(e: unknown): Out | undefined {
  if (e instanceof PageConflict) return { status: 409, body: { error: e.message, hash: e.page.hash, page: e.page } };
  if (CODED.some((C) => e instanceof C)) { const x = e as Error & { status: number }; return bad(x.message, x.status); }
  if (e instanceof ChartError) return bad(e.message, 400);
  if (e instanceof LensRefused) return bad(e.message, /^没有解读/.test(e.message) ? 404 : /还没出结果/.test(e.message) ? 409 : 400);
  // the ported ledgers (life, graph, matter-ops, imports) refuse with a plain Error; a TypeError and the like stay bugs,
  // and so does a system error (fs/sqlite set `code`): a missing file isn't the caller's mistake
  if (e instanceof Error && e.constructor === Error && !("code" in e)) {
    const msg = e.message;
    return bad(msg, /^(没有|no )|图里没有/.test(msg) ? 404 : /已经|先撤销|现在是|过期/.test(msg) ? 409 : 400);
  }
  return undefined;
}

/** the business write under a savepoint: a refusal rolls back what it wrote so far, then is answered (and stored) */
function attempt(db: Db, fn: () => Done): Done {
  db.raw.exec("SAVEPOINT ledger_write");
  try {
    const out = fn();
    db.raw.exec("RELEASE ledger_write");
    return out;
  } catch (e) {
    db.raw.exec("ROLLBACK TO ledger_write");
    db.raw.exec("RELEASE ledger_write");
    const r = refusal(e);
    if (r) return r;
    throw e;
  }
}

async function attemptAsync(fn: () => Promise<Out>): Promise<Out> {
  try { return await fn(); } catch (e) {
    const r = refusal(e);
    if (r) return r;
    throw e;
  }
}

// ── views that aren't W5 entities (persons, relations, graph, imports): pulled on demand, never in the stream ──

const personView = (r: Row): Person => ({
  id: String(r.id), name: String(r.name), circle: str(r.circle), note: str(r.note), first_seen: int(r.first_seen),
  last_seen: int(r.last_seen), status: r.status ? String(r.status) : r.hidden ? "hidden" : "active", merged_into: int(r.merged_into),
});
const relationView = (r: Row): Relation => ({
  id: String(r.id), a: Number(r.a), b: Number(r.b), rel: String(r.rel), conf: String(r.conf), src: str(r.src),
  evidence: str(r.evidence), ts: int(r.ts), status: String(r.status),
});
const importView = (r: Row): ImportRow => ({
  id: String(r.id), ts: int(r.ts), origin: str(r.origin), summary: r.summary ?? null, commit_sha: str(r.commit_sha) || null, status: String(r.status),
});
const edgeOut = (e: { a: string; b: string; rel: string; conf: string; weight: number; first_ts: number | null; last_ts: number | null; evidence: unknown[] }): GraphEdge => ({
  a: e.a, b: e.b, rel: e.rel, conf: e.conf, weight: e.weight, first_ts: e.first_ts ?? null, last_ts: e.last_ts ?? null, evidence: e.evidence ?? [],
});

export function ledgerRoutes(d: { db: Db; blobs: string }): LedgerRoute[] {
  const { db, blobs } = d;
  const seq = () => headSeq(db);
  /** a read: one transaction so the rows and the seq agree; a refusal (no such row) is its 4xx */
  const read = (fn: (req: Req, c: Caller, m: RegExpExecArray) => Out): H => (req, c, m) => {
    try { return db.tx(() => fn(req, c, m)); } catch (e) { const r = refusal(e); if (r) return r; throw e; }
  };
  const write = (op: string, fn: (req: Req, c: Caller, m: RegExpExecArray) => Done): H =>
    (req, c, m) => withOp(db, c, req, op, () => attempt(db, () => fn(req, c, m)));
  // fn must be safe to run again after a crash before its answer is stored (ops.ts withOpAsync)
  const writeAsync = (op: string, fn: (req: Req, c: Caller, m: RegExpExecArray) => Promise<Out>): H =>
    (req, c, m) => withOpAsync(db, c, req, op, () => attemptAsync(() => fn(req, c, m)));
  const actor = (c: Caller, why?: string): Actor => ({ by: who(c), ...(why ? { why } : {}) });
  const row = (sql: string, ...a: (string | number | null)[]) => db.one<Row>(sql, ...a);
  const rows = (sql: string, ...a: (string | number | null)[]) => db.all<Row>(sql, ...a);
  const matterRow = (id: number) => row("SELECT * FROM matters WHERE id = ?", id);
  const opRow = (id: number | null) => (id == null ? undefined : row("SELECT * FROM matter_ops WHERE id = ?", id));
  const nodeOut = (id: string, label?: string | null): GraphNode => {
    const n = row("SELECT kind, label, ts FROM graph_nodes WHERE id = ?", id);
    return { id, kind: id === "me" ? "me" : String(n?.kind ?? "page"), label: label ?? str(n?.label), ts: int(n?.ts) };
  };

  return [
    // ── 今天 ──
    { method: "GET", path: "/api/v1/morning", fn: read((req) => {
      const q = parse(MorningQuery, req.query);
      if (!q) return bad("date is YYYY-MM-DD");
      return { status: 200, body: morningView(blobs, q.date ?? today()) };
    }) },

    // ── matters, events, topics, tidy ──
    { method: "GET", path: "/api/v1/matters", fn: read((req) => {
      const q = parse(MattersQuery, req.query);
      if (!q) return bad("status is one status, open or all; q a search");
      const st = q.status ?? "open";
      const w: string[] = [], a: string[] = [];
      if (st === "open") w.push(OPEN_MATTER);
      else if (st !== "all") { w.push("status = ?"); a.push(st); }
      if (q.q) { w.push("(title LIKE ? OR keys_json LIKE ?)"); a.push(`%${q.q}%`, `%${q.q}%`); }
      const list = rows(`SELECT * FROM matters ${w.length ? `WHERE ${w.join(" AND ")}` : ""} ORDER BY COALESCE(last_activity_at, opened_at, 0) DESC, id DESC LIMIT 200`, ...a);
      return { status: 200, body: { seq: seq(), matters: list.map((r) => matterView(db, r)) } };
    }) },

    { method: "GET", path: `/api/v1/matters/${ID}`, fn: read((_q, _c, m) => {
      const r = matterRow(idOf(m));
      if (!r) return bad("没有这件事", 404);
      const fam = familyIds(Number(r.id));
      const ids = fam.length ? fam : [Number(r.id)];
      const qs = ids.map(() => "?").join(",");
      const tag = `"m${r.id}"`;
      return { status: 200, body: {
        seq: seq(),
        matter: matterView(db, r),
        children: rows("SELECT * FROM matters WHERE parent_id = ? AND status <> 'merged' ORDER BY id", Number(r.id)).map((x) => matterView(db, x)),
        events: rows(`SELECT * FROM events WHERE matter_id IN (${qs}) ORDER BY ts DESC, id DESC LIMIT 50`, ...ids).map(eventView),
        ops: rows("SELECT * FROM matter_ops WHERE touches_json LIKE ? ORDER BY id DESC LIMIT 50", `%${tag}%`).map(matterOpView),
        thread_ids: rows(`SELECT id FROM threads WHERE matter_id IN (${qs}) ORDER BY id`, ...ids).map((x) => String(x.id)),
      } };
    }) },

    { method: "POST", path: "/api/v1/matters", fn: write("matter.create", (req, c) => {
      const b = parse(MatterCreateReq, req.body);
      if (!b) return bad("body: { title, parent_id?, domain?: work|personal, why?, close_condition?, intention?, direction? }");
      if (b.parent_id != null && !matterRow(b.parent_id)) return bad("没有这件事", 404);
      const r = createMatter(
        {
          title: b.title,
          domain: b.domain,
          parentId: b.parent_id,
          closeCondition: b.close_condition,
          intention: b.intention,
          direction: b.direction,
        },
        actor(c, b.why),
      );
      const after = matterRow(r.id), o = opRow(r.op);
      return { status: 200, body: { matter: after ? matterView(db, after) : null, op: o ? matterOpView(o) : null } };
    }) },

    // Guided matter closure review (事收, owner-only §读5.1)
    { method: "POST", path: `/api/v1/matters/${ID}/review`, fn: write("matter.review", (req, c, m) => {
      const b = parse(MatterReviewReq, req.body);
      if (!b) return bad("body: { status?: done|dropped|parked, owner_words?, feeling?, facts?, queue_chat? }");
      const id = idOf(m), cur = matterRow(id);
      if (!cur) return bad("没有这件事", 404);
      const curStatus = String(cur.status);
      if (curStatus === "merged") return bad("已合并的事项不能复盘", 409);

      const targetStatus = b.status ?? "done";
      const ownerWordsRaw = b.owner_words?.trim() ?? "";
      const feelingRaw = b.feeling?.trim() ?? "";
      const isOpen = ["open", "active", "paused", "closing"].includes(curStatus);

      if (targetStatus === "parked") {
        if (["open", "active", "closing"].includes(curStatus)) {
          pauseMatter(id, actor(c, feelingRaw || ownerWordsRaw || undefined));
        }
      } else if (isOpen) {
        closeMatter(id, targetStatus, actor(c));
      }

      let reviewId: number | undefined;
      if (ownerWordsRaw || feelingRaw) {
        const words: string[] = [];
        if (ownerWordsRaw) {
          for (const line of ownerWordsRaw.split(/\n+/).map((s) => s.trim()).filter(Boolean)) words.push(line);
        }
        if (feelingRaw) {
          words.push(ownerWordsRaw ? `感受：${feelingRaw}` : feelingRaw);
        }
        const facts = b.facts?.trim() || `事 #${id}「${String(cur.title ?? "")}」（状态：${targetStatus}${cur.close_condition ? `；原定收的条件：${cur.close_condition}` : ""}）`;
        const rv = submitReview({
          kind: "matter",
          period: `matter:${id}`,
          matterId: id,
          facts,
          ownerWords: words,
          noticings: [],
          questions: [],
          runId: `owner:${who(c)}:${Date.now().toString(36)}`,
        });
        reviewId = rv.id;
        if (targetStatus === "parked") {
          db.run("UPDATE matters SET status = 'paused', paused_at = COALESCE(paused_at, ?) WHERE id = ?", Date.now(), id);
        }
        db.emit("matter", id);
      }

      let queuedChat = false;
      if (b.queue_chat === true) {
        queueMatterReview(id);
        queuedChat = true;
      }

      return {
        status: 200,
        body: {
          ok: true,
          matter_id: String(id),
          ...(reviewId !== undefined ? { review_id: reviewId } : {}),
          ...(queuedChat ? { queued_chat: true } : {}),
        },
        ...(queuedChat ? { after: () => { kickInbox(); } } : {}),
      };
    }) },

    { method: "POST", path: `/api/v1/matters/${ID}/regroup`, fn: write("matter.regroup", (req, c, m) => {
      const b = parse(MatterRegroupReq, req.body);
      if (!b) return bad("body: { op: attach|merge|detach|main|status|rename, target?, status?, title?, why?, board_stage? }");
      const id = idOf(m), cur = matterRow(id);
      if (!cur) return bad("没有这件事", 404);
      const a = actor(c, b.why);
      let op: number, result = id;
      switch (b.op) {
        case "attach": if (!b.target) return bad("attach 要 target"); op = attachMatters([id], b.target, a); break;
        case "merge": if (!b.target) return bad("merge 要 target"); op = mergeMatters([id], b.target, a); result = b.target; break;
        case "detach": op = detachMatter(id, a); break;
        // a mainline is a matter with nothing above it: detach it; with a target, start a mainline over both ※
        case "main":
          if (b.target) { const r = createMainline(b.title ?? String(cur.title ?? ""), [id, b.target], a); op = r.op; result = r.id; }
          else if (cur.parent_id != null) op = detachMatter(id, a);
          else return bad("它已经是主线了", 409);
          break;
        case "status":
          if (b.status === "closing" || b.status === "done" || b.status === "dropped") op = closeMatter(id, b.status, a);
          else if (b.status === "paused") op = pauseMatter(id, a);
          else if (b.status === "open" || b.status === "active") op = resumeMatter(id, a);
          else return bad("status 是 closing、done、dropped、paused 或 active");
          break;
        case "rename": if (!b.title) return bad("rename 要 title"); op = renameMatter(id, b.title, a); break;
      }
      if (b.board_stage !== undefined) {
        db.run("UPDATE matters SET board_stage = ?, last_activity_at = ? WHERE id = ?", b.board_stage, Date.now(), result);
        db.emit("matter", result);
      }
      const after = matterRow(result), o = opRow(op);
      return { status: 200, body: { matter: after ? matterView(db, after) : null, op: o ? matterOpView(o) : null } };
    }) },

    { method: "PATCH", path: `/api/v1/matters/${ID}/stage`, fn: write("matter.stage", (req, _c, m) => {
      const b = parse(MatterStageReq, req.body);
      if (!b) return bad("body: { board_stage: triage|active|waiting|review|paused|done|null, why? }");
      const id = idOf(m), cur = matterRow(id);
      if (!cur) return bad("没有这件事", 404);
      if (String(cur.status) === "merged") return bad("已合并的事项不可调整看板阶段", 409);
      const now = Date.now();
      const curStatus = String(cur.status);
      let nextStatus = curStatus;
      let pausedAt = int(cur.paused_at);
      let closedAt = int(cur.closed_at);

      if (b.board_stage === "paused") {
        nextStatus = "paused";
        pausedAt = pausedAt ?? now;
      } else if (b.board_stage === "done") {
        if (curStatus !== "dropped" && curStatus !== "reviewed") {
          nextStatus = "done";
          closedAt = closedAt ?? now;
        }
      } else if (b.board_stage !== null && (curStatus === "paused" || curStatus === "done" || curStatus === "closing")) {
        nextStatus = "active";
        pausedAt = null;
        closedAt = null;
      }

      db.run(
        "UPDATE matters SET board_stage = ?, status = ?, paused_at = ?, closed_at = ?, last_activity_at = ? WHERE id = ?",
        b.board_stage,
        nextStatus,
        pausedAt,
        closedAt,
        now,
        id,
      );
      db.emit("matter", id);
      const after = matterRow(id)!;
      return { status: 200, body: { matter: matterView(db, after), op: null } };
    }) },

    { method: "POST", path: `/api/v1/matter-ops/${ID}/undo`, fn: write("matter_op.undo", (_q, c, m) => {
      const o = opRow(idOf(m));
      if (!o) return bad("没有这个操作", 404);
      if (o.undone_at != null) return { status: 409, body: { error: "已经撤销过了", matter_op: matterOpView(o) } };
      undoOp(Number(o.id), who(c));
      return { status: 200, body: { op: matterOpView(opRow(Number(o.id))!) } };
    }) },

    { method: "GET", path: "/api/v1/events", fn: read((req) => {
      const q = parse(EventsQuery, req.query);
      if (!q) return bad("state, level, matter_id, topic, before (a cursor from next_before)");
      const w: string[] = [], a: (string | number)[] = [];
      const list = (col: string, v?: string) => { if (!v) return; const xs = v.split(",").filter(Boolean); w.push(`${col} IN (${xs.map(() => "?").join(",")})`); a.push(...xs); };
      list("state", q.state); list("level", q.level);
      if (q.matter_id) { const fam = familyIds(Number(q.matter_id)); w.push(`matter_id IN (${fam.map(() => "?").join(",") || "NULL"})`); a.push(...fam); }
      if (q.topic) { w.push("topic = ?"); a.push(normTopic(q.topic) ?? q.topic); }
      if (q.before) { w.push("id < ?"); a.push(Number(q.before)); }
      const LIMIT = 200;
      const got = rows(`SELECT * FROM events ${w.length ? `WHERE ${w.join(" AND ")}` : ""} ORDER BY id DESC LIMIT ?`, ...a, LIMIT);
      return { status: 200, body: { seq: seq(), events: got.map(eventView), next_before: got.length === LIMIT ? String(got.at(-1)!.id) : null } };
    }) },

    { method: "PATCH", path: `/api/v1/events/${ID}`, fn: write("event.patch", (req, c, m) => {
      const b = parse(EventPatchReq, req.body);
      if (!b || (!b.level && !b.state)) return bad("body: { level?, state? }，至少一个");
      const id = idOf(m);
      if (!row("SELECT id FROM events WHERE id = ?", id)) return bad("没有这个事件", 404);
      eventAction(id, { level: b.level, state: b.state }, actor(c));   // a matter_op: undoable like the rest
      return { status: 200, body: { event: eventView(row("SELECT * FROM events WHERE id = ?", id)!) } };
    }) },

    { method: "GET", path: "/api/v1/topics", fn: read((req) => {
      const q = parse(TopicsQuery, req.query);
      if (!q) return bad("days is a number");
      const days = Math.min(Math.max(Number(q.days ?? 14), 1), 90);
      const topics = topicCandidates(days, 1, 1, 100).map((t) => ({
        topic: String(t.topic), n: Number(t.n), places: Number(t.places), where: String(t.where_ ?? "").split(",").filter(Boolean),
        last: Number(t.last), open: Number(t.asks ?? 0),
      }));
      return { status: 200, body: { seq: seq(), topics } };
    }) },

    { method: "GET", path: "/api/v1/topics/events", fn: read((req) => {
      const q = parse(TopicQuery, req.query);
      if (!q) return bad("t is the topic");
      const topic = normTopic(q.t) ?? q.t;
      return { status: 200, body: { seq: seq(), topic, events: eventsQuery({ topic, limit: 200 }).reverse().map(eventView) } };
    }) },

    { method: "POST", path: "/api/v1/topics/link", fn: write("topic.link", (req, c) => {
      const b = parse(TopicLinkReq, req.body);
      if (!b) return bad("body: { topic, matter_id }");
      const r = topicToMatter(b.topic, { matterId: b.matter_id }, actor(c));
      const after = matterRow(r.id), o = opRow(r.op);
      return { status: 200, body: { matter: after ? matterView(db, after) : null, op: o ? matterOpView(o) : null } };
    }) },

    { method: "GET", path: "/api/v1/tidy", fn: read(() => ({ status: 200, body: { seq: seq(), items: tidyWaiting().map(tidyView) } })) },

    { method: "POST", path: "/api/v1/tidy/run", fn: writeAsync("tidy.run", async (req) => {
      const b = parse(TidyRunReq, req.body);
      if (!b) return bad("body: { days?: 1..30 }");
      const summary = await runTidy({ reason: "manual", windowDays: b.days ?? 14, forceModel: true });
      return {
        status: 200,
        body: {
          seq: seq(),
          created_matters: summary.created_matters,
          attached_events: summary.attached_events,
          linked_threads: summary.linked_threads,
          filtered_noise: summary.filtered_noise,
          settled_watches: summary.settled_watches,
          questions_added: summary.questions_added,
          tidy_pending: summary.tidy_pending,
          matter_ids: summary.matter_ids.map(String),
          op_ids: summary.op_ids.map(String),
          degraded_to_rules: summary.degraded_to_rules,
          model_error: summary.model_error,
        },
      };
    }) },

    { method: "POST", path: `/api/v1/tidy/${ID}`, fn: write("tidy.act", (req, c, m) => {
      const b = parse(TidyActReq, req.body);
      if (!b) return bad("body: { a }");
      const id = idOf(m), cur = row("SELECT * FROM matter_reviews WHERE id = ?", id);
      if (cur && !["pending", "shown"].includes(String(cur.status))) return { status: 409, body: { error: "这条已经答过了", tidy: tidyView(cur) } };
      const r = actOnTidy(id, b.a, who(c));
      const o = opRow(r.op);
      return { status: 200, body: { tidy: tidyView(r.row), op: o ? matterOpView(o) : null } };
    }) },

    { method: "POST", path: `/api/v1/tidy/${ID}/undo`, fn: write("tidy.undo", (_q, c, m) => {
      const id = idOf(m);
      try { return { status: 200, body: { tidy: tidyView(undoTidy(id, who(c))) } }; } catch (e) {
        const cur = row("SELECT * FROM matter_reviews WHERE id = ?", id);
        if (e instanceof TidyError && e.status === 409 && cur) return { status: 409, body: { error: e.message, tidy: tidyView(cur) } };
        throw e;
      }
    }) },

    // ── 读: timeline, notes, people, graph, imports ──
    { method: "GET", path: "/api/v1/timeline", fn: read((req) => {
      const q = parse(TimelineQuery, req.query);
      if (!q) return bad("from and to are YYYY-MM-DD; domain, person, matter, kind optional");
      const from = dateMs(q.from), to = dateMs(q.to, true);
      if (!Number.isFinite(from) || !Number.isFinite(to) || to < from) return bad("from 要不晚于 to");
      if (to - from > 93 * 86400_000) return bad("一次最多 93 天");
      const t = timeline({ from, to, kinds: q.kind ? [q.kind] : undefined, matter: q.matter ? Number(q.matter) : undefined, domain: q.domain, person: q.person ? Number(q.person) : undefined });
      return { status: 200, body: { seq: seq(), from: q.from, to: q.to, lines: t.lines, kinds: t.kinds } };
    }) },

    { method: "POST", path: "/api/v1/notes", fn: write("note.add", (req, c) => {
      const b = parse(NoteReq, req.body);
      if (!b) return bad("body: { text, domain?, matter_id?, people? }");
      const id = addNote({ text: b.text, domain: b.domain, matterId: b.matter_id, people: b.people, src: who(c) });
      return { status: 200, body: { note: noteView(row("SELECT * FROM life_notes WHERE id = ?", id)!) } };
    }) },

    { method: "GET", path: "/api/v1/persons", fn: read((req) => {
      const q = parse(PersonsQuery, req.query);
      if (!q) return bad("q and circle are text");
      return { status: 200, body: { persons: peopleList(q.q ?? "", q.circle ?? "").map((p) => personView(p as Row)) } };
    }) },

    { method: "GET", path: `/api/v1/persons/${ID}`, fn: read((_q, _c, m) => {
      const p = personDetail(idOf(m));
      const r = row("SELECT * FROM persons WHERE id = ?", p.id)!;
      const matterIds = p.matters.map((e) => /^m:(\d+)$/.exec(e.id)?.[1]).filter((x): x is string => !!x).map(Number).slice(0, 50);
      const names = [String(r.name), ...p.aliases.filter((a) => a.kind === "name").map((a) => String(a.alias))];
      return { status: 200, body: {
        person: personView(r),
        aliases: p.aliases.map((a) => ({ kind: String(a.kind), alias: String(a.alias), src: str(a.src) })),
        relations: p.relations.map((x) => relationView(x as Row)),
        matters: matterIds.map((id) => matterRow(id)).filter((x): x is Row => !!x).map((x) => matterView(db, x)),
        events: rows(`SELECT * FROM events WHERE actor IN (${names.map(() => "?").join(",")}) ORDER BY ts DESC, id DESC LIMIT 30`, ...names).map(eventView),
      } };
    }) },

    { method: "PATCH", path: `/api/v1/persons/${ID}`, fn: write("person.patch", (req, _c, m) => {
      const b = parse(PersonPatchReq, req.body);
      if (!b) return bad("body: { name?, circle?, note?, hidden? }");
      return { status: 200, body: { person: personView(setPerson(idOf(m), b)!) } };
    }) },

    { method: "POST", path: "/api/v1/persons/merge", fn: write("person.merge", (req) => {
      const b = parse(PersonMergeReq, req.body);
      if (!b) return bad("body: { from, into }");
      mergePersons(b.from, b.into);
      return { status: 200, body: { person: personView(row("SELECT * FROM persons WHERE id = ?", b.into)!), other: personView(row("SELECT * FROM persons WHERE id = ?", b.from)!) } };
    }) },

    { method: "POST", path: `/api/v1/persons/${ID}/split`, fn: write("person.split", (req, _c, m) => {
      const b = parse(PersonSplitReq, req.body);
      if (!b) return bad("body: { name, aliases: [{ kind, alias }] }");
      const from = idOf(m);
      if (!row("SELECT id FROM persons WHERE id = ? AND status <> 'merged'", from)) return bad("没有这个人", 404);
      // splitAlias makes a new person per alias; the first makes it, the rest move to that same one
      const [first, ...rest] = b.aliases;
      const { id } = splitAlias(from, first!.kind, first!.alias);
      for (const a of rest) {
        if (!db.run("UPDATE person_aliases SET person_id = ?, src = 'owner' WHERE person_id = ? AND kind = ? AND alias = ?", id, from, a.kind, a.alias).changes)
          return bad(`这个人没有这个叫法：${a.kind}`);   // the savepoint takes the first move back too
      }
      setPerson(id, { name: b.name });
      return { status: 200, body: { person: personView(row("SELECT * FROM persons WHERE id = ?", id)!), other: personView(row("SELECT * FROM persons WHERE id = ?", from)!) } };
    }) },

    { method: "POST", path: "/api/v1/relations", fn: write("relation.add", (req, c) => {
      const b = parse(RelationReq, req.body);
      if (!b) return bad("body: { a, b, rel, evidence? }");
      // my own click is EXTRACTED (graph.ts addRelation); what the agent relays stays INFERRED
      const { id } = addRelation(b.a, b.b, b.rel, { conf: "EXTRACTED", src: who(c), evidence: b.evidence });
      return { status: 200, body: { relation: relationView(row("SELECT * FROM relations WHERE id = ?", id)!) } };
    }) },

    { method: "POST", path: `/api/v1/relations/${ID}`, fn: write("relation.act", (req, _c, m) => {
      const b = parse(RelationActReq, req.body);
      if (!b) return bad("body: { action: confirm|drop }");
      setRelation(idOf(m), b.action);
      return { status: 200, body: { relation: relationView(row("SELECT * FROM relations WHERE id = ?", idOf(m))!) } };
    }) },

    { method: "GET", path: "/api/v1/graph", fn: read((req) => {
      const q = parse(GraphQuery, req.query);
      if (!q) return bad("focus is a node id; limit a number; matters 1 or 0");
      const v = q.focus ? egoView(q.focus) : circleView(Math.min(Number(q.limit ?? 60), 200), q.matters === "1" || q.matters === "true");
      const built = Number(db.kvGet("graph.built") ?? 0);
      return { status: 200, body: { nodes: v.nodes.map((n) => nodeOut(n.id, n.label)), edges: v.edges.map(edgeOut), built_at: built || null } };
    }) },

    { method: "GET", path: "/api/v1/graph/path", fn: read((req) => {
      const q = parse(GraphPathQuery, req.query);
      if (!q) return bad("a and b are node ids");
      const p = pathBetween(q.a, q.b);
      if (!p) return { status: 200, body: { nodes: [], edges: [] } };
      const ids = [q.a, ...p.hops.map((h) => h.to)];
      return { status: 200, body: { nodes: ids.map((id) => nodeOut(id)), edges: p.hops.map((h) => edgeOut(h.edge)) } };
    }) },

    { method: "POST", path: "/api/v1/graph/rebuild", fn: write("graph.rebuild", () => {
      const r = rebuildGraph();
      return { status: 200, body: { built_at: Number(db.kvGet("graph.built") ?? Date.now()), nodes: r.nodes, edges: r.edges } };
    }) },

    { method: "GET", path: "/api/v1/imports", fn: read(() => ({ status: 200, body: { prompt: promptText(), imports: importsList().map((r) => importView(r as Row)) } })) },

    // writes nothing but a pending file (no client_op_id): the token ties the apply to exactly this preview
    { method: "POST", path: "/api/v1/imports/preview", fn: (req) => attemptAsync(async () => {
      const b = parse(ImportPreviewReq, req.body);
      if (!b) return bad("body: { origin, text }");
      const p = await previewImport(b.text, b.origin);
      const errors = p.already ? [`这份材料已经导入过了（#${p.already}）`] : [];
      const counts = { people: p.plan.people.length, matters: p.plan.matters.length, events: p.plan.events.n, open: p.plan.events.open };
      return { status: 200, body: { token: p.sha, summary: p.plan, errors, counts } };
    }) },

    // safe to run again: a second apply of the same token is refused (「已经导入过了」), not applied twice
    { method: "POST", path: "/api/v1/imports", fn: writeAsync("import.apply", async (req) => {
      const b = parse(ImportApplyReq, req.body);
      if (!b) return bad("body: { token }");
      const r = await applyImport(b.token);
      const imp = importsList().find((x) => Number(x.id) === r.id);
      return { status: 200, body: { import: importView((imp ?? { id: r.id, status: "applied" }) as Row) } };
    }) },

    { method: "POST", path: `/api/v1/imports/${ID}/undo`, fn: write("import.undo", (_q, _c, m) => {
      undoImport(idOf(m));
      const imp = importsList().find((x) => Number(x.id) === idOf(m));
      return { status: 200, body: { import: importView((imp ?? { id: idOf(m), status: "undone" }) as Row) } };
    }) },

    // ── 读: body (P6: checkup upload → confirm; a sentence; Health Connect days, only while I've switched it on) ──
    { method: "GET", path: "/api/v1/body", fn: read((req) => {
      const q = parse(BodyQuery, req.query);
      if (!q) return bad("from and to are YYYY-MM-DD; kind optional");
      return { status: 200, body: { seq: seq(), entries: bodyList(q).map(bodyView), sync: bodySync() } };
    }) },

    { method: "POST", path: "/api/v1/body", fn: write("body.note", (req) => {
      const b = parse(BodyNoteReq, req.body);
      if (!b) return bad("body: { kind: note|symptom, summary, date? }");
      return { status: 200, body: { body: bodyView(addBodyNote(b)) } };
    }) },

    // a retried chunk is a no-op past what was received (body.ts uploadChunk counts bytes on disk)
    { method: "POST", path: "/api/v1/body/uploads", fn: writeAsync("body.upload", async (req) => {
      const b = parse(BodyUploadReq, req.body);
      if (!b) return bad("body: { upload_id, name, mime, total, offset, data_b64 }");
      const r = await uploadChunk(b);
      return { status: 200, body: { received: r.received, body: r.body ? bodyView(r.body) : null } };
    }) },

    { method: "POST", path: `/api/v1/body/${ID}/confirm`, fn: writeAsync("body.confirm", async (req, _c, m) => {
      const b = parse(BodyConfirmReq, req.body);
      if (!b) return bad("body: { summary?, metrics?, date? }");
      return { status: 200, body: { body: bodyView(await confirmBody(idOf(m), b)) } };
    }) },

    { method: "DELETE", path: `/api/v1/body/${ID}`, fn: writeAsync("body.delete", async (_q, _c, m) => {
      await deleteBody(idOf(m));
      return { status: 200, body: { id: String(idOf(m)), deleted: true } };
    }) },

    { method: "PUT", path: "/api/v1/body/sync", fn: write("body.sync", (req, c) => {
      const b = parse(BodySyncReq, req.body);
      if (!b) return bad("body: { on }");
      return { status: 200, body: { sync: setBodySync(b.on, who(c)) } };
    }) },

    { method: "POST", path: "/api/v1/body/sync/days", fn: write("body.sync_days", (req) => {
      const b = parse(BodySyncDaysReq, req.body);
      if (!b) return bad("body: { days: [{ date, metrics }] }，1–31 天");
      return { status: 200, body: syncDays(b.days) };
    }) },

    // ── 读: self items, self/ pages, charts, birth info ──
    { method: "GET", path: "/api/v1/self/items", fn: read((req) => {
      const q = parse(SelfItemsQuery, req.query);
      if (!q) return bad("kind and status are text");
      return { status: 200, body: { seq: seq(), items: listSelfItems({ kind: q.kind, statuses: q.status ? q.status.split(",") : undefined }).map(selfItemView) } };
    }) },

    { method: "POST", path: "/api/v1/self/items", fn: write("self_item.create", (req, c) => {
      const b = parse(SelfItemCreateReq, req.body);
      if (!b) return bad("body: { kind: habit|rhythm, text, side? }");
      const id = createSelfItem(b, who(c));
      return { status: 200, body: { item: selfItemView(row("SELECT * FROM self_items WHERE id = ?", id)!) } };
    }) },

    { method: "PATCH", path: `/api/v1/self/items/${ID}`, fn: write("self_item.patch", (req, c, m) => {
      const b = parse(SelfItemPatchReq, req.body);
      if (!b) return bad("body: { text?, side?, note? }");
      editSelfItem(idOf(m), b, who(c));
      return { status: 200, body: { item: selfItemView(row("SELECT * FROM self_items WHERE id = ?", idOf(m))!) } };
    }) },

    { method: "POST", path: `/api/v1/self/items/${ID}/mark`, fn: write("self_item.mark", (req, c, m) => {
      const b = parse(SelfMarkReq, req.body);
      if (!b) return bad("body: { status, note? }");
      markSelfItem(idOf(m), b.status, b.note, who(c));
      return { status: 200, body: { item: selfItemView(row("SELECT * FROM self_items WHERE id = ?", idOf(m))!) } };
    }) },

    { method: "DELETE", path: `/api/v1/self/items/${ID}`, fn: write("self_item.delete", (_q, c, m) => {
      const cur = deleteSelfItem(idOf(m), { src: who(c) });
      return { status: 200, body: { item: selfItemView(cur as Row) } };
    }) },

    { method: "GET", path: "/api/v1/self/pages", fn: read(() => ({ status: 200, body: { pages: selfPages() } })) },

    { method: "GET", path: "/api/v1/self/page", fn: read((req) => {
      const q = parse(SelfPageQuery, req.query);
      if (!q) return bad("path is a page under self/");
      return { status: 200, body: selfPage(q.path) };
    }) },

    // hash-locked: a retry after a crash past the commit meets a changed hash and gets 409 with the page as it is
    { method: "PUT", path: "/api/v1/self/page", fn: writeAsync("self_page.put", async (req, c) => {
      const b = parse(SelfPagePutReq, req.body);
      if (!b) return bad("body: { path, text, hash }");
      const r = await writeSelfPage(b.path, b.text, { hash: b.hash, source: "console", actor: via(c) });
      return { status: 200, body: { page: r.page, changed: r.changed, sha: r.sha } };
    }) },

    // the versions of one page (VOICE.md's history in 自己; self/practice.md too)
    { method: "GET", path: "/api/v1/self/page/history", fn: (req) => attemptAsync(async () => {
      const q = parse(SelfPageQuery, req.query);
      if (!q) return bad("path is a page under self/, or VOICE.md");
      return { status: 200, body: await selfPageHistory(q.path) };
    }) },

    // back to a version as a new commit; running it again after a crash writes the same text, so nothing changes
    { method: "POST", path: "/api/v1/self/page/rollback", fn: writeAsync("self_page.rollback", async (req, c) => {
      const b = parse(SelfPageRollbackReq, req.body);
      if (!b) return bad("body: { path, sha }");
      const r = await rollbackSelfPage(b.path, b.sha, { source: "console", actor: via(c) });
      return { status: 200, body: { page: r.page, changed: r.changed, sha: r.sha } };
    }) },

    { method: "GET", path: "/api/v1/self/charts", fn: read(() => ({ status: 200, body: { charts: selfCharts() } })) },

    { method: "GET", path: "/api/v1/self/profile", fn: () => attemptAsync(async () => ({ status: 200, body: await profileForm() })) },

    { method: "PUT", path: "/api/v1/self/profile", fn: writeAsync("self_profile.put", async (req, c) => {
      const b = parse(FormSaveReq, req.body);
      if (!b) return bad("body: { values, hash, ack? }");
      try {
        const res = await saveProfileForm(db, { values: b.values, hash: b.hash, ack: b.ack ?? [] }, { source: "console", actor: via(c) });
        if (res.changed) void kickLens();
        return { status: 200, body: res };
      } catch (e) {
        if (e instanceof NeedAck) return { status: 409, body: { error: e.message, need_ack: e.need } };
        // stale: the hash it is at now, so the client can show what changed (ConfigRefused)
        if (e instanceof ConfigError && e.status === 409) return { status: 409, body: { error: e.message, hash: (await profileForm()).hash } };
        throw e;
      }
    }) },

    { method: "POST", path: "/api/v1/self/profile/rollback", fn: writeAsync("self_profile.rollback", async (req, c) => {
      const body = req.body as { sha?: unknown; ack?: unknown } | undefined;
      const sha = body?.sha;
      if (typeof sha !== "string") return bad("body: { sha, ack? }");
      const ack = Array.isArray(body?.ack) ? body.ack.filter((x): x is string => typeof x === "string") : [];
      try {
        const res = await rollbackProfile(db, sha, { source: "console", actor: via(c), ack });
        if (res.changed) void kickLens();
        return { status: 200, body: res };
      } catch (e) {
        if (e instanceof NeedAck) return { status: 409, body: { error: e.message, need_ack: e.need } };
        throw e;
      }
    }) },

    { method: "GET", path: "/api/v1/lenses", fn: read(() => {
      const executor = lensExecutorStatus();
      return { status: 200, body: { lenses: lensList(), ...(executor ? { executor } : {}) } };
    }) },

    // Read-only instant deterministic chart preview (writes nothing, no client_op_id; owner-only §读5.1 via /api/v1 client authz)
    { method: "POST", path: "/api/v1/lenses/preview", fn: read((req) => {
      const b = parse(LensPreviewReq, req.body);
      if (!b) return bad("body: { lens, method?, cast_method?, question?, target_date?, birth? }");
      const def = LENSES[b.lens];
      if (!def) return bad(`没有这门镜头：${b.lens}（有：${Object.keys(LENSES).join("、")}）`);
      const method = b.method ?? (b.lens === "bazi" ? "natal" : b.lens === "ziwei" ? (b.birth ? "natal" : "zhanbu") : "cast");
      const m = def.methods[method];
      if (!m) return bad(`${def.zh}没有 ${method}（有：${Object.keys(def.methods).join("、")}）`);
      if (b.cast_method !== undefined && !CAST_METHODS[b.cast_method]) {
        return bad(`不支持的起卦方式：${b.cast_method}（有：${Object.keys(CAST_METHODS).join("、")}）`);
      }

      let effectiveBirth: Birth | null = null;
      if (b.birth !== undefined) {
        const cand: Record<string, unknown> = { ...b.birth };
        if (typeof cand.place === "string" && cand.longitude === undefined) {
          const city = resolveCity(cand.place);
          if (city) {
            cand.longitude = city.lon;
            if (cand.timezone === undefined && city.tz !== undefined) cand.timezone = city.tz;
          }
        }
        if (typeof cand.shichen === "string") {
          if (cand.shichen.trim() === "") delete cand.shichen;
          else {
            const sc = resolveShichen(cand.shichen);
            if (sc) cand.shichen = sc.id;
          }
        }
        const issues = birthIssues(cand);
        if (m.birth && issues.length > 0) return bad(issues.map((i) => i.message).join("；"));
        effectiveBirth = issues.length === 0 ? (cand as unknown as Birth) : null;
      } else {
        const saved = selfLensConf().birth;
        if (m.birth && !birthReady(saved)) return bad("出生信息还没填全，请先在出生信息页填写日期、时间、性别和出生地");
        effectiveBirth = birthReady(saved) ? saved : null;
      }

      const computed = computeLensChart({
        lens: b.lens,
        method,
        birth: effectiveBirth,
        question: b.question,
        castMethod: b.cast_method,
        targetDate: b.target_date,
      });
      const interp = interpretChart(computed.chartData, { method, question: b.question });
      const summary = (() => {
        const d: ChartData = computed.chartData;
        const tip = interp.notice[0] ?? "";
        if (d.kind === "bazi") {
          return `四柱 ${d.pillars.map((p) => `${p.stem}${p.branch}`).join(" ")} · 日主${d.dayMaster.stem}${d.dayMaster.element}（${d.dayMaster.strength}）${tip ? `。${tip}` : ""}`;
        }
        if (d.kind === "ziwei") {
          return `${d.bureau} · 命宫${d.mingBranch} / 身宫${d.shenBranch}${tip ? `。${tip}` : ""}`;
        }
        return `${d.primary.name}${d.transformed ? ` 之 ${d.transformed.name}` : "（静卦）"}：${d.primary.plainSummary}`;
      })();
      return { status: 200, body: { lens: b.lens, method, chart_data: computed.chartData, chart_text: computed.text, summary } };
    }) },

    { method: "GET", path: "/api/v1/lenses/cities", fn: read((req) => {
      const q = parse(CitiesQuery, req.query);
      if (!q) return bad("q is text; limit is a positive integer");
      const limit = q.limit ? Math.min(Math.max(Number(q.limit), 1), 300) : 30;
      return { status: 200, body: { cities: searchCities(q.q ?? "", limit), shichen: [...SHICHEN_OPTIONS] } };
    }) },

    // First-Impression Mirror (初识镜像): owner-only §读5.1
    { method: "GET", path: "/api/v1/lenses/mirror", fn: read(() => {
      const voiceFile = join(home().agentHome, "VOICE.md");
      const voiceText = existsSync(voiceFile) ? readFileSync(voiceFile, "utf8") : "";
      const voiceEdited = Boolean(row("SELECT 1 FROM config_changes WHERE file = 'VOICE.md' LIMIT 1"));
      const voiceReady = voiceText.trim().length > 0 && (!voiceText.includes("还没和他一起定过") || voiceEdited);
      const { birth } = selfLensConf();
      if (!birthReady(birth)) {
        return {
          status: 200,
          body: {
            birth_ready: false,
            hypotheses: [],
            intro: "填写出生信息后，即可对照八字与紫微生成三段初识镜像，供你结合真实生活感受。",
            voice_ready: voiceReady,
          },
        };
      }
      const now = new Date();
      const baziOut = buildBaziChart(birth, { targetDate: now });
      const ziweiOut = buildZiweiChart(birth, { mode: "natal", targetDate: now });
      const rawHypotheses = buildFirstImpressionMirror(baziOut.chartData, ziweiOut.chartData, now);

      const feedbackRows = rows("SELECT id, status, evidence_json, note FROM self_items WHERE evidence_json LIKE '%\"mirror:%' ORDER BY updated_at DESC, id DESC");
      const fbById = new Map<string, { feedback: string; owner_note?: string }>();
      for (const r of feedbackRows) {
        let ev: string[] = [];
        try {
          const parsed = JSON.parse(String(r.evidence_json ?? "[]"));
          if (Array.isArray(parsed)) ev = parsed.map(String);
        } catch { continue; }
        const hTag = ev.find((t) => t.startsWith("mirror:") && !t.startsWith("mirror_feeling:"));
        if (!hTag) continue;
        const hid = hTag.slice("mirror:".length);
        if (fbById.has(hid)) continue;
        const fTag = ev.find((t) => t.startsWith("mirror_feeling:"));
        const fb = fTag ? fTag.slice("mirror_feeling:".length) : (String(r.status) === "endorsed" ? "resonant" : "not_quite");
        const noteStr = typeof r.note === "string" && r.note.trim() ? r.note.trim() : undefined;
        fbById.set(hid, { feedback: fb, ...(noteStr ? { owner_note: noteStr } : {}) });
      }

      const hypotheses: MirrorHypothesis[] = rawHypotheses.map((h) => {
        const fb = fbById.get(h.id);
        return fb ? { ...h, feedback: fb.feedback, ...(fb.owner_note ? { owner_note: fb.owner_note } : {}) } : h;
      });
      const feedbackList: MirrorFeedbackInput[] = [...fbById.entries()].map(([hid, fb]) => ({
        hypothesis_id: hid,
        feeling: fb.feedback,
        ...(fb.owner_note ? { owner_note: fb.owner_note } : {}),
      }));
      const guidance = buildMirrorGuidance(baziOut.chartData, ziweiOut.chartData, hypotheses, feedbackList, now);
      const latestNatal = row("SELECT id FROM readings WHERE lens IN ('bazi','ziwei') AND method = 'natal' AND status = 'done' ORDER BY id DESC LIMIT 1");
      return {
        status: 200,
        body: {
          birth_ready: true,
          bazi: baziOut.chartData,
          ziwei: ziweiOut.chartData,
          hypotheses,
          intro: "以下是根据你的出生信息，用八字与紫微合看生成的三段初识观察。只当一面镜子，贴或不贴都由你自己说了算。",
          ...(latestNatal ? { reading_id: String(latestNatal.id) } : {}),
          voice_ready: voiceReady,
          voice_suggestion: guidance.voice_suggestion,
          practice_suggestion: guidance.practice_suggestion,
        },
      };
    }) },

    // First-Impression Mirror feedback: confirmed write, owner-only §读5.1
    { method: "POST", path: "/api/v1/lenses/mirror/feedback", fn: write("lens.mirror_feedback", (req, c) => {
      const b = parse(MirrorFeedbackReq, req.body);
      if (!b || !b.hypothesis_id.trim() || !b.hypothesis_text.trim()) {
        return bad("body: { hypothesis_id, hypothesis_text, feeling: resonant|not_quite, note?, reading_id?, seed_self? }");
      }
      const hid = b.hypothesis_id.trim().slice(0, 80);
      const htext = b.hypothesis_text.trim().slice(0, 500);
      const noteClean = b.note?.trim() ? b.note.trim().slice(0, 300) : undefined;
      const actor = who(c);

      let revisitId: number | undefined;
      if (b.reading_id !== undefined && b.reading_id.trim() !== "") {
        if (!/^\d{1,15}$/.test(b.reading_id.trim())) return bad("reading_id 要是正整数");
        const rid = Number(b.reading_id.trim());
        const rvText = noteClean
          ? `[初识镜像 ${hid}] ${noteClean}`
          : `[初识镜像 ${hid}] ${b.feeling === "resonant" ? "说中了" : "不太像"}`;
        revisitId = revisitReading(rid, {
          text: rvText,
          feeling: b.feeling === "resonant" ? "resonant" : "not_yet",
          src: actor,
        });
      }

      let selfItemId: number | undefined;
      if (b.seed_self !== false) {
        const now = Date.now();
        const status = b.feeling === "resonant" ? "endorsed" : "candidate";
        const note = noteClean ?? (b.feeling === "resonant" ? "初识镜像：说中了" : "初识镜像：不太像");
        const mirrorTag = `mirror:${hid}`;
        const existingRows = rows("SELECT id, evidence_json FROM self_items WHERE evidence_json LIKE ? ORDER BY id DESC", `%${mirrorTag}%`);
        const existing = existingRows.find((r) => {
          try {
            const arr = JSON.parse(String(r.evidence_json ?? "[]"));
            return Array.isArray(arr) && arr.map(String).includes(mirrorTag);
          } catch { return false; }
        });
        const baseEvidence = [
          mirrorTag,
          `mirror_feeling:${b.feeling}`,
          `said:${actor}`,
          ...(b.reading_id?.trim() ? [`reading:${b.reading_id.trim()}`] : []),
        ];
        if (existing) {
          let prevEv: string[] = [];
          try {
            const arr = JSON.parse(String(existing.evidence_json ?? "[]"));
            if (Array.isArray(arr)) prevEv = arr.map(String).filter((t) => !t.startsWith("mirror_feeling:"));
          } catch { prevEv = []; }
          const mergedEv = [...new Set([...prevEv, ...baseEvidence])];
          selfItemId = Number(existing.id);
          db.run(
            "UPDATE self_items SET text=?, side='nourish', status=?, evidence_json=?, owner_said=1, last_seen=?, updated_at=?, note=? WHERE id=?",
            htext, status, JSON.stringify(mergedEv), now, now, note, selfItemId,
          );
          db.emit("self_item", selfItemId);
        } else {
          selfItemId = Number(db.run(
            "INSERT INTO self_items(kind, side, text, status, evidence_json, owner_said, first_seen, last_seen, updated_at, note) VALUES('rhythm', 'nourish', ?, ?, ?, 1, ?, ?, ?, ?)",
            htext, status, JSON.stringify(baseEvidence), now, now, now, note,
          ).lastInsertRowid);
          db.emit("self_item", selfItemId);
        }
        renderSelf();
      }

      return {
        status: 200,
        body: {
          ok: true,
          ...(selfItemId !== undefined ? { self_item_id: String(selfItemId) } : {}),
          ...(revisitId !== undefined ? { revisit_id: String(revisitId) } : {}),
        },
      };
    }) },

    // ── 参: readings, crosschecks, disagreements ──
    { method: "GET", path: "/api/v1/readings", fn: read((req) => {
      const q = parse(ReadingsQuery, req.query);
      if (!q) return bad("lens, horizon, matter_id, before (a cursor from next_before)");
      const w: string[] = [], a: (string | number)[] = [];
      if (q.lens) { w.push("lens = ?"); a.push(q.lens); }
      if (q.horizon) { w.push("horizon = ?"); a.push(q.horizon); }
      if (q.matter_id) { w.push("matter_id = ?"); a.push(Number(q.matter_id)); }
      if (q.before) { w.push("id < ?"); a.push(Number(q.before)); }
      const LIMIT = 100;
      const got = rows(`SELECT * FROM readings ${w.length ? `WHERE ${w.join(" AND ")}` : ""} ORDER BY id DESC LIMIT ?`, ...a, LIMIT);
      return { status: 200, body: { seq: seq(), readings: got.map((r) => readingView(db, blobs, r)), next_before: got.length === LIMIT ? String(got.at(-1)!.id) : null } };
    }) },

    { method: "GET", path: `/api/v1/readings/${ID}`, fn: read((_q, _c, m) => {
      const r = row("SELECT * FROM readings WHERE id = ?", idOf(m));
      return r ? { status: 200, body: { seq: seq(), reading: readingView(db, blobs, r) } } : bad("没有这条解读", 404);
    }) },

    { method: "POST", path: "/api/v1/readings", fn: write("reading.ask", (req) => {
      const b = parse(ReadingAskReq, req.body);
      if (!b) return bad("body: { lens, question, horizon?, matter_id?, method?, cast_method?, mode?, revisit_at?, changed_because? }");
      const mode = b.mode === undefined ? "auto" : (b.mode === "auto" || b.mode === "llm" || b.mode === "instant" ? b.mode : undefined);
      if (!mode) return bad("mode 只能是 auto、llm 或 instant");
      const id = requestReading({
        lens: b.lens,
        method: b.method,
        question: b.question,
        horizon: b.horizon,
        matterId: b.matter_id,
        castMethod: b.cast_method,
        mode,
        revisitAt: b.revisit_at,
        changedBecause: b.changed_because,
        requestedBy: "owner",
        originLane: "console:main",
      });
      return { status: 200, body: { seq: seq(), reading: readingView(db, blobs, row("SELECT * FROM readings WHERE id = ?", id)!) } };
    }) },

    { method: "POST", path: `/api/v1/readings/${ID}/revisits`, fn: write("reading.revisit", (req, c, m) => {
      const b = parse(RevisitReq, req.body);
      if (!b) return bad("body: { claim_idx?, text, feeling? }");
      revisitReading(idOf(m), { claimIdx: b.claim_idx, text: b.text, feeling: b.feeling, src: who(c) });
      return { status: 200, body: { seq: seq(), reading: readingView(db, blobs, row("SELECT * FROM readings WHERE id = ?", idOf(m))!) } };
    }) },

    { method: "GET", path: "/api/v1/crosschecks", fn: read((req) => {
      const q = parse(CrosschecksQuery, req.query);
      if (!q) return bad("kind, matter_id, before (a cursor from next_before)");
      const LIMIT = 50;
      const got = crosschecksList({ kind: q.kind, matterId: q.matter_id ? Number(q.matter_id) : undefined, before: q.before ? Number(q.before) : undefined, limit: LIMIT });
      return { status: 200, body: { seq: seq(), crosschecks: got.map(crosscheckView), next_before: got.length === LIMIT ? String(got.at(-1)!.id) : null } };
    }) },

    { method: "POST", path: "/api/v1/crosschecks", fn: write("crosscheck.create", (req) => {
      const b = parse(CrosscheckCreateReq, req.body);
      if (!b) return bad("body: { question, facts_summary, kind?, matter_id?, reading_id?, lens_summary?, agreements?, divergences?, blind_spots?, suggestion? }");
      let matterId: number | null = null;
      if (b.matter_id !== undefined && b.matter_id.trim() !== "") {
        if (!/^\d{1,15}$/.test(b.matter_id.trim())) return bad("matter_id 要是正整数");
        matterId = Number(b.matter_id.trim());
      }
      let readingId: number | null = null;
      if (b.reading_id !== undefined && b.reading_id.trim() !== "") {
        if (!/^\d{1,15}$/.test(b.reading_id.trim())) return bad("reading_id 要是正整数");
        readingId = Number(b.reading_id.trim());
      }
      const id = createSideBySideCrosscheck({
        kind: b.kind,
        question: b.question,
        matterId,
        readingId,
        factsSummary: b.facts_summary,
        lensSummary: b.lens_summary,
        agreements: b.agreements,
        divergences: b.divergences,
        blindSpots: b.blind_spots,
        suggestion: b.suggestion,
      });
      return { status: 200, body: { seq: seq(), crosscheck: crosscheckView(row("SELECT * FROM crosschecks WHERE id = ?", id)!) } };
    }) },

    { method: "GET", path: `/api/v1/crosschecks/${ID}`, fn: read((_q, _c, m) => {
      const r = row("SELECT * FROM crosschecks WHERE id = ?", idOf(m));
      return r ? { status: 200, body: { seq: seq(), crosscheck: crosscheckView(r) } } : bad("没有这次互参", 404);
    }) },

    { method: "POST", path: `/api/v1/crosschecks/${ID}/revisit`, fn: write("crosscheck.revisit", (req, _c, m) => {
      const b = parse(CrosscheckRevisitReq, req.body);
      if (!b) return bad("body: { feeling, text? }");
      return { status: 200, body: { seq: seq(), crosscheck: crosscheckView(revisitCrosscheck(idOf(m), b)) } };
    }) },

    { method: "GET", path: "/api/v1/disagreements", fn: read(() => {
      const x = disagreements();
      return { status: 200, body: {
        seq: seq(),
        self_items: x.self_items.map(selfItemView),
        held: x.held.map((r) => proposalView(blobs, r)),
        disputes: x.disputes.map((r) => { const v = crosscheckView(r); return { crosscheck_id: v.id, ts: v.ts, question: v.question, disputes: v.disputes }; }),
      } };
    }) },

    // ── 觉: outlooks, reviews ──
    { method: "GET", path: "/api/v1/outlooks", fn: read((req) => {
      const q = parse(OutlooksQuery, req.query);
      if (!q) return bad("horizon and period are text");
      let got: Row[];
      if (q.horizon || q.period) {
        const w: string[] = [], a: string[] = [];
        if (q.horizon) { w.push("horizon = ?"); a.push(q.horizon); }
        if (q.period) { w.push("period = ?"); a.push(q.period); }
        got = rows(`SELECT * FROM outlooks WHERE ${w.join(" AND ")} ORDER BY id DESC LIMIT 200`, ...a);
      } else {
        got = rows("SELECT * FROM outlooks WHERE (horizon = 'day' AND period = ?) OR (horizon = 'week' AND period = ?) OR (horizon = 'month' AND period = ?) ORDER BY id",
          periodFor("day"), periodFor("week"), periodFor("month"));
      }
      return { status: 200, body: { seq: seq(), outlooks: got.map((r) => outlookView(db, r)) } };
    }) },

    { method: "POST", path: `/api/v1/outlooks/${ID}/revisits`, fn: write("outlook.revisit", (req, c, m) => {
      const b = parse(RevisitReq, req.body);
      if (!b) return bad("body: { text, feeling? }");
      if (!row("SELECT id FROM outlooks WHERE id = ?", idOf(m))) return bad("没有这条前瞻", 404);
      revisitOutlook(idOf(m), { text: b.text, feeling: b.feeling, src: who(c) });
      return { status: 200, body: { seq: seq(), outlook: outlookView(db, row("SELECT * FROM outlooks WHERE id = ?", idOf(m))!) } };
    }) },

    { method: "GET", path: "/api/v1/reviews", fn: read((req) => {
      const q = parse(ReviewsQuery, req.query);
      if (!q) return bad("kind, before (a cursor from next_before)");
      const w: string[] = [], a: (string | number)[] = [];
      if (q.kind) { w.push("kind = ?"); a.push(q.kind); }
      if (q.before) { w.push("id < ?"); a.push(Number(q.before)); }
      const LIMIT = 50;
      const got = rows(`SELECT * FROM reviews ${w.length ? `WHERE ${w.join(" AND ")}` : ""} ORDER BY id DESC LIMIT ?`, ...a, LIMIT);
      return { status: 200, body: { seq: seq(), reviews: got.map(reviewView), open: openReviews(), next_before: got.length === LIMIT ? String(got.at(-1)!.id) : null } };
    }) },

    { method: "GET", path: `/api/v1/reviews/${ID}`, fn: read((_q, _c, m) => {
      const r = row("SELECT * FROM reviews WHERE id = ?", idOf(m));
      if (!r) return bad("没有这次复盘", 404);
      // what went with it: crosschecks that cite it, the outlooks of the same period (or matter)
      const cc = rows("SELECT * FROM crosschecks WHERE sources_json LIKE ? ORDER BY id", `%"review:${r.id}"%`);
      const ol = r.kind === "matter" && r.matter_id != null
        ? rows("SELECT * FROM outlooks WHERE matter_id = ? ORDER BY id", Number(r.matter_id))
        : rows("SELECT * FROM outlooks WHERE horizon = ? AND period = ? ORDER BY id", String(r.kind), String(r.period));
      return { status: 200, body: { seq: seq(), review: reviewView(r), crosschecks: cc.map(crosscheckView), outlooks: ol.map((x) => outlookView(db, x)) } };
    }) },

    // ── suggestions and dismissals ──
    { method: "GET", path: "/api/v1/suggestions", fn: read((req) => {
      const q = parse(SuggestionsQuery, req.query);
      if (!q) return bad("status is text");
      return { status: 200, body: { seq: seq(), suggestions: suggestionsList(q.status ?? "new").map(suggestionView) } };
    }) },

    { method: "POST", path: `/api/v1/suggestions/${ID}/act`, fn: write("suggestion.act", (req, c, m) => {
      const b = parse(SuggestionActReq, req.body);
      if (!b) return bad("body: { thread_id?, text? }");
      const r = actOnSuggestion(idOf(m), { threadId: b.thread_id, text: b.text, deviceId: c.device_id });
      return { status: 200, body: { suggestion: suggestionView(r.row), input_id: r.inputId == null ? null : String(r.inputId) } };
    }) },

    { method: "GET", path: "/api/v1/dismissals", fn: read((req) => {
      const q = parse(DismissalsQuery, req.query);
      if (!q) return bad("kind and status are text");
      return { status: 200, body: { dismissals: dismissalsList(q).map(dismissalView) } };
    }) },

    { method: "POST", path: "/api/v1/dismissals", fn: write("dismissal.add", (req, c) => {
      const b = parse(DismissReq, req.body);
      if (!b) return bad("body: { ref, reason? }");
      return { status: 200, body: { dismissal: dismissalView(dismiss(b.ref, { reason: b.reason, src: who(c) })) } };
    }) },

    { method: "POST", path: `/api/v1/dismissals/${ID}/lift`, fn: write("dismissal.lift", (_q, c, m) => (
      { status: 200, body: { dismissal: dismissalView(liftDismissal(idOf(m), who(c))) } }
    )) },
  ];
}
