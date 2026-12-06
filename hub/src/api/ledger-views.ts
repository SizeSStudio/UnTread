// Views of the W5 entities (protocol/api/entities.ts W5_ENTITY_DATA, 04 §10.1): read once here for GET, the pump and
// write answers alike. JSON columns go out parsed; ids are strings, foreign keys numbers. Free text a model wrote is
// redacted on the way out like run errors are. Who may see which is PRIVACY in protocol/api/ledgers.ts: views.ts's
// visibleTo is the wall, this file only shapes rows.
import {
  ChartData, MatterBoardStage, W5_ENTITY_NAMES, type Body, type Crosscheck, type Event, type Matter, type MatterOp, type Note, type Outlook, type Reading,
  type Review, type Revisit, type SelfItem, type Suggestion, type Tidy, type Timer, type W5EntityName,
} from "../../../protocol/api/entities.ts";
import { PRIVACY, type Privacy } from "../../../protocol/api/ledgers.ts";
import type { Db, Row } from "../db/db.ts";
import { redact } from "../tools/redact.ts";
import { blobRef } from "./views.ts";

const str = (v: unknown): string | null => (v === null || v === undefined ? null : String(v));
const int = (v: unknown): number | null => (v === null || v === undefined || v === "" ? null : Number(v));
const red = (v: unknown): string | null => (v === null || v === undefined ? null : redact(String(v)));
function json<T>(v: unknown, dflt: T): T {
  if (typeof v !== "string" || !v) return dflt;
  try { return (JSON.parse(v) ?? dflt) as T; } catch { return dflt; }
}
const strs = (v: unknown): string[] => { const a = json<unknown>(v, []); return Array.isArray(a) ? a.map(String) : []; };
const ints = (v: unknown): number[] => { const a = json<unknown>(v, []); return Array.isArray(a) ? a.map(Number).filter(Number.isFinite) : []; };
const boardStageOf = (v: unknown): Matter["board_stage"] => {
  if (typeof v !== "string" || !v) return null;
  const parsed = MatterBoardStage.safeParse(v);
  return parsed.success ? parsed.data : null;
};

export const eventView = (r: Row): Event => ({
  id: String(r.id), ts: Number(r.ts), source: String(r.source), ref: String(r.ref), place: str(r.place), actor: str(r.actor),
  kind: String(r.kind), level: String(r.level), summary: String(r.summary), link: str(r.link), domain: str(r.domain),
  matter_id: int(r.matter_id), topic: str(r.topic), state: String(r.state), done_at: int(r.done_at), done_by: str(r.done_by),
});

export function matterView(db: Db, r: Row, counts = true): Matter {
  const m: Matter = {
    id: String(r.id), title: str(r.title), domain: str(r.domain), lane: str(r.lane), status: String(r.status),
    close_condition: str(r.close_condition), keys: strs(r.keys_json), parent_id: int(r.parent_id), merged_into: int(r.merged_into),
    paused_at: int(r.paused_at), last_activity_at: int(r.last_activity_at), opened_at: int(r.opened_at), closed_at: int(r.closed_at),
    reviewed_at: int(r.reviewed_at),
    board_stage: boardStageOf(r.board_stage),
  };
  if (!counts) return m;
  const id = Number(r.id);
  const childIds = db
    .all<{ id: number }>("SELECT id FROM matters WHERE parent_id = ? AND status NOT IN ('merged','done','dropped')", id)
    .map((x) => Number(x.id));
  const fam = [id, ...childIds];
  const qs = fam.map(() => "?").join(",");
  const openAsks = Number(
    db.one<{ n: number }>(`SELECT COUNT(*) AS n FROM events WHERE matter_id IN (${qs}) AND state = 'open' AND level IN ('reply','decide')`, ...fam)?.n ?? 0,
  );
  const pendingApprs = Number(
    db.one<{ n: number }>(`SELECT COUNT(*) AS n FROM approvals WHERE matter_id IN (${qs}) AND status = 'pending'`, ...fam)?.n ?? 0,
  );
  const waitMeCount = openAsks + pendingApprs;
  const waitThemCount = Number(
    db.one<{ n: number }>(`SELECT COUNT(*) AS n FROM events WHERE matter_id IN (${qs}) AND state = 'open' AND level = 'watch'`, ...fam)?.n ?? 0,
  );
  const isClosed = ["done", "dropped", "merged", "reviewed"].includes(String(r.status));
  const waitingOn: "me" | "them" | "both" | null = isClosed
    ? null
    : waitMeCount > 0 && waitThemCount > 0
      ? "both"
      : waitMeCount > 0
        ? "me"
        : waitThemCount > 0
          ? "them"
          : null;

  let waitSince: number | null = null;
  if (!isClosed && waitThemCount > 0) {
    waitSince = int(db.one<{ t: number | null }>(`SELECT MIN(ts) AS t FROM events WHERE matter_id IN (${qs}) AND state = 'open' AND level = 'watch'`, ...fam)?.t);
  } else if (!isClosed && waitMeCount > 0) {
    const evTs = int(db.one<{ t: number | null }>(`SELECT MIN(ts) AS t FROM events WHERE matter_id IN (${qs}) AND state = 'open' AND level IN ('reply','decide')`, ...fam)?.t);
    const apTs = int(db.one<{ t: number | null }>(`SELECT MIN(ts) AS t FROM approvals WHERE matter_id IN (${qs}) AND status = 'pending'`, ...fam)?.t);
    const candidates = [evTs, apTs].filter((x): x is number => x != null);
    waitSince = candidates.length ? Math.min(...candidates) : null;
  }

  let waitSummary: string | null = null;
  if (!isClosed) {
    const topAppr = pendingApprs > 0
      ? db.one<{ title: string | null }>(`SELECT title FROM approvals WHERE matter_id IN (${qs}) AND status = 'pending' ORDER BY ts DESC, id DESC LIMIT 1`, ...fam)
      : undefined;
    if (topAppr?.title) {
      waitSummary = red(String(topAppr.title).replace(/\s+/g, " ").trim())?.slice(0, 80) ?? null;
    } else if (openAsks > 0) {
      const topAsk = db.one<{ actor: string | null; summary: string }>(
        `SELECT actor, summary FROM events WHERE matter_id IN (${qs}) AND state = 'open' AND level IN ('reply','decide')
          ORDER BY CASE level WHEN 'decide' THEN 0 ELSE 1 END, ts DESC, id DESC LIMIT 1`,
        ...fam,
      );
      if (topAsk) {
        const line = `${topAsk.actor ? `${topAsk.actor}：` : ""}${String(topAsk.summary ?? "").replace(/\s+/g, " ").trim()}`;
        waitSummary = red(line)?.slice(0, 80) ?? null;
      }
    } else if (waitThemCount > 0) {
      const topWatch = db.one<{ actor: string | null; summary: string }>(
        `SELECT actor, summary FROM events WHERE matter_id IN (${qs}) AND state = 'open' AND level = 'watch' ORDER BY ts DESC, id DESC LIMIT 1`,
        ...fam,
      );
      if (topWatch) {
        const line = `${topWatch.actor ? `${topWatch.actor}：` : ""}${String(topWatch.summary ?? "").replace(/\s+/g, " ").trim()}`;
        waitSummary = red(line)?.slice(0, 80) ?? null;
      }
    }
  }

  const tag = `%"m${id}"%`;
  const autoOps = db.all<{ id: number; kind: string; undo_json: string | null; undone_at: number | null }>(
    "SELECT id, kind, undo_json, undone_at FROM matter_ops WHERE by = 'auto_tidy' AND touches_json LIKE ? ORDER BY id DESC LIMIT 10",
    tag,
  );
  const autoCreated = autoOps.some((o) => o.kind === "auto_create" && o.undone_at == null);
  const latestOp = db.one<{ id: number; by: string; undo_json: string | null }>(
    "SELECT id, by, undo_json FROM matter_ops WHERE undone_at IS NULL AND touches_json LIKE ? ORDER BY id DESC LIMIT 1",
    tag,
  );
  const lastAutoOpId = latestOp && latestOp.by === "auto_tidy" && latestOp.undo_json != null ? String(latestOp.id) : null;

  return {
    ...m,
    open_events: openAsks,
    children: childIds.length,
    waiting_on: waitingOn,
    wait_me_count: waitMeCount,
    wait_them_count: waitThemCount,
    wait_since: waitSince,
    wait_summary: waitSummary,
    auto_created: autoCreated,
    last_auto_op_id: lastAutoOpId,
  };
}

export const matterOpView = (r: Row): MatterOp => ({
  id: String(r.id), ts: Number(r.ts), kind: String(r.kind), summary: str(r.summary), why: str(r.why), by: String(r.by),
  review_id: int(r.review_id), touches: strs(r.touches_json), undoable: !!r.undo_json && r.undone_at == null,
  undone_at: int(r.undone_at), undone_by: str(r.undone_by),
});

/** followup timers only: schedule / task timers are internal (04 §10.1) → undefined. */
export const timerView = (r: Row): Timer | undefined => r.kind !== "followup" ? undefined : ({
  id: String(r.id), kind: String(r.kind), lane: str(r.lane), due_at: Number(r.due_at), note: str(r.note), status: String(r.status),
  created_by: str(r.created_by), matter_id: int(r.matter_id), task_id: str(r.task_id), fired_at: int(r.fired_at), ts: int(r.ts),
});

export const suggestionView = (r: Row): Suggestion => ({
  id: String(r.id), ts: Number(r.ts), origin: String(r.origin), text: redact(String(r.text)), why_now: red(r.why_now),
  opener: red(r.opener), domain: String(r.domain), matter_id: int(r.matter_id), refs: strs(r.refs_json), status: String(r.status),
  decided_at: int(r.decided_at),
});

/** The options a tidy question offers; filled in by ledgers/tidy.ts (it knows the kinds) so views stay free of it. */
let tidyOptions: (r: Row) => { a: string; label: string }[] = () => [];
let tidyText: (r: Row) => string | null = () => null;
export const setTidyOptions = (fn: typeof tidyOptions, text?: typeof tidyText) => { tidyOptions = fn; if (text) tidyText = text; };

export const tidyView = (r: Row): Tidy => ({
  id: String(r.id), kind: String(r.kind), prio: Number(r.prio), why: red(r.why), data: json<unknown>(r.data_json, null),
  origin: String(r.origin), status: String(r.status), snooze_until: int(r.snooze_until), created_at: int(r.created_at),
  decided_at: int(r.decided_at), decided_by: str(r.decided_by), action: str(r.action), op_id: int(r.op_id),
  options: r.status === "pending" || r.status === "shown" ? tidyOptions(r) : [],
  text: tidyText(r),
});

const revisitView = (r: Row, claims: boolean): Revisit => ({
  id: String(r.id), ...(claims ? { claim_idx: int(r.claim_idx) } : {}), ts: int(r.ts), text: str(r.text), feeling: str(r.feeling), src: str(r.src),
});

/** The lens display names & method labels; lens/lens.ts fills them (LENSES) so this file doesn't import the engine. */
let lensName: (id: string) => string | null = () => null;
let lensMethodName: (lens: string, method: string) => string | null = () => null;
export const setLensNames = (fn: typeof lensName) => { lensName = fn; };
export const setLensMethodNames = (fn: typeof lensMethodName) => { lensMethodName = fn; };

export function readingView(db: Db, blobs: string, r: Row): Reading {
  const claims = json<unknown>(r.claims_json, []);
  const rawChart = json<unknown>(r.chart_data_json, undefined);
  const parsedChart = rawChart !== undefined ? ChartData.safeParse(rawChart) : undefined;
  const chartData = parsedChart?.success ? parsedChart.data : undefined;
  const interpMode = typeof r.interpretation_mode === "string" && r.interpretation_mode.trim() ? r.interpretation_mode.trim() : undefined;
  const methodStr = str(r.method);
  const methodLabel = methodStr ? lensMethodName(String(r.lens), methodStr) ?? undefined : undefined;
  return {
    id: String(r.id), ts: Number(r.ts), lens: String(r.lens), lens_name: lensName(String(r.lens)), method: methodStr,
    profile_version: str(r.profile_version), question: str(r.question), horizon: str(r.horizon), period: str(r.period),
    matter_id: int(r.matter_id), outlook_id: int(r.outlook_id), reading: str(r.reading), notice: strs(r.notice_json),
    claims: Array.isArray(claims)
      ? claims.filter((c) => c && typeof c === "object" && typeof (c as { claim?: unknown }).claim === "string").map((c) => {
          const x = c as { claim: string; revisit_at?: unknown; look_for?: unknown };
          return { claim: x.claim, revisit_at: str(x.revisit_at), look_for: str(x.look_for) };
        })
      : [],
    chart_ref: blobRef(blobs, r.chart_ref), frozen_hash: str(r.frozen_hash), status: String(r.status), error: red(r.error),
    requested_by: str(r.requested_by), done_at: int(r.done_at),
    revisits: db.all<Row>("SELECT * FROM reading_revisits WHERE reading_id = ? ORDER BY ts, id", Number(r.id)).map((x) => revisitView(x, true)),
    ...(chartData ? { chart_data: chartData } : {}),
    ...(interpMode ? { interpretation_mode: interpMode } : {}),
    ...(methodLabel ? { method_label: methodLabel } : {}),
  };
}

export const crosscheckView = (r: Row): Crosscheck => ({
  id: String(r.id), ts: Number(r.ts), kind: String(r.kind), matter_id: int(r.matter_id), outlook_id: int(r.outlook_id),
  person_id: int(r.person_id), question: str(r.question), prompt_version: str(r.prompt_version),
  sources: json<unknown[]>(r.sources_json, []).filter((s): s is { slot: unknown; refs: unknown } => !!s && typeof s === "object")
    .map((s) => ({ slot: String(s.slot), refs: Array.isArray(s.refs) ? s.refs.map(String) : [] })),
  reading_ids: ints(r.reading_ids_json), agreements: str(r.agreements), divergences: str(r.divergences),
  blind_spots: str(r.blind_spots), suggestion: str(r.suggestion), disputes: json<unknown[]>(r.disputes_json, []),
  frozen_hash: String(r.frozen_hash), status: String(r.status), feeling: str(r.feeling), owner_words: str(r.owner_words),
  revisited_at: int(r.revisited_at),
});

export const outlookView = (db: Db, r: Row): Outlook => ({
  id: String(r.id), horizon: String(r.horizon), period: String(r.period), lane: str(r.lane), parent_id: int(r.parent_id),
  text: String(r.text), why_refs: strs(r.why_refs_json), look_for: str(r.look_for), revisit_at: str(r.revisit_at),
  reading_ids: ints(r.reading_ids_json), frozen_hash: str(r.frozen_hash), status: String(r.status), matter_id: int(r.matter_id),
  ts: Number(r.ts),
  revisits: db.all<Row>("SELECT * FROM outlook_revisits WHERE outlook_id = ? ORDER BY ts, id", Number(r.id)).map((x) => revisitView(x, false)),
});

export const reviewView = (r: Row): Review => ({
  id: String(r.id), kind: String(r.kind), period: String(r.period), matter_id: int(r.matter_id), facts: str(r.facts),
  owner_words: strs(r.owner_words_json), agent_notes: str(r.agent_notes), status: String(r.status), delivery: str(r.delivery), ts: int(r.ts),
});

export const selfItemView = (r: Row): SelfItem => ({
  id: String(r.id), kind: String(r.kind), side: str(r.side), text: String(r.text), status: String(r.status),
  evidence: strs(r.evidence_json), owner_said: Number(r.owner_said) === 1, mismatch: ints(r.mismatch_json),
  first_seen: int(r.first_seen), last_seen: int(r.last_seen), updated_at: int(r.updated_at), note: str(r.note),
});

export const bodyView = (r: Row): Body => ({
  id: String(r.id), ts: Number(r.ts), date: String(r.date), kind: String(r.kind), summary: String(r.summary),
  metrics: json<Record<string, unknown> | null>(r.metrics_json, null), source: String(r.source), raw_ref: str(r.raw_ref),
  confirmed: Number(r.confirmed) === 1, note: str(r.note),
});

export const noteView = (r: Row): Note => ({
  id: String(r.id), ts: int(r.ts), text: String(r.text), domain: str(r.domain), matter_id: int(r.matter_id),
  people: strs(r.people_json), src: str(r.src),
});

/** W5 entities whose view is here; learned, proposal and config are W5b's (views.ts). */
export type LedgerEntityName = Exclude<W5EntityName, "learned" | "proposal" | "config">;
/** The table behind each of them (views.ts sourceOf reads it). */
export const LEDGER_SOURCE: Record<LedgerEntityName, { sql: string; key: (ref: string) => string | number }> = {
  event: { sql: "SELECT * FROM events WHERE id = ?", key: Number },
  matter: { sql: "SELECT * FROM matters WHERE id = ?", key: Number },
  matter_op: { sql: "SELECT * FROM matter_ops WHERE id = ?", key: Number },
  timer: { sql: "SELECT * FROM timers WHERE id = ?", key: Number },
  suggestion: { sql: "SELECT * FROM suggestions WHERE id = ?", key: Number },
  tidy: { sql: "SELECT * FROM matter_reviews WHERE id = ?", key: Number },
  reading: { sql: "SELECT * FROM readings WHERE id = ?", key: Number },
  crosscheck: { sql: "SELECT * FROM crosschecks WHERE id = ?", key: Number },
  outlook: { sql: "SELECT * FROM outlooks WHERE id = ?", key: Number },
  review: { sql: "SELECT * FROM reviews WHERE id = ?", key: Number },
  self_item: { sql: "SELECT * FROM self_items WHERE id = ?", key: Number },
  body: { sql: "SELECT * FROM body_entries WHERE id = ?", key: Number },
  note: { sql: "SELECT * FROM life_notes WHERE id = ?", key: Number },
};

/** A W5 row as its entity; undefined = not something the stream carries (a schedule timer). */
export function ledgerFromRow(db: Db, blobs: string, entity: LedgerEntityName, r: Row): unknown {
  switch (entity) {
    case "event": return eventView(r);
    case "matter": return matterView(db, r);
    case "matter_op": return matterOpView(r);
    case "timer": return timerView(r);
    case "suggestion": return suggestionView(r);
    case "tidy": return tidyView(r);
    case "reading": return readingView(db, blobs, r);
    case "crosscheck": return crosscheckView(r);
    case "outlook": return outlookView(db, r);
    case "review": return reviewView(r);
    case "self_item": return selfItemView(r);
    case "body": return bodyView(r);
    case "note": return noteView(r);
  }
}

/** §读5.1 level of an entity or read view; unknown names count as owner (fail closed). */
export const privacyOf = (entity: string): Privacy => PRIVACY[entity] ?? "owner";
/** every W5 entity name: the privacy wall in views.ts covers W5b's too */
export const W5_ENTITIES = new Set<string>(W5_ENTITY_NAMES);
export const LEDGER_ENTITIES = new Set<string>(Object.keys(LEDGER_SOURCE));
