// The /api/v1 dispatcher (03 「api」): one entry, `dispatch(req, caller)`. The link (W2a) calls it for every `req`
// frame from an authenticated connection, the admin socket for the CLI, tests in-process. Order:
//   1. authorize(caller, req) — the ONE authorization call; node → 403 for all of /api/v1 (authz.ts)
//   2. route → validate query/body with protocol/api's schemas (400) → view functions → body
// Reads are here; the write routes (W3a) are writes.ts, each inside its client_ops transaction (ops.ts). The CLI's
// device writes come the same way (hub-admin.sock → dispatch), with a client_op_id of its own.
// /node/v1 (W4): after the same authorize() (only role `node` gets there), to `node` (tasks/node-api.ts).
// Responses carry untrusted text as data (JSON strings); nothing is pre-rendered.
import { closeSync, existsSync, openSync, readSync, statSync } from "node:fs";
import { join } from "node:path";
import type { z } from "zod";
import type { Req } from "../../../protocol/frames.ts";
import { PROTOCOL } from "../../../protocol/version.ts";
import type { MetaRes } from "../../../protocol/api/meta.ts";
import type { StatusRes } from "../../../protocol/api/status.ts";
import { BootstrapReq, StreamItemReq, StreamReq, type BootstrapRes } from "../../../protocol/api/stream.ts";
import {
  ApprovalsDeliveryQuery, ApprovalsQuery, BLOB_CHUNK, BlobQuery, DevicesQuery, ThreadItemsQuery, ThreadsQuery,
  type ApprovalsDeliveryRes, type ApprovalsRes, type BlobRes, type DevicesRes, type ThreadItemsRes, type ThreadsRes,
} from "../../../protocol/api/read.ts";
import { deliverySummary } from "../approvals.ts";
import { TasksQuery, type NodesRes, type TaskRes, type TasksRes } from "../../../protocol/api/tasks.ts";
import { TracesQuery, type TraceDetailRes, type TracesRes } from "../../../protocol/api/traces.ts";
import type { Db, Row } from "../db/db.ts";
import { getTraceTimeline, listTraceGroups } from "../audit/traces.ts";
import type { NodePeer } from "../link/session.ts";
import { log } from "../log.ts";
import { authorize, type Authorize, type Caller } from "./authz.ts";
import { Pump, type Conn, type PumpOpts } from "./pump.ts";
import { writeRoutes, type DeviceWrites, type Runs } from "./writes.ts";
import { taskWriteRoutes, type TaskWrites } from "./task-writes.ts";
import type { Out } from "./ops.ts";
import { approvalView, deviceView, easeView, headSeq, nodeView, projectView, readView, runView, taskView, threadView, timeline, worktreeView } from "./views.ts";
import { pushRoutes } from "./push-routes.ts";
import { itselfStatusRoutes, type StatusDeps } from "./itself-status.ts";
import { itselfWriteRoutes, type ItselfWriteDeps } from "./itself-writes.ts";
import { ledgerRoutes } from "./ledger-routes.ts";
import { matterTimelineRoutes } from "./matter-timeline.ts";
import { localImageRoutes, type LocalImageHomeDeps } from "./local-image.ts";
import { localFileRoutes } from "./local-file.ts";
import { roomRoutes } from "./room-routes.ts";
import { artifactRoutes } from "./artifact-routes.ts";
import { searchRoutes } from "./search-routes.ts";
import { workspaceFileRoutes, type WorkspaceRootSpec } from "./workspace-files.ts";
import { diagnosticsRoutes, type ContextRuns } from "./diagnostics-routes.ts";
import { kbGovernanceRoutes } from "./kb-governance.ts";
import { projectRoutes } from "./project-routes.ts";
import { kbDocsRoutes, type KbDocsOps } from "./kb-docs.ts";
import { wikiRoutes, type WikiRouteOps } from "./wiki-routes.ts";
import type { LocalNodeCaller } from "../kb/local-transport.ts";
import type { TierCall } from "../triage/complete.ts";
import { ArtifactService } from "../artifacts/service.ts";
import type { DiagnosticsRuntime } from "../diagnostics/index.ts";
import { RoomService } from "../rooms/service.ts";
import type { McpTestEntry, McpTestOpts, McpTestResult } from "../runner/mcp-test.ts";
import type { KbNodeTransport } from "../tools/registry.ts";
import { Push } from "../push/queue.ts";

export type { Caller, Conn, Out, WorkspaceRootSpec };
/**
 * A caller on a connection that can carry a stream (the link); the admin socket and tests may leave `conn` out.
 * `peer`: a node's connection, for the hub's requests back down (only role `node` has one).
 */
export interface DispatchCaller extends Caller { conn?: Conn; peer?: NodePeer }
/** Node → hub routes (tasks/node-api.ts). The caller is a `node`: authorize() already said so. */
export type NodeRoutes = (req: Req, caller: DispatchCaller) => Promise<Out>;

export interface ApiRuns extends Runs, ContextRuns {}

export interface ApiDeps {
  db: Db;
  blobs: string;
  home?: LocalImageHomeDeps;
  hubSha: () => string;
  status?: () => StatusRes;
  pump?: PumpOpts;
  /** default: link/roles.ts (main.ts passes it explicitly) */
  authorize?: Authorize;
  /** the dispatcher (queue position, stop, contextUsage, compactLane); missing: stop says stopped:false */
  runs?: ApiRuns;
  /** the link's invites and removal; missing: those routes 404 */
  devices?: DeviceWrites;
  redraftTriage?: (approvalId: number) => void;
  /** /node/v1 (W4); without it every /node/v1 path is 404 */
  node?: NodeRoutes;
  /** the task engine's writes (W4a); missing: the task write routes 404 */
  tasks?: TaskWrites;
  /** push (W3b): presence, reads, FCM token, 省心; missing: one is made here and never started (tests) */
  push?: Push;
  /** 它自己 (W5b): status reads always; the writes only when `writes` says where secrets.env and agent-home are */
  itself?: { status?: Omit<StatusDeps, "db" | "blobs">; writes?: Omit<ItselfWriteDeps, "db" | "blobs"> };
  /** the KB node (#107 matter timeline & v0.27 KB governance); missing: local/offline fallback only */
  kbNodes?: KbNodeTransport;
  /** KB 1.0 Wave 1-C: live local-node RPC caller (backed by NodeLink live socket; 503 local_node_offline if down) */
  callLocalNode?: LocalNodeCaller;
  /** KB 1.0 Wave 1-C: optional test overrides for kb-docs routes */
  kbDocsOps?: KbDocsOps;
  /** KB 1.0 Wave 2-A/2-B: LLM caller for manual `POST /api/v1/wiki/compile` */
  wikiComplete?: TierCall;
  /** KB 1.0 Wave 2-A/2-B: optional test overrides for wiki routes */
  wikiOps?: WikiRouteOps;
  /** v0.27: Multi-Agent War Rooms service; missing: a DB-backed default RoomService is created */
  rooms?: RoomService;
  /** v0.27: In-App HTML Artifacts & Widgets service; missing: a DB+blobs default ArtifactService is created */
  artifacts?: ArtifactService;
  /** v0.27: Diagnostics runtime (logs.sqlite store + pulse + bundle export) */
  diagnostics?: DiagnosticsRuntime;
  /** v0.27: Read-only workspace file browser roots (defaults to agentHome when `home` is provided) */
  workspaceRoots?: () => readonly WorkspaceRootSpec[];
  /** v0.27: Hub start timestamp & version string for diagnostics overview */
  startedAt?: number;
  version?: string;
  /** v0.27: Optional override for POST /api/v1/mcp/test (for unit tests) */
  mcpTester?: (entry: McpTestEntry, opts?: McpTestOpts) => Promise<McpTestResult>;
  /** low-frequency route hit telemetry (ARCH-05); flushed to kv on interval, threshold, or stop() */
  routeHits?: { flushEveryMs?: number; flushThreshold?: number };
}

export const ROUTE_HITS_KV_KEY = "api.route_hits";
export interface RouteHitsSnapshot {
  version: 1;
  updated_at: number;
  hits: Record<string, number>;
}

const ROUTE_HITS_FLUSH_MS = 60_000;
const ROUTE_HITS_FLUSH_THRESHOLD = 100;
const ROUTE_HITS_MAX_KEYS = 512;

/** Normalize a registered regex route pattern into a static template without dynamic values or query strings. */
export function normalizeRouteTemplate(raw: string): string {
  const pathOnly = raw.split("?", 1)[0] ?? raw;
  return pathOnly
    .replace(/\(t\\d\{[^}]+\}\)/g, ":taskId")
    .replace(/\(\\d\{[^}]+\}\)/g, ":id")
    .replace(/\(\[0-9a-f\]\{[^}]+\}\)/g, ":sha")
    .replace(/\(\[a-z\]\[a-z0-9_-\]\{[^}]+\}\\\.yaml\)/g, ":file")
    .replace(/\(\[a-z\]\{[^}]+\}\)/g, ":tier")
    .replace(/\(\[A-Za-z0-9_:\-]+\{[^}]+\}\)/g, ":id")
    .replace(/\(\[A-Za-z0-9_\-]+\{[^}]+\}\)/g, ":id")
    .replace(/\(\[A-Za-z0-9_]+\{[^}]+\}\)/g, ":id")
    .replace(/\(\[\^\/\]\{[^}]+\}\)/g, ":id")
    .replace(/\([^)]+\)/g, ":param");
}

const TIMELINE_BOOT = 20, PAGE = 50, PAGE_MAX = 200, LIST_MAX = 200;
const ENDED_TASK = "('done','failed','cancelled')";
const TASK_STATUSES = ["queued", "running", "waiting", "waiting_node", "interrupted", "done", "failed", "cancelled"];

const bad = (error: string, status = 400): Out => ({ status, body: { error } });
function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

type Handler = (req: Req, caller: DispatchCaller, m: RegExpExecArray) => Out | Promise<Out>;

export class Api {
  readonly db: Db; readonly blobs: string; readonly pump: Pump; readonly push: Push;
  readonly rooms: RoomService; readonly artifacts: ArtifactService;
  readonly #d: ApiDeps;
  readonly #authorize: Authorize;
  readonly #routes: { method: Req["method"]; key: string; re: RegExp; fn: Handler }[];
  readonly #hitBuffer = new Map<string, number>();
  readonly #hitFlushMs: number;
  readonly #hitThreshold: number;
  #hitPending = 0;
  #hitFlushQueued = false;
  #hitTimer: ReturnType<typeof setInterval> | null = null;

  constructor(d: ApiDeps) {
    this.#d = d; this.db = d.db; this.blobs = d.blobs;
    this.#authorize = d.authorize ?? authorize;
    this.#hitFlushMs = d.routeHits?.flushEveryMs ?? ROUTE_HITS_FLUSH_MS;
    this.#hitThreshold = Math.max(1, d.routeHits?.flushThreshold ?? ROUTE_HITS_FLUSH_THRESHOLD);
    this.pump = new Pump(d.db, d.blobs, d.pump);
    this.push = d.push ?? new Push({ db: d.db });
    this.rooms = d.rooms ?? new RoomService({ db: d.db });
    this.artifacts = d.artifacts ?? new ArtifactService({ db: d.db, blobs: d.blobs });
    const defaultWorkspaceRoots = (): readonly WorkspaceRootSpec[] =>
      d.home?.agentHome ? [{ id: "agent-home", label: "Agent Home", path: d.home.agentHome }] : [];
    const r = (method: Req["method"], path: string, fn: Handler) => ({
      method,
      key: `${method} ${normalizeRouteTemplate(path)}`,
      re: new RegExp(`^${path}$`),
      fn,
    });
    this.#routes = [
      r("GET", "/api/v1/meta", () => ({ status: 200, body: this.meta() })),
      r("GET", "/api/v1/status", () => (d.status ? { status: 200, body: d.status() } : bad("no status here", 404))),
      r("POST", "/api/v1/bootstrap", (q) => (parse(BootstrapReq, q.body) ? { status: 200, body: this.bootstrap() } : bad("bad body"))),
      r("POST", "/api/v1/stream", (q, c) => this.#stream(q, c)),
      r("POST", "/api/v1/stream/expand", (q, c) => this.#streamItem(q, c, "expand")),
      r("POST", "/api/v1/stream/collapse", (q, c) => this.#streamItem(q, c, "collapse")),
      r("GET", "/api/v1/threads", (q) => this.#threads(q)),
      r("GET", "/api/v1/threads/([^/]{1,80})/items", (q, _c, m) => this.#threadItems(q, m[1]!)),
      r("GET", "/api/v1/approvals", (q) => this.#approvals(q)),
      r("GET", "/api/v1/approvals/delivery", (q) => this.#approvalsDelivery(q)),
      r("GET", "/api/v1/devices", (q) => this.#devices(q)),
      r("GET", "/api/v1/blobs/([^/]{1,80})", (q, _c, m) => this.#blob(q, m[1]!)),
      ...localImageRoutes({ db: d.db, blobs: d.blobs, home: d.home, strictDevices: Boolean(d.devices) }).map((w) => r(w.method, w.path, w.fn)),
      ...localFileRoutes({ db: d.db, blobs: d.blobs, home: d.home, strictDevices: Boolean(d.devices) }).map((w) => r(w.method, w.path, w.fn)),
      ...writeRoutes({ db: d.db, blobs: d.blobs, runs: d.runs, devices: d.devices, redraftTriage: d.redraftTriage }).map((w) => r(w.method, w.path, w.fn)),
      ...(d.tasks ? taskWriteRoutes({ db: d.db, blobs: d.blobs, engine: d.tasks, agentHome: d.home?.agentHome }) : []).map((w) => r(w.method, w.path, w.fn)),
      r("GET", "/api/v1/tasks", (q) => this.#tasks(q)),
      r("GET", "/api/v1/tasks/(t\\d{1,15})", (_q, _c, m) => this.#task(m[1]!)),
      r("GET", "/api/v1/nodes", () => this.#nodes()),
      ...pushRoutes(d.db, this.push).map((w) => r(w.method, w.path, w.fn)),
      ...itselfStatusRoutes({ db: d.db, blobs: d.blobs, kbNodes: d.kbNodes, ...d.itself?.status }).map((w) => r(w.method, w.path, w.fn)),
      ...(d.itself?.writes ? itselfWriteRoutes({ db: d.db, blobs: d.blobs, ...d.itself.writes }) : []).map((w) => r(w.method, w.path, w.fn)),
      // 读参觉改 (W5a)
      ...ledgerRoutes({ db: d.db, blobs: d.blobs }).map((w) => r(w.method, w.path, w.fn)),
      // 单事全貌 (#107): matter ↔ KB entity bindings, one timeline per matter / project
      ...matterTimelineRoutes({ db: d.db, kbNodes: d.kbNodes }).map((w) => r(w.method, w.path, w.fn)),
      // v0.27: Multi-Agent War Rooms, HTML Artifacts/Widgets, Global Search, Workspace Files, Diagnostics, MCP Test, Compaction, KB Governance
      ...roomRoutes({ db: d.db, rooms: this.rooms }).map((w) => r(w.method, w.path, w.fn)),
      ...artifactRoutes({ db: d.db, artifacts: this.artifacts }).map((w) => r(w.method, w.path, w.fn)),
      ...searchRoutes({ db: d.db, agentHome: () => d.home?.agentHome ?? d.itself?.status?.memoryDir?.(), kbNodes: d.kbNodes }).map((w) => r(w.method, w.path, w.fn)),
      ...workspaceFileRoutes({ roots: d.workspaceRoots ?? defaultWorkspaceRoots }).map((w) => r(w.method, w.path, w.fn)),
      ...diagnosticsRoutes({
        db: d.db,
        blobs: d.blobs,
        home: d.home,
        diagnostics: d.diagnostics,
        runs: d.runs,
        startedAt: d.startedAt,
        version: d.version,
        mcpTester: d.mcpTester,
      }).map((w) => r(w.method, w.path, w.fn)),
      ...kbGovernanceRoutes({ db: d.db, kbNodes: d.kbNodes }).map((w) => r(w.method, w.path, w.fn)),
      // PD-08 M1 (#307): Lightweight Project containers
      ...projectRoutes({ db: d.db }).map((w) => r(w.method, w.path, w.fn)),
      // KB 1.0 Wave 1-C: pure-additive KB docs, detail, doc-meta & Vault original streaming
      ...kbDocsRoutes({
        db: d.db,
        kbNodes: d.kbNodes,
        callLocalNode: d.callLocalNode,
        agentHome: () => d.home?.agentHome ?? d.itself?.status?.memoryDir?.(),
        kbOps: d.kbDocsOps,
      }).map((w) => r(w.method, w.path, w.fn)),
      // KB 1.0 Wave 2-A/2-B: Layer 1 Entity Wiki list, inspect, Zone A curate & compile
      ...wikiRoutes({
        db: d.db,
        kbNodes: d.kbNodes,
        agentHome: () => d.home?.agentHome ?? d.itself?.status?.memoryDir?.(),
        wikiComplete: d.wikiComplete,
        ops: d.wikiOps,
      }).map((w) => r(w.method, w.path, w.fn)),
      // 胶水层行为轨迹 (#117): read-only action trace groups & step drill-down timeline
      r("GET", "/api/v1/traces", (q) => this.#traces(q)),
      r("GET", "/api/v1/traces/([^/]{1,160})", (_q, _c, m) => this.#traceDetail(m[1]!)),
    ];
  }

  /** Every request, from any transport. Never throws: an internal error is a 500 (logged without the body). */
  async dispatch(req: Req, caller: DispatchCaller): Promise<Out> {
    const verdict = this.#authorize(caller, req);
    if (!verdict.ok) return bad(verdict.error, verdict.status);
    const [path, qs] = req.path.split("?", 2) as [string, string | undefined];
    if (path.startsWith("/node/v1/")) {
      if (!this.#d.node) return bad(`no route ${req.method} ${path}`, 404);
      try { return await this.#d.node(req, caller); } catch (e) {
        log("api", "node handler failed", { path, err: String((e as Error)?.message ?? e).slice(0, 200) });
        return bad("internal error", 500);
      }
    }
    // a query may come in the path (the CLI's adminRequest) or as `query`; `query` wins on a clash
    if (qs) req = { ...req, query: { ...Object.fromEntries(new URLSearchParams(qs)), ...(req.query ?? {}) } };
    let methodOk = false;
    for (const rt of this.#routes) {
      const m = rt.re.exec(path);
      if (!m) continue;
      if (rt.method !== req.method) { methodOk = true; continue; }
      this.#recordRouteHit(rt.key);
      // await: a task write waits for its node, and its rejection must land in this catch too
      try { return await rt.fn(req, caller, m); } catch (e) {
        log("api", "handler failed", { path, err: String((e as Error)?.message ?? e).slice(0, 200) });
        return bad("internal error", 500);
      }
    }
    return methodOk ? bad(`${req.method} not allowed on ${path}`, 405) : bad(`no route ${req.method} ${path}`, 404);
  }

  #recordRouteHit(key: string) {
    // Only pre-normalized static route keys enter memory; query params, bodies, and path values are never stored.
    if (!this.#hitBuffer.has(key) && this.#hitBuffer.size >= ROUTE_HITS_MAX_KEYS) return;
    this.#hitBuffer.set(key, (this.#hitBuffer.get(key) ?? 0) + 1);
    this.#hitPending++;
    if (this.#hitPending >= this.#hitThreshold && !this.#hitFlushQueued) {
      this.#hitFlushQueued = true;
      queueMicrotask(() => {
        this.#hitFlushQueued = false;
        this.flushRouteHits();
      });
    }
  }

  /** Best-effort batch flush of buffered normalized route hit counts into kv; never throws. */
  flushRouteHits(): void {
    if (this.#hitBuffer.size === 0) return;
    const batch = new Map(this.#hitBuffer);
    this.#hitBuffer.clear();
    this.#hitPending = 0;
    try {
      this.db.tx(() => {
        const raw = this.db.kvGet(ROUTE_HITS_KV_KEY);
        const hits: Record<string, number> = {};
        if (raw) {
          try {
            const parsed = JSON.parse(raw) as Partial<RouteHitsSnapshot>;
            if (parsed && typeof parsed.hits === "object" && parsed.hits !== null) {
              for (const [k, v] of Object.entries(parsed.hits)) {
                if (typeof v === "number" && Number.isFinite(v) && v > 0) hits[k] = Math.trunc(v);
              }
            }
          } catch { /* ignore corrupt prior telemetry and rebuild from this batch */ }
        }
        for (const [k, delta] of batch) hits[k] = (hits[k] ?? 0) + delta;
        const snap: RouteHitsSnapshot = { version: 1, updated_at: Date.now(), hits };
        this.db.kvSet(ROUTE_HITS_KV_KEY, JSON.stringify(snap));
      });
    } catch {
      // Never affect request handling or shutdown; restore bounded delta for next flush opportunity.
      for (const [k, delta] of batch) {
        if (!this.#hitBuffer.has(k) && this.#hitBuffer.size >= ROUTE_HITS_MAX_KEYS) continue;
        this.#hitBuffer.set(k, (this.#hitBuffer.get(k) ?? 0) + delta);
        this.#hitPending += delta;
      }
    }
  }

  /** The link calls this when a connection closes. */
  closeConn(conn: Conn) { this.pump.close(conn); }

  start() {
    this.pump.start();
    if (!this.#hitTimer && this.#hitFlushMs > 0) {
      this.#hitTimer = setInterval(() => this.flushRouteHits(), this.#hitFlushMs);
      this.#hitTimer.unref?.();
    }
  }

  stop() {
    if (this.#hitTimer) { clearInterval(this.#hitTimer); this.#hitTimer = null; }
    this.flushRouteHits();
    this.pump.stop();
  }

  meta(): MetaRes { return { protocol: { current: PROTOCOL.current, min: PROTOCOL.min }, hub_sha: this.#d.hubSha() }; }

  /** One consistent read: the snapshot and the seq it is at (§触6.4). Synchronous inside one tx, so no write lands between. */
  bootstrap(): BootstrapRes {
    const { db, blobs } = this;
    return db.tx(() => {
      const threads = db.all<Row>("SELECT * FROM threads WHERE status = 'open' ORDER BY pinned DESC, last_item_at DESC").map((r) => threadView(db, r));
      const timelines: BootstrapRes["timelines"] = {};
      for (const t of threads) timelines[t.id] = timeline(db, blobs, t.lane, undefined, TIMELINE_BOOT)!;
      const retainSince = Date.now() - 7 * 86_400_000;
      const approvals = db.all<Row>(
        `SELECT * FROM approvals
          WHERE status = 'pending'
             OR (status = 'approved' AND kind = 'send'
                 AND COALESCE(decided_at, ts) >= ?
                 AND EXISTS (
                   SELECT 1 FROM outbox o
                    WHERE o.approval_id = approvals.id
                      AND o.status IN ('queued','streaming','sending','failed','unknown','unrouted','awaiting_auth')
                 ))
          ORDER BY CASE WHEN status = 'pending' THEN 0 ELSE 1 END, id DESC
          LIMIT ?`,
        retainSince, LIST_MAX,
      ).map((r) => approvalView(db, blobs, r));
      // read marks of what this snapshot shows (threads, pending approvals)
      const refs = [...threads.map((t) => `thread:${t.id}`), ...approvals.map((a) => `approval:${a.id}`)];
      const reads = refs.length
        ? db.all<Row>(`SELECT * FROM reads WHERE ref IN (${refs.map(() => "?").join(",")})`, ...refs).map(readView) : [];
      return {
        seq: headSeq(db),
        threads,
        timelines,
        runs: db.all<Row>("SELECT * FROM runs WHERE status = 'running' ORDER BY started").map((r) => runView(r, db)),
        approvals,
        tasks: db.all<Row>(`SELECT * FROM tasks WHERE status NOT IN ${ENDED_TASK} ORDER BY ts`).map((r) => taskView(blobs, r, db)),
        devices: db.all<Row>("SELECT * FROM devices WHERE removed_at IS NULL ORDER BY created_at").map(deviceView),
        nodes: db.all<Row>("SELECT * FROM nodes ORDER BY device_id").map((r) => nodeView(db, r)),
        projects: db.all<Row>("SELECT * FROM projects WHERE status = 'active' ORDER BY sort_order ASC, updated_at DESC, created_at ASC").map(projectView),
        ease: easeView(db.one<Row>("SELECT v FROM kv WHERE k = 'ease'")),
        reads,
      };
    });
  }

  #stream(req: Req, c: DispatchCaller): Out {
    const b = parse(StreamReq, req.body);
    if (!b) return bad("body must be { after: seq }");
    if (!c.conn) return bad("this transport can't carry a stream");
    return { status: 200, body: this.pump.open(c.conn, c, b.after) };
  }

  #streamItem(req: Req, c: DispatchCaller, what: "expand" | "collapse"): Out {
    const b = parse(StreamItemReq, req.body);
    if (!b) return bad("body must be { item }");
    if (!c.conn) return bad("this transport can't carry a stream");
    return { status: 200, body: what === "expand" ? this.pump.expand(c.conn, b.item) : this.pump.collapse(c.conn, b.item) };
  }

  #threads(req: Req): Out {
    const q = parse(ThreadsQuery, req.query);
    const st = q?.status ?? "all";
    if (!q || !["open", "archived", "all"].includes(st)) return bad("status is open, archived or all");
    const { db } = this;
    return db.tx(() => {
      const rows = st === "all" ? db.all<Row>("SELECT * FROM threads ORDER BY pinned DESC, last_item_at DESC")
        : db.all<Row>("SELECT * FROM threads WHERE status = ? ORDER BY pinned DESC, last_item_at DESC", st);
      const body: ThreadsRes = { seq: headSeq(db), threads: rows.map((r) => threadView(db, r)) };
      return { status: 200, body };
    });
  }

  #threadItems(req: Req, id: string): Out {
    const q = parse(ThreadItemsQuery, req.query);
    if (!q) return bad("before is a cursor from next_before; limit a number");
    const limit = Math.min(Math.max(Number(q.limit ?? PAGE), 1), PAGE_MAX);
    const { db, blobs } = this;
    return db.tx(() => {
      const t = db.one<Row>("SELECT * FROM threads WHERE id = ?", id);
      if (!t) return bad("no such thread", 404);
      const page = timeline(db, blobs, String(t.lane), q.before, limit);
      if (!page) return bad("before is not a cursor from next_before");
      const body: ThreadItemsRes = { seq: headSeq(db), thread: threadView(db, t), ...page };
      return { status: 200, body };
    });
  }

  #approvals(req: Req): Out {
    const q = parse(ApprovalsQuery, req.query);
    if (!q) return bad("status is one status or all");
    const st = q.status ?? "pending";
    const { db, blobs } = this;
    return db.tx(() => {
      // decided: 「处理过的」 (02 protocol, 07 P5 #7) — every card that isn't pending any more, of the last two days
      const rows = st === "all" ? db.all<Row>("SELECT * FROM approvals ORDER BY id DESC LIMIT ?", LIST_MAX)
        : st === "decided" ? db.all<Row>("SELECT * FROM approvals WHERE status <> 'pending' AND COALESCE(decided_at, ts) >= ? ORDER BY id DESC LIMIT ?", Date.now() - 2 * 86_400_000, LIST_MAX)
        : db.all<Row>("SELECT * FROM approvals WHERE status = ? ORDER BY id DESC LIMIT ?", st, LIST_MAX);
      const body: ApprovalsRes = { seq: headSeq(db), approvals: rows.map((r) => approvalView(db, blobs, r)) };
      return { status: 200, body };
    });
  }

  /** S3: how a batch of approved sends went out (protocol read.ts ApprovalsDeliveryQuery) */
  #approvalsDelivery(req: Req): Out {
    const q = parse(ApprovalsDeliveryQuery, req.query);
    const ids = q?.ids !== undefined ? q.ids.split(",").filter(Boolean) : undefined;
    if (!q || (ids !== undefined && (ids.length === 0 || !ids.every((x) => /^\d{1,12}$/.test(x))))) return bad("ids is comma-separated approval ids; since is ms");
    const { db } = this;
    return db.tx(() => {
      const body: ApprovalsDeliveryRes = { seq: headSeq(db), ...deliverySummary(db, { ids: ids?.map(Number), since: q.since ? Number(q.since) : undefined }) };
      return { status: 200, body };
    });
  }

  #devices(req: Req): Out {
    const q = parse(DevicesQuery, req.query);
    if (!q) return bad("all=1 lists removed devices too");
    const all = q.all === "1" || q.all === "true";
    const { db } = this;
    return db.tx(() => {
      const rows = db.all<Row>(`SELECT * FROM devices ${all ? "" : "WHERE removed_at IS NULL"} ORDER BY created_at`);
      const body: DevicesRes = { seq: headSeq(db), devices: rows.map(deviceView) };
      return { status: 200, body };
    });
  }

  /** GET /api/v1/tasks?status= — one status, open (not finished; the default) or all. Newest first. */
  #tasks(req: Req): Out {
    const q = parse(TasksQuery, req.query);
    const st = q?.status ?? "open";
    if (!q || !(st === "open" || st === "all" || TASK_STATUSES.includes(st))) return bad("status is open, all or one task status");
    const { db, blobs } = this;
    return db.tx(() => {
      const rows = st === "all" ? db.all<Row>("SELECT * FROM tasks ORDER BY ts DESC LIMIT ?", LIST_MAX)
        : st === "open" ? db.all<Row>(`SELECT * FROM tasks WHERE status NOT IN ${ENDED_TASK} ORDER BY ts DESC LIMIT ?`, LIST_MAX)
        : db.all<Row>("SELECT * FROM tasks WHERE status = ? ORDER BY ts DESC LIMIT ?", st, LIST_MAX);
      const body: TasksRes = { seq: headSeq(db), tasks: rows.map((r) => taskView(blobs, r, db)) };
      return { status: 200, body };
    });
  }

  #task(id: string): Out {
    const { db, blobs } = this;
    return db.tx(() => {
      const r = db.one<Row>("SELECT * FROM tasks WHERE id = ?", id);
      if (!r) return bad("no such task", 404);
      const body: TaskRes = { seq: headSeq(db), task: taskView(blobs, r, db, { detail: true }) };
      return { status: 200, body };
    });
  }

  /** GET /api/v1/nodes — every node, and the worktrees I could clean (§办3.4: only when I press it). */
  #nodes(): Out {
    const { db } = this;
    return db.tx(() => {
      const body: NodesRes = {
        seq: headSeq(db), nodes: db.all<Row>("SELECT * FROM nodes ORDER BY device_id").map((r) => nodeView(db, r)),
        worktrees: db.all<Row>("SELECT * FROM worktrees WHERE state = 'cleanable' ORDER BY node, created_at").map(worktreeView),
      };
      return { status: 200, body };
    });
  }

  /** GET /api/v1/traces?category=&status=&ref=&limit= — grouped glue-layer action traces (#117). */
  #traces(req: Req): Out {
    const q = parse(TracesQuery, req.query);
    if (!q) return bad("category, status, ref, or limit is invalid");
    const limit = q.limit ? Math.min(Math.max(Number(q.limit), 1), 200) : 60;
    const body: TracesRes = this.db.tx(() => listTraceGroups(this.db, {
      category: q.category,
      status: q.status,
      ref: q.ref,
      limit,
    }));
    return { status: 200, body };
  }

  /** GET /api/v1/traces/:traceId — full ordered step timeline for one trace_id (#117). */
  #traceDetail(traceId: string): Out {
    const body: TraceDetailRes | null = this.db.tx(() => getTraceTimeline(this.db, traceId));
    if (!body) return bad("no such trace", 404);
    return { status: 200, body };
  }

  /** 02 「大载荷」: at most BLOB_CHUNK bytes a call; the client pulls in order and `cancel`s to stop. */
  #blob(req: Req, sha: string): Out {
    if (!/^[0-9a-f]{64}$/.test(sha)) return bad("not a sha256");
    const q = parse(BlobQuery, req.query);
    if (!q) return bad("offset and len are byte counts");
    const f = join(this.blobs, sha);
    if (!existsSync(f)) return bad("no such blob", 404);
    const total = statSync(f).size;
    const offset = Number(q.offset ?? 0);
    if (offset > total) return bad("offset is past the end");
    const len = Math.min(Number(q.len ?? BLOB_CHUNK), BLOB_CHUNK, total - offset);
    const buf = Buffer.alloc(Math.max(len, 0));
    if (len > 0) {
      const fd = openSync(f, "r");
      try { readSync(fd, buf, 0, len, offset); } finally { closeSync(fd); }
    }
    const end = offset + len;
    const body: BlobRes = { data_b64: buf.toString("base64"), total, next_offset: end < total ? end : null };
    return { status: 200, body };
  }
}

export const createApi = (d: ApiDeps) => new Api(d);
