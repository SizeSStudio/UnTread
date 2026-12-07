// View functions (03 「api」): the one place an entity's content is read, shared by bootstrap, GET and the event pump,
// so a client sees the same shape whichever way it arrived. Shapes are protocol/api/entities.ts. Bodies were redacted
// when they were written (items.ts); free-text columns that weren't (run errors, task errors) are redacted here.
// Text goes out as data: nothing here renders HTML or follows a link.
import { existsSync, openSync, readFileSync, readSync, closeSync, statSync } from "node:fs";
import { join } from "node:path";
import type { Approval, Artifact, BlobRef, ConfigChange, Device, DiffStat, EntityData, EntityName, Input, Item, KbDocEvent, Learned, Node, Project, Proposal, Room, Run, Task, TaskPr, TaskSession, Thread, TimelineEntry, WikiEntityEvent, Worktree } from "../../../protocol/api/entities.ts";
import type { ArtifactFile } from "../../../protocol/api/artifacts.ts";
import type { RoomParticipant } from "../../../protocol/api/rooms.ts";
import { normalizePlanSteps } from "../../../protocol/plan.ts";
import { LEDGER_ENTITIES, LEDGER_SOURCE, W5_ENTITIES, ledgerFromRow, privacyOf, type LedgerEntityName } from "./ledger-views.ts";
import { measureConf } from "../config/load.ts";
import type { Ease, Read } from "../../../protocol/api/push.ts";
import type { Db, Row } from "../db/db.ts";
import { localMidnight } from "../time.ts";
import { deliveryInfo } from "../approvals.ts";
import { redact, redactDeep } from "../tools/redact.ts";

const PREVIEW = 2048;
const str = (v: unknown): string | null => (v === null || v === undefined ? null : String(v));
const int = (v: unknown): number | null => (v === null || v === undefined ? null : Number(v));
const json = (v: unknown): unknown => {
  if (typeof v !== "string" || !v) return null;
  try { return JSON.parse(v); } catch { return null; }
};
const red = (v: unknown): string | null => (v === null || v === undefined ? null : redact(String(v)));

/** A `blob:<sha>` column as a BlobRef; null when there is none or the file is gone (GC'd). */
export function blobRef(blobs: string, ref: unknown, preview?: string): BlobRef | null {
  const m = typeof ref === "string" ? /^blob:([0-9a-f]{64})$/.exec(ref) : null;
  if (!m) return null;
  const f = join(blobs, m[1]!);
  if (!existsSync(f)) return null;
  const size = statSync(f).size;
  if (preview === undefined) {
    const buf = Buffer.alloc(Math.min(PREVIEW, size));
    const fd = openSync(f, "r");
    try { readSync(fd, buf, 0, buf.length, 0); } finally { closeSync(fd); }
    preview = redact(buf.toString("utf8").replace(/�$/, ""));
  }
  return { ref: `blob:${m[1]}`, size, preview };
}

/** The root mainline id of a matter, walking merged_into and parent_id on read (§触6.5). */
export function mainlineOf(db: Db, matterId: number | null): number | null {
  if (matterId == null) return null;
  let id = matterId;
  let last: number | null = null;
  const seen = new Set<number>([matterId]);
  for (let i = 0; i < 20; i++) {
    const m: { id: number; parent_id: number | null; merged_into: number | null } | undefined = db.one(
      "SELECT id, parent_id, merged_into FROM matters WHERE id = ?", id);
    if (!m) break;
    last = Number(m.id);
    const next: number | null = m.merged_into != null ? Number(m.merged_into) : m.parent_id != null ? Number(m.parent_id) : null;
    if (next == null || seen.has(next)) break;
    seen.add(next);
    id = next;
  }
  return last;
}

export const threadView = (db: Db, r: Row): Thread => {
  const matterId = int(r.matter_id);
  const specialistId = str(r.specialist_id);
  const projectId = str(r.project_id);
  return {
    id: String(r.id), lane: String(r.lane), kind: String(r.kind), domain: String(r.domain), title: str(r.title),
    matter_id: matterId, task_id: str(r.task_id), status: String(r.status), pinned: Number(r.pinned) === 1,
    created_at: Number(r.created_at), last_item_at: int(r.last_item_at), mainline_id: mainlineOf(db, matterId),
    specialist_id: specialistId,
    project_id: projectId,
  };
};

export function inputView(r: Row): Input {
  const p = (json(r.payload_json) ?? {}) as Record<string, unknown>;
  const owner = (r.kind === "user" || r.kind === "command") && ((typeof r.device_id === "string" && r.device_id !== "") || p.owner === true);
  const rawAtt = Array.isArray(p.attachments) ? p.attachments : [];
  const attachments = rawAtt
    .filter((a): a is { name: string; mime: string; size: number; blob_ref?: string } =>
      Boolean(a && typeof a === "object" && typeof (a as { name?: unknown }).name === "string" && typeof (a as { mime?: unknown }).mime === "string" && typeof (a as { size?: unknown }).size === "number"),
    )
    .map((a) => ({
      name: a.name,
      mime: a.mime,
      size: Math.max(0, Math.round(a.size)),
      ...(typeof a.blob_ref === "string" && /^blob:[0-9a-f]{64}$/.test(a.blob_ref) ? { blob_ref: a.blob_ref } : {}),
    }));
  return {
    id: String(r.id), lane: String(r.lane), kind: String(r.kind), source: String(r.source), status: String(r.status),
    run_id: str(r.run_id), device_id: str(r.device_id),
    text: typeof p.text === "string" ? p.text : null,
    sender_name: typeof p.sender_name === "string" ? p.sender_name : null,
    owner, ts: Number(r.ts),
    ...(attachments.length > 0 ? { attachments } : {}),
  };
}

export const runView = (r: Row, db?: Db): Run => {
  const id = String(r.id);
  let usage: Run["usage"];
  if (db) {
    const u = db.one<{ n: number; i: number; o: number; c: number }>(
      "SELECT COUNT(*) AS n, COALESCE(SUM(input_tokens), 0) AS i, COALESCE(SUM(output_tokens), 0) AS o, COALESCE(SUM(cost), 0) AS c FROM usage WHERE run_id = ?",
      id,
    );
    usage = u && Number(u.n) > 0
      ? { input: Math.max(0, Math.round(Number(u.i))), output: Math.max(0, Math.round(Number(u.o))), cost: Math.max(0, Number(u.c)) }
      : null;
  }
  return {
    id, lane: str(r.lane), role: str(r.role), tier: str(r.tier), model: str(r.model), status: String(r.status),
    stop_reason: str(r.stop_reason), error: red(r.error), task_id: str(r.task_id), device_id: str(r.device_id),
    started: int(r.started), ended: int(r.ended),
    ...(db ? { usage } : {}),
  };
};

/**
 * The `delta.item` a row finishes (protocol/api/stream.ts). An assistant message's deltas stream before its row
 * exists, under `<run>:a<n>`; every finished message writes exactly one row (dispatch.ts onItem), so n = how many
 * assistant rows of the run came before it. pump.ts's Live counts the same way.
 */
export const liveKeyOf = (db: Db, r: Row): string | null => {
  if (r.kind === "tool") return String(r.id);
  if (r.kind !== "assistant") return null;
  const n = Number(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM run_items WHERE run_id = ? AND kind = 'assistant' AND id < ?", String(r.run_id), Number(r.id))?.n ?? 0);
  return assistantKey(String(r.run_id), n);
};
export const assistantKey = (run: string, n: number) => `${run}:a${n}`;

export function itemView(db: Db, blobs: string, r: Row): Item {
  const body = json(r.body_json);
  const preview = body && typeof body === "object" && typeof (body as { preview?: unknown }).preview === "string" ? (body as { preview: string }).preview : undefined;
  return {
    id: String(r.id), lane: String(r.lane), run_id: String(r.run_id), kind: String(r.kind), status: String(r.status),
    ts: Number(r.ts), ended: int(r.ended), name: str(r.name), call_id: str(r.call_id), body,
    blob: blobRef(blobs, r.body_ref, preview), truncated: Number(r.truncated) === 1, live_key: liveKeyOf(db, r),
  };
}

export function approvalView(db: Db, blobs: string, r: Row): Approval {
  const id = Number(r.id);
  const out = db.one<Row>("SELECT status, error, ts FROM outbox WHERE approval_id = ?", id);
  const sn = r.status === "pending"
    ? db.one<{ snooze: string | null; not_before: number | null }>(
        "SELECT snooze, not_before FROM push_queue WHERE ref = ? AND snooze IS NOT NULL AND state IN ('wait','night','counted') ORDER BY id DESC LIMIT 1",
        `approval:${id}`)
    : undefined;
  const request = json(r.request_json);
  const reqPreview = r.request_ref ? JSON.stringify(request ?? "").slice(0, PREVIEW) : undefined;
  return {
    id: String(r.id), kind: String(r.kind), status: String(r.status), origin_lane: str(r.origin_lane), run_id: str(r.run_id),
    task_id: str(r.task_id), requester: str(r.requester), channel: str(r.channel), target: json(r.target_json),
    as_identity: str(r.as_identity), title: str(r.title), draft: str(r.draft), draft_version: Number(r.draft_version),
    request, request_blob: blobRef(blobs, r.request_ref, reqPreview), options: json(r.options_json), answer: json(r.answer_json),
    context: json(r.context_json), context_blob: blobRef(blobs, r.context_ref), refs: json(r.refs_json), checks: json(r.checks_json),
    expires_at: int(r.expires_at), decided_by: str(r.decided_by), decided_at: int(r.decided_at), decide_note: str(r.decide_note),
    final_text: str(r.final_text), result: str(r.result), matter_id: int(r.matter_id),
    delivery: out ? { status: String(out.status), error: red(out.error), ts: int(out.ts), ...deliveryInfo(str(r.channel), String(out.status), str(out.error)) } : null,
    ts: Number(r.ts),
    snooze: sn?.snooze ?? null,
    snooze_until: sn ? int(sn.not_before) : null,
  };
}

/**
 * A task. With `db` (every path that has one) the W4 fields too: needs_you is computed here (04 §4: interrupted, or
 * running with no output for measure.stuck_minutes and not waiting out a quota), never stored. `prs` (indexed by
 * task_prs_task) and `diff_stat` (only when `diff_ref` is finalized, zero disk IO while running) are included on the
 * base view so task lists and stream events can render status capsules without N+1 fetches. `detail` (GET /tasks/:id)
 * adds `sessions` and `worktrees`.
 */
export function taskView(blobs: string, r: Row, db?: Db, o: { detail?: boolean; now?: number } = {}): Task {
  const rawSteps = json(r.steps_json);
  const steps = Array.isArray(rawSteps)
    ? normalizePlanSteps(rawSteps).map((s) => ({ title: redact(s.title), status: s.status }))
    : [];
  const base: Task = {
    id: String(r.id), origin_lane: str(r.origin_lane), goal: String(r.goal), status: String(r.status), repo: str(r.repo),
    node: str(r.node), agent: str(r.agent), attempt: Number(r.attempt), turn: Number(r.turn), quota_until: int(r.quota_until),
    result: redactDeep(json(r.result_json)), diff_blob: blobRef(blobs, r.diff_ref), error: red(r.error), matter_id: int(r.matter_id),
    started: int(r.started), ended: int(r.ended), ts: Number(r.ts),
    ...(steps.length > 0 ? { steps } : {}),
    parent_id: str(r.parent_id),
    base_branch: str(r.base_branch),
    room_id: str(r.room_id),
    review_state: str(r.review_state),
    watch_json: str(r.watch_json),
    project_id: str(r.project_id),
  };
  if (!db) return base;
  const id = String(r.id), now = o.now ?? Date.now();
  const stuck = r.status === "running" && r.quota_until == null && r.last_output_at != null && Number(r.last_output_at) < now - measureConf().stuck_minutes * 60_000;
  const waiting = db.one<{ id: number }>("SELECT id FROM approvals WHERE task_id = ? AND attempt = ? AND status = 'pending' AND kind IN ('glance','ask') ORDER BY id LIMIT 1", id, Number(r.attempt));
  const caps = r.node && r.agent ? ((json(db.one<{ caps_json: string }>("SELECT caps_json FROM nodes WHERE device_id = ?", String(r.node))?.caps_json) ?? {}) as Record<string, unknown>)[String(r.agent)] : undefined;
  const dependsOn = db
    .all<{ depends_on_task_id: string; require_done: number }>(
      "SELECT depends_on_task_id, require_done FROM task_deps WHERE task_id = ? ORDER BY created_at ASC",
      id,
    )
    .map((dep) => ({ task_id: String(dep.depends_on_task_id), require_done: Number(dep.require_done) !== 0 }));
  const t: Task = {
    ...base, workdir: str(r.workdir), mode: str(r.mode), session_ref: str(r.session_ref), last_output_at: int(r.last_output_at),
    needs_you: r.status === "interrupted" || stuck,
    waiting_approval: waiting ? String(waiting.id) : null,
    queued_steers: Number(db.one<{ n: number }>("SELECT COUNT(*) AS n FROM inbox WHERE lane = ? AND status = 'received' AND kind = 'user'", `task:${id}`)?.n ?? 0),
    diff_stat: r.diff_ref ? diffStat(blobs, r.diff_ref) : null,
    prs: db.all<Row>("SELECT * FROM task_prs WHERE task_id = ? ORDER BY id", id).map(prView),
    depends_on: dependsOn,
    ...(caps && typeof caps === "object" ? { caps: Object.fromEntries(Object.entries(caps).filter(([, v]) => typeof v === "boolean")) as Record<string, boolean> } : {}),
  };
  if (!o.detail) return t;
  return {
    ...t,
    sessions: db.all<Row>("SELECT * FROM task_sessions WHERE task_id = ? ORDER BY opened_at", id).map((s) => sessionView(blobs, s)),
    worktrees: db.all<Row>("SELECT * FROM worktrees WHERE task_id = ? ORDER BY created_at", id).map(worktreeView),
  };
}

export const sessionView = (blobs: string, r: Row): TaskSession => ({
  node: String(r.node), agent: String(r.agent), session_ref: String(r.session_ref), workdir: str(r.workdir), proc: String(r.proc),
  last_attempt: Number(r.last_attempt), handoff_blob: blobRef(blobs, r.handoff_ref), opened_at: Number(r.opened_at), released_at: int(r.released_at),
});
export const worktreeView = (r: Row): Worktree => ({
  node: String(r.node), path: String(r.path), task_id: String(r.task_id), repo: String(r.repo), branch: String(r.branch), state: String(r.state),
  cleanable_at: int(r.cleanable_at), deleted_at: int(r.deleted_at), deleted_by: str(r.deleted_by), created_at: Number(r.created_at),
});
export const prView = (r: Row): TaskPr => ({
  id: String(r.id), task_id: String(r.task_id), node: String(r.node), url: String(r.url), repo: str(r.repo), number: int(r.number),
  branch: str(r.branch), state: String(r.state), ci: str(r.ci), head_sha: str(r.head_sha), red_streak: Number(r.red_streak),
  checked_at: int(r.checked_at), opened_at: Number(r.opened_at), closed_at: int(r.closed_at),
});

/** The files of a unified diff (git diff's `diff --git a/… b/…` headers), counted from the blob. Not there → null. */
export function diffStat(blobs: string, ref: unknown): DiffStat | null {
  const m = typeof ref === "string" ? /^blob:([0-9a-f]{64})$/.exec(ref) : null;
  if (!m || !existsSync(join(blobs, m[1]!))) return null;
  const files: DiffStat["files"] = [];
  let cur: DiffStat["files"][number] | undefined;
  for (const line of readFileSync(join(blobs, m[1]!), "utf8").split("\n")) {
    const h = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
    if (h) { files.push((cur = { path: h[2]!, added: 0, removed: 0 })); continue; }
    if (!cur) continue;
    if (line.startsWith("Binary files ")) cur.binary = true;
    else if (line.startsWith("+") && !line.startsWith("+++ ")) cur.added++;
    else if (line.startsWith("-") && !line.startsWith("--- ")) cur.removed++;
  }
  return { files, added: files.reduce((a, f) => a + f.added, 0), removed: files.reduce((a, f) => a + f.removed, 0) };
}

export const deviceView = (r: Row): Device => ({
  id: String(r.id), name: String(r.name), platform: str(r.platform), role: String(r.role), version: str(r.version),
  created_at: Number(r.created_at), last_seen: int(r.last_seen), last_ip_masked: str(r.last_ip_masked),
  removed_at: int(r.removed_at), removed_by: str(r.removed_by),
  push: typeof r.push_token === "string" && r.push_token.length > 0,
});

export const readView = (r: Row): Read => ({ ref: String(r.ref), upto_ts: int(r.upto_ts), read_at: Number(r.read_at), via: String(r.via) });

/** kv `ease` = {on, since} (W3b writes it). 第 N 天 counts local days, 1 on the day it went on. */
export function easeView(r: Row | undefined, now = Date.now()): Ease {
  const v = json(r?.v) as { on?: boolean; since?: number } | null;
  if (!v?.on || typeof v.since !== "number") return { on: false, since: null, day: null };
  return { on: true, since: v.since, day: Math.max(1, Math.round((localMidnight(now) - localMidnight(v.since)) / 86400_000) + 1) };
}

/**
 * nodes joined with devices (the local node has no devices row: it never pairs). sha, target_sha, upgrade_failed and
 * the node's name live in extra_json, written by the nodes module (W4a); running and cleanable are counted here.
 */
export function nodeView(db: Db, r: Row): Node {
  const x = (json(r.extra_json) ?? {}) as Record<string, unknown>;
  const id = String(r.device_id);
  const d = db.one<Row>("SELECT name, platform FROM devices WHERE id = ?", id);
  const n = (sql: string) => Number(db.one<{ n: number }>(sql, id)?.n ?? 0);
  return {
    id, name: str(d?.name) ?? (id === "local" ? "本机" : str(x.name) ?? id.slice(0, 8)), platform: str(d?.platform), os: str(r.os),
    version: str(r.version), sha: str(x.sha), target_sha: str(x.target_sha), status: String(r.status), status_at: int(r.status_at),
    agents: json(r.agents_json),
    ...(Array.isArray(x.agent_probes) ? { agent_probes: x.agent_probes as Node["agent_probes"] } : {}),
    caps: json(r.caps_json), quotas: json(r.quota_json), max_parallel: int(r.max_parallel),
    upgrade_failed: x.upgrade_failed ?? null,
    running: n("SELECT COUNT(*) AS n FROM tasks WHERE node = ? AND status IN ('running','waiting','waiting_node')"),
    cleanable: n("SELECT COUNT(*) AS n FROM worktrees WHERE node = ? AND state = 'cleanable'"),
  };
}

// ── W5b: 它自己 (learned_items, proposals, config_changes; 04 §9) ─────────────────────────────────────────────────

const arr = (v: unknown): string[] => { const j = json(v); return Array.isArray(j) ? j.map(String) : []; };

export const learnedView = (r: Row): Learned => ({
  id: String(r.id), kind: String(r.kind), scope: str(r.scope), text: String(r.text), src: arr(r.src_json), ref: str(r.ref),
  visibility: String(r.visibility), status: String(r.status), effective_at: Number(r.effective_at), vetoed_at: int(r.vetoed_at),
  veto_ref: str(r.veto_ref), created_at: Number(r.created_at), updated_at: int(r.updated_at),
});

export function proposalView(blobs: string, r: Row): Proposal {
  const held = json(r.held_json) as { said?: unknown; used?: unknown } | null;
  return {
    id: String(r.id), ts: int(r.ts), tier: String(r.tier), target: String(r.target), route: str(r.route),
    problem: str(r.problem), hypothesis: str(r.hypothesis), change: str(r.change), evidence: arr(r.evidence_json),
    held: held ? { said: Array.isArray(held.said) ? held.said.map(String) : [], used: Array.isArray(held.used) ? held.used.map(String) : [] } : null,
    old_ref: blobRef(blobs, r.old_ref), new_ref: blobRef(blobs, r.new_ref), old_version: str(r.old_version), new_version: str(r.new_version),
    replay: json(r.replay_json), status: String(r.status), approval_id: str(r.approval_id), decide_note: str(r.decide_note),
    task_id: str(r.task_id), pr_url: str(r.pr_url), applied_at: int(r.applied_at), applied_sha: str(r.applied_sha),
    review_due: int(r.review_due), review: json(r.review_json), rollback_approval_id: str(r.rollback_approval_id), rollback_of: int(r.rollback_of),
  };
}

/** config_changes, entity `config`. Rows never hold a secret value (secrets-edit.ts writes only "added NAME" etc). */
export const configChangeView = (r: Row): ConfigChange => ({
  id: String(r.id), ts: int(r.ts), file: str(r.file), diff: str(r.diff), source: str(r.source), actor: str(r.actor),
});

// ── v0.27: War Rooms & Artifacts (v6.sql) ────────────────────────────────────────────────────────────────────────

const SHA256_RE = /^[0-9a-f]{64}$/;

export function roomView(db: Db, r: Row): Room {
  const participants: RoomParticipant[] = db
    .all<Row>("SELECT * FROM room_participants WHERE room_id = ? ORDER BY joined_at ASC, agent_id ASC", String(r.id))
    .map((p) => ({
      agent_id: String(p.agent_id),
      kind: String(p.kind) as RoomParticipant["kind"],
      label: String(p.label),
      node_id: str(p.node_id),
      agent_type: str(p.agent_type),
      specialist_id: str(p.specialist_id),
      session_ref: str(p.session_ref),
      last_seq: Number(p.last_seq ?? 0),
      status: String(p.status ?? "idle") as RoomParticipant["status"],
      joined_at: Number(p.joined_at),
    }));
  return {
    id: String(r.id),
    title: String(r.title),
    goal: str(r.goal),
    matter_id: int(r.matter_id),
    repo: str(r.repo),
    node_id: str(r.node_id),
    steward_id: String(r.steward_id),
    status: String(r.status) as Room["status"],
    wake_budget: Number(r.wake_budget),
    created_at: Number(r.created_at),
    updated_at: Number(r.updated_at),
    participants,
  };
}

export function artifactView(r: Row): Artifact {
  const rawFiles = json(r.files_json);
  let files: ArtifactFile[] | undefined;
  if (Array.isArray(rawFiles)) {
    files = [];
    for (const item of rawFiles) {
      if (!item || typeof item !== "object") continue;
      const rec = item as Record<string, unknown>;
      if (
        typeof rec.path === "string"
        && typeof rec.mime === "string"
        && typeof rec.blob_sha === "string"
        && SHA256_RE.test(rec.blob_sha)
        && typeof rec.size === "number"
        && Number.isFinite(rec.size)
        && rec.size >= 0
      ) {
        files.push({
          path: rec.path,
          size: Math.trunc(rec.size),
          mime: rec.mime,
          blob_sha: rec.blob_sha,
        });
      }
    }
  }
  return {
    id: String(r.id),
    kind: String(r.kind) as Artifact["kind"],
    name: String(r.name),
    title: str(r.title),
    version: Number(r.version),
    entry: String(r.entry),
    blob_sha: String(r.blob_sha),
    size: Number(r.size),
    ...(files ? { files } : {}),
    allow_network: Number(r.allow_network) !== 0,
    thread_id: str(r.thread_id),
    room_id: str(r.room_id),
    task_id: str(r.task_id),
    ts: Number(r.ts),
  };
}

// ── PD-08 M1 (#307): Lightweight Project containers (v8.sql) ─────────────────────────────────────────────────────

export function projectView(r: Row): Project {
  const rawChats = json(r.feishu_chat_ids_json);
  const feishuChatIds = Array.isArray(rawChats)
    ? rawChats.filter((x): x is string => typeof x === "string" && x.trim().length > 0)
    : [];
  return {
    id: String(r.id),
    name: String(r.name),
    domain: String(r.domain) === "personal" ? "personal" : "work",
    workspace_path: str(r.workspace_path),
    node_id: str(r.node_id),
    default_executor: str(r.default_executor),
    feishu_chat_ids: feishuChatIds,
    sort_order: Number(r.sort_order ?? 0),
    status: String(r.status) === "archived" ? "archived" : "active",
    created_at: Number(r.created_at),
    updated_at: Number(r.updated_at),
  };
}

// ── KB 1.0 real-time signal caches (v9.sql) ──────────────────────────────────────────────────────────────────────

export const kbDocSignalView = (r: Row): KbDocEvent => ({
  id: String(r.id),
  entity_id: str(r.entity_id),
  domain: String(r.domain),
  title: String(r.title),
  doc_class: String(r.doc_class) as KbDocEvent["doc_class"],
  lifecycle_status: String(r.lifecycle_status) as KbDocEvent["lifecycle_status"],
  doc_family_id: String(r.doc_family_id),
  inbox_state: String(r.inbox_state) as KbDocEvent["inbox_state"],
  vault_status: String(r.vault_status) as KbDocEvent["vault_status"],
  version_label: String(r.version_label ?? ""),
  version_count: Math.max(1, Number(r.version_count ?? 1)),
  mtime: Number(r.mtime ?? 0),
  ts: Number(r.ts),
});

export const wikiEntitySignalView = (r: Row): WikiEntityEvent => ({
  id: String(r.id),
  path: String(r.path),
  title: String(r.title),
  visibility: String(r.visibility) === "owner" ? "owner" : "work",
  compiled_at: str(r.compiled_at),
  dirty: Number(r.dirty ?? 0) !== 0,
  commit_sha: str(r.commit_sha),
  ts: Number(r.ts),
});

/** The table and key behind each entity the stream carries (the rest of W5 is LEDGER_SOURCE in ledger-views.ts). */
const SOURCE: Record<Exclude<EntityName, LedgerEntityName>, { sql: string; key: (ref: string) => string | number }> = {
  thread: { sql: "SELECT * FROM threads WHERE id = ?", key: (r) => r },
  input: { sql: "SELECT * FROM inbox WHERE id = ?", key: Number },
  run: { sql: "SELECT * FROM runs WHERE id = ?", key: (r) => r },
  item: { sql: "SELECT * FROM run_items WHERE id = ?", key: Number },
  approval: { sql: "SELECT * FROM approvals WHERE id = ?", key: Number },
  task: { sql: "SELECT * FROM tasks WHERE id = ?", key: (r) => r },
  device: { sql: "SELECT * FROM devices WHERE id = ?", key: (r) => r },
  read: { sql: "SELECT * FROM reads WHERE ref = ?", key: (r) => r },
  // ease is always there (off when the kv row is missing): the LEFT JOIN gives one row either way
  ease: { sql: "SELECT kv.v FROM (SELECT ? AS id) one LEFT JOIN kv ON kv.k = 'ease' AND one.id = 'ease'", key: (r) => r },
  node: { sql: "SELECT * FROM nodes WHERE device_id = ?", key: (r) => r },
  learned: { sql: "SELECT * FROM learned_items WHERE id = ?", key: Number },
  proposal: { sql: "SELECT * FROM proposals WHERE id = ?", key: Number },
  config: { sql: "SELECT * FROM config_changes WHERE id = ?", key: Number },
  room: { sql: "SELECT * FROM rooms WHERE id = ?", key: (r) => r },
  artifact: { sql: "SELECT * FROM artifacts WHERE id = ?", key: (r) => r },
  project: { sql: "SELECT * FROM projects WHERE id = ?", key: (r) => r },
  kb_doc: { sql: "SELECT * FROM kb_doc_signals WHERE id = ?", key: (r) => r },
  wiki_entity: { sql: "SELECT * FROM wiki_entity_signals WHERE id = ?", key: (r) => r },
};

// LEDGER_SOURCE is only read inside functions: ledger-views.ts imports blobRef from here (a cycle at load time)
export const isEntity = (e: string): e is EntityName => Object.hasOwn(SOURCE, e) || Object.hasOwn(LEDGER_SOURCE, e);
const sourceOf = (e: EntityName) => (LEDGER_ENTITIES.has(e) ? LEDGER_SOURCE[e as LedgerEntityName] : SOURCE[e as Exclude<EntityName, LedgerEntityName>]);

export function fromRow<E extends EntityName>(db: Db, blobs: string, entity: E, r: Row): EntityData[E] {
  switch (entity) {
    case "thread": return threadView(db, r) as EntityData[E];
    case "input": return inputView(r) as EntityData[E];
    case "run": return runView(r, db) as EntityData[E];
    case "item": return itemView(db, blobs, r) as EntityData[E];
    case "approval": return approvalView(db, blobs, r) as EntityData[E];
    case "task": return taskView(blobs, r, db) as EntityData[E];
    case "device": return deviceView(r) as EntityData[E];
    case "read": return readView(r) as EntityData[E];
    case "ease": return easeView(r) as EntityData[E];
    case "node": return nodeView(db, r) as EntityData[E];
    case "learned": return learnedView(r) as EntityData[E];
    case "proposal": return proposalView(blobs, r) as EntityData[E];
    case "config": return configChangeView(r) as EntityData[E];
    case "room": return roomView(db, r) as EntityData[E];
    case "artifact": return artifactView(r) as EntityData[E];
    case "project": return projectView(r) as EntityData[E];
    case "kb_doc": return kbDocSignalView(r) as EntityData[E];
    case "wiki_entity": return wikiEntitySignalView(r) as EntityData[E];
    default: return ledgerFromRow(db, blobs, entity as LedgerEntityName, r) as EntityData[E];
  }
  throw new Error(`no view for ${String(entity)}`);
}

/** The entity as it is now; undefined = gone (or not an entity we carry). */
export function view(db: Db, blobs: string, entity: string, ref: string): unknown {
  if (!isEntity(entity)) return undefined;
  const s = sourceOf(entity);
  const r = db.one<Row>(s.sql, s.key(ref));
  return r ? (fromRow(db, blobs, entity, r) ?? undefined) : undefined;
}

// ── visibility (§读5.1, 04 「可见」) ──────────────────────────────────────────────────────────────────────────
// /api/v1 has one reader role, `client` (a paired device or the CLI): it is me, so it sees work, personal and owner
// content alike. A `node` never gets here (the dispatcher's authorize() 403s it) and never holds a stream; this check
// is the second wall, so even a wiring mistake can't push personal content to a node.
export type Role = "client" | "node";
// W5 (§读5.1, PRIVACY in protocol/api/ledgers.ts): owner and personal entities go to client connections only, said
// out loud here so loosening the role check above can't leak them; row-level ones are clients only too for now.
export const visibleTo = (role: Role, entity: string, _data: unknown): boolean => {
  if (W5_ENTITIES.has(entity) && privacyOf(entity) !== "row" && role !== "client") return false;
  return role === "client";
};

// ── timelines (§触6.4 「时间线不重复存」) ───────────────────────────────────────────────────────────────────────
// A thread's lane, merged from inbox, approvals, tasks and run_items by (ts, rank, key). The cursor is that triple,
// opaque to clients. ※ no lane index on inbox/approvals/tasks yet (04 v1); at 04 §13's volumes a scan is milliseconds.
const RANK = { input: 0, approval: 1, task: 2, item: 3 } as const;
const TL_SQL = `
SELECT * FROM (
  SELECT ts, 0 AS rank, printf('%020d', id) AS k, 'input' AS entity, CAST(id AS TEXT) AS ref FROM inbox WHERE lane = ?1
  UNION ALL SELECT ts, 1, printf('%020d', id), 'approval', CAST(id AS TEXT) FROM approvals WHERE origin_lane = ?1
  UNION ALL SELECT ts, 2, id, 'task', id FROM tasks WHERE origin_lane = ?1
  UNION ALL SELECT ts, 3, printf('%020d', id), 'item', CAST(id AS TEXT) FROM run_items WHERE lane = ?1
) WHERE (ts, rank, k) < (?2, ?3, ?4) ORDER BY ts DESC, rank DESC, k DESC LIMIT ?5`;

const encodeCursor = (ts: number, rank: number, k: string) => `${ts}.${rank}.${k}`;
function decodeCursor(c: string | undefined): [number, number, string] | null {
  if (c === undefined) return [Number.MAX_SAFE_INTEGER, 9, "~"];
  const m = /^(\d{1,15})\.(\d)\.([A-Za-z0-9_:-]{1,80})$/.exec(c);
  return m ? [Number(m[1]), Number(m[2]), m[3]!] : null;
}

export function timeline(db: Db, blobs: string, lane: string, before: string | undefined, limit: number): { entries: TimelineEntry[]; next_before: string | null } | null {
  const cur = decodeCursor(before);
  if (!cur) return null;
  const rows = db.all<{ ts: number; rank: number; k: string; entity: keyof typeof RANK; ref: string }>(TL_SQL, lane, cur[0], cur[1], cur[2], limit + 1);
  const more = rows.length > limit;
  const page = rows.slice(0, limit);
  const entries: TimelineEntry[] = [];
  for (const r of page.toReversed()) {
    const data = view(db, blobs, r.entity, r.ref);
    if (data !== undefined) entries.push({ entity: r.entity, id: r.ref, ts: Number(r.ts), data });
  }
  const last = page[page.length - 1];
  return { entries, next_before: more && last ? encodeCursor(Number(last.ts), Number(last.rank), String(last.k)) : null };
}

/** change_log's newest seq (0 before the first event). Read inside the same synchronous stretch as the data. */
export const headSeq = (db: Db): number =>
  Number(db.one<{ seq: number }>("SELECT seq FROM sqlite_sequence WHERE name = 'change_log'")?.seq ?? 0);
