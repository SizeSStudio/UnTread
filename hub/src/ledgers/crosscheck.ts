// 互参账本 (DESIGN §参2): several views of one thing side by side — facts, AI reasoning, lens readings, body, others'
// words, mine; every slot optional. Written once and frozen (frozen_hash over the content, prompt_version for the
// method); afterwards only my revisit is added. New in W5 (core had only readings.notice), so nothing is ported.
// It isn't a job of its own: the main agent writes one with crosscheck_submit inside the existing rhythm (opening a
// matter, outlooks, reviews, matter close, or when I ask), and it never takes from the proactive quota ※.
import { createHash } from "node:crypto";
import { all, emit, one, run, tx } from "../db/ambient.ts";
import { log } from "../log.ts";

type Row = Record<string, any>;
/** the method's version; bump it when crosscheck_submit's guidance or fields change (§参2: compare across versions) */
export const CROSSCHECK_PROMPT_VERSION = "cc-1";
export const CROSSCHECK_KINDS = ["matter", "outlook", "review", "habit", "relation", "body", "ad_hoc"] as const;
export const SLOTS = ["facts", "ai", "lens", "body", "others", "mine"] as const;

export interface CrosscheckInput {
  kind: (typeof CROSSCHECK_KINDS)[number];
  matterId?: number | null; outlookId?: number | null; personId?: number | null;
  question?: string | null;
  sources: { slot: string; refs: string[] }[];
  readingIds?: number[];
  agreements?: string | null; divergences?: string | null; blindSpots?: string | null; suggestion?: string | null;
  /** 取信: what couldn't be settled, as "A (where, when) vs B (where, when)" */
  disputes?: { a: { ref: string; date?: string | null }; b: { ref: string; date?: string | null }; note?: string | null }[];
  runId?: string | null;
}

export class CrosscheckError extends Error {
  readonly status: 400 | 404 | 409;
  constructor(msg: string, status: 400 | 404 | 409) { super(msg); this.status = status; }
}

const clip = (s: string | null | undefined, n: number) => (s && s.trim() ? s.trim().slice(0, n) : null);

/** the frozen part: everything but the revisit */
function frozenOf(r: { kind: string; matter_id: unknown; outlook_id: unknown; person_id: unknown; question: unknown; prompt_version: unknown; sources_json: unknown; reading_ids_json: unknown; agreements: unknown; divergences: unknown; blind_spots: unknown; suggestion: unknown; disputes_json: unknown }) {
  return createHash("sha256").update(JSON.stringify([r.kind, r.matter_id, r.outlook_id, r.person_id, r.question, r.prompt_version, r.sources_json,
    r.reading_ids_json, r.agreements, r.divergences, r.blind_spots, r.suggestion, r.disputes_json])).digest("hex");
}

export function submitCrosscheck(o: CrosscheckInput): number {
  if (!CROSSCHECK_KINDS.includes(o.kind)) throw new CrosscheckError(`kind 只能是 ${CROSSCHECK_KINDS.join(" / ")}`, 400);
  const sources = o.sources
    .filter((s) => (SLOTS as readonly string[]).includes(s.slot))
    .map((s) => ({ slot: s.slot, refs: s.refs.map(String).filter(Boolean).slice(0, 30).map((x) => x.slice(0, 120)) }));
  if (!sources.length) throw new CrosscheckError(`至少写一面：${SLOTS.join(" / ")}`, 400);
  if (!o.agreements?.trim() && !o.divergences?.trim() && !o.blindSpots?.trim())
    throw new CrosscheckError("对得上、对不上、缺了哪面，至少写一样", 400);
  const readingIds = [...new Set((o.readingIds ?? []).filter((n) => Number.isInteger(n) && n > 0))];
  for (const id of readingIds) if (!one("SELECT 1 FROM readings WHERE id=?", id)) throw new CrosscheckError(`没有解读 #${id}`, 400);
  const row = {
    kind: o.kind, matter_id: o.matterId ?? null, outlook_id: o.outlookId ?? null, person_id: o.personId ?? null,
    question: clip(o.question, 1000), prompt_version: CROSSCHECK_PROMPT_VERSION, sources_json: JSON.stringify(sources),
    reading_ids_json: readingIds.length ? JSON.stringify(readingIds) : null,
    agreements: clip(o.agreements, 4000), divergences: clip(o.divergences, 4000), blind_spots: clip(o.blindSpots, 2000),
    suggestion: clip(o.suggestion, 1000),
    disputes_json: o.disputes?.length ? JSON.stringify(o.disputes.slice(0, 20)) : null,
  };
  const id = tx(() => {
    const id = Number(run(`INSERT INTO crosschecks(ts, kind, matter_id, outlook_id, person_id, question, prompt_version, sources_json, reading_ids_json,
        agreements, divergences, blind_spots, suggestion, disputes_json, frozen_hash, run_id) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
      Date.now(), row.kind, row.matter_id, row.outlook_id, row.person_id, row.question, row.prompt_version, row.sources_json, row.reading_ids_json,
      row.agreements, row.divergences, row.blind_spots, row.suggestion, row.disputes_json, frozenOf(row), o.runId ?? null).lastInsertRowid);
    emit("crosscheck", id);
    return id;
  });
  log("crosscheck", "submitted", { id, kind: o.kind, slots: sources.map((s) => s.slot).join(",") });
  return id;
}

export interface SideBySideCrosscheckInput {
  kind?: string;
  question: string;
  matterId?: number | null;
  readingId?: number | null;
  factsSummary: string;
  lensSummary?: string | null;
  agreements?: string | null;
  divergences?: string | null;
  blindSpots?: string | null;
  suggestion?: string | null;
}

/**
 * Create a frozen side-by-side crosscheck (facts + optional lens reading) from owner UI input.
 * Auto-derives calm, plain-Chinese agreements / divergences / blind_spots / suggestion when omitted
 * (DESIGN §参2: honest about missing slots, never proposes widening or new data sources).
 */
export function createSideBySideCrosscheck(o: SideBySideCrosscheckInput): number {
  const question = o.question.trim();
  const facts = o.factsSummary.trim();
  if (!question) throw new CrosscheckError("question 不能为空", 400);
  if (!facts) throw new CrosscheckError("facts_summary 不能为空", 400);

  const kind = (o.kind?.trim() || (o.matterId ? "matter" : "ad_hoc")) as (typeof CROSSCHECK_KINDS)[number];
  if (!CROSSCHECK_KINDS.includes(kind)) throw new CrosscheckError(`kind 只能是 ${CROSSCHECK_KINDS.join(" / ")}`, 400);

  let lensSummary = o.lensSummary?.trim() || "";
  const readingIds: number[] = [];
  if (o.readingId != null) {
    if (!Number.isInteger(o.readingId) || o.readingId <= 0) throw new CrosscheckError("reading_id 不对", 400);
    const r = one("SELECT id, lens, method, reading, notice_json FROM readings WHERE id=?", o.readingId);
    if (!r) throw new CrosscheckError(`没有解读 #${o.readingId}`, 404);
    readingIds.push(o.readingId);
    if (!lensSummary) {
      let noticeText = "";
      try {
        const arr = JSON.parse(String(r.notice_json ?? "[]"));
        if (Array.isArray(arr) && arr.length) noticeText = arr.map(String).join("；");
      } catch { /* ignore */ }
      const snippet = noticeText || String(r.reading ?? "").replace(/\s+/g, " ").trim().slice(0, 200);
      lensSummary = snippet ? `[${r.lens}${r.method ? `·${r.method}` : ""}] ${snippet}` : `引用解读 #${o.readingId}`;
    }
  }

  const sources: { slot: string; refs: string[] }[] = [
    { slot: "facts", refs: [facts.slice(0, 120), ...(o.matterId ? [`matter:${o.matterId}`] : [])] },
  ];
  if (readingIds.length || lensSummary) {
    sources.push({
      slot: "lens",
      refs: [...readingIds.map((id) => `reading:${id}`), ...(lensSummary ? [lensSummary.slice(0, 120)] : [])],
    });
  }

  const agreements =
    o.agreements?.trim() ||
    (lensSummary
      ? `事实侧记录：「${facts.slice(0, 160)}」；镜头侧参考：「${lensSummary.slice(0, 160)}」。可先对照两面在时间节点与当前节奏上的呼应处。`
      : `当前记录的事实侧线索：「${facts.slice(0, 180)}」。`);
  const divergences =
    o.divergences?.trim() ||
    (lensSummary
      ? "事实线索与镜头视角各自独立，若有体感出入先如实留档，待约定节点结合实际结果再回看，不强行凑一致。"
      : null);
  const blindSpots =
    o.blindSpots?.trim() ||
    (lensSummary
      ? "本次仅对照了事实与镜头两面，尚未纳入近期身体节律记录、相关人原话或后续进展反馈，回看时可结合亲身经历补全。"
      : "本次仅记录了事实侧线索，尚未对照镜头参考、近期身体状态或相关人原话。");
  const suggestion =
    o.suggestion?.trim() ||
    "先选一个最小、可验证的现实小步推进，到回看时记录真实感受（「说中了 / 一般 / 还没到」都算数）。";

  return submitCrosscheck({
    kind,
    matterId: o.matterId ?? null,
    question,
    sources,
    readingIds,
    agreements,
    divergences,
    blindSpots,
    suggestion,
  });
}

/** my feeling and words; the frozen part stays. A second revisit adds to the words, it doesn't replace them. */
export function revisitCrosscheck(id: number, o: { feeling: "resonant" | "neutral" | "not_yet"; text?: string }): Row {
  return tx(() => {
    const cur = one("SELECT * FROM crosschecks WHERE id=?", id);
    if (!cur) throw new CrosscheckError(`没有互参 #${id}`, 404);
    const words = o.text?.trim() ? (cur.owner_words ? `${cur.owner_words}\n${o.text.trim()}` : o.text.trim()).slice(-8000) : cur.owner_words;
    run("UPDATE crosschecks SET status='revisited', feeling=?, owner_words=?, revisited_at=? WHERE id=?", o.feeling, words ?? null, Date.now(), id);
    emit("crosscheck", id);
    return one("SELECT * FROM crosschecks WHERE id=?", id);
  });
}

/** still the same as when it was written? (tests, and a check the client may show) */
export const crosscheckIntact = (r: Row) => frozenOf(r as never) === r.frozen_hash;

export function crosschecksList(o: { kind?: string; matterId?: number; before?: number; limit?: number }): Row[] {
  const w: string[] = [], a: unknown[] = [];
  if (o.kind) { w.push("kind=?"); a.push(o.kind); }
  if (o.matterId) { w.push("matter_id=?"); a.push(o.matterId); }
  if (o.before) { w.push("id<?"); a.push(o.before); }
  return all(`SELECT * FROM crosschecks ${w.length ? `WHERE ${w.join(" AND ")}` : ""} ORDER BY id DESC LIMIT ?`, ...(a as never[]), o.limit ?? 50);
}

/** for review / outlook prompts: the period's crosschecks, short */
export function crosschecksText(o: { from: number; to: number; matterId?: number }): string {
  const rows = o.matterId
    ? all("SELECT * FROM crosschecks WHERE matter_id=? ORDER BY id", o.matterId)
    : all("SELECT * FROM crosschecks WHERE ts BETWEEN ? AND ? ORDER BY id", o.from, o.to);
  return rows.map((r) => `- 互参 #${r.id}（${r.kind}${r.question ? `：${String(r.question).slice(0, 60)}` : ""}）${r.divergences ? `对不上：${String(r.divergences).slice(0, 200)}` : ""}${r.feeling ? `；我回看：${r.feeling}${r.owner_words ? `「${String(r.owner_words).slice(0, 120)}」` : ""}` : ""}`).join("\n");
}

/**
 * GET /api/v1/disagreements — 对不上 in one place: self items that contradict endorsed ones, proposals held because
 * what I said and what I do differ, crosscheck disputes. A dispute counts as unsettled until I revisit that crosscheck ※.
 */
export function disagreements(): { self_items: Row[]; held: Row[]; disputes: Row[] } {
  return {
    self_items: all("SELECT * FROM self_items WHERE mismatch_json IS NOT NULL AND mismatch_json NOT IN ('', '[]') AND status IN ('candidate','endorsed','seeing_off') ORDER BY updated_at DESC, id DESC LIMIT 100"),
    held: all("SELECT * FROM proposals WHERE status='held' ORDER BY id DESC LIMIT 100"),
    disputes: all("SELECT * FROM crosschecks WHERE disputes_json IS NOT NULL AND disputes_json NOT IN ('', '[]') AND status <> 'revisited' ORDER BY id DESC LIMIT 100"),
  };
}
