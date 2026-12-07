// 读参觉改 on /api/v1 (W5; docs/tech/02 路由表, DESIGN §读 §参 §觉 §改, §触6.9 P5/P6). Reads carry `seq` like the
// other lists; writes carry client_op_id and are listed in write.ts WRITES. All text is untrusted (§触6.8).
//
// Privacy (§读5.1, PRIVACY below). Paired client devices see what I see (§触6.7), so every route here answers a
// client in full; a node gets 403 on all of /api/v1. What the levels change is everywhere else:
//   owner    — self/, charts, birth info, readings, crosschecks, outlooks, reviews, self_items, body. Whole only in
//              clients and my Feishu DM; groups get a line or two; runs started by timers, approvals, tasks or system
//              events can't read or write them whole with tools; nobody else sees them. A push says 「有一条私人的」.
//   personal — timeline, life notes: clients and my DM only, never groups or workbench, not searchable from Feishu lanes.
//   row      — decided per row: events / matters / suggestions by `domain`, learned by `visibility`, proposals by
//              `route`, dismissals by `kind`, persons by `circle` (04 §8 notes).
import { z } from "zod";
import {
  BaziChartData, Body, ChartData, Crosscheck, Event, Matter, MatterBoardStage, MatterOp, Note, Outlook, Proposal, Reading, Review, SelfItem, Suggestion, Tidy, Timer, ZiweiChartData,
} from "./entities.ts";
export { MatterBoardStage };
import { Ease } from "./push.ts";
import { FormPayload } from "./config-form.ts";

const seq = z.number().int().nonnegative();
const ms = z.number().int();
const int = z.number().int();
const text = z.string();
const uint = z.string().regex(/^\d{1,15}$/);
/** local date, YYYY-MM-DD (requests only: response dates stay plain strings) */
export const LOCAL_DATE = z.string().regex(/^\d{4}-\d{2}-\d{2}$/);
const rowRef = z.string().regex(/^[a-z_]{1,32}:[^\s]{1,120}$/);

export const Privacy = z.enum(["owner", "personal", "row"]);
export type Privacy = z.infer<typeof Privacy>;

/**
 * §读5.1 level of each W5 entity and read view. The pump sends `owner` and `personal` to `client` connections only;
 * push titles for them say only 「有一条私人的」. Only grows.
 */
export const PRIVACY: Readonly<Record<string, Privacy>> = {
  // entities (W5_ENTITY_DATA)
  event: "row", matter: "row", matter_op: "row", timer: "row", config: "row",
  suggestion: "row", tidy: "row", learned: "row", proposal: "row",
  reading: "owner", crosscheck: "owner", outlook: "owner", review: "owner", self_item: "owner", body: "owner",
  note: "personal",
  // read views that aren't entities
  timeline: "personal", person: "row", graph: "row", self_page: "owner", chart: "owner", profile: "owner",
  practice: "owner", disagreement: "owner", morning: "owner", dismissal: "row", import: "personal",
  matter_timeline: "row", mirror: "owner", lens_preview: "owner",
  // KB 1.0 real-time signal entities (visible strictly to role==="client")
  kb_doc: "row", wiki_entity: "row",
};

// ── 今天: the morning brief and what goes with it (§触1.1, §觉2, §寸6) ────────────────────────────────────────────

/** A reading claim whose revisit_at date is due (or overdue) and awaiting owner reflection. */
export const DueRevisit = z.object({
  reading_id: z.string(),
  lens: z.string(),
  method: z.string(),
  question: z.string().nullable().optional(),
  claim_idx: z.number(),
  claim: z.string(),
  revisit_at: z.string(),
  look_for: z.string().nullable().optional(),
  frozen_hash: z.string().nullable().optional(),
  created_ts: z.string(),
});
export type DueRevisit = z.infer<typeof DueRevisit>;

/**
 * GET /api/v1/morning?date= (default today, local). The brief itself is a run in the main lane (its items are in
 * that thread); this gathers what the 今天 view shows next to it. Counts are computed on read.
 */
export const MorningQuery = z.object({ date: LOCAL_DATE.optional() });
export const MorningRes = z.object({
  seq,
  date: z.string(),
  /** the brief's run and its last item; null before it has gone out */
  brief: z.object({ run_id: z.string(), thread_id: z.string().nullable(), item_ref: z.string().nullable(), ts: ms }).nullable(),
  /** today's reading(s) (horizon day) and outlook items */
  readings: z.array(Reading),
  outlooks: z.array(Outlook),
  ease: Ease.optional(),
  /** 省心 on: the ease line and, on day 3, the question (push/queue.ts morningFacts) */
  ease_line: text.nullable().optional(),
  /** 夜里来的: what waited through the night, by push category */
  night: z.array(z.object({ cat: z.string(), n: int.nonnegative() })),
  /** 知道就好 */
  fyi: int.nonnegative(),
  tidy_pending: int.nonnegative(),
  suggestions_new: int.nonnegative(),
  /** follow-ups due today */
  timers: z.array(Timer),
  /** reading claims due for revisit today or overdue */
  due_revisits: z.array(DueRevisit).optional(),
});
export type MorningRes = z.infer<typeof MorningRes>;

// ── 办 side the old console had under 生活: matters, events, topics, tidy (§读2, §读3) ─────────────────────────────

/** GET /api/v1/matters?status=&q= — status: one | open (not finished, default) | all. */
export const MattersQuery = z.object({ status: z.string().optional(), q: z.string().max(200).optional() });
export const MattersRes = z.object({ seq, matters: z.array(Matter) });
export type MattersRes = z.infer<typeof MattersRes>;
/** GET /api/v1/matters/:id — with children, recent events, ops, and the threads on it. */
export const MatterRes = z.object({
  seq,
  matter: Matter,
  children: z.array(Matter),
  events: z.array(Event),
  ops: z.array(MatterOp),
  thread_ids: z.array(z.string()),
});
export type MatterRes = z.infer<typeof MatterRes>;

/**
 * POST /api/v1/matters/:id/regroup — the same ops the 整理 and the agent use, logged in matter_ops (undoable):
 *   attach (under `target` as its mainline) | merge (into `target`) | detach | main (make it a mainline)
 *   status (`status`) | rename (`title`)
 */
export const MatterRegroupReq = z.object({
  op: z.enum(["attach", "merge", "detach", "main", "status", "rename"]),
  target: z.number().int().positive().optional(),
  status: z.string().max(20).optional(),
  title: z.string().trim().min(1).max(200).optional(),
  why: z.string().max(500).optional(),
  /** v0.27: optional Kanban board stage override applied alongside regroup/status updates */
  board_stage: MatterBoardStage.nullable().optional(),
});
export type MatterRegroupReq = z.infer<typeof MatterRegroupReq>;
/** PATCH /api/v1/matters/:id/stage — move a matter to a Kanban board stage (null clears override). */
export const MatterStageReq = z.object({
  board_stage: MatterBoardStage.nullable(),
  why: z.string().max(500).optional(),
});
export type MatterStageReq = z.infer<typeof MatterStageReq>;
export const MatterStageRes = z.object({ matter: Matter, op: MatterOp.nullable().optional() });
export type MatterStageRes = z.infer<typeof MatterStageRes>;
/**
 * POST /api/v1/matters (#160) — open a matter by hand: a new mainline, or with `parent_id` a 子事 under that mainline
 * (a 子事's id means its mainline; the 子事 takes the mainline's domain, `domain` is ignored then). Logged in
 * matter_ops as `create`, undoable. Answers MatterOpRes.
 */
export const MatterCreateReq = z.object({
  title: z.string().trim().min(1).max(60),
  parent_id: z.number().int().positive().optional(),
  domain: z.enum(["work", "personal"]).optional(),
  why: z.string().max(500).optional(),
  close_condition: z.string().optional(),
  intention: z.string().optional(),
  direction: z.string().optional(),
});
export type MatterCreateReq = z.infer<typeof MatterCreateReq>;
export const MatterOpRes = z.object({ matter: Matter.nullable(), op: MatterOp.nullable() });
export type MatterOpRes = z.infer<typeof MatterOpRes>;
/**
 * POST /api/v1/matters/:id/review — guided matter closure review (事收): optionally closes the matter
 * (done / dropped / parked), books owner reflection and facts as a matter review, or queues a deep chat review.
 */
export const MatterReviewReq = z.object({
  status: z.enum(["done", "dropped", "parked"]).optional(),
  owner_words: z.string().optional(),
  feeling: z.string().optional(),
  facts: z.string().optional(),
  queue_chat: z.boolean().optional(),
});
export type MatterReviewReq = z.infer<typeof MatterReviewReq>;
export const MatterReviewRes = z.object({
  ok: z.boolean(),
  matter_id: z.string(),
  review_id: z.number().optional(),
  queued_chat: z.boolean().optional(),
});
export type MatterReviewRes = z.infer<typeof MatterReviewRes>;
/** POST /api/v1/matter-ops/:id/undo — 409 when already undone. */
export const MatterOpUndoRes = z.object({ op: MatterOp });

// ── 单事全貌 (#107): a matter and its bound KB entities on one timeline ─────────────────────────────────────────────

/** matter_kb (04): one matter ↔ one KB entity (project / repo) on the node's knowledge base. */
export const KbBinding = z.object({
  matter_id: z.string(),
  entity_id: z.string(),
  /** the name when it was bound, so it still shows while the KB node is offline */
  entity_name: text.nullable(),
  by: z.string(),
  created_at: ms,
});
export type KbBinding = z.infer<typeof KbBinding>;
/** A KB entity one could bind; `score` > 0 when the matter's title or keys match its name or aliases (a suggestion). */
export const KbEntityCandidate = z.object({
  id: z.string(), kind: z.string(), domain: z.string(), name: text, aliases: z.array(text), score: z.number(),
});
export type KbEntityCandidate = z.infer<typeof KbEntityCandidate>;
/** GET /api/v1/matters/:id/kb — its bindings (the family's), and when the KB node answers, entities to bind. */
export const MatterKbRes = z.object({
  bindings: z.array(KbBinding),
  candidates: z.array(KbEntityCandidate),
  kb: z.object({ connected: z.boolean(), error: text.nullable() }),
});
export type MatterKbRes = z.infer<typeof MatterKbRes>;
/** POST /api/v1/matters/:id/kb — bind; POST /api/v1/matters/:id/kb/unbind — unbind (entity_name ignored). */
export const MatterKbBindReq = z.object({
  entity_id: z.string().trim().min(1).max(200),
  entity_name: z.string().trim().max(200).optional(),
});
export type MatterKbBindReq = z.infer<typeof MatterKbBindReq>;
export const MatterKbBindRes = z.object({ bindings: z.array(KbBinding) });

/**
 * The five strands on one line: comms (飞书/邮件/SDLC events), chat (threads), code (KB commits, PRs, documents),
 * decision (KB claims and decision events), task (tasks, approvals, matter_ops).
 */
export const TIMELINE_KINDS = ["comms", "chat", "code", "decision", "task"] as const;
export const TimelineItem = z.object({
  /** unique on the line: event:12, thread:th_…, kb_event:7, kb_doc:<artifact>, claim:3, task:t4, approval:9, matter_op:5 */
  id: z.string(),
  ts: ms,
  /** comms | chat | code | decision | task */
  kind: z.string(),
  /** where it came from: feishu | mail | sdlc | … (events.source), thread, kb:git_commit, kb:doc, kb:claim, task, approval, matter_op */
  source: z.string(),
  title: text,
  summary: text.nullable(),
  /** where to open it: thread:<id> | task:<id> | approval:<id> | event:<id> | matter:<id> | kb:<artifact_id> | a http(s) link */
  ref: z.string().nullable(),
  /** small extras: status, level, state, agent, entity, claim status, superseded_by … */
  meta: z.record(z.string(), z.union([z.string(), z.number(), z.boolean(), z.null()])),
});
export type TimelineItem = z.infer<typeof TimelineItem>;
/** A KB claim as the overview shows it (active / disputed first; superseded / rejected stay, so dropped routes aren't re-argued). */
export const KbClaim = z.object({
  id: z.string(), status: z.string(), topic: text, text, doc_date: z.string().nullable(), superseded_by: text.nullable(),
  entity_id: z.string().nullable(),
});
export type KbClaim = z.infer<typeof KbClaim>;
/**
 * GET /api/v1/matters/:id/timeline?kinds=&limit=&before_ts= — kinds: comma list of TIMELINE_KINDS (default all);
 * limit default 80, at most 200; before_ts pages back. The KB part is fetched from the KB node when one is online and
 * the matter (or a child) is bound; otherwise only the hub's own strands come back, `kb.connected` says which.
 */
export const MatterTimelineQuery = z.object({
  kinds: z.string().max(100).optional(), limit: uint.optional(), before_ts: uint.optional(),
});
export const MatterTimelineRes = z.object({
  seq,
  matter: Matter,
  bindings: z.array(KbBinding),
  overview: z.object({
    status: z.string(),
    /** active / disputed claims of the bound entities, newest first, at most 8 */
    decisions: z.array(KbClaim),
    /** superseded / rejected ones (most recent few), so a dropped route isn't proposed again */
    settled: z.array(KbClaim),
    /** what is still open: events waiting at reply / decide, tasks not ended, approvals pending */
    waiting: z.array(TimelineItem),
  }),
  items: z.array(TimelineItem),
  /** items per kind before the kinds filter (the chips) */
  counts: z.record(z.string(), int.nonnegative()),
  /** pass as before_ts for the next page; null when this was the last */
  next_before_ts: ms.nullable(),
  kb: z.object({ connected: z.boolean(), error: text.nullable() }),
});
export type MatterTimelineRes = z.infer<typeof MatterTimelineRes>;
/**
 * GET /api/v1/kb/entities/:id/timeline?kinds=&limit=&before_ts= — the same line from the project's side: the
 * entity's KB strands plus everything on the matters bound to it. `:id` goes in raw (ent:repo:app), not %-encoded:
 * the hub refuses `%` in paths.
 */
export const KbEntityTimelineRes = z.object({
  seq,
  entity_id: z.string(),
  matters: z.array(Matter),
  decisions: z.array(KbClaim),
  items: z.array(TimelineItem),
  counts: z.record(z.string(), int.nonnegative()),
  next_before_ts: ms.nullable(),
  kb: z.object({ connected: z.boolean(), error: text.nullable() }),
});
export type KbEntityTimelineRes = z.infer<typeof KbEntityTimelineRes>;

/** GET /api/v1/events?state=&level=&matter_id=&topic=&before= — newest first, at most 200. */
export const EventsQuery = z.object({
  state: z.string().optional(), level: z.string().optional(), matter_id: uint.optional(), topic: z.string().max(200).optional(),
  before: uint.optional(),
});
export const EventsRes = z.object({ seq, events: z.array(Event), next_before: z.string().nullable() });
export type EventsRes = z.infer<typeof EventsRes>;
/** PATCH /api/v1/events/:id — level and / or state (done_by `owner@client`). */
export const EventPatchReq = z.object({
  level: z.enum(["fyi", "watch", "reply", "decide"]).optional(),
  state: z.enum(["open", "done", "dropped", "seen"]).optional(),
});
export type EventPatchReq = z.infer<typeof EventPatchReq>;
export const EventRes = z.object({ event: Event });

/** GET /api/v1/topics?days= (default 14) — recent 话头 without a matter. */
export const TopicsQuery = z.object({ days: uint.optional() });
export const Topic = z.object({
  topic: text, n: int.nonnegative(), places: int.nonnegative(), where: z.array(text), last: ms, open: int.nonnegative(),
});
export const TopicsRes = z.object({ seq, topics: z.array(Topic) });
/** GET /api/v1/topics/events?t= — one topic's events. */
export const TopicQuery = z.object({ t: z.string().min(1).max(200) });
export const TopicRes = z.object({ seq, topic: text, events: z.array(Event) });
/** POST /api/v1/topics/link — put a topic's events under a matter (a matter_op). */
export const TopicLinkReq = z.object({ topic: z.string().min(1).max(200), matter_id: z.number().int().positive() });

/** GET /api/v1/tidy — 每日整理 questions still waiting (pending | shown, not snoozed). */
export const TidyRes = z.object({ seq, items: z.array(Tidy) });
/** POST /api/v1/tidy/:id { a } — answer with one of its options; 409 (with the item) when already decided. */
export const TidyActReq = z.object({ a: z.string().min(1).max(40) });
export const TidyActRes = z.object({ tidy: Tidy, op: MatterOp.nullable() });
/** POST /api/v1/tidy/:id/undo — take the answer back: the op is undone, the question rests for a month. */
export const TidyUndoRes = z.object({ tidy: Tidy });
/** POST /api/v1/tidy/run — run auto-tidy immediately over the recent window (default 14 days). */
export const TidyRunReq = z.object({ days: z.number().int().min(1).max(30).optional() });
export type TidyRunReq = z.infer<typeof TidyRunReq>;
export const TidyRunRes = z.object({
  seq,
  created_matters: int.nonnegative(),
  attached_events: int.nonnegative(),
  linked_threads: int.nonnegative(),
  filtered_noise: int.nonnegative(),
  settled_watches: int.nonnegative(),
  questions_added: int.nonnegative(),
  tidy_pending: int.nonnegative(),
  matter_ids: z.array(z.string()),
  op_ids: z.array(z.string()),
  degraded_to_rules: z.boolean(),
  model_error: text.nullable(),
});
export type TidyRunRes = z.infer<typeof TidyRunRes>;

// ── 读: timeline, notes, people and the 因缘 graph, imports (§读4, §读5.3) ────────────────────────────────────────

/**
 * GET /api/v1/timeline?from=&to=&domain=&person=&matter=&kind= — hub/ledgers timeline_query (§读5.3); not a SQL view.
 * Dates are local; at most 93 days per call ※.
 */
export const TimelineQuery = z.object({
  from: LOCAL_DATE, to: LOCAL_DATE,
  domain: z.string().max(20).optional(), person: uint.optional(), matter: uint.optional(), kind: z.string().max(20).optional(),
});
/** One line. kind: said | said_group | note | sent | approval | task | matter | event | outlook | revisit | review */
export const LifeLine = z.object({
  kind: z.string(),
  ts: ms,
  /** where to open it (event:12, matter:3, approval:7, …) */
  ref: z.string(),
  text,
  /** work | family | friends | body | mind */
  domain: z.string().nullable(),
  matter_id: int.nullable(),
  people: z.array(text),
  place: text.nullable(),
});
export type LifeLine = z.infer<typeof LifeLine>;
export const TimelineRes = z.object({
  seq, from: z.string(), to: z.string(), lines: z.array(LifeLine),
  /** lines per kind in this range, before the kind filter (the chips) */
  kinds: z.record(z.string(), int.nonnegative()),
});
export type TimelineRes = z.infer<typeof TimelineRes>;

/** POST /api/v1/notes — 随手记 (src `owner@client`). */
export const NoteReq = z.object({
  text: z.string().trim().min(1).max(4000),
  domain: z.enum(["work", "family", "friends", "body", "mind"]).optional(),
  matter_id: z.number().int().positive().optional(),
  people: z.array(z.string().min(1).max(60)).max(20).optional(),
});
export type NoteReq = z.infer<typeof NoteReq>;
export const NoteRes = z.object({ note: Note });

/** persons (04 §4). Not in the stream: pulled on demand. */
export const Person = z.object({
  id: z.string(),
  name: text,
  /** family | friend | work | … (persons.circle; decides where they may be mentioned) */
  circle: z.string().nullable(),
  note: text.nullable(),
  first_seen: ms.nullable(),
  last_seen: ms.nullable(),
  /** active | hidden | merged */
  status: z.string(),
  merged_into: int.nullable(),
});
export type Person = z.infer<typeof Person>;
export const Relation = z.object({
  id: z.string(),
  a: int, b: int,
  rel: text,
  /** EXTRACTED | INFERRED */
  conf: z.string(),
  src: z.string().nullable(),
  evidence: text.nullable(),
  ts: ms.nullable(),
  /** active | dropped */
  status: z.string(),
});
export type Relation = z.infer<typeof Relation>;
/** GET /api/v1/persons?q=&circle= */
export const PersonsQuery = z.object({ q: z.string().max(100).optional(), circle: z.string().max(20).optional() });
export const PersonsRes = z.object({ persons: z.array(Person) });
/** GET /api/v1/persons/:id — aliases, relations, matters and recent events with them. */
export const PersonRes = z.object({
  person: Person,
  aliases: z.array(z.object({ kind: z.string(), alias: text, src: z.string().nullable() })),
  relations: z.array(Relation),
  matters: z.array(Matter),
  events: z.array(Event),
});
/** PATCH /api/v1/persons/:id */
export const PersonPatchReq = z.object({
  name: z.string().trim().min(1).max(60).optional(),
  circle: z.string().max(20).nullable().optional(),
  note: z.string().max(300).nullable().optional(),
  hidden: z.boolean().optional(),
});
/** POST /api/v1/persons/merge — `from` becomes a pointer to `into`. */
export const PersonMergeReq = z.object({ from: z.number().int().positive(), into: z.number().int().positive() });
/** POST /api/v1/persons/:id/split — these aliases are someone else: a new person with this name takes them. */
export const PersonSplitReq = z.object({
  name: z.string().trim().min(1).max(60),
  aliases: z.array(z.object({ kind: z.string().max(20), alias: z.string().max(200) })).min(1).max(50),
});
export const PersonWriteRes = z.object({ person: Person, other: Person.optional() });
/** POST /api/v1/relations — I say how two people are related (conf EXTRACTED, src owner@client). */
export const RelationReq = z.object({
  a: z.number().int().positive(), b: z.number().int().positive(), rel: z.string().trim().min(1).max(60),
  evidence: z.string().max(300).optional(),
});
/** POST /api/v1/relations/:id { action } — confirm an inferred one (→ EXTRACTED) or drop it. */
export const RelationActReq = z.object({ action: z.enum(["confirm", "drop"]) });
export const RelationRes = z.object({ relation: Relation });

/** GET /api/v1/graph?focus=&limit=&matters= — the 因缘 graph around one node (§读4). No self/, body, readings in it. */
export const GraphQuery = z.object({ focus: z.string().max(200).optional(), limit: uint.optional(), matters: z.string().max(5).optional() });
export const GraphNode = z.object({ id: z.string(), kind: z.string(), label: text.nullable(), ts: ms.nullable() });
export const GraphEdge = z.object({
  a: z.string(), b: z.string(), rel: z.string(), conf: z.string(), weight: z.number(),
  first_ts: ms.nullable(), last_ts: ms.nullable(), evidence: z.array(z.unknown()),
});
export const GraphRes = z.object({ nodes: z.array(GraphNode), edges: z.array(GraphEdge), built_at: ms.nullable() });
/** GET /api/v1/graph/path?a=&b= — the shortest chain between two nodes, or none. */
export const GraphPathQuery = z.object({ a: z.string().min(1).max(200), b: z.string().min(1).max(200) });
export const GraphPathRes = z.object({ nodes: z.array(GraphNode), edges: z.array(GraphEdge) });
/** POST /api/v1/graph/rebuild — rebuild from the ledgers now (otherwise nightly). */
export const GraphRebuildRes = z.object({ built_at: ms, nodes: int.nonnegative(), edges: int.nonnegative() });

/** imports (04 §7): bring old chats / notes in through a prompt I run elsewhere, preview, apply, undo. */
export const ImportRow = z.object({
  id: z.string(), ts: ms.nullable(), origin: z.string().nullable(), summary: z.unknown(), commit_sha: z.string().nullable(),
  /** applying | applied | failed | undone */
  status: z.string(),
});
/** GET /api/v1/imports — the prompt to paste into another tool, and past imports. */
export const ImportsRes = z.object({ prompt: text, imports: z.array(ImportRow) });
/** POST /api/v1/imports/preview — writes nothing; `token` ties the apply to exactly this preview. */
export const ImportPreviewReq = z.object({ origin: z.string().max(60), text: z.string().min(1).max(500_000) });
export const ImportPreviewRes = z.object({
  token: z.string(), summary: z.unknown(), errors: z.array(text), counts: z.record(z.string(), int.nonnegative()),
});
/** POST /api/v1/imports { token } — apply a preview. */
export const ImportApplyReq = z.object({ token: z.string().min(1).max(200) });
export const ImportRes = z.object({ import: ImportRow });

// ── 读: body (§读5.2, §触6.9 P6) ─────────────────────────────────────────────────────────────────────────────────

/** GET /api/v1/body?from=&to=&kind= */
export const BodyQuery = z.object({ from: LOCAL_DATE.optional(), to: LOCAL_DATE.optional(), kind: z.string().max(20).optional() });
/** Health Connect daily summaries: off by default; I switch it on (a new source, §0.3). */
export const BodySync = z.object({ on: z.boolean(), since: ms.nullable(), last_date: z.string().nullable() });
export const BodyRes = z.object({ seq, entries: z.array(Body), sync: BodySync });
export type BodyRes = z.infer<typeof BodyRes>;
/** POST /api/v1/body — one sentence about how I feel (source owner_chat, confirmed). */
export const BodyNoteReq = z.object({
  kind: z.enum(["note", "symptom"]),
  summary: z.string().trim().min(1).max(2000),
  date: LOCAL_DATE.optional(),
});
export const BodyEntryRes = z.object({ body: Body });
/**
 * POST /api/v1/body/uploads — a checkup report (PDF, photo, screenshot), in chunks like blobs (≤ 512 KiB of data per
 * call, 32 MiB a file ※). The last chunk answers with the parsed entry, `confirmed: false`; nothing goes into self/body/
 * until POST /api/v1/body/:id/confirm. The original stays in the owner-only attachment area (raw_ref body:<path>).
 */
export const BodyUploadReq = z.object({
  upload_id: z.string().regex(/^[A-Za-z0-9_-]{8,64}$/),
  name: z.string().min(1).max(200),
  mime: z.string().min(1).max(100),
  total: z.number().int().positive().max(32 * 1024 * 1024),
  offset: z.number().int().nonnegative(),
  data_b64: z.string().max(700_000),
});
export const BodyUploadRes = z.object({ received: int.nonnegative(), body: Body.nullable() });
/** POST /api/v1/body/:id/confirm — I checked the parse (fix it here if needed); then it is booked. */
export const BodyConfirmReq = z.object({
  summary: z.string().trim().min(1).max(4000).optional(),
  metrics: z.record(z.string(), z.unknown()).optional(),
  date: LOCAL_DATE.optional(),
});
/** DELETE /api/v1/body/:id — an unconfirmed parse, or an entry I don't want kept. */
/** PUT /api/v1/body/sync { on } — switch Health Connect sync. Off: the phone reads nothing and the hub refuses days. */
export const BodySyncReq = z.object({ on: z.boolean() });
export const BodySyncRes = z.object({ sync: BodySync });
/** POST /api/v1/body/sync/days — daily summaries only, never raw tracks; one row per date (upsert). 409 when off. */
export const BodySyncDaysReq = z.object({
  days: z.array(z.object({ date: LOCAL_DATE, metrics: z.record(z.string(), z.number()) })).min(1).max(31),
});
export const BodySyncDaysRes = z.object({ saved: int.nonnegative(), sync: BodySync });

// ── 读: what it thinks of me (self_items), self/, charts, birth info (§读5.1, §改1) ─────────────────────────────────

/** GET /api/v1/self/items?kind=&status= — 习气 and 节律, candidates included. */
export const SelfItemsQuery = z.object({ kind: z.string().max(20).optional(), status: z.string().max(20).optional() });
export const SelfItemsRes = z.object({ seq, items: z.array(SelfItem) });
/** POST /api/v1/self/items/:id/mark — endorse, drop, send off, let go, back to candidate (my own word: ownerDirect). */
export const SelfMarkReq = z.object({
  status: z.enum(["endorsed", "dropped", "candidate", "seeing_off", "let_go"]),
  note: z.string().max(300).optional(),
});
/** PATCH /api/v1/self/items/:id — fix the wording, side or note. */
export const SelfItemPatchReq = z.object({
  text: z.string().trim().min(1).max(500).optional(),
  side: z.enum(["drain", "nourish"]).nullable().optional(),
  note: z.string().max(300).nullable().optional(),
});
/** POST /api/v1/self/items — I name one myself (owner_said, endorsed). */
export const SelfItemCreateReq = z.object({
  kind: z.enum(["habit", "rhythm"]),
  text: z.string().trim().min(1).max(500),
  side: z.enum(["drain", "nourish"]).nullable().optional(),
});
/**
 * DELETE /api/v1/self/items/:id — gone from self_items and habits.md / rhythms.md. A candidate deleted this way also
 * gets a dismissal (kind self_candidate) so the same one isn't raised again without new evidence ※.
 */
export const SelfItemRes = z.object({ item: SelfItem });

/** GET /api/v1/self/pages — the files under self/ (charts and body summaries included). */
export const SelfPage = z.object({
  path: z.string(), title: text.nullable(), bytes: int.nonnegative(), mtime: ms.nullable(),
  /** I can edit it here (self_page's rules: not habits.md / rhythms.md, not charts/ or outlooks/) */
  editable: z.boolean(),
});
export const SelfPagesRes = z.object({ pages: z.array(SelfPage) });
/** GET /api/v1/self/page?path= — a page under self/, or VOICE.md (the agent-home root file for how it talks to me, §寸7) */
export const SelfPageQuery = z.object({ path: z.string().min(1).max(300) });
export const SelfPageRes = z.object({ path: z.string(), text, hash: z.string(), mtime: ms.nullable() });
/**
 * PUT /api/v1/self/page { path, text, hash } — practice.md (功课) and the other editable pages. Locked by hash: 409 with
 * the current page. One git commit each; config_changes notes only version and length.
 */
export const SelfPagePutReq = z.object({ path: z.string().min(1).max(300), text: z.string().max(200_000), hash: z.string().min(1).max(100) });
export const SelfPagePutRes = z.object({
  page: SelfPageRes, changed: z.boolean(),
  /** the new version (short git sha) when it changed: the receipt shows it and history / rollback use it */
  sha: z.string().nullable().optional(),
});
/**
 * GET /api/v1/self/page/history?path= — the page's versions, newest first (at most 30). `via` is who wrote it through
 * the hub (console, chat…); null for the seed's default and other commits.
 */
export const SelfPageVersion = z.object({ sha: z.string(), at: ms, subject: text, via: z.string().nullable() });
export const SelfPageHistoryRes = z.object({ path: z.string(), entries: z.array(SelfPageVersion) });
/** POST /api/v1/self/page/rollback { path, sha } — the page as it was at `sha`, as a new commit (so it can be undone too). Answers SelfPagePutRes. */
export const SelfPageRollbackReq = z.object({ path: z.string().min(1).max(300), sha: z.string().regex(/^[0-9a-f]{6,40}$/) });

/** GET /api/v1/self/charts — the frozen fact charts, one per lens and profile version. */
export const Chart = z.object({
  lens: z.string(), lens_name: text.nullable(), profile_version: z.string().nullable(), at: ms.nullable(),
  path: z.string(), chart_ref: z.string().nullable(), summary: text.nullable(),
});
export const ChartsRes = z.object({ charts: z.array(Chart) });

/**
 * GET /api/v1/self/profile — birth info and lens switches (config/self.yaml), as a form: same shape and same save path
 * as the config editor (hash, zod, git commit, config_changes saying only that it changed) ※. Owner only.
 * PUT /api/v1/self/profile — FormSaveReq (itself.ts); POST /api/v1/self/profile/rollback { sha }.
 */
export const ProfileRes = FormPayload;

/** GET /api/v1/lenses — the lenses there are, whether each is on and needs birth info. */
export const Lens = z.object({
  id: z.string(), name: text, on: z.boolean(), needs_birth: z.boolean(), methods: z.array(z.string()),
  /** missing birth info, script not installed… */
  unavailable: text.nullable(),
  /** true when backed by UnTread's built-in deterministic engine */
  builtin: z.boolean().optional(),
  /** structured metadata for each supported method */
  methods_meta: z.array(z.object({
    id: z.string(),
    label: z.string(),
    needs_birth: z.boolean().optional(),
    description: z.string().optional(),
  })).optional(),
});
export type Lens = z.infer<typeof Lens>;
export const LensExecutorStatus = z.object({
  configured: z.string(),
  active: z.string().nullable(),
  ready: z.boolean(),
  reason: text.nullable(),
});
export type LensExecutorStatus = z.infer<typeof LensExecutorStatus>;

export const LensesRes = z.object({
  lenses: z.array(Lens),
  executor: LensExecutorStatus.optional(),
});
export type LensesRes = z.infer<typeof LensesRes>;

/** POST /api/v1/lenses/preview — instant deterministic chart preview (writes nothing). */
export const LensPreviewReq = z.object({
  lens: z.string(),
  method: z.string().optional(),
  cast_method: z.string().optional(),
  question: z.string().optional(),
  target_date: z.string().optional(),
  birth: z.record(z.string(), z.unknown()).optional(),
});
export type LensPreviewReq = z.infer<typeof LensPreviewReq>;
export const LensPreviewRes = z.object({
  lens: z.string(),
  method: z.string(),
  chart_data: ChartData,
  chart_text: z.string(),
  summary: z.string().optional(),
});
export type LensPreviewRes = z.infer<typeof LensPreviewRes>;

/** GET /api/v1/lenses/cities?q=&limit= — birth city longitude/timezone lookup and traditional shichen options. */
export const CitiesQuery = z.object({
  q: z.string().max(100).optional(),
  limit: uint.optional(),
});
export type CitiesQuery = z.infer<typeof CitiesQuery>;
export const CityItem = z.object({
  name: z.string(),
  province: z.string().optional(),
  lon: z.number(),
  tz: z.number().optional(),
});
export type CityItem = z.infer<typeof CityItem>;
export const CitiesRes = z.object({
  cities: z.array(CityItem),
  shichen: z.array(z.object({
    id: z.string(),
    label: z.string(),
    range: z.string(),
    midpoint: z.string(),
  })),
});
export type CitiesRes = z.infer<typeof CitiesRes>;

/** GET /api/v1/lenses/mirror — First-Impression Mirror (初识镜像) hypotheses from natal charts. */
export const MirrorHypothesis = z.object({
  id: z.string(),
  index: z.number(),
  title: z.string(),
  body: z.string(),
  source_cue: z.string(),
  feedback: z.string().optional(),
  owner_note: z.string().optional(),
});
export type MirrorHypothesis = z.infer<typeof MirrorHypothesis>;
export const MirrorVoiceSuggestion = z.object({
  recommended_prefs: z.array(z.string()),
  rationale: z.string(),
  draft_rules: z.array(z.string()).optional(),
});
export type MirrorVoiceSuggestion = z.infer<typeof MirrorVoiceSuggestion>;
export const MirrorPracticeSuggestion = z.object({
  title: z.string(),
  body: z.string(),
  markdown_snippet: z.string(),
});
export type MirrorPracticeSuggestion = z.infer<typeof MirrorPracticeSuggestion>;
export const MirrorRes = z.object({
  birth_ready: z.boolean(),
  bazi: BaziChartData.optional(),
  ziwei: ZiweiChartData.optional(),
  hypotheses: z.array(MirrorHypothesis),
  intro: z.string().optional(),
  reading_id: z.string().optional(),
  voice_ready: z.boolean().optional(),
  voice_suggestion: MirrorVoiceSuggestion.optional(),
  practice_suggestion: MirrorPracticeSuggestion.optional(),
});
export type MirrorRes = z.infer<typeof MirrorRes>;

/** POST /api/v1/lenses/mirror/feedback — record owner resonance on a First-Impression Mirror hypothesis. */
export const MirrorFeedbackReq = z.object({
  hypothesis_id: z.string(),
  hypothesis_text: z.string(),
  feeling: z.enum(["resonant", "not_quite"]),
  note: z.string().optional(),
  reading_id: z.string().optional(),
  seed_self: z.boolean().optional(),
});
export type MirrorFeedbackReq = z.infer<typeof MirrorFeedbackReq>;
export const MirrorFeedbackRes = z.object({
  ok: z.boolean(),
  self_item_id: z.string().optional(),
  revisit_id: z.string().optional(),
});
export type MirrorFeedbackRes = z.infer<typeof MirrorFeedbackRes>;

// ── 参: readings, crosschecks, disagreements (§参1, §参2, §进3.1) ────────────────────────────────────────────────

/** GET /api/v1/readings?lens=&horizon=&matter_id=&before= — newest first, at most 100. */
export const ReadingsQuery = z.object({
  lens: z.string().max(40).optional(), horizon: z.string().max(10).optional(), matter_id: uint.optional(), before: uint.optional(),
});
export const ReadingsRes = z.object({ seq, readings: z.array(Reading), next_before: z.string().nullable() });
export const ReadingRes = z.object({ seq, reading: Reading });
/** POST /api/v1/readings — ask a lens now (queued like a job's; requested_by owner). */
export const ReadingAskReq = z.object({
  lens: z.string().min(1).max(40),
  question: z.string().trim().min(1).max(1000),
  horizon: z.enum(["day", "week", "month", "matter"]).optional(),
  matter_id: z.number().int().positive().optional(),
  method: z.string().max(40).optional(),
  /** liuyao casting method: coins | dayan | time | random */
  cast_method: z.string().optional(),
  /** interpretation mode: auto | llm | instant */
  mode: z.string().optional(),
  /** optional target revisit date */
  revisit_at: z.string().optional(),
  /** reason for re-casting/re-reading on the same matter or period */
  changed_because: z.string().optional(),
});
export type ReadingAskReq = z.infer<typeof ReadingAskReq>;
/** POST /api/v1/readings/:id/revisits — looking back: the whole reading, or claim `claim_idx`. Append-only. */
export const RevisitReq = z.object({
  claim_idx: z.number().int().nonnegative().nullable().optional(),
  text: z.string().trim().min(1).max(2000),
  feeling: z.enum(["resonant", "neutral", "not_yet"]).optional(),
});

/** GET /api/v1/crosschecks?kind=&matter_id=&before= */
export const CrosschecksQuery = z.object({ kind: z.string().max(20).optional(), matter_id: uint.optional(), before: uint.optional() });
export const CrosschecksRes = z.object({ seq, crosschecks: z.array(Crosscheck), next_before: z.string().nullable() });
export const CrosscheckRes = z.object({ seq, crosscheck: Crosscheck });
/** POST /api/v1/crosschecks — create a frozen side-by-side crosscheck from lens + facts in the UI. */
export const CrosscheckCreateReq = z.object({
  kind: z.string().optional(),
  question: z.string(),
  matter_id: z.string().optional(),
  reading_id: z.string().optional(),
  facts_summary: z.string(),
  lens_summary: z.string().optional(),
  agreements: z.string().optional(),
  divergences: z.string().optional(),
  blind_spots: z.string().optional(),
  suggestion: z.string().optional(),
});
export type CrosscheckCreateReq = z.infer<typeof CrosscheckCreateReq>;
/** POST /api/v1/crosschecks/:id/revisit — my feeling and words; the frozen part doesn't change. */
export const CrosscheckRevisitReq = z.object({
  feeling: z.enum(["resonant", "neutral", "not_yet"]),
  text: z.string().max(2000).optional(),
});

/**
 * GET /api/v1/disagreements — 对不上, in one place (§参2 取信, §改1, §进3.1): self items that contradict endorsed ones,
 * proposals held because what I said and what I do differ, crosscheck disputes nobody settled.
 */
export const DisagreementsRes = z.object({
  seq,
  self_items: z.array(SelfItem),
  held: z.array(Proposal),
  disputes: z.array(z.object({ crosscheck_id: z.string(), ts: ms, question: text.nullable(), disputes: z.array(z.unknown()) })),
});

// ── 觉: outlooks, reviews (§觉2, §觉4) ──────────────────────────────────────────────────────────────────────────

/** GET /api/v1/outlooks?horizon=&period= — default: the current day, week and month. */
export const OutlooksQuery = z.object({ horizon: z.string().max(10).optional(), period: z.string().max(20).optional() });
export const OutlooksRes = z.object({ seq, outlooks: z.array(Outlook) });
/** POST /api/v1/outlooks/:id/revisits — same body as a reading revisit (no claim_idx). */

/** GET /api/v1/reviews?kind=&before= — and the ones waiting for me to talk (review_open). */
export const ReviewsQuery = z.object({ kind: z.string().max(10).optional(), before: uint.optional() });
export const ReviewsRes = z.object({
  seq,
  reviews: z.array(Review),
  open: z.array(z.object({ kind: z.string(), period: z.string(), deadline: ms, thread_id: z.string().nullable() })),
  next_before: z.string().nullable(),
});
export const ReviewRes = z.object({ seq, review: Review, crosschecks: z.array(Crosscheck), outlooks: z.array(Outlook) });

// ── suggestions and dismissals (§寸1) ───────────────────────────────────────────────────────────────────────────

/** GET /api/v1/suggestions?status= (default new) */
export const SuggestionsQuery = z.object({ status: z.string().max(20).optional() });
export const SuggestionsRes = z.object({ seq, suggestions: z.array(Suggestion) });
/**
 * POST /api/v1/suggestions/:id/act — 去做: the opener goes into `thread_id` (default console:main) as my message;
 * the suggestion becomes acted.
 */
export const SuggestionActReq = z.object({ thread_id: z.string().max(100).optional(), text: z.string().min(1).max(20_000).optional() });
export const SuggestionActRes = z.object({ suggestion: Suggestion, input_id: z.string().nullable() });

/** dismissals (04 §9): one 不要了, with the fingerprint that blocks it coming back. */
export const Dismissal = z.object({
  id: z.string(),
  ts: ms,
  /** suggestion | outlook_item | tidy | self_candidate | proposal | learned */
  kind: z.string(),
  text,
  /** suggestion:5 | proposal:12 | self_item:9 | learned:3 | matter_review:<fp> | outlook:7 */
  ref: z.string().nullable(),
  reason: text.nullable(),
  src: z.string().nullable(),
  /** active | reraised | final | lifted */
  status: z.string(),
  reraised_at: ms.nullable(),
  reraise_ref: z.string().nullable(),
});
export type Dismissal = z.infer<typeof Dismissal>;
/** GET /api/v1/dismissals?kind=&status= */
export const DismissalsQuery = z.object({ kind: z.string().max(20).optional(), status: z.string().max(20).optional() });
export const DismissalsRes = z.object({ dismissals: z.array(Dismissal) });
/**
 * POST /api/v1/dismissals { ref, reason? } — 不要了 for a suggestion (suggestion:<id>), an outlook item (outlook:<id>),
 * a tidy question (tidy:<id>) or a self candidate (self_item:<id>). Proposals are rejected on their card, learned
 * items vetoed with their own route; both also end up here. The same ref twice answers with the existing row.
 */
export const DismissReq = z.object({ ref: rowRef, reason: z.string().max(1000).optional() });
export const DismissRes = z.object({ dismissal: Dismissal });
/** POST /api/v1/dismissals/:id/lift — 恢复: it may come back. */
