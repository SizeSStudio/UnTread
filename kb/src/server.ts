import { randomBytes, timingSafeEqual } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import type { IncomingMessage, Server } from "node:http";
import { createServer } from "node:http";
import { dirname } from "node:path";
import type { DatabaseSync, SQLInputValue } from "node:sqlite";
import { runBench } from "./bench.ts";
import { withDbWriteLock } from "./db.ts";
import { runIngest } from "./ingest.ts";
import {
  addEntityAlias,
  browseTarget,
  deleteHumanOverride,
  getDocumentOutline,
  getFullDocument,
  getMcpTelemetry,
  getOverview,
  getPeople,
  getTimeline,
  mergeEntities,
  queryClaims,
  queryViews,
  readChunk,
  safeJsonObject,
  safeJsonParse,
  safeJsonStringArray,
  saveHumanOverride,
  searchKb,
} from "./query.ts";
import type { KbConfig } from "./types.ts";

interface MetaValRow {
  val: string;
}

interface SnapshotEntityRow {
  id: string;
  kind: string;
  domain: string;
  name: string;
  summary: string;
  aliases_json: string;
  meta_json: string;
  artifact_count: number;
  event_count: number;
  claim_count: number;
}

interface SnapshotArtifactRow {
  id: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  entity_name: string | null;
  mount_id: string;
  uri: string;
  title: string;
  summary: string;
  mtime: number;
  bytes: number;
  parsed_chars: number;
  parse_status: string;
  parse_note: string;
  content_sha256: string;
  duplicate_of: string | null;
  sensitivity: string;
}

interface CountRow {
  n: number;
}

export function buildSnapshotPayload(db: DatabaseSync, cfg?: KbConfig) {
  const ownTx = !db.isTransaction;
  if (ownTx) db.exec("BEGIN DEFERRED;");
  try {
    return buildSnapshotPayloadInTx(db, cfg);
  } finally {
    if (ownTx && db.isTransaction) {
      try {
        db.exec("COMMIT;");
      } catch {
        try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
      }
    }
  }
}

function buildSnapshotPayloadInTx(db: DatabaseSync, cfg?: KbConfig) {
  const statsRaw = (db.prepare("SELECT val FROM meta WHERE key='last_stats'").get() as unknown as MetaValRow | undefined)?.val;
  const lastIngestAt =
    (db.prepare("SELECT val FROM meta WHERE key='last_ingest_at'").get() as unknown as MetaValRow | undefined)?.val ?? "";
  const onlineRaw = (
    db.prepare("SELECT val FROM meta WHERE key='online_sources_status'").get() as unknown as MetaValRow | undefined
  )?.val;
  const onlineParsed = safeJsonParse<unknown>(onlineRaw, []);
  const onlineSourcesStatus = Array.isArray(onlineParsed) ? onlineParsed : [];
  const stats = safeJsonObject(statsRaw);
  const overview = getOverview(db, "owner", cfg?.routingRules?.domainLabels);
  const bench = runBench(db, cfg);
  const mcpTelemetry = getMcpTelemetry(db);

  const entities = (
    db
      .prepare(`
        SELECT e.id, e.kind, e.domain, e.name, e.summary, e.aliases_json, e.meta_json,
          (SELECT COUNT(*) FROM artifacts a WHERE a.entity_id = e.id) AS artifact_count,
          (SELECT COUNT(*) FROM events ev WHERE ev.entity_id = e.id) AS event_count,
          (SELECT COUNT(*) FROM claims c WHERE c.entity_id = e.id) AS claim_count
        FROM entities e
        ORDER BY artifact_count DESC, e.name ASC
      `)
      .all() as unknown as SnapshotEntityRow[]
  ).map((e) => ({
    ...e,
    aliases: safeJsonStringArray(e.aliases_json),
    meta: safeJsonObject(e.meta_json),
  }));

  const artifacts = db
    .prepare(`
      SELECT a.id, a.kind, a.category, a.domain, a.entity_id, e.name AS entity_name,
        a.mount_id, a.uri, a.title, a.summary, a.mtime, a.bytes, a.parsed_chars, a.parse_status, a.parse_note,
        a.content_sha256, a.duplicate_of, a.sensitivity
      FROM artifacts a LEFT JOIN entities e ON e.id = a.entity_id
      ORDER BY CASE WHEN a.category = 'archive' THEN 1 ELSE 0 END, a.mtime DESC
      LIMIT 1800
    `)
    .all() as unknown as SnapshotArtifactRow[];

  const byMount = db
    .prepare(`SELECT mount_id, COUNT(*) AS n FROM artifacts GROUP BY mount_id ORDER BY n DESC LIMIT 30`)
    .all();

  const events = db
    .prepare(`
      SELECT ev.id, ev.kind, ev.domain, ev.entity_id, e.name AS entity_name, ev.ts, ev.agent, ev.summary, ev.artifact_id, a.title AS artifact_title, ev.decision_cues, ev.sensitivity
      FROM events ev
      LEFT JOIN entities e ON e.id = ev.entity_id
      LEFT JOIN artifacts a ON a.id = ev.artifact_id
      ORDER BY ev.ts DESC, ev.id DESC
      LIMIT 350
    `)
    .all();

  const claimsByStatus = db.prepare(`SELECT status, COUNT(*) AS n FROM claims GROUP BY status`).all();
  const claims = db
    .prepare(`
      SELECT c.id, c.domain, c.entity_id, e.name AS entity_name, c.topic, c.text, c.status, c.doc_date, c.superseded_by, c.source_artifact, c.human_locked, c.sensitivity, c.updated_at
      FROM claims c LEFT JOIN entities e ON e.id = c.entity_id
      ORDER BY CASE c.status WHEN 'disputed' THEN 0 WHEN 'superseded' THEN 1 WHEN 'active' THEN 2 WHEN 'hypothesis' THEN 3 ELSE 4 END, c.doc_date DESC, c.id DESC
      LIMIT 360
    `)
    .all();

  const overrides = db.prepare("SELECT * FROM human_overrides ORDER BY updated_at DESC").all();
  const people = getPeople(db);
  const sensitivityStats = db.prepare(`SELECT sensitivity, COUNT(*) AS n FROM artifacts GROUP BY sensitivity`).all();

  const views = db
    .prepare(`
      SELECT v.*, e.name AS entity_name
      FROM views v LEFT JOIN entities e ON e.id = v.entity_id
      ORDER BY v.id DESC
    `)
    .all();
  const viewsByObserver = db
    .prepare(`SELECT observer, COUNT(*) AS n FROM views GROUP BY observer ORDER BY n DESC`)
    .all();

  const domainNames = [...new Set(entities.map((e) => e.domain))];
  const graphNodes: { id: string; label: string; group: string; domain: string; weight: number }[] = [];
  const graphLinks: { source: string; target: string; rel: string }[] = [];

  for (const d of domainNames) graphNodes.push({ id: `dom:${d}`, label: d, group: "domain", domain: d, weight: 12 });
  for (const e of entities) {
    graphNodes.push({
      id: e.id,
      label: e.name,
      group: e.kind,
      domain: e.domain,
      weight: Math.max(4, Math.min(14, 3 + e.artifact_count * 0.25)),
    });
    graphLinks.push({ source: `dom:${e.domain}`, target: e.id, rel: "contains" });
  }
  for (const ed of db
    .prepare(`SELECT src, dst, rel FROM graph_edges WHERE rel = 'owns_repo'`)
    .all() as unknown as { src: string; dst: string; rel: string }[]) {
    graphLinks.push({ source: ed.src, target: ed.dst, rel: ed.rel });
  }

  const addedArtIds = new Set<string>();
  const byEnt = new Map<string, SnapshotArtifactRow[]>();
  for (const a of artifacts) {
    if (!a.entity_id) continue;
    const arr = byEnt.get(a.entity_id) ?? [];
    if (arr.length < 3) {
      arr.push(a);
      byEnt.set(a.entity_id, arr);
    }
  }
  for (const [eid, arr] of byEnt.entries()) {
    for (const a of arr) {
      if (addedArtIds.size >= 55) break;
      addedArtIds.add(a.id);
      graphNodes.push({ id: a.id, label: a.title.slice(0, 28), group: "artifact", domain: a.domain, weight: 3 });
      graphLinks.push({ source: eid, target: a.id, rel: "has_artifact" });
    }
  }

  const byKind = db
    .prepare(`SELECT kind, COUNT(*) AS n, SUM(parsed_chars) AS chars FROM artifacts GROUP BY kind ORDER BY n DESC`)
    .all();
  const byCategory = db.prepare(`SELECT category, COUNT(*) AS n FROM artifacts GROUP BY category ORDER BY n DESC`).all();
  const parseIssues = db
    .prepare(`SELECT id, kind, title, uri, parse_status, parse_note, parsed_chars FROM artifacts WHERE parse_status != 'ok' ORDER BY mtime DESC LIMIT 40`)
    .all();

  return {
    lastIngestAt,
    stats,
    onlineSourcesStatus,
    overview,
    bench,
    mcpTelemetry,
    byKind,
    byCategory,
    byMount,
    parseIssues,
    entities,
    people,
    overrides,
    sensitivityStats,
    claimsByStatus,
    viewsByObserver,
    artifacts,
    events,
    claims,
    views,
    graph: { nodes: graphNodes, links: graphLinks },
  };
}

export function exportStandaloneHtml(db: DatabaseSync, templatePath: string, outPath: string, cfg?: KbConfig): void {
  const tpl = readFileSync(templatePath, "utf8");
  const payload = buildSnapshotPayload(db, cfg);
  const safeJson = JSON.stringify(payload)
    .replace(/</g, "\\u003c")
    .replace(/\u2028/g, "\\u2028")
    .replace(/\u2029/g, "\\u2029");
  const html = tpl.replace("/*__EMBEDDED_SNAPSHOT__*/null", safeJson);
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, html, "utf8");
}

const MAX_JSON_BODY_BYTES = 1_048_576;
const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]"]);

class PayloadTooLargeError extends Error {
  constructor() {
    super("request body too large");
    this.name = "PayloadTooLargeError";
  }
}

export type InspectorServer = Server & { readonly writeToken: string };

function readJsonBody(req: IncomingMessage, maxBytes = MAX_JSON_BODY_BYTES): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let total = 0;
    let settled = false;
    req.on("data", (c: Buffer) => {
      if (settled) return;
      total += c.length;
      if (total > maxBytes) {
        settled = true;
        req.resume();
        reject(new PayloadTooLargeError());
        return;
      }
      chunks.push(c);
    });
    req.on("error", (err) => {
      if (settled) return;
      settled = true;
      reject(err);
    });
    req.on("end", () => {
      if (settled) return;
      settled = true;
      const raw = Buffer.concat(chunks).toString("utf8").trim();
      if (!raw) {
        resolve({});
        return;
      }
      try {
        const parsed = JSON.parse(raw) as unknown;
        resolve(parsed && typeof parsed === "object" && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : {});
      } catch {
        resolve({});
      }
    });
  });
}

function isLoopbackHostHeader(hostHeader: string, expectedPort: number): boolean {
  if (!hostHeader) return false;
  let parsed: URL;
  try {
    parsed = new URL(`http://${hostHeader}`);
  } catch {
    return false;
  }
  if (!LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase())) return false;
  if (parsed.username || parsed.password || parsed.pathname !== "/" || parsed.search || parsed.hash) return false;
  const headerPort = parsed.port ? Number(parsed.port) : 80;
  return headerPort === expectedPort;
}

function isAllowedLoopbackOrigin(originHeader: string, expectedPort: number): boolean {
  let parsed: URL;
  try {
    parsed = new URL(originHeader);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:") return false;
  if (parsed.origin !== originHeader) return false;
  if (!LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase())) return false;
  const originPort = parsed.port ? Number(parsed.port) : 80;
  return originPort === expectedPort;
}

function hasValidBearerToken(authHeader: string | undefined, expectedToken: string): boolean {
  if (!authHeader || !authHeader.startsWith("Bearer ")) return false;
  const supplied = authHeader.slice(7);
  const a = Buffer.from(supplied, "utf8");
  const b = Buffer.from(expectedToken, "utf8");
  return a.length === b.length && timingSafeEqual(a, b);
}

export function startInspectorServer(
  db: DatabaseSync,
  templatePath: string,
  port = 7842,
  reingestCtx?: { cfg: KbConfig; rootDir: string; snapshotOut: string; writeToken?: string },
): InspectorServer {
  const writeToken = reingestCtx?.writeToken?.trim() || randomBytes(32).toString("hex");

  const server = createServer(async (req, res) => {
    const addr = server.address();
    const actualPort = typeof addr === "object" && addr ? addr.port : port || 7842;

    // Never emit Access-Control-Allow-Origin: *; harden against cross-origin, DNS rebinding, and framing.
    res.setHeader("X-Content-Type-Options", "nosniff");
    res.setHeader("X-Frame-Options", "DENY");
    res.setHeader("Referrer-Policy", "no-referrer");
    res.setHeader("Vary", "Origin");

    let url: URL;
    try {
      url = new URL(req.url ?? "/", `http://127.0.0.1:${actualPort}`);
    } catch {
      res.writeHead(400, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
      res.end(JSON.stringify({ ok: false, error: "bad request url" }));
      return;
    }

    const rawHost = req.headers.host;
    if (rawHost !== undefined) {
      if (typeof rawHost !== "string" || !isLoopbackHostHeader(rawHost.trim(), actualPort)) {
        res.writeHead(403, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
        res.end(JSON.stringify({ ok: false, error: "forbidden host" }));
        return;
      }
    }

    const rawOrigin = req.headers.origin;
    if (rawOrigin !== undefined) {
      if (typeof rawOrigin !== "string" || !isAllowedLoopbackOrigin(rawOrigin.trim(), actualPort)) {
        res.writeHead(403, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
        res.end(JSON.stringify({ ok: false, error: "cross-origin request rejected" }));
        return;
      }
    }

    const secFetchSite =
      typeof req.headers["sec-fetch-site"] === "string"
        ? req.headers["sec-fetch-site"].trim().toLowerCase()
        : undefined;
    if (
      secFetchSite === "cross-site" ||
      (url.pathname.startsWith("/api/") && secFetchSite && secFetchSite !== "same-origin" && secFetchSite !== "none")
    ) {
      res.writeHead(403, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
      res.end(JSON.stringify({ ok: false, error: "cross-site request rejected" }));
      return;
    }

    if (req.method === "OPTIONS") {
      res.writeHead(204, { "Cache-Control": "no-store" });
      res.end();
      return;
    }

    if (url.pathname.startsWith("/api/")) {
      res.setHeader("Cache-Control", "no-store");
    }

    // Disabled for security (P0-3): never execute host OS commands via HTTP.
    if (url.pathname === "/api/open" || url.pathname.startsWith("/api/open/")) {
      res.writeHead(404, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify({ ok: false, error: "endpoint disabled" }));
      return;
    }

    const requireWriteAuth = (): boolean => {
      if (hasValidBearerToken(req.headers.authorization, writeToken)) return true;
      res.writeHead(401, {
        "Content-Type": "application/json; charset=utf-8",
        "Cache-Control": "no-store",
        "WWW-Authenticate": 'Bearer realm="untread-kb"',
      });
      res.end(JSON.stringify({ ok: false, error: "unauthorized" }));
      return false;
    };

    if (url.pathname === "/" || url.pathname === "/index.html") {
      const html = readFileSync(templatePath, "utf8").replace(
        '/*__LIVE_WRITE_TOKEN__*/""',
        () => JSON.stringify(writeToken),
      );
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
      res.end(html);
      return;
    }
    if (url.pathname === "/api/snapshot") {
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(buildSnapshotPayload(db, reingestCtx?.cfg)));
      return;
    }
    if (url.pathname === "/api/docs") {
      const days = Number(url.searchParams.get("days") ?? 0);
      const category = url.searchParams.get("category") || "";
      const domain = url.searchParams.get("domain") || "";
      const entityId = url.searchParams.get("entity_id") || "";
      const q = (url.searchParams.get("q") || "").trim();
      const hideArchive = url.searchParams.get("hide_archive") === "1";
      const ocrOnly = url.searchParams.get("ocr_only") === "1";
      const dupOnly = url.searchParams.get("dup_only") === "1";
      const limit = Math.max(1, Math.min(Number(url.searchParams.get("limit") ?? 120), 300));
      const where: string[] = ["1=1"];
      const args: SQLInputValue[] = [];
      if (days > 0) {
        where.push("a.mtime >= ?");
        args.push(Date.now() - days * 86400_000);
      }
      if (category) {
        where.push("a.category = ?");
        args.push(category);
      } else if (hideArchive && !ocrOnly && !dupOnly) {
        where.push("a.category != 'archive'");
      }
      if (ocrOnly) where.push("a.parse_note LIKE '%ocr=true%'");
      if (dupOnly) where.push("a.duplicate_of IS NOT NULL");
      if (domain) {
        where.push("a.domain = ?");
        args.push(domain);
      }
      if (entityId) {
        where.push("a.entity_id = ?");
        args.push(entityId);
      }
      if (q) {
        const like = `%${q}%`;
        where.push("(a.title LIKE ? OR a.summary LIKE ? OR a.uri LIKE ? OR IFNULL(e.name,'') LIKE ?)");
        args.push(like, like, like, like);
      }
      const total = Number(
        (
          db
            .prepare(`SELECT COUNT(*) AS n FROM artifacts a LEFT JOIN entities e ON e.id = a.entity_id WHERE ${where.join(" AND ")}`)
            .get(...args) as unknown as CountRow | undefined
        )?.n ?? 0,
      );
      const items = db
        .prepare(`
          SELECT a.id, a.kind, a.category, a.domain, a.entity_id, e.name AS entity_name,
            a.mount_id, a.uri, a.title, a.summary, a.mtime, a.bytes, a.parsed_chars, a.parse_status, a.parse_note,
            a.content_sha256, a.duplicate_of, a.sensitivity
          FROM artifacts a LEFT JOIN entities e ON e.id = a.entity_id
          WHERE ${where.join(" AND ")}
          ORDER BY a.mtime DESC
          LIMIT ?
        `)
        .all(...args, limit);
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify({ total, items }));
      return;
    }
    if (url.pathname === "/api/events") {
      const tl = getTimeline(db, {
        kind: url.searchParams.get("kind") || undefined,
        agent: url.searchParams.get("agent") || undefined,
        domain: url.searchParams.get("domain") || undefined,
        entityId: url.searchParams.get("entity_id") || undefined,
        decisionsOnly: url.searchParams.get("decisions_only") === "1",
        q: url.searchParams.get("q") || undefined,
        limit: Number(url.searchParams.get("limit") ?? 200),
      });
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify({ total: tl.total, items: tl.items }));
      return;
    }
    if (url.pathname === "/api/doc") {
      const id = url.searchParams.get("id") ?? "";
      const doc = getFullDocument(db, id);
      res.writeHead(doc ? 200 : 404, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(doc ?? { error: "not found" }));
      return;
    }
    if (url.pathname === "/api/outline") {
      const id = url.searchParams.get("id") ?? "";
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(getDocumentOutline(db, id)));
      return;
    }
    if (url.pathname === "/api/override" && req.method === "POST") {
      if (!requireWriteAuth()) return;
      try {
        const body = await readJsonBody(req);
        const resBody = await withDbWriteLock(db, () =>
          body.action === "delete"
            ? deleteHumanOverride(db, String(body.target_key ?? ""))
            : saveHumanOverride(db, {
                targetKey: String(body.target_key ?? ""),
                targetKind: String(body.target_kind ?? ""),
                verdict: String(body.verdict ?? ""),
                reassignEntity: body.reassign_entity ? String(body.reassign_entity) : undefined,
                claimStatus: body.claim_status ? String(body.claim_status) : undefined,
                note: body.note ? String(body.note) : "",
              }),
        );
        res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify(resBody));
      } catch (e) {
        const status = e instanceof PayloadTooLargeError ? 413 : 500;
        const message = e instanceof Error ? e.message : String(e);
        res.writeHead(status, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify({ ok: false, error: message }));
      }
      return;
    }
    if (url.pathname === "/api/entity/alias" && req.method === "POST") {
      if (!requireWriteAuth()) return;
      try {
        const body = await readJsonBody(req);
        const out = await withDbWriteLock(db, () =>
          addEntityAlias(db, String(body.entity_id ?? ""), String(body.alias ?? "")),
        );
        res.writeHead(out.ok ? 200 : 400, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify(out));
      } catch (e) {
        const status = e instanceof PayloadTooLargeError ? 413 : 500;
        const message = e instanceof Error ? e.message : String(e);
        res.writeHead(status, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify({ ok: false, error: message }));
      }
      return;
    }
    if (url.pathname === "/api/entity/merge" && req.method === "POST") {
      if (!requireWriteAuth()) return;
      try {
        const body = await readJsonBody(req);
        const out = await withDbWriteLock(db, () =>
          mergeEntities(db, String(body.source_id ?? ""), String(body.target_id ?? "")),
        );
        res.writeHead(out.ok ? 200 : 400, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify(out));
      } catch (e) {
        const status = e instanceof PayloadTooLargeError ? 413 : 500;
        const message = e instanceof Error ? e.message : String(e);
        res.writeHead(status, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify({ ok: false, error: message }));
      }
      return;
    }
    if (url.pathname === "/api/mcp-logs") {
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(getMcpTelemetry(db)));
      return;
    }
    if (url.pathname === "/api/search") {
      const q = url.searchParams.get("q") ?? "";
      const domain = url.searchParams.get("domain") || undefined;
      const mode = url.searchParams.get("mode") === "raw_bm25" ? "raw_bm25" : "ontology_boosted";
      const limit = Number(url.searchParams.get("limit") ?? 10);
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(searchKb(db, q, { domain, mode, limit })));
      return;
    }
    if (url.pathname === "/api/browse") {
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(browseTarget(db, url.searchParams.get("target") ?? "")));
      return;
    }
    if (url.pathname === "/api/chunk") {
      const aid = url.searchParams.get("artifact_id") ?? "";
      const cid = url.searchParams.get("chunk_id");
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(readChunk(db, aid, cid ? Number(cid) : undefined)));
      return;
    }
    if (url.pathname === "/api/claims") {
      const rawStatus = url.searchParams.get("status") || undefined;
      const items = queryClaims(db, url.searchParams.get("q") ?? "", true, {
        status: rawStatus && rawStatus !== "all" ? rawStatus : undefined,
        domain: url.searchParams.get("domain") || undefined,
        limit: Number(url.searchParams.get("limit") ?? 250),
      });
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(items));
      return;
    }
    if (url.pathname === "/api/views") {
      const items = queryViews(db, url.searchParams.get("q") || undefined, {
        observer: url.searchParams.get("observer") || undefined,
        domain: url.searchParams.get("domain") || undefined,
        limit: Number(url.searchParams.get("limit") ?? 220),
      });
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify(items));
      return;
    }
    if (url.pathname === "/api/reingest" && req.method === "POST" && reingestCtx) {
      if (!requireWriteAuth()) return;
      try {
        const stats = await runIngest(db, reingestCtx.cfg, reingestCtx.rootDir);
        await withDbWriteLock(db, () =>
          exportStandaloneHtml(db, templatePath, reingestCtx.snapshotOut, reingestCtx.cfg),
        );
        res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify({ ok: true, stats }));
      } catch (e) {
        const message = e instanceof Error ? e.message : String(e);
        res.writeHead(500, { "Content-Type": "application/json; charset=utf-8" });
        res.end(JSON.stringify({ ok: false, error: message }));
      }
      return;
    }

    res.writeHead(404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ error: "not found" }));
  });
  Object.defineProperty(server, "writeToken", {
    value: writeToken,
    enumerable: false,
    writable: false,
    configurable: false,
  });
  server.listen(port, "127.0.0.1", () => {
    const addr = server.address();
    const actualPort = typeof addr === "object" && addr ? addr.port : port;
    console.log(`UnTread KB Console listening at http://127.0.0.1:${actualPort}`);
  });
  return server as InspectorServer;
}
