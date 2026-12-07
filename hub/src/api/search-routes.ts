// Global Full-Text Search route on /api/v1/search (v0.27 + KB 1.0 Wave 1-C; protocol/api/search.ts).
// Searches messages (messages_fts + console run_items/inbox fallback), memory pages (pages_fts),
// tasks, matters, and war rooms/room_messages. Explicit `scope=kb` queries kb.sqlite (canonical default,
// optional `include_legacy`); `scope=all` NEVER emits `kb:` refs.
import type { DatabaseSync } from "node:sqlite";
import type { z } from "zod";
import { searchKb } from "../../../kb/src/query.ts";
import { SearchQuery, type SearchHit, type SearchRes, type SearchScope } from "../../../protocol/api/search.ts";
import type { Req } from "../../../protocol/frames.ts";
import { KbQueryRes } from "../../../protocol/node/kb.ts";
import type { Db, Row } from "../db/db.ts";
import type { LocalKbTransport } from "../kb/local-transport.ts";
import { syncPages } from "../memory/wiki.ts";
import { redact } from "../tools/redact.ts";
import type { KbNodeTransport } from "../tools/registry.ts";
import type { Caller } from "./authz.ts";
import type { Out } from "./ops.ts";

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface SearchRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

export interface SearchRouteDeps {
  db: Db;
  agentHome?: () => string | undefined;
  kbNodes?: KbNodeTransport;
}

const DEFAULT_LIMIT = 20;
const SNIPPET_LEN = 180;

const bad = (error: string, status = 400): Out => ({ status, body: { error } });

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

function escapeLike(term: string): string {
  return `%${term.replace(/[\\%_]/g, (c) => `\\${c}`)}%`;
}

function ftsPhrase(terms: readonly string[]): string {
  return terms.map((t) => `"${t.replace(/"/g, '""')}"`).join(" AND ");
}

function collapseWs(raw: string): string {
  return raw.replace(/\s+/g, " ").trim();
}

/** Build a clean plain-text contextual snippet centered around the first matching term (no raw HTML). */
function makeSnippet(rawText: string, terms: readonly string[], maxLen = SNIPPET_LEN): string {
  const clean = collapseWs(redact(rawText));
  if (!clean) return "";
  if (clean.length <= maxLen) return clean;
  const lower = clean.toLowerCase();
  let bestIdx = -1;
  for (const t of terms) {
    const idx = lower.indexOf(t.toLowerCase());
    if (idx >= 0 && (bestIdx === -1 || idx < bestIdx)) bestIdx = idx;
  }
  if (bestIdx === -1) return `${clean.slice(0, maxLen - 1)}…`;
  const lead = Math.max(0, bestIdx - Math.floor(maxLen * 0.35));
  const end = Math.min(clean.length, lead + maxLen);
  const prefix = lead > 0 ? "…" : "";
  const suffix = end < clean.length ? "…" : "";
  return `${prefix}${clean.slice(lead, end).trim()}${suffix}`;
}

function splitTerms(q: string): { all: string[]; long: string[]; short: string[] } {
  const all = q.split(/\s+/).map((t) => t.trim()).filter(Boolean);
  const long = all.filter((t) => [...t].length >= 3);
  const short = all.filter((t) => [...t].length < 3);
  return { all, long, short };
}

function hasAllTerms(haystack: string, terms: readonly string[]): boolean {
  const low = haystack.toLowerCase();
  return terms.every((t) => low.includes(t.toLowerCase()));
}

function threadLookup(db: Db): Map<string, { id: string; title: string | null }> {
  const map = new Map<string, { id: string; title: string | null }>();
  for (const r of db.all<{ id: string; lane: string; title: string | null }>(
    "SELECT id, lane, title FROM threads",
  )) {
    map.set(String(r.lane), { id: String(r.id), title: r.title == null ? null : String(r.title) });
  }
  return map;
}

function searchMessages(
  db: Db,
  terms: { all: string[]; long: string[]; short: string[] },
  perScopeLimit: number,
  threadsByLane: Map<string, { id: string; title: string | null }>,
): SearchHit[] {
  const hits: SearchHit[] = [];
  const seen = new Set<string>();

  // 1) Channel/imported messages via messages_fts (trigram >= 3 chars) or LIKE fallback
  try {
    let rows: Row[] = [];
    if (terms.long.length > 0) {
      const where: string[] = ["messages_fts MATCH ?"];
      const args: (string | number)[] = [ftsPhrase(terms.long)];
      for (const s of terms.short) {
        where.push("m.text LIKE ? ESCAPE '\\'");
        args.push(escapeLike(s));
      }
      rows = db.all<Row>(
        `SELECT m.id, m.text, m.lane, m.surface, m.ts, m.chat_id,
                snippet(messages_fts, 0, '', '', '…', 20) AS snip
           FROM messages_fts
           JOIN messages m ON m.rid = messages_fts.rowid
          WHERE ${where.join(" AND ")}
          ORDER BY m.ts DESC
          LIMIT ?`,
        ...args,
        perScopeLimit,
      );
    } else if (terms.short.length > 0) {
      const where = terms.short.map(() => "text LIKE ? ESCAPE '\\'").join(" AND ");
      const args = terms.short.map(escapeLike);
      rows = db.all<Row>(
        `SELECT id, text, lane, surface, ts, chat_id, NULL AS snip
           FROM messages
          WHERE ${where}
          ORDER BY ts DESC
          LIMIT ?`,
        ...args,
        perScopeLimit,
      );
    }

    for (const r of rows) {
      const id = String(r.id);
      const lane = r.lane == null ? null : String(r.lane);
      const th = lane ? threadsByLane.get(lane) : undefined;
      const text = String(r.text ?? "");
      const snip = r.snip ? collapseWs(redact(String(r.snip))) : makeSnippet(text, terms.all);
      const key = `message:${id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      hits.push({
        kind: "message",
        id,
        title: redact(th?.title || (r.surface ? String(r.surface) : lane || "消息")),
        snippet: snip || makeSnippet(text, terms.all),
        ref: th ? `thread:${th.id}` : lane ? `lane:${lane}` : `message:${id}`,
        lane,
        ts: r.ts == null ? null : Number(r.ts),
      });
    }
  } catch {
    // Fall back gracefully to console run_items / inbox below if FTS query fails
  }

  // 2) Console & thread assistant replies (`run_items` kind='assistant') + user inputs (`inbox` kind='user')
  if (hits.length < perScopeLimit && terms.all.length > 0) {
    const remaining = perScopeLimit - hits.length;
    const likeWhere = terms.all.map(() => "body_json LIKE ? ESCAPE '\\'").join(" AND ");
    const likeArgs = terms.all.map(escapeLike);
    const itemRows = db.all<Row>(
      `SELECT id, lane, ts, body_json
         FROM run_items
        WHERE kind = 'assistant' AND body_json IS NOT NULL AND ${likeWhere}
        ORDER BY ts DESC, id DESC
        LIMIT ?`,
      ...likeArgs,
      remaining,
    );
    for (const r of itemRows) {
      const lane = String(r.lane);
      const th = threadsByLane.get(lane);
      let text = "";
      try {
        const parsed = JSON.parse(String(r.body_json)) as { text?: unknown; preview?: unknown };
        text = typeof parsed.text === "string" ? parsed.text : typeof parsed.preview === "string" ? parsed.preview : "";
      } catch {
        text = "";
      }
      if (!text || !hasAllTerms(text, terms.all)) continue;
      const id = `item:${String(r.id)}`;
      if (seen.has(id)) continue;
      seen.add(id);
      hits.push({
        kind: "message",
        id,
        title: redact(th?.title || (lane === "console:main" ? "主对话" : lane)),
        snippet: makeSnippet(text, terms.all),
        ref: th ? `thread:${th.id}` : `lane:${lane}`,
        lane,
        ts: Number(r.ts),
      });
    }
  }

  if (hits.length < perScopeLimit && terms.all.length > 0) {
    const remaining = perScopeLimit - hits.length;
    const likeWhere = terms.all.map(() => "payload_json LIKE ? ESCAPE '\\'").join(" AND ");
    const likeArgs = terms.all.map(escapeLike);
    const inboxRows = db.all<Row>(
      `SELECT id, lane, ts, payload_json
         FROM inbox
        WHERE kind = 'user' AND payload_json IS NOT NULL AND ${likeWhere}
        ORDER BY ts DESC, id DESC
        LIMIT ?`,
      ...likeArgs,
      remaining,
    );
    for (const r of inboxRows) {
      const lane = String(r.lane);
      const th = threadsByLane.get(lane);
      let text = "";
      try {
        const parsed = JSON.parse(String(r.payload_json)) as { text?: unknown };
        text = typeof parsed.text === "string" ? parsed.text : "";
      } catch {
        text = "";
      }
      if (!text || !hasAllTerms(text, terms.all)) continue;
      const id = `input:${String(r.id)}`;
      if (seen.has(id)) continue;
      seen.add(id);
      hits.push({
        kind: "message",
        id,
        title: redact(th?.title || (lane === "console:main" ? "主对话" : lane)),
        snippet: makeSnippet(text, terms.all),
        ref: th ? `thread:${th.id}` : `lane:${lane}`,
        lane,
        ts: Number(r.ts),
      });
    }
  }

  return hits;
}

function searchPages(
  db: Db,
  terms: { all: string[]; long: string[]; short: string[] },
  perScopeLimit: number,
  agentHome?: string,
): SearchHit[] {
  if (agentHome) {
    try {
      syncPages({ db, agentHome });
    } catch {
      // best effort
    }
  }

  const where: string[] = [];
  const args: (string | number)[] = [];
  if (terms.long.length > 0) {
    where.push("pages_fts MATCH ?");
    args.push(ftsPhrase(terms.long));
  }
  for (const s of terms.short) {
    where.push("(pages_fts.body LIKE ? ESCAPE '\\' OR pages_fts.title LIKE ? ESCAPE '\\' OR pages_fts.path LIKE ? ESCAPE '\\')");
    const pat = escapeLike(s);
    args.push(pat, pat, pat);
  }
  if (where.length === 0) return [];

  try {
    const rows = db.all<Row>(
      `SELECT pages_fts.path, pages_fts.title, pages_fts.body,
              ${terms.long.length > 0 ? "snippet(pages_fts, 2, '', '', '…', 20)" : "NULL"} AS snip,
              p.mtime
         FROM pages_fts
         LEFT JOIN pages p ON p.path = pages_fts.path
        WHERE ${where.join(" AND ")}
        ${terms.long.length > 0 ? "ORDER BY rank" : "ORDER BY COALESCE(p.mtime, 0) DESC, pages_fts.path ASC"}
        LIMIT ?`,
      ...args,
      perScopeLimit,
    );

    return rows.map((r) => {
      const path = String(r.path);
      const title = r.title == null || !String(r.title).trim() ? path : String(r.title);
      const rawSnip = r.snip ? collapseWs(redact(String(r.snip))) : makeSnippet(String(r.body ?? ""), terms.all);
      return {
        kind: "page",
        id: path,
        title: redact(title),
        snippet: rawSnip || redact(title),
        ref: `page:${path}`,
        lane: null,
        ts: r.mtime == null ? null : Number(r.mtime),
      };
    });
  } catch {
    return [];
  }
}

function searchTasks(db: Db, terms: { all: string[] }, perScopeLimit: number): SearchHit[] {
  if (terms.all.length === 0) return [];
  const conds: string[] = [
    "NOT EXISTS (SELECT 1 FROM kv WHERE k = 'task.profile:' || tasks.id AND v = 'lens')",
  ];
  const args: (string | number)[] = [];
  for (const t of terms.all) {
    const pat = escapeLike(t);
    conds.push(
      "(id LIKE ? ESCAPE '\\' OR goal LIKE ? ESCAPE '\\' OR COALESCE(context, '') LIKE ? ESCAPE '\\' OR COALESCE(repo, '') LIKE ? ESCAPE '\\' OR COALESCE(error, '') LIKE ? ESCAPE '\\')",
    );
    args.push(pat, pat, pat, pat, pat);
  }

  const rows = db.all<Row>(
    `SELECT id, goal, status, repo, agent, error, context, ts, started, ended
       FROM tasks
      WHERE ${conds.join(" AND ")}
      ORDER BY COALESCE(ended, started, ts) DESC
      LIMIT ?`,
    ...args,
    perScopeLimit,
  );

  return rows.map((r) => {
    const id = String(r.id);
    const goal = redact(String(r.goal ?? ""));
    const combined = [goal, r.repo ? String(r.repo) : "", r.error ? String(r.error) : "", r.context ? String(r.context) : ""]
      .filter(Boolean)
      .join(" · ");
    return {
      kind: "task",
      id,
      title: `${id} · ${collapseWs(goal).slice(0, 100)}`,
      snippet: makeSnippet(combined, terms.all),
      ref: `task:${id}`,
      lane: `task:${id}`,
      ts: Number(r.ended ?? r.started ?? r.ts),
    };
  });
}

function searchMatters(db: Db, terms: { all: string[] }, perScopeLimit: number): SearchHit[] {
  if (terms.all.length === 0) return [];
  const conds: string[] = ["status != 'merged'"];
  const args: (string | number)[] = [];
  for (const t of terms.all) {
    const pat = escapeLike(t);
    conds.push(
      "(COALESCE(title, '') LIKE ? ESCAPE '\\' OR COALESCE(keys_json, '') LIKE ? ESCAPE '\\' OR COALESCE(close_condition, '') LIKE ? ESCAPE '\\')",
    );
    args.push(pat, pat, pat);
  }

  const rows = db.all<Row>(
    `SELECT id, title, status, board_stage, lane, keys_json, close_condition, last_activity_at, opened_at
       FROM matters
      WHERE ${conds.join(" AND ")}
      ORDER BY COALESCE(last_activity_at, opened_at, 0) DESC, id DESC
      LIMIT ?`,
    ...args,
    perScopeLimit,
  );

  return rows.map((r) => {
    const id = String(r.id);
    const title = redact(String(r.title ?? `事项 #${id}`));
    const extras = [
      r.board_stage ? `阶段:${String(r.board_stage)}` : `状态:${String(r.status)}`,
      r.close_condition ? String(r.close_condition) : "",
      r.keys_json ? String(r.keys_json) : "",
    ]
      .filter(Boolean)
      .join(" · ");
    return {
      kind: "matter",
      id,
      title,
      snippet: makeSnippet(`${title} · ${extras}`, terms.all),
      ref: `matter:${id}`,
      lane: r.lane == null ? null : String(r.lane),
      ts: r.last_activity_at != null ? Number(r.last_activity_at) : r.opened_at != null ? Number(r.opened_at) : null,
    };
  });
}

function searchRooms(db: Db, terms: { all: string[] }, perScopeLimit: number): SearchHit[] {
  if (terms.all.length === 0) return [];
  const hits: SearchHit[] = [];

  // 1) Rooms metadata (title, goal, repo)
  const roomConds: string[] = [];
  const roomArgs: (string | number)[] = [];
  for (const t of terms.all) {
    const pat = escapeLike(t);
    roomConds.push(
      "(title LIKE ? ESCAPE '\\' OR COALESCE(goal, '') LIKE ? ESCAPE '\\' OR COALESCE(repo, '') LIKE ? ESCAPE '\\')",
    );
    roomArgs.push(pat, pat, pat);
  }
  const roomRows = db.all<Row>(
    `SELECT id, title, goal, repo, status, updated_at
       FROM rooms
      WHERE ${roomConds.join(" AND ")}
      ORDER BY updated_at DESC
      LIMIT ?`,
    ...roomArgs,
    perScopeLimit,
  );
  for (const r of roomRows) {
    const id = String(r.id);
    const title = redact(String(r.title));
    const detail = [r.goal ? String(r.goal) : "", r.repo ? String(r.repo) : ""].filter(Boolean).join(" · ");
    hits.push({
      kind: "room",
      id,
      title,
      snippet: makeSnippet(detail || title, terms.all),
      ref: `room:${id}`,
      lane: `room:${id}`,
      ts: Number(r.updated_at),
    });
  }

  // 2) Room messages
  const msgConds: string[] = [];
  const msgArgs: (string | number)[] = [];
  for (const t of terms.all) {
    msgConds.push("m.text LIKE ? ESCAPE '\\'");
    msgArgs.push(escapeLike(t));
  }
  const msgRows = db.all<Row>(
    `SELECT m.id, m.room_id, m.author_label, m.text, m.ts, r.title AS room_title
       FROM room_messages m
       JOIN rooms r ON r.id = m.room_id
      WHERE ${msgConds.join(" AND ")}
      ORDER BY m.ts DESC, m.seq DESC
      LIMIT ?`,
    ...msgArgs,
    perScopeLimit,
  );
  for (const r of msgRows) {
    const roomId = String(r.room_id);
    const title = `${redact(String(r.room_title))} · ${redact(String(r.author_label))}`;
    hits.push({
      kind: "room_message",
      id: String(r.id),
      title,
      snippet: makeSnippet(String(r.text ?? ""), terms.all),
      ref: `room:${roomId}`,
      lane: `room:${roomId}`,
      ts: Number(r.ts),
    });
  }

  return hits;
}

function asLocalKb(kbNodes?: KbNodeTransport): LocalKbTransport | undefined {
  if (!kbNodes) return undefined;
  const cand = kbNodes as Partial<LocalKbTransport>;
  return typeof cand.withLocalDb === "function" ? (cand as LocalKbTransport) : undefined;
}

function searchKbLocal(
  kbDb: DatabaseSync,
  rawQuery: string,
  terms: { all: string[] },
  perScopeLimit: number,
  includeLegacy: boolean,
): SearchHit[] {
  const hits: SearchHit[] = [];
  const seen = new Set<string>();
  const artMetaStmt = kbDb.prepare(
    "SELECT id, title, summary, lifecycle_status, mtime FROM artifacts WHERE id = ?",
  );

  // 1) Primary FTS + ontology-boosted KB search (canonical default; post-filter guards Wave 1-0 & post-curation alike).
  try {
    const searchOpts = {
      scope: "owner" as const,
      limit: Math.min(perScopeLimit * 3, 120),
      ...(includeLegacy ? { includeLegacy: true, includeSuperseded: true } : {}),
    } as Parameters<typeof searchKb>[2];
    const res = searchKb(kbDb, rawQuery, searchOpts);
    for (const h of res.hits) {
      if (hits.length >= perScopeLimit) break;
      if (seen.has(h.artifact_id)) continue;
      const meta = artMetaStmt.get(h.artifact_id) as
        | { id: string; title: string; summary: string; lifecycle_status?: string; mtime?: number }
        | undefined;
      const lifecycle = String(meta?.lifecycle_status ?? "canonical");
      if (!includeLegacy && lifecycle !== "canonical") continue;
      seen.add(h.artifact_id);
      const mtime = Number(meta?.mtime ?? 0);
      hits.push({
        kind: "kb_doc",
        id: h.artifact_id,
        title: redact(h.title || meta?.title || h.artifact_id),
        snippet: makeSnippet(h.snippet || h.heading || meta?.summary || h.title, terms.all),
        ref: `kb:${h.artifact_id}`,
        lane: null,
        ts: Number.isFinite(mtime) && mtime > 0 ? mtime : null,
      });
    }
  } catch {
    // Fall back to title/summary LIKE match below
  }

  // 2) Fallback LIKE match on artifact title/summary for short terms or title-only matches.
  if (hits.length < perScopeLimit && terms.all.length > 0) {
    try {
      const conds: string[] = [];
      const args: (string | number)[] = [];
      if (!includeLegacy) {
        conds.push("lifecycle_status = 'canonical'");
      }
      for (const t of terms.all) {
        const pat = escapeLike(t);
        conds.push("(title LIKE ? ESCAPE '\\' OR summary LIKE ? ESCAPE '\\')");
        args.push(pat, pat);
      }
      const rows = kbDb
        .prepare(
          `SELECT id, title, summary, mtime
             FROM artifacts
            WHERE ${conds.join(" AND ")}
            ORDER BY mtime DESC, id ASC
            LIMIT ?`,
        )
        .all(...args, perScopeLimit) as unknown as { id: string; title: string; summary: string; mtime: number }[];
      for (const r of rows) {
        if (hits.length >= perScopeLimit) break;
        const id = String(r.id);
        if (seen.has(id)) continue;
        seen.add(id);
        const mtime = Number(r.mtime ?? 0);
        hits.push({
          kind: "kb_doc",
          id,
          title: redact(String(r.title || id)),
          snippet: makeSnippet(String(r.summary || r.title || ""), terms.all),
          ref: `kb:${id}`,
          lane: null,
          ts: Number.isFinite(mtime) && mtime > 0 ? mtime : null,
        });
      }
    } catch {
      // ignore if schema unavailable
    }
  }

  return hits;
}

async function searchKbDocs(
  kbNodes: KbNodeTransport | undefined,
  rawQuery: string,
  terms: { all: string[] },
  perScopeLimit: number,
  includeLegacy: boolean,
): Promise<SearchHit[]> {
  if (!kbNodes) return [];
  const localKb = asLocalKb(kbNodes);
  if (localKb) {
    try {
      const localHits = localKb.withLocalDb((kbDb) =>
        searchKbLocal(kbDb, rawQuery, terms, perScopeLimit, includeLegacy),
      );
      if (localHits !== undefined) return localHits;
    } catch {
      // fall through to remote KB node if any
    }
  }
  const target = kbNodes.kbNode();
  if (!target) return [];
  try {
    const res = await kbNodes.request(
      target.deviceId,
      "POST",
      "/node/v1/kb/query",
      {
        tool: "kb_search",
        args: {
          query: rawQuery,
          limit: perScopeLimit,
          rows: true,
          ...(includeLegacy ? { include_legacy: true, include_superseded: true } : {}),
        },
        scope: "owner",
        client: "untread-search",
      },
      8_000,
    );
    if (res.status !== 200) return [];
    const parsed = KbQueryRes.safeParse(res.body);
    if (!parsed.success || !parsed.data.ok || !Array.isArray(parsed.data.rows)) return [];
    const out: SearchHit[] = [];
    for (const row of parsed.data.rows) {
      if (out.length >= perScopeLimit) break;
      const aid = typeof row.artifact_id === "string" ? row.artifact_id : typeof row.id === "string" ? row.id : "";
      if (!aid) continue;
      if (!includeLegacy && typeof row.lifecycle_status === "string" && row.lifecycle_status !== "canonical") {
        continue;
      }
      const title = typeof row.title === "string" ? row.title : aid;
      const snippet = typeof row.snippet === "string" ? row.snippet : typeof row.summary === "string" ? row.summary : title;
      const mtime = typeof row.mtime === "number" && Number.isFinite(row.mtime) ? row.mtime : null;
      out.push({
        kind: "kb_doc",
        id: aid,
        title: redact(title),
        snippet: makeSnippet(snippet, terms.all),
        ref: `kb:${aid}`,
        lane: null,
        ts: mtime,
      });
    }
    return out;
  } catch {
    return [];
  }
}

export function searchRoutes(d: SearchRouteDeps): SearchRoute[] {
  const { db } = d;
  return [
    {
      method: "GET",
      path: "/api/v1/search",
      fn: async (req, c) => {
        if (c.role !== "client") return bad("only a client device", 403);
        const q = parse(SearchQuery, req.query);
        if (!q) return bad("q is 1–200 chars; scope is all|messages|pages|tasks|matters|rooms|kb; limit is 1–100");

        const scope: SearchScope = q.scope ?? "all";
        const limit = q.limit ?? DEFAULT_LIMIT;
        const terms = splitTerms(q.q);
        if (terms.all.length === 0) {
          const empty: SearchRes = { q: q.q, scope, hits: [], total: 0, truncated: false };
          return { status: 200, body: empty };
        }

        const perScopeLimit = scope === "all" ? Math.min(limit, 30) : Math.min(limit + 1, 101);
        const rawHits: SearchHit[] = [];

        if (scope === "kb") {
          const includeLegacy = q.include_legacy === "1" || q.include_legacy === "true";
          rawHits.push(...(await searchKbDocs(d.kbNodes, q.q, terms, perScopeLimit, includeLegacy)));
        } else {
          // Invariant: scope=all MUST NOT query KB or emit `kb:` refs.
          db.tx(() => {
            const threadsByLane = scope === "all" || scope === "messages" ? threadLookup(db) : new Map();
            if (scope === "all" || scope === "messages") {
              rawHits.push(...searchMessages(db, terms, perScopeLimit, threadsByLane));
            }
            if (scope === "all" || scope === "pages") {
              rawHits.push(...searchPages(db, terms, perScopeLimit, d.agentHome?.()));
            }
            if (scope === "all" || scope === "tasks") {
              rawHits.push(...searchTasks(db, terms, perScopeLimit));
            }
            if (scope === "all" || scope === "matters") {
              rawHits.push(...searchMatters(db, terms, perScopeLimit));
            }
            if (scope === "all" || scope === "rooms") {
              rawHits.push(...searchRooms(db, terms, perScopeLimit));
            }
          });
        }

        rawHits.sort((a, b) => (b.ts ?? 0) - (a.ts ?? 0));
        const total = rawHits.length;
        const hits = rawHits.slice(0, limit);
        const body: SearchRes = {
          q: q.q,
          scope,
          hits,
          total,
          truncated: total > limit,
        };
        return { status: 200, body };
      },
    },
  ];
}
