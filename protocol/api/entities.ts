// What an `ev` frame's `data` is, per entity (docs/tech/02 「应用帧」, DESIGN §触6.4). The hub fills these with the same
// view function for bootstrap, GET and events, so one entity always has one shape. Everything text-like here is
// untrusted (agent output, messages, mail, diffs): clients render it as text, never as HTML (§触6.8).
//
// Forward compatibility: statuses and kinds are plain strings (the known values are in the comments), so a newer hub
// adding a value doesn't make an older client's parse fail. Unknown entities are ignored by clients (02).
import { z } from "zod";
import { AgentProbe } from "../node/hello.ts";
import { PlanStep, PlanStepStatus } from "../plan.ts";
import { Ease, Read } from "./push.ts";
import { Room } from "./rooms.ts";
import { Artifact } from "./artifacts.ts";
import { Project } from "./projects.ts";
import { KbDocEvent, WikiEntityEvent } from "./kb.ts";

export { PlanStep, PlanStepStatus, Room, Artifact, Project, KbDocEvent, WikiEntityEvent };

const ms = z.number().int();
const text = z.string();

/** A large payload kept out of events (02 「大载荷」): pull it with GET /api/v1/blobs/:sha. */
export const BlobRef = z.object({
  ref: z.string().regex(/^blob:[0-9a-f]{64}$/),
  size: z.number().int().nonnegative(),
  /** the first ~2 KB, already redacted */
  preview: z.string(),
});
export type BlobRef = z.infer<typeof BlobRef>;

/** threads (04 §6). One per lane a client can look at. */
export const Thread = z.object({
  id: z.string(),
  /** console:main | console:t:<id> | task:<task_id> | feishu:dm:owner | feishu:wb:<thread> */
  lane: z.string(),
  /** general | matter | task | feishu */
  kind: z.string(),
  /** work | personal (§读5.1: personal reaches client devices only) */
  domain: z.string(),
  title: text.nullable(),
  matter_id: z.number().int().nullable(),
  task_id: z.string().nullable(),
  /** open | archived */
  status: z.string(),
  pinned: z.boolean(),
  created_at: ms,
  last_item_at: ms.nullable(),
  /** W3: the root of the mainline its matter sits under (along parent_id / merged_into, computed on read, §触6.5) */
  mainline_id: z.number().int().nullable().optional(),
  /** #189: optional specialist profile id bound to this direct-chat thread (specialists.yaml) */
  specialist_id: z.string().nullable().optional(),
  /** PD-08 (#307): optional Project container id this thread belongs to */
  project_id: z.string().nullable().optional(),
});
export type Thread = z.infer<typeof Thread>;

/** Metadata for an owner-attached image/file stored in Hub blobs (never carries raw base64 over events). */
export const InputAttachment = z.object({
  name: z.string(),
  mime: z.string(),
  size: z.number().int().nonnegative(),
  blob_ref: z.string().regex(/^blob:[0-9a-f]{64}$/).optional(),
});
export type InputAttachment = z.infer<typeof InputAttachment>;

/** inbox (04 §1): one input of a lane. */
export const Input = z.object({
  id: z.string(),
  lane: z.string(),
  /** user | command | card | timer | system | approval | task */
  kind: z.string(),
  /** feishu | client | card | timer | job | approval | task | … */
  source: z.string(),
  /** received | processing | done | interrupted | failed | dropped */
  status: z.string(),
  run_id: z.string().nullable(),
  /** the client device that sent it; null for channels, timers, the system */
  device_id: z.string().nullable(),
  text: text.nullable(),
  /** who said it, when it isn't me (a channel's display name) */
  sender_name: text.nullable(),
  /** true = I typed it (a client device, or the channel said the sender is me) */
  owner: z.boolean(),
  ts: ms,
  /** optional multimodal attachments sent with this user input */
  attachments: z.array(InputAttachment).optional(),
});
export type Input = z.infer<typeof Input>;

/** runs (04 §1): one round of an agent on a lane. */
export const Run = z.object({
  id: z.string(),
  lane: z.string().nullable(),
  /** main | draft | dream | improve | lens | expert | task */
  role: z.string().nullable(),
  tier: z.string().nullable(),
  model: z.string().nullable(),
  /** running | done | failed | aborted | interrupted */
  status: z.string(),
  stop_reason: z.string().nullable(),
  /** redacted */
  error: text.nullable(),
  task_id: z.string().nullable(),
  device_id: z.string().nullable(),
  started: ms.nullable(),
  ended: ms.nullable(),
  usage: z.object({
    input: z.number().int().nonnegative(),
    output: z.number().int().nonnegative(),
    cost: z.number().nonnegative(),
  }).nullable().optional(),
});
export type Run = z.infer<typeof Run>;

/** run_items (04 §1): a finished assistant message, a tool call, a notice, or a live plan checklist. Bodies were redacted before storage. */
export const Item = z.object({
  id: z.string(),
  lane: z.string(),
  run_id: z.string(),
  /** assistant | tool | notice | plan */
  kind: z.string(),
  /** running | done | error */
  status: z.string(),
  ts: ms,
  ended: ms.nullable(),
  /** tool: the tool's name; notice: its category; plan: "plan" */
  name: z.string().nullable(),
  call_id: z.string().nullable(),
  /** assistant {text}; tool {args, result}; notice {text, ref}; plan {steps}; a big body is {preview} plus `blob` */
  body: z.unknown(),
  /** the whole body when it was over 16 KB */
  blob: BlobRef.nullable(),
  /** a field was cut and the hub has no full copy either */
  truncated: z.boolean(),
  /** the `delta.item` this row finishes: `<run_id>:a<n>` for an assistant message, the id for a tool call, else null */
  live_key: z.string().nullable(),
});
export type Item = z.infer<typeof Item>;

/** The outbox row behind a send approval: did it go out (04 §2 cl_outbox_u). */
export const Delivery = z.object({
  /**
   * queued | streaming | sending | sent | failed | unknown | expired | unrouted | awaiting_auth. awaiting_auth: not sent
   * and not failed — the identity it goes out as (sending as me) isn't authorised; the hub rechecks on its own and sends
   * it once, same idempotency key, when authorisation is back.
   */
  status: z.string(),
  error: text.nullable(),
  ts: ms.nullable(),
  /** why it isn't out, in words for the card (awaiting_auth, failed, unrouted, unknown, expired while waiting); null = nothing to explain */
  reason: text.nullable().optional(),
  /** machine code behind `reason`: lark_cli_missing | user_auth_missing | user_auth_expired | user_scope_missing | unrouted */
  reason_code: z.string().nullable().optional(),
  /** where to fix it: `settings:connectors` (the same hints as traces' action_hint) */
  action_hint: z.string().nullable().optional(),
  /** POST /api/v1/approvals/:id/retry takes it (failed, unrouted, awaiting_auth) */
  retryable: z.boolean().optional(),
});
export type Delivery = z.infer<typeof Delivery>;

/** approvals (04 §2): send, plan, glance, ask, proposal, rollback cards. */
export const Approval = z.object({
  id: z.string(),
  /** send | plan | glance | ask | proposal | rollback */
  kind: z.string(),
  /** pending | approved | rejected | expired | superseded | invalidated */
  status: z.string(),
  origin_lane: z.string().nullable(),
  run_id: z.string().nullable(),
  task_id: z.string().nullable(),
  /** a run role, or node:<device_id> */
  requester: z.string().nullable(),
  channel: z.string().nullable(),
  target: z.unknown(),
  /** user | bot */
  as_identity: z.string().nullable(),
  title: text.nullable(),
  draft: text.nullable(),
  /** optimistic lock for edits and decisions (W3) */
  draft_version: z.number().int(),
  /** glance: what the agent asked to do, as it gave it; over 16 KB this is a preview and `request_blob` has it all */
  request: z.unknown(),
  request_blob: BlobRef.nullable(),
  /** glance | ask: [{id, label, kind}] as the agent gave them */
  options: z.unknown(),
  answer: z.unknown(),
  context: z.unknown(),
  context_blob: BlobRef.nullable(),
  refs: z.unknown(),
  checks: z.unknown(),
  expires_at: ms.nullable(),
  decided_by: z.string().nullable(),
  decided_at: ms.nullable(),
  decide_note: text.nullable(),
  final_text: text.nullable(),
  result: text.nullable(),
  matter_id: z.number().int().nullable(),
  /** send: the message it became; null before it was queued */
  delivery: Delivery.nullable(),
  ts: ms,
  /** W3 暂缓: tonight | morning | monday, and when it comes back; null = not snoozed */
  snooze: z.string().nullable().optional(),
  snooze_until: ms.nullable().optional(),
});
export type Approval = z.infer<typeof Approval>;

/** A diff's shape without its text: which files, how many lines each way. */
export const DiffStat = z.object({
  files: z.array(z.object({ path: z.string(), added: z.number().int().nonnegative(), removed: z.number().int().nonnegative(), binary: z.boolean().optional() })),
  added: z.number().int().nonnegative(),
  removed: z.number().int().nonnegative(),
});
export type DiffStat = z.infer<typeof DiffStat>;

/** task_sessions (04 §4): every session a task had; the task's current one is `session_ref`. */
export const TaskSession = z.object({
  node: z.string(),
  agent: z.string(),
  session_ref: z.string(),
  workdir: z.string().nullable(),
  /** live | released | lost */
  proc: z.string(),
  last_attempt: z.number().int(),
  /** the handoff text it was opened with (a later session after a move or a lost one) */
  handoff_blob: BlobRef.nullable(),
  opened_at: ms,
  released_at: ms.nullable(),
});
export type TaskSession = z.infer<typeof TaskSession>;

/** worktrees (04 §4). Cleaned only when I press 清理; the branch stays. */
export const Worktree = z.object({
  node: z.string(),
  path: z.string(),
  task_id: z.string(),
  repo: z.string(),
  branch: z.string(),
  /** in_use | kept | cleanable | deleting | deleted */
  state: z.string(),
  cleanable_at: ms.nullable(),
  deleted_at: ms.nullable(),
  deleted_by: z.string().nullable(),
  created_at: ms,
});
export type Worktree = z.infer<typeof Worktree>;

/** task_prs (04 §4): a PR a task opened and its CI as the last check saw it. */
export const TaskPr = z.object({
  id: z.string(),
  task_id: z.string(),
  node: z.string(),
  url: z.string(),
  repo: z.string().nullable(),
  number: z.number().int().nullable(),
  branch: z.string().nullable(),
  /** open | merged | closed */
  state: z.string(),
  /** pending | green | red | none */
  ci: z.string().nullable(),
  head_sha: z.string().nullable(),
  /** reds in a row; the third goes to a notification (04 §14) */
  red_streak: z.number().int(),
  checked_at: ms.nullable(),
  opened_at: ms,
  closed_at: ms.nullable(),
});
export type TaskPr = z.infer<typeof TaskPr>;

/** v0.27: a dependency edge between two tasks (require_done: false unlocks on review_state/in_review). */
export const TaskDep = z.object({
  task_id: z.string(),
  require_done: z.boolean(),
});
export type TaskDep = z.infer<typeof TaskDep>;

/** tasks (04 §4). */
export const Task = z.object({
  id: z.string(),
  origin_lane: z.string().nullable(),
  goal: text,
  /** queued | running | waiting | waiting_node | interrupted | done | failed | cancelled */
  status: z.string(),
  repo: z.string().nullable(),
  /** devices.id of the node */
  node: z.string().nullable(),
  /** claude | codex | pi | acp:<name> */
  agent: z.string().nullable(),
  attempt: z.number().int(),
  turn: z.number().int(),
  quota_until: ms.nullable(),
  result: z.unknown(),
  diff_blob: BlobRef.nullable(),
  error: text.nullable(),
  matter_id: z.number().int().nullable(),
  started: ms.nullable(),
  ended: ms.nullable(),
  ts: ms,
  // W4 (optional: an older hub leaves them out)
  /** the current session's directory on the node (a worktree path when one was made) */
  workdir: z.string().nullable().optional(),
  /** host | sandbox (Claude Code on a Linux node) */
  mode: z.string().nullable().optional(),
  session_ref: z.string().nullable().optional(),
  /** the node's last report; it doesn't produce events of its own (04 §10.1), the steps do */
  last_output_at: ms.nullable().optional(),
  /** 「需要你处理」(04 §4): interrupted, or running with no output for measure.stuck_minutes; computed when read */
  needs_you: z.boolean().optional(),
  /** a glance / ask card of this attempt is pending: its approval id */
  waiting_approval: z.string().nullable().optional(),
  /** steers queued for the next turn (the agent can't take them mid-turn, or a card is open) */
  queued_steers: z.number().int().nonnegative().optional(),
  /** what the agent can do on its node, from the node's hello: {steer, resume, permissions, ask, …} */
  caps: z.record(z.string(), z.boolean()).optional(),
  /** the finished diff's files, for the Android file list (07 diff); the text itself is `diff_blob` */
  diff_stat: DiffStat.nullable().optional(),
  sessions: z.array(TaskSession).optional(),
  worktrees: z.array(Worktree).optional(),
  prs: z.array(TaskPr).optional(),
  /** #195: live structured plan steps snapshot reported by the task's executor (whole-list overwrite) */
  steps: z.array(PlanStep).optional(),
  // v0.27: Task DAG, War Room binding, review state, and watch config (all optional)
  parent_id: z.string().nullable().optional(),
  depends_on: z.array(TaskDep).optional(),
  base_branch: z.string().nullable().optional(),
  room_id: z.string().nullable().optional(),
  review_state: z.string().nullable().optional(),
  watch_json: z.string().nullable().optional(),
  /** PD-08 (#307): optional Project container id inherited from its thread or explicitly bound */
  project_id: z.string().nullable().optional(),
});
export type Task = z.infer<typeof Task>;

/** nodes (04 §4) joined with its devices row. Only changes of state make events, not heartbeats. */
export const Node = z.object({
  /** devices.id; `local` is the node on the hub's own machine */
  id: z.string(),
  name: z.string(),
  platform: z.string().nullable(),
  os: z.string().nullable(),
  /** the node program's version */
  version: z.string().nullable(),
  /** the commit it runs, and the hub's (they differ while it upgrades) */
  sha: z.string().nullable(),
  target_sha: z.string().nullable(),
  /** online | offline | draining | outdated */
  status: z.string(),
  status_at: ms.nullable(),
  /** [{kind, version, offline?}] */
  agents: z.unknown(),
  /** Full executor probe results reported by the node (ready & unavailable reasons). */
  agent_probes: z.array(AgentProbe).optional(),
  /** {<agent>: {steer, resume, rewind, permissions, ask}} */
  caps: z.unknown(),
  /** what the agents report left of their subscription: {<agent>: {left, resets_at}} */
  quotas: z.unknown(),
  max_parallel: z.number().int().nullable(),
  /** the last self-upgrade, when it failed: {from, to, error} */
  upgrade_failed: z.unknown(),
  /** tasks running or waiting on it now */
  running: z.number().int().nonnegative(),
  /** worktrees I can clean up there */
  cleanable: z.number().int().nonnegative(),
});
export type Node = z.infer<typeof Node>;

/** devices (04 §5). No public key, no push token. */
export const Device = z.object({
  id: z.string(),
  name: text,
  /** android | macos | windows | linux | ios */
  platform: z.string().nullable(),
  /** client | node */
  role: z.string(),
  version: z.string().nullable(),
  created_at: ms,
  last_seen: ms.nullable(),
  /** IPv4 /24, IPv6 /48 */
  last_ip_masked: z.string().nullable(),
  removed_at: ms.nullable(),
  removed_by: z.string().nullable(),
  /** W3: has an FCM token (the token itself never leaves the hub) */
  push: z.boolean().optional(),
});
export type Device = z.infer<typeof Device>;

/** W1–W4 entities; ENTITY_DATA (end of file) adds the W5 ones whose hub views exist. */
const BASE_ENTITY_DATA = {
  thread: Thread, input: Input, run: Run, item: Item, approval: Approval, task: Task, device: Device,
  // W3: `read` id = its ref; `ease` has the one id "ease"
  read: Read, ease: Ease,
  node: Node,
} as const;

/** One line of a thread's timeline: inputs, run items, approvals and tasks of that lane, merged by time (§触6.4). */
export const TimelineEntry = z.object({
  /** input | item | approval | task (clients skip entities they don't know) */
  entity: z.string(),
  id: z.string(),
  ts: ms,
  data: z.unknown(),
});
export type TimelineEntry = z.infer<typeof TimelineEntry>;

// ── W5: 读参觉改、它自己 (04 §7–§9, §10.1; DESIGN §读 §参 §觉 §改 §进) ────────────────────────────────────────────────
//
// The hub already writes change_log rows for these (04 §10.1); the pump skips them until they are in ENTITY_DATA.
// W5a spread W5_ENTITY_DATA into ENTITY_DATA (below) together with the hub's views (hub/src/api/ledger-views.ts);
// this map stays (protocol-check registers its schemas as entity.<name> already).
// Who may see what: PRIVACY in api/ledgers.ts (§读5.1). Every id is a string like the other entities' (`ev.id`);
// foreign keys stay numbers like Thread.matter_id. JSON columns arrive parsed (no *_json on the wire).

const rowId = z.string();
const int = z.number().int();

/** events (04 §3): one thing someone needs from me or told me, from triage, replies, approvals, imports. */
export const Event = z.object({
  id: rowId,
  ts: ms,
  source: z.string(),
  ref: z.string(),
  place: text.nullable(),
  actor: text.nullable(),
  /** ask | decision | commitment | progress | risk | deadline | info */
  kind: z.string(),
  /** fyi | watch | reply | decide */
  level: z.string(),
  summary: text,
  link: z.string().nullable(),
  /** work | personal */
  domain: z.string().nullable(),
  matter_id: int.nullable(),
  topic: text.nullable(),
  /** open | done | dropped | seen */
  state: z.string(),
  done_at: ms.nullable(),
  /** replied | approved | rejected | owner | owner@<surface> | import */
  done_by: z.string().nullable(),
});
export type Event = z.infer<typeof Event>;

/** v0.27: explicit Kanban board column override for matters (optional; falls back to derived status/waiting posture). */
export const MatterBoardStage = z.enum(["triage", "active", "waiting", "review", "paused", "done"]);
export type MatterBoardStage = z.infer<typeof MatterBoardStage>;

/** matters (04 §3). `parent_id` = the mainline it sits under (one level); computed counts are optional. */
export const Matter = z.object({
  id: rowId,
  title: text.nullable(),
  domain: z.string().nullable(),
  lane: z.string().nullable(),
  /** open | active | paused | closing | reviewed | done | dropped | merged */
  status: z.string(),
  close_condition: text.nullable(),
  /** 话头、关键词 */
  keys: z.array(text),
  parent_id: int.nullable(),
  merged_into: int.nullable(),
  paused_at: ms.nullable(),
  last_activity_at: ms.nullable(),
  opened_at: ms.nullable(),
  closed_at: ms.nullable(),
  reviewed_at: ms.nullable(),
  /** events still open at reply / decide level */
  open_events: int.nonnegative().optional(),
  children: int.nonnegative().optional(),
  /** waiting posture across this matter and its open children: me | them | both | null */
  waiting_on: z.enum(["me", "them", "both"]).nullable().optional(),
  /** open reply/decide events + pending approvals on this matter family */
  wait_me_count: int.nonnegative().optional(),
  /** open watch events (waiting on others / follow-up) on this matter family */
  wait_them_count: int.nonnegative().optional(),
  /** earliest ts among active waiting items (prioritizing open watch when waiting on them) */
  wait_since: ms.nullable().optional(),
  /** redacted one-line preview of the top item currently waiting on me or them */
  wait_summary: text.nullable().optional(),
  /** true if created by auto_tidy and not undone */
  auto_created: z.boolean().optional(),
  /** latest undoable matter_op id by auto_tidy touching this matter */
  last_auto_op_id: rowId.nullable().optional(),
  /** v0.27: optional Kanban board stage column */
  board_stage: MatterBoardStage.nullable().optional(),
});
export type Matter = z.infer<typeof Matter>;

/** matter_ops (04 §3): merge, attach, move… each one undoable until undone. */
export const MatterOp = z.object({
  id: rowId,
  ts: ms,
  /** merge | attach | main | detach | status | event | move | topic | rename */
  kind: z.string(),
  summary: text.nullable(),
  why: text.nullable(),
  by: z.string(),
  review_id: int.nullable(),
  /** ["m12", "e88"] */
  touches: z.array(z.string()),
  /** has undo data and isn't undone yet */
  undoable: z.boolean(),
  undone_at: ms.nullable(),
  undone_by: z.string().nullable(),
});
export type MatterOp = z.infer<typeof MatterOp>;

/** timers, kind followup only (04 §10.1): 到点再看一眼. schedule / task timers are internal. */
export const Timer = z.object({
  id: rowId,
  /** followup */
  kind: z.string(),
  lane: z.string().nullable(),
  due_at: ms,
  note: text.nullable(),
  /** pending | done | cancelled | missed | skipped | skipped_by_check */
  status: z.string(),
  /** owner | agent */
  created_by: z.string().nullable(),
  matter_id: int.nullable(),
  task_id: z.string().nullable(),
  fired_at: ms.nullable(),
  ts: ms.nullable(),
});
export type Timer = z.infer<typeof Timer>;

/**
 * config_changes (04 §9), entity `config`. Never a secret value: secrets.env rows only say "added NAME" / "updated
 * NAME" / "cleared NAME"; self.yaml rows only say it changed.
 */
export const ConfigChange = z.object({
  id: rowId,
  ts: ms.nullable(),
  file: z.string().nullable(),
  diff: text.nullable(),
  /** console | client | chat | card | command | upgrade | proposal | manual */
  source: z.string().nullable(),
  /** device:<id> | <channel> | run:<id> */
  actor: z.string().nullable(),
});
export type ConfigChange = z.infer<typeof ConfigChange>;

/** suggestions (04 §2): something it thought of, with why now and how I'd ask for it. */
export const Suggestion = z.object({
  id: rowId,
  ts: ms,
  /** agent */
  origin: z.string(),
  text,
  why_now: text.nullable(),
  opener: text.nullable(),
  /** work | personal */
  domain: z.string(),
  matter_id: int.nullable(),
  refs: z.array(z.string()),
  /** new | acted | dismissed | expired */
  status: z.string(),
  decided_at: ms.nullable(),
});
export type Suggestion = z.infer<typeof Suggestion>;

/** matter_reviews (04 §3), entity `tidy`: one 每日整理 question with its options (§读3). */
export const Tidy = z.object({
  id: rowId,
  /** group | stale | old_ask | suspect | topic */
  kind: z.string(),
  prio: int,
  why: text.nullable(),
  /** what the question is about (events, matters, topic); shape per kind */
  data: z.unknown(),
  /** code | model */
  origin: z.string(),
  /** pending | shown | acted | ok | void */
  status: z.string(),
  snooze_until: ms.nullable(),
  created_at: ms.nullable(),
  decided_at: ms.nullable(),
  decided_by: z.string().nullable(),
  /** the option I took, and the matter_op it made (undo goes through that op) */
  action: z.string().nullable(),
  op_id: int.nullable(),
  /** what I can answer: `a` goes into POST /api/v1/tidy/:id */
  options: z.array(z.object({ a: z.string(), label: text })),
  /** the question in words (W5a: the client had nothing to show but `data`) */
  text: text.nullable().optional(),
});
export type Tidy = z.infer<typeof Tidy>;

/** learned_items (04 §9), entity `learned`: 学到的, each one I can veto (§进3.2). */
export const Learned = z.object({
  id: rowId,
  /** insight | style | reminder_pref | example | memory_edit | triage_rule (#161, his triage corrections) */
  kind: z.string(),
  /** insight: lens:<lens> | crosscheck | guidance; style, example: person:<id> | scene:<name> */
  scope: z.string().nullable(),
  text,
  /** ["approval:12", "review:3", "reading:7"] */
  src: z.array(z.string()),
  /** memory_edit → home:<path>@<commit>; example → approval:<id> */
  ref: z.string().nullable(),
  /** owner | work | shared */
  visibility: z.string(),
  /** live | vetoed | superseded */
  status: z.string(),
  effective_at: ms,
  vetoed_at: ms.nullable(),
  /** dismissal:<id> */
  veto_ref: z.string().nullable(),
  created_at: ms,
  updated_at: ms.nullable(),
});
export type Learned = z.infer<typeof Learned>;

/** proposals (04 §9): one improve proposal. B changes a TUNABLE file, C code via a node agent's PR (§进2.4). */
export const Proposal = z.object({
  id: rowId,
  ts: ms.nullable(),
  /** B | C */
  tier: z.string(),
  /** B: the file; C: the code area. Dedupe against waiting cards goes by it (§进2.4) */
  target: z.string(),
  /** owner (reviews, outlooks, crosscheck method → my DM and clients) | admin */
  route: z.string().nullable(),
  problem: text.nullable(),
  hypothesis: text.nullable(),
  change: text.nullable(),
  /** case ids, at least 2 */
  evidence: z.array(z.string()),
  /** status held: what I said vs what it saw me do (§进3.1) */
  held: z.object({ said: z.array(z.string()), used: z.array(z.string()) }).nullable(),
  /** B: whole file before / after; C: null (no patch) */
  old_ref: BlobRef.nullable(),
  new_ref: BlobRef.nullable(),
  old_version: z.string().nullable(),
  new_version: z.string().nullable(),
  /** replay: old vs new, expected cost change */
  replay: z.unknown(),
  /** proposed | held | approved | live | kept | rolled_back | rejected | expired | superseded | conflict */
  status: z.string(),
  /** the card (approval kind proposal) it rides on */
  approval_id: z.string().nullable(),
  decide_note: text.nullable(),
  task_id: z.string().nullable(),
  pr_url: z.string().nullable(),
  applied_at: ms.nullable(),
  applied_sha: z.string().nullable(),
  /** two weeks after going live */
  review_due: ms.nullable(),
  review: z.unknown(),
  rollback_approval_id: z.string().nullable(),
  rollback_of: int.nullable(),
});
export type Proposal = z.infer<typeof Proposal>;

/** reading_revisits / outlook_revisits: what I said looking back. */
export const Revisit = z.object({
  id: rowId,
  /** reading: which claim (claims[i]); null = the whole reading. Absent on outlook revisits */
  claim_idx: int.nullable().optional(),
  ts: ms.nullable(),
  /** my own words */
  text: text.nullable(),
  /** resonant | neutral | not_yet (my words win) */
  feeling: z.string().nullable(),
  src: z.string().nullable(),
});
export type Revisit = z.infer<typeof Revisit>;

/** Structured Four-Pillar Bazi (八字) chart payload produced by built-in deterministic engine. */
export const BaziChartData = z.object({
  kind: z.literal("bazi"),
  calendar: z.enum(["solar", "lunar"]),
  solarDate: z.string(),
  trueSolarTime: z.string(),
  lunarLabel: z.string(),
  gender: z.enum(["male", "female"]),
  place: z.string().optional(),
  dayMaster: z.object({
    stem: z.string(),
    element: z.string(),
    polarity: z.string(),
    strength: z.string(),
    favorable: z.array(z.string()),
  }),
  pillars: z.array(z.object({
    key: z.string(),
    label: z.string(),
    stem: z.string(),
    branch: z.string(),
    stemElement: z.string(),
    branchElement: z.string(),
    tenGod: z.string(),
    hiddenStems: z.array(z.object({
      stem: z.string(),
      element: z.string(),
      tenGod: z.string(),
    })),
    nayin: z.string(),
    lifeStage: z.string(),
  })),
  elements: z.array(z.object({
    element: z.string(),
    count: z.number(),
    percent: z.number(),
  })),
  voidBranches: z.tuple([z.string(), z.string()]),
  dayunStartAge: z.number(),
  dayun: z.array(z.object({
    stem: z.string(),
    branch: z.string(),
    startAge: z.number(),
    endAge: z.number(),
    startYear: z.number(),
    tenGod: z.string(),
    active: z.boolean().optional(),
  })),
  liunian: z.object({
    year: z.number(),
    stem: z.string(),
    branch: z.string(),
    tenGod: z.string(),
  }).optional(),
  liuyue: z.object({
    month: z.number(),
    term: z.string(),
    stem: z.string(),
    branch: z.string(),
    tenGod: z.string(),
  }).optional(),
});
export type BaziChartData = z.infer<typeof BaziChartData>;

/** Structured 12-Palace Ziwei Doushu / Zhanbu (紫微/紫占) chart payload produced by built-in deterministic engine. */
export const ZiweiChartData = z.object({
  kind: z.literal("ziwei"),
  mode: z.string(),
  solarDate: z.string(),
  trueSolarTime: z.string().optional(),
  lunarLabel: z.string(),
  gender: z.string().optional(),
  place: z.string().optional(),
  bureau: z.string(),
  mingBranch: z.string(),
  shenBranch: z.string(),
  mingMaster: z.string(),
  shenMaster: z.string(),
  yearStem: z.string(),
  sihua: z.object({
    lu: z.string(),
    quan: z.string(),
    ke: z.string(),
    ji: z.string(),
  }),
  palaces: z.array(z.object({
    branch: z.string(),
    stem: z.string(),
    name: z.string(),
    isMing: z.boolean().optional(),
    isShen: z.boolean().optional(),
    daxian: z.string().optional(),
    majorStars: z.array(z.object({
      name: z.string(),
      brightness: z.string().optional(),
      sihua: z.string().optional(),
    })),
    auxStars: z.array(z.object({
      name: z.string(),
      kind: z.string(),
      sihua: z.string().optional(),
    })),
    sanfang: z.array(z.string()),
  })),
  focus: z.object({
    year: z.number().optional(),
    month: z.number().optional(),
    liunianBranch: z.string().optional(),
    liuyueBranch: z.string().optional(),
  }).optional(),
});
export type ZiweiChartData = z.infer<typeof ZiweiChartData>;

/** Structured Liuyao / Zhouyi (六爻) hexagram chart payload produced by built-in deterministic engine. */
export const LiuyaoChartData = z.object({
  kind: z.literal("liuyao"),
  castMethod: z.string(),
  castTime: z.string(),
  ganzhi: z.object({
    year: z.string(),
    month: z.string(),
    day: z.string(),
    hour: z.string(),
  }),
  voidBranches: z.tuple([z.string(), z.string()]),
  question: z.string().optional(),
  primary: z.object({
    name: z.string(),
    shortName: z.string(),
    number: z.number(),
    palace: z.string(),
    palaceElement: z.string(),
    upperTrigram: z.string(),
    lowerTrigram: z.string(),
    guaCi: z.string(),
    xiangCi: z.string(),
    plainSummary: z.string(),
  }),
  transformed: z.object({
    name: z.string(),
    shortName: z.string(),
    number: z.number(),
    upperTrigram: z.string(),
    lowerTrigram: z.string(),
    guaCi: z.string(),
    plainSummary: z.string(),
  }).optional(),
  nuclear: z.object({
    name: z.string(),
    shortName: z.string(),
    number: z.number(),
  }).optional(),
  lines: z.array(z.object({
    position: z.number(),
    label: z.string(),
    value: z.number(),
    yinYang: z.string(),
    moving: z.boolean(),
    changedTo: z.string().optional(),
    branch: z.string(),
    element: z.string(),
    relative: z.string(),
    spirit: z.string(),
    isShi: z.boolean().optional(),
    isYing: z.boolean().optional(),
    isVoid: z.boolean().optional(),
    yaoCi: z.string(),
  })),
  movingPositions: z.array(z.number()),
  ruleHint: z.string(),
});
export type LiuyaoChartData = z.infer<typeof LiuyaoChartData>;

/** Structured visual chart payload discriminated by `kind`. */
export const ChartData = z.discriminatedUnion("kind", [BaziChartData, ZiweiChartData, LiuyaoChartData]);
export type ChartData = z.infer<typeof ChartData>;

/** readings + reading_revisits (04 §8), entity `reading`: one lens's view, frozen once done (§参1). */
export const Reading = z.object({
  id: rowId,
  ts: ms,
  /** a lens id | agent */
  lens: z.string(),
  /** the lens's display name */
  lens_name: text.nullable().optional(),
  method: z.string().nullable(),
  profile_version: z.string().nullable(),
  question: text.nullable(),
  /** day | week | month | matter */
  horizon: z.string().nullable(),
  period: z.string().nullable(),
  matter_id: int.nullable(),
  outlook_id: int.nullable(),
  reading: text.nullable(),
  notice: z.array(text),
  claims: z.array(z.object({ claim: text, revisit_at: z.string().nullable().optional(), look_for: text.nullable().optional() })),
  /** the chart as it was (blob) */
  chart_ref: BlobRef.nullable(),
  frozen_hash: z.string().nullable(),
  /** queued | running | done | failed */
  status: z.string(),
  error: text.nullable(),
  /** job | owner | agent */
  requested_by: z.string().nullable(),
  done_at: ms.nullable(),
  revisits: z.array(Revisit),
  /** structured chart payload from built-in deterministic engines (bazi | ziwei | liuyao) */
  chart_data: ChartData.optional(),
  /** offline_llm | local_engine */
  interpretation_mode: z.string().optional(),
  /** human-readable method label */
  method_label: z.string().optional(),
});
export type Reading = z.infer<typeof Reading>;

/** crosschecks (04 §8): facts, lenses, body, others' words and mine side by side; frozen when written (§参2). */
export const Crosscheck = z.object({
  id: rowId,
  ts: ms,
  /** matter | outlook | review | habit | relation | body | ad_hoc */
  kind: z.string(),
  matter_id: int.nullable(),
  outlook_id: int.nullable(),
  person_id: int.nullable(),
  question: text.nullable(),
  prompt_version: z.string().nullable(),
  /** which views it actually used: [{slot: facts | lens | body | others | mine, refs}] */
  sources: z.array(z.object({ slot: z.string(), refs: z.array(z.string()) })),
  reading_ids: z.array(int),
  agreements: text.nullable(),
  divergences: text.nullable(),
  blind_spots: text.nullable(),
  suggestion: text.nullable(),
  /** 取信: what can't be settled, [{a: {ref, date}, b: {ref, date}}] */
  disputes: z.array(z.unknown()),
  frozen_hash: z.string(),
  /** done | revisited */
  status: z.string(),
  feeling: z.string().nullable(),
  owner_words: text.nullable(),
  revisited_at: ms.nullable(),
});
export type Crosscheck = z.infer<typeof Crosscheck>;

/** outlooks + outlook_revisits (04 §8): one 前瞻 item, frozen when written (§觉2). */
export const Outlook = z.object({
  id: rowId,
  /** day | week | month | matter */
  horizon: z.string(),
  period: z.string(),
  lane: z.string().nullable(),
  parent_id: int.nullable(),
  text,
  /** ["reading:12", "review:3"] */
  why_refs: z.array(z.string()),
  look_for: text.nullable(),
  /** local date */
  revisit_at: z.string().nullable(),
  reading_ids: z.array(int),
  frozen_hash: z.string().nullable(),
  /** drafted | sent | discussed | revisited */
  status: z.string(),
  matter_id: int.nullable(),
  ts: ms,
  revisits: z.array(Revisit),
});
export type Outlook = z.infer<typeof Outlook>;

/** reviews (04 §8): day, week, month, or a matter closing (§觉4). */
export const Review = z.object({
  id: rowId,
  /** day | week | month | matter */
  kind: z.string(),
  period: z.string(),
  matter_id: int.nullable(),
  facts: text.nullable(),
  owner_words: z.array(text),
  agent_notes: text.nullable(),
  /** chatted | unchatted */
  status: z.string(),
  /** sent | replied | not_sent */
  delivery: z.string().nullable(),
  ts: ms.nullable(),
});
export type Review = z.infer<typeof Review>;

/** self_items (04 §8): 习气 and 节律 it sees in me, each with its evidence; I can endorse, edit, drop, delete (§改1). */
export const SelfItem = z.object({
  id: rowId,
  /** habit | rhythm */
  kind: z.string(),
  /** drain | nourish | null */
  side: z.string().nullable(),
  text,
  /** candidate | endorsed | seeing_off | faded | let_go | dropped */
  status: z.string(),
  /** ["msg:…", "review:3", …] */
  evidence: z.array(z.string()),
  /** I said it myself */
  owner_said: z.boolean(),
  /** 对不上: endorsed items it contradicts */
  mismatch: z.array(int),
  first_seen: ms.nullable(),
  last_seen: ms.nullable(),
  updated_at: ms.nullable(),
  note: text.nullable(),
});
export type SelfItem = z.infer<typeof SelfItem>;

/** body_entries (04 §8), entity `body` (§读5.2). */
export const Body = z.object({
  id: rowId,
  ts: ms,
  /** local date */
  date: z.string(),
  /** daily_summary | checkup | symptom | note */
  kind: z.string(),
  summary: text,
  /** {sleep_min, steps, hr_rest, …} or checkup values */
  metrics: z.record(z.string(), z.unknown()).nullable(),
  /** owner_chat (a sentence I said, in chat or typed into a client) | upload | device_sync */
  source: z.string(),
  /** body:<relative path>: the original, in the owner-only attachment area */
  raw_ref: z.string().nullable(),
  /** a checkup is parsed first; only after I confirm it goes into self/body/ */
  confirmed: z.boolean(),
  note: text.nullable(),
});
export type Body = z.infer<typeof Body>;

/** life_notes (04 §8), entity `note`: 随手记. */
export const Note = z.object({
  id: rowId,
  ts: ms.nullable(),
  text,
  /** work | family | friends | body | mind */
  domain: z.string().nullable(),
  matter_id: int.nullable(),
  people: z.array(text),
  /** owner@<surface> */
  src: z.string().nullable(),
});
export type Note = z.infer<typeof Note>;

/** W5 entities (04 §10.1 names), all in ENTITY_DATA since W5a; only grows. */
export const W5_ENTITY_DATA = {
  event: Event, matter: Matter, matter_op: MatterOp, timer: Timer, config: ConfigChange,
  suggestion: Suggestion, tidy: Tidy, learned: Learned, proposal: Proposal,
  reading: Reading, crosscheck: Crosscheck, outlook: Outlook, review: Review, self_item: SelfItem, body: Body, note: Note,
} as const;
export type W5EntityName = keyof typeof W5_ENTITY_DATA;
export const W5_ENTITY_NAMES = Object.keys(W5_ENTITY_DATA) as W5EntityName[];

/**
 * `ev.entity` → the shape of `ev.data` on upsert. A delete carries no data. Only grows. Declared last because the W5
 * schemas are defined above it. W5b brought learned, proposal and config with their views (views.ts); W5a the rest
 * (ledger-views.ts). Who may see them is PRIVACY in api/ledgers.ts.
 */
export const ENTITY_DATA = {
  ...BASE_ENTITY_DATA,
  ...W5_ENTITY_DATA,
  room: Room,
  artifact: Artifact,
  project: Project,
  kb_doc: KbDocEvent,
  wiki_entity: WikiEntityEvent,
} as const;
export type EntityName = keyof typeof ENTITY_DATA;
export const ENTITY_NAMES = Object.keys(ENTITY_DATA) as EntityName[];
export type EntityData = { [K in EntityName]: z.infer<(typeof ENTITY_DATA)[K]> };
