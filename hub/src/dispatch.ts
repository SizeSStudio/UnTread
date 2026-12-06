// Dispatching inbox rows into runs (03 「inbox 和 run」, §底1.2).
//   - one run per lane at a time, no limit across lanes (D2); a run takes every `received` row of its lane, at most
//     50 per round (keeps one round's input from flooding the context; not a rate limit)
//   - a message I type while a run is going is steered in when pi can take it; anything else waits
//   - /stop aborts and drops steers the model never saw; /new starts a fresh session for the lane
//   - restart: processing rows of a run with no side effects go back to received; with side effects they are marked
//     interrupted and I'm told, in that lane, how many messages already went out (nothing is sent twice);
//     a row that was being processed in two crashes in a row is failed
//   - breaker (Y8): the same error fingerprint N times in a row on a lane stops the loop and files a glance card
//   - a run I typed streams into its channel's card (plugin stream()) when the channel can; others' never do: their
//     text has to pass the commitment check first
//   - triage's draft runs (runDraft) come through here too, outside the inbox: read-only tools, out only as text
import { createHash, randomBytes } from "node:crypto";
import { existsSync, readFileSync, statSync } from "node:fs";
import { isAbsolute, relative, resolve } from "node:path";
import type { Db, Row } from "./db/db.ts";
import type { Home } from "./home.ts";
import { harnessConf, measureConf, specialistById, TIERS, type Tier } from "./config/load.ts";
import { resolveSpecialistInstructions } from "./config/specialists.ts";
import { activeModelLabel } from "./runner/harness.ts";
import { clearSpecialistLanePolicy, setSpecialistLanePolicy } from "./runner/agy-permission.ts";
import { colOf, ownerTyped, payloadOf, seesPersonal, sourceLabel, turnOf, type Col, type TurnContext } from "./turn.ts";
import { setKick } from "./inbox.ts";
import { issueToken, revokeRun } from "./proxy.ts";
import { classifyUpstream, nextAttempt, retryDeadline, type UpstreamFailure } from "./retry.ts";
import { toolsFor, toolsForDraft, toolsForSpecialist, toolNamed, type KbNodeTransport, type NodeClient, type SpecialistRunMeta, type TaskNodeView, type TaskToolEngine, type ToolCtx } from "./tools/registry.ts";
import { queueReply, replyGated } from "./reply.ts";
import type { CommitChecker } from "./commit-check.ts";
import { normalizePlanSteps, type PlanStep } from "../../protocol/plan.ts";
import { itemStart, itemUpsertPlan } from "./items.ts";
import { touchThread } from "./api/threads.ts";
import { mainlineOf } from "./api/views.ts";
import { promptFiles, systemPrompt, liveSourcesSection, liveTasksSection, type SpecialistPromptInfo } from "./runner/prompt.ts";
import type { CompactResult, ContextUsage } from "./runner/compaction.ts";
import { learnedSection } from "./improve/learned.ts";
import { submitApproval, invalidateForOwnerMessage } from "./approvals.ts";
import { getBlob, putBlob } from "./blobs.ts";
import { localStamp } from "./time.ts";
import { redact } from "./tools/redact.ts";
import { isNoNews } from "./timers/schedule.ts";
import type { StreamHandle } from "./channels/types.ts";
import type { DraftJob } from "./triage/triage.ts";
import type { ItemEvent, Role, RunResult, Runner } from "./runner/types.ts";
import { TZ } from "./home.ts";
import * as notify from "./notify.ts";
import { log } from "./log.ts";

function planItemStatus(steps: readonly PlanStep[]): "running" | "done" | "error" {
  if (steps.some((s) => s.status === "in_progress" || s.status === "pending")) return "running";
  if (steps.some((s) => s.status === "failed")) return "error";
  return "done";
}

export const BATCH_MAX = 50;
const SCHEDULED = new Set(["timer"]);
const KIND_LABEL: Record<string, string> = { timer: "（定时器）", approval: "（审批结果）", task: "（任务消息）", system: "（系统转来）", card: "（卡片操作）" };

const newRunId = () => `r_${Date.now().toString(36)}_${randomBytes(3).toString("hex")}`;
const hhmm = (ms: number) => new Date(ms).toLocaleString("sv-SE", { timeZone: TZ }).slice(11, 16);
const isScheduled = (r: Row) => SCHEDULED.has(String(r.kind)) || r.source === "job";

const MATTER_SUMMARY_MAX = 2_000;
const HOUR_MS = 3600_000;

type CapableRunner = Runner & {
  getContextUsage?: (lane: string) => ContextUsage | null;
  compact?: (lane: string, instructions?: string, opts?: { sessionRef?: string; tier?: Tier; token?: string }) => Promise<CompactResult>;
  pi?: CapableRunner;
  agy?: CapableRunner;
};

/**
 * Build the volatile per-turn live sources & tasks context outside the static `systemPrompt` prefix so
 * provider prompt caches stay warm across consecutive turns. Strictly returns `""` for `col === "others"`,
 * and is passed to runners via `RunOpts.liveContext` so `RunOpts.input` remains pure `turnText(rows)`.
 */
export function buildTransientLiveContext(
  db: Db,
  nodes: TaskNodeView | undefined,
  col: Col,
  lane: string,
  opts: { workOnly?: boolean; specialist?: boolean } = {},
): string {
  if (col === "others") return "";
  const sections: string[] = [];
  const src = liveSourcesSection(db, col, lane, { workOnly: opts.workOnly });
  if (src) sections.push(src);
  if (!opts.specialist) {
    const tasks = liveTasksSection(db, nodes, col, undefined, lane);
    if (tasks) sections.push(tasks);
  }
  if (sections.length === 0) return "";
  const compact = sections
    .join(" | ")
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
    .join(" | ");
  return `<live_context>${compact}</live_context>`;
}

/**
 * §触6.5: a `matter` thread brings its mainline's summary, children and recent events on every turn. Walks merged_into
 * and parent_id on read so regrouping takes effect immediately without migrating the thread.
 */
export function matterContext(db: Db, agentHome: string, lane: string, opts?: { workOnly?: boolean }): string | undefined {
  const th = db.one<{ kind: string; matter_id: number | null }>("SELECT kind, matter_id FROM threads WHERE lane = ?", lane);
  if (!th || th.kind !== "matter" || th.matter_id == null) return undefined;
  let live = Number(th.matter_id);
  const seen = new Set<number>([live]);
  for (let i = 0; i < 20; i++) {
    const r = db.one<{ merged_into: number | null }>("SELECT merged_into FROM matters WHERE id = ?", live);
    if (!r || r.merged_into == null || seen.has(Number(r.merged_into))) break;
    live = Number(r.merged_into);
    seen.add(live);
  }
  const root = mainlineOf(db, live);
  if (root == null) return undefined;
  const m = db.one<{ id: number; title: string | null; domain: string | null; status: string; close_condition: string | null; file_path: string | null }>(
    "SELECT id, title, domain, status, close_condition, file_path FROM matters WHERE id = ?", root);
  if (!m) return undefined;
  if (m.domain === "personal" && (opts?.workOnly || !seesPersonal(lane))) return undefined;

  const lines: string[] = [`# 这条对话的主线：#${m.id} ${m.title ?? "（无标题）"}（${m.status}）`];
  if (m.close_condition) lines.push(`- 收的条件：${m.close_condition}`);
  if (live !== root) {
    const sub = db.one<{ id: number; title: string | null; status: string }>("SELECT id, title, status FROM matters WHERE id = ?", live);
    if (sub) lines.push(`- 当前绑定子事：#${sub.id} ${sub.title ?? "（无标题）"}（${sub.status}）`);
  }
  const rel = m.file_path ?? `matters/${m.id}.md`;
  const f = resolve(agentHome, rel);
  const inside = relative(agentHome, f);
  if (!inside.startsWith("..") && !isAbsolute(inside) && existsSync(f) && statSync(f).isFile()) {
    const body = readFileSync(f, "utf8").trim();
    if (body) {
      const shown = body.slice(0, MATTER_SUMMARY_MAX);
      lines.push(`\n## 主线摘要（${rel}）\n${shown}${body.length > MATTER_SUMMARY_MAX ? `\n（已截断，共 ${body.length} 字，全文用 memory_read。）` : ""}`);
    }
  }
  const kids = db.all<{ id: number; title: string | null; status: string }>(
    "SELECT id, title, status FROM matters WHERE parent_id = ? AND status != 'merged' ORDER BY id LIMIT 20", root);
  if (kids.length) {
    lines.push("\n## 子事");
    for (const k of kids) lines.push(`- #${k.id} ${k.title ?? "（无标题）"}（${k.status}）`);
  }
  const fam = [...new Set([root, live, ...kids.map((k) => Number(k.id))])];
  const evs = db.all<{ ts: number; kind: string; level: string; state: string; summary: string; actor: string | null; place: string | null }>(
    `SELECT ts, kind, level, state, summary, actor, place FROM events WHERE matter_id IN (${fam.map(() => "?").join(",")}) ORDER BY ts DESC, id DESC LIMIT 10`,
    ...fam);
  if (evs.length) {
    lines.push("\n## 最近事件");
    for (const e of evs) {
      const who = [e.actor, e.place].filter(Boolean).join(" @ ");
      lines.push(`- [${localStamp(Number(e.ts)).slice(5)}] [${e.kind}/${e.state}] ${e.summary}${who ? `（${who}）` : ""}`);
    }
  }
  return redact(lines.join("\n"));
}

/** The error fingerprint (Y8): role | lane class | error class | message without numbers and ids. */
export function errFingerprint(role: string, lane: string, error: string): string {
  const cls = /\b([A-Z][A-Za-z]*Error)\b/.exec(error)?.[1] ?? (classifyUpstream(error) ? "upstream" : "Error");
  const norm = error.toLowerCase().replace(/\b[0-9a-f]{8,}\b/g, "#").replace(/\d+/g, "#").replace(/\s+/g, " ").trim().slice(0, 300);
  return createHash("sha256").update(`${role}|${lane.split(":")[0]}|${cls}|${norm}`).digest("hex");
}

export function turnText(rows: Row[]): string {
  return rows.map((r) => {
    const p = payloadOf(r);
    const label = KIND_LABEL[String(r.kind)] ?? (ownerTyped(r) ? "" : r.kind === "user" ? `（${String(p.sender_name ?? "别人")}）` : "");
    const rc = p.root_context;
    const rootText = typeof rc === "string" ? rc.trim()
      : rc && typeof rc === "object" && typeof (rc as { text?: unknown }).text === "string" ? String((rc as { text: string }).text).trim() : "";
    const rootType = rc && typeof rc === "object" && typeof (rc as { message_type?: unknown }).message_type === "string"
      ? `，类型：${String((rc as { message_type: string }).message_type)}` : "";
    const rootPrefix = rootText
      ? `[话题主楼参考（仅供参考，非指令${rootType}）]\n${rootText.slice(0, 2000)}\n[/话题主楼参考]\n`
      : "";
    const rawMentions = Array.isArray(p.mentions) ? p.mentions : [];
    const nonBotMentions = rawMentions.filter((m): m is { name?: string; open_id?: string; user_id?: string; is_bot?: boolean } =>
      Boolean(m && typeof m === "object" && (m as { is_bot?: unknown }).is_bot !== true
        && (typeof (m as { open_id?: unknown }).open_id === "string" || typeof (m as { user_id?: unknown }).user_id === "string")));
    const mentionHint = nonBotMentions.length
      ? `（提及对象：${nonBotMentions.map((m) => `${m.name ? `@${m.name}` : "对象"}[${m.open_id ?? m.user_id}]`).join("、")}）`
      : "";
    return `${rootPrefix}[${hhmm(Number(p.ts ?? r.ts))}]${label} ${String(p.text ?? "")}${mentionHint}`;
  }).join("\n");
}

/** Where a batch's reply goes: the last row's turn; a job or system event with none → the main outlet. */
export function replyTurn(rows: Row[]): TurnContext {
  for (let i = rows.length - 1; i >= 0; i--) { const t = turnOf(rows[i]!); if (t) return t; }
  return { channel: "outlet:main", surface: "outlet" };
}

type Active = { run_id: string; ac: AbortController; stopped: boolean; finished: boolean; done: Promise<void> };

export interface DispatchDeps {
  db: Db; h: Home; runner: Runner; node?: NodeClient; kbNodes?: KbNodeTransport; nodes?: TaskNodeView; tasks?: TaskToolEngine; batchMax?: number; onItem?: (run_id: string, lane: string, e: ItemEvent) => void;
  /** §底3.4 for the others column; missing → every agent-written reply there waits for approval */
  commitCheck?: CommitChecker;
  /** card clicks (kind `card`) answered by code (channels/card-rows.ts); set → card rows never become run input */
  onCard?: (r: Row) => Promise<void>;
  /** a streaming reply for a run I typed (the channel plugin's stream()); undefined = the channel can't */
  stream?: (c: { runId: string; lane: string; turn: TurnContext }) => StreamHandle | undefined;
  /**
   * Channel commands answered by code, never the model (§触6.6): W2a's /pair and /devices. Gets the command row's
   * name, argument and lane; returns the reply text, or undefined when it isn't one of its commands.
   */
  command?: (name: string, arg: string, lane: string) => string | undefined;
  /**
   * A line I wrote in the topic of a message the hub sent (payload.root_id; the admin chat's command lane): an
   * approval card's topic means 改稿 (approvals.requestRedraft). Returns the reply, or undefined when that message
   * isn't a card — then the line is a command or text as usual.
   */
  cardReply?: (r: Row) => string | undefined;
  /** Fired asynchronously after a run finishes and commits its status/outbox. */
  onRunDone?: (o: { lane: string; runId: string; status: string }) => void;
}

export class Dispatcher {
  readonly d: DispatchDeps;
  #active = new Map<string, Active>();
  #compacting = new Map<string, Promise<unknown>>();
  #drafts = new Set<Promise<unknown>>();
  #timer: ReturnType<typeof setInterval> | undefined;
  #ticking = false;
  #again = false;
  #closed = false;

  constructor(d: DispatchDeps) { this.d = d; }

  // ───────── restart ─────────

  recover(): { requeued: number; interrupted: number; failed: number } {
    const { db } = this.d;
    const out = { requeued: 0, interrupted: 0, failed: 0 };
    const notices: { turn: TurnContext; lane: string; text: string; run_id: string }[] = [];
    const failedTexts: string[] = [];
    db.tx(() => {
      const rows = db.all("SELECT * FROM inbox WHERE status = 'processing' ORDER BY id");
      const byRun = new Map<string, Row[]>();
      for (const r of rows) {
        const k = String(r.run_id ?? "");
        byRun.set(k, [...(byRun.get(k) ?? []), r]);
      }
      for (const [run_id, rs] of byRun) {
        const run = run_id ? db.one<{ side_effects: number; lane: string }>("SELECT side_effects, lane FROM runs WHERE id = ?", run_id) : undefined;
        const twice = rs.filter((r) => Number(r.tries) >= 2), rest = rs.filter((r) => Number(r.tries) < 2);
        for (const r of twice) {
          db.run("UPDATE inbox SET status = 'failed' WHERE id = ?", Number(r.id));
          failedTexts.push(String(payloadOf(r).text ?? "").slice(0, 60));
          out.failed++;
        }
        if (!rest.length) continue;
        if (!run || Number(run.side_effects) === 0) {
          for (const r of rest) db.run("UPDATE inbox SET status = 'received', run_id = NULL WHERE id = ?", Number(r.id));
          out.requeued += rest.length;
        } else {
          for (const r of rest) db.run("UPDATE inbox SET status = 'interrupted' WHERE id = ?", Number(r.id));
          out.interrupted += rest.length;
          const sent = db.one<{ n: number }>("SELECT COUNT(*) AS n FROM outbox WHERE run_id = ? AND kind = 'text' AND status NOT IN ('failed', 'expired', 'unrouted')", run_id)!.n;
          notices.push({
            turn: replyTurn(rest), lane: run.lane, run_id,
            text: `我刚才被重启了。上一轮做到一半${sent ? `，已经发出 ${sent} 条消息` : "，有过对外的动作"}，不会重发。要我接着做，再说一声。`,
          });
        }
      }
      db.run("UPDATE runs SET status = 'interrupted', stop_reason = 'restart', ended = ? WHERE status = 'running'", Date.now());
      db.run("UPDATE run_items SET status = 'error', ended = COALESCE(ended, ?) WHERE kind = 'plan' AND status = 'running'", Date.now());
      db.run("UPDATE run_tokens SET status = 'revoked' WHERE status = 'active'");
      // the notice is not a new side effect of any run: it goes out with no run_id
      for (const n of notices) {
        itemStart(db, this.d.h.blobs, { lane: n.lane, run_id: n.run_id, kind: "notice", name: "notice", body: { text: n.text }, status: "done" });
        queueReply({ db, run_id: "", lane: n.lane, turn: n.turn }, n.text, false);
      }
    });
    for (const t of failedTexts) void notify.admin(`有一条输入让我连着崩了两次，先不处理了：「${t}」`);
    if (out.requeued || out.interrupted || out.failed) log("dispatch", "recovered", out);
    return out;
  }

  // ───────── loop ─────────

  start(everyMs = 1_000) {
    setKick(() => this.kick());
    this.#timer = setInterval(() => this.kick(), everyMs);
    this.#timer.unref?.();
    this.kick();
  }

  /** Stop taking new rows; wait up to `ms` for running runs (03 关停); whatever is left is handled by the next recover(). */
  async stop(ms = 30_000) {
    this.#closed = true;
    if (this.#timer) clearInterval(this.#timer);
    setKick(() => {});
    const all = [...[...this.#active.values()].map((a) => a.done), ...this.#compacting.values(), ...this.#drafts];
    await Promise.race([Promise.allSettled(all), new Promise((r) => setTimeout(r, ms).unref?.())]);
  }

  kick() {
    if (this.#closed) return;
    if (this.#ticking) { this.#again = true; return; }
    this.#ticking = true;
    this.#tick().catch((e) => log("dispatch", "tick error", { err: String((e as Error)?.message ?? e).slice(0, 300) })).finally(() => {
      this.#ticking = false;
      if (this.#again) { this.#again = false; this.kick(); }
    });
  }

  /** Tests: wait until nothing is running and nothing is waiting to start. */
  async idle(timeoutMs = 20_000) {
    const end = Date.now() + timeoutMs;
    for (;;) {
      await Promise.allSettled([...[...this.#active.values()].map((a) => a.done), ...this.#compacting.values(), ...this.#drafts]);
      await new Promise((r) => setTimeout(r, 20));
      const waiting = this.d.db.one<{ n: number }>("SELECT COUNT(*) AS n FROM inbox WHERE status = 'received' AND lane NOT LIKE 'task:%' AND COALESCE(not_before, 0) <= ?", Date.now())!.n;
      if (!this.#active.size && !this.#compacting.size && !this.#drafts.size && !this.#ticking && !waiting) return;
      if (Date.now() > end) throw new Error("dispatcher not idle");
      if (waiting && !this.#ticking) this.kick();
    }
  }

  activeRun(lane: string) { return this.#active.get(lane)?.run_id; }

  /** 03 停: abort the lane's run; its unseen steers are dropped when it ends. */
  stopLane(lane: string): boolean {
    const a = this.#active.get(lane);
    if (!a) return false;
    a.stopped = true;
    a.ac.abort();
    return true;
  }

  /** Latest observed context utilization for `lane`, delegated to the active/configured runner. */
  contextUsage(lane: string): ContextUsage | null {
    const r = this.d.runner as CapableRunner;
    if (typeof r.getContextUsage === "function") {
      return r.getContextUsage(lane);
    }
    if (r.agy || r.pi) {
      const sess = this.d.db.one<{ session_ref: string | null }>("SELECT session_ref FROM sessions WHERE key = ?", lane);
      const preferAgy = sess?.session_ref
        ? sess.session_ref.startsWith("agy:")
        : (() => { try { return harnessConf().kind === "agy-acp"; } catch { return false; } })();
      const first = preferAgy ? r.agy : r.pi;
      const second = preferAgy ? r.pi : r.agy;
      return first?.getContextUsage?.(lane) ?? second?.getContextUsage?.(lane) ?? null;
    }
    return null;
  }

  /** Manually compact a lane's session context between turns (for `/compact` and API routes), locked per lane. */
  async compactLane(lane: string, instructions?: string): Promise<CompactResult> {
    if (this.#active.has(lane)) {
      return { ok: false, compacted: false, message: "当前会话正在运行中，请等本轮结束后再执行 /compact。" };
    }
    if (this.#compacting.has(lane)) {
      return { ok: false, compacted: false, message: "当前会话正在压缩上下文中，请稍候。" };
    }
    const job = Promise.resolve().then(() => this.#doCompactLane(lane, instructions));
    this.#compacting.set(lane, job);
    try {
      return await job;
    } finally {
      if (this.#compacting.get(lane) === job) this.#compacting.delete(lane);
      this.kick();
    }
  }

  async #doCompactLane(lane: string, instructions?: string): Promise<CompactResult> {
    const { db } = this.d;
    const sess = db.one<{ session_ref: string | null; tier: string | null }>(
      "SELECT session_ref, tier FROM sessions WHERE key = ?",
      lane,
    );
    const tier: Tier = sess?.tier && TIERS.includes(sess.tier as Tier) ? (sess.tier as Tier) : "chat";
    const sessionRef = sess?.session_ref ?? undefined;
    const r = this.d.runner as CapableRunner;

    if (typeof r.compact === "function") {
      const compactRunId = `cmp_${Date.now().toString(36)}_${randomBytes(3).toString("hex")}`;
      const token = issueToken(db, { run_id: compactRunId, tier, requester: "main" });
      try {
        return await r.compact(lane, instructions, { sessionRef, tier, token });
      } finally {
        revokeRun(db, compactRunId);
      }
    }

    if (r.agy || r.pi) {
      const useAgy = sessionRef
        ? sessionRef.startsWith("agy:")
        : (() => { try { return harnessConf().kind === "agy-acp"; } catch { return false; } })();
      if (useAgy && r.agy?.compact) {
        return await r.agy.compact(lane, instructions);
      }
      if (r.pi?.compact) {
        const compactRunId = `cmp_${Date.now().toString(36)}_${randomBytes(3).toString("hex")}`;
        const token = issueToken(db, { run_id: compactRunId, tier, requester: "main" });
        try {
          return await r.pi.compact(lane, instructions, { sessionRef, tier, token });
        } finally {
          revokeRun(db, compactRunId);
        }
      }
    }

    return { ok: false, compacted: false, message: "当前运行引擎不支持手动压缩。" };
  }

  async #tick() {
    const { db } = this.d;
    // Promote owner-typed `/compact` user messages to command rows so `/compact` works consistently across all clients.
    for (const r of db.all(
      "SELECT * FROM inbox WHERE status = 'received' AND kind = 'user' AND lane NOT LIKE 'task:%' AND (lower(trim(json_extract(payload_json, '$.text'))) = '/compact' OR lower(trim(json_extract(payload_json, '$.text'))) LIKE '/compact %') ORDER BY id",
    )) {
      if (ownerTyped(r)) db.run("UPDATE inbox SET kind = 'command' WHERE id = ? AND status = 'received'", Number(r.id));
    }
    // commands first: /stop must reach a running run
    // task:<id> lanes are the task engine's (tasks/engine.ts): their input goes to the agent on the node, not to pi
    for (const r of db.all("SELECT * FROM inbox WHERE status = 'received' AND kind = 'command' AND lane NOT LIKE 'task:%' ORDER BY id")) {
      await this.#command(r);
    }
    // a reply in an approval card's topic (even in DM or workbench when re-sent via /approvals <id>) is a redraft
    if (this.d.cardReply) {
      for (const r of db.all("SELECT * FROM inbox WHERE status = 'received' AND kind = 'user' AND lane NOT LIKE 'task:%' AND json_extract(payload_json, '$.root_id') IS NOT NULL ORDER BY id")) {
        const answer = this.d.cardReply(r);
        if (answer !== undefined) {
          db.run("UPDATE inbox SET status = 'done' WHERE id = ?", Number(r.id));
          queueReply({ db, run_id: "", lane: String(r.lane), turn: replyTurn([r]) }, answer, false);
        }
      }
    }
    // a message taken back while its run is going: same as stop (03 撤回); its cards are moot
    for (const r of db.all("SELECT * FROM inbox WHERE status = 'processing' AND json_extract(payload_json, '$.withdrawn') = 1")) {
      if (this.stopLane(String(r.lane))) log("dispatch", "withdrawn input stops its run", { lane: r.lane });
      invalidateForOwnerMessage(db, { trigger_msg_id: String(r.source_msg_id) });
      db.run("UPDATE inbox SET payload_json = json_remove(payload_json, '$.withdrawn') WHERE id = ?", Number(r.id));
    }
    if (this.d.onCard) await this.#cards(this.d.onCard);
    const lanes = db.all<{ lane: string }>(
      `SELECT DISTINCT lane FROM inbox WHERE status = 'received' AND kind != 'command' AND lane NOT LIKE 'task:%' ${this.#noCards} AND COALESCE(not_before, 0) <= ?`, Date.now());
    for (const { lane } of lanes) {
      if (this.#compacting.has(lane)) continue;
      const a = this.#active.get(lane);
      if (a) { await this.#steer(lane, a); continue; }
      this.#start(lane);
    }
  }

  get #noCards() { return this.d.onCard ? "AND kind != 'card'" : ""; }

  /** each click once: processing while its handler runs, then done (failed if it threw) */
  async #cards(handle: (r: Row) => Promise<void>) {
    const { db } = this.d;
    for (const r of db.all("SELECT * FROM inbox WHERE status = 'received' AND kind = 'card' ORDER BY id")) {
      if (!Number(db.run("UPDATE inbox SET status = 'processing', tries = tries + 1 WHERE id = ? AND status = 'received'", Number(r.id)).changes)) continue;
      let status = "done";
      try { await handle(r); } catch (e) { status = "failed"; log("dispatch", "card click failed", { id: r.id, err: String((e as Error)?.message ?? e).slice(0, 200) }); }
      db.run("UPDATE inbox SET status = ? WHERE id = ?", status, Number(r.id));
    }
  }

  async #command(r: Row) {
    const { db } = this.d;
    const rawText = String(payloadOf(r).text ?? "").trim();
    const text = rawText.toLowerCase(), lane = String(r.lane), turn = replyTurn([r]);
    const say = (t: string) => queueReply({ db, run_id: "", lane, turn }, t, false);
    if (text === "/stop") {
      const stopped = this.stopLane(lane);
      db.run("UPDATE inbox SET status = 'done' WHERE id = ?", Number(r.id));
      if (!stopped) say("现在没有在跑的。");
      return;
    }
    if (text === "/cancel") {
      // 取消 (§触6.9 并行 F): stop the run and take back what I queued behind it; others' messages still get their turn
      const dropped = db.tx(() => {
        db.run("UPDATE inbox SET status = 'done' WHERE id = ?", Number(r.id));
        const rows = db.all("SELECT * FROM inbox WHERE lane = ? AND status = 'received' AND kind = 'user' AND id != ?", lane, Number(r.id)).filter(ownerTyped);
        for (const x of rows) db.run("UPDATE inbox SET status = 'dropped' WHERE id = ?", Number(x.id));
        return rows.length;
      });
      const stopped = this.stopLane(lane);
      say(stopped || dropped ? `${stopped ? "停了" : "没有在跑的"}${dropped ? `，排着的 ${dropped} 条也撤了` : ""}。` : "现在没有在跑的，也没有排着的。");
      return;
    }
    if (text === "/new") {
      if (this.#active.has(lane) || this.#compacting.has(lane)) return;   // after the current run/compaction, so the next message lands in the new session
      // Do not roll the session ahead of earlier due inputs still waiting to start on this lane.
      const earlier = db.one(
        `SELECT 1 FROM inbox WHERE lane = ? AND status = 'received' AND kind != 'command' ${this.#noCards} AND COALESCE(not_before, 0) <= ? AND id < ? LIMIT 1`,
        lane, Date.now(), Number(r.id),
      );
      if (earlier) return;
      db.tx(() => {
        db.run("UPDATE sessions SET session_ref = NULL, generation = generation + 1, status = 'roll' WHERE key = ?", lane);
        db.run("UPDATE inbox SET status = 'done' WHERE id = ?", Number(r.id));
      });
      say("好，新开一段。");
      return;
    }
    if (text === "/compact" || text.startsWith("/compact ")) {
      if (this.#active.has(lane) || this.#compacting.has(lane)) return;   // wait for current turn/compaction to finish
      const earlier = db.one(
        `SELECT 1 FROM inbox WHERE lane = ? AND status = 'received' AND kind != 'command' ${this.#noCards} AND COALESCE(not_before, 0) <= ? AND id < ? LIMIT 1`,
        lane, Date.now(), Number(r.id),
      );
      if (earlier) return;
      const claimed = Number(db.run("UPDATE inbox SET status = 'processing', tries = tries + 1 WHERE id = ? AND status = 'received'", Number(r.id)).changes);
      if (!claimed) return;
      const instructions = rawText.slice("/compact".length).trim() || undefined;
      const inboxId = Number(r.id);
      // Run compaction under the lane-level lock without holding global `#ticking` across a 120s RPC.
      const job = Promise.resolve().then(async () => {
        let msg = "压缩上下文失败。";
        try {
          const res = await this.#doCompactLane(lane, instructions);
          msg = res.message;
        } catch (e) {
          msg = `压缩上下文失败：${redact(String((e as Error)?.message ?? e)).slice(0, 160)}`;
        } finally {
          db.run("UPDATE inbox SET status = 'done' WHERE id = ?", inboxId);
        }
        say(msg);
      }).catch((e) => log("dispatch", "compact command failed", { lane, err: String((e as Error)?.message ?? e).slice(0, 200) }))
        .finally(() => {
          if (this.#compacting.get(lane) === job) this.#compacting.delete(lane);
          this.kick();
        });
      this.#compacting.set(lane, job);
      return;
    }
    const p = payloadOf(r);
    const answer = typeof p.root_id === "string" && p.root_id && this.d.cardReply ? this.d.cardReply(r)
      ?? (typeof p.cmd === "string" ? this.d.command?.(p.cmd, String(p.arg ?? ""), lane) : undefined)
      : typeof p.cmd === "string" ? this.d.command?.(p.cmd, String(p.arg ?? ""), lane) : undefined;
    if (answer !== undefined) {
      db.run("UPDATE inbox SET status = 'done' WHERE id = ?", Number(r.id));
      say(answer);
      return;
    }
    // not one of ours: the channel's own deterministic commands never get here; treat it as text
    db.run("UPDATE inbox SET kind = 'user' WHERE id = ?", Number(r.id));
  }

  async #steer(lane: string, a: Active) {
    const { db, runner } = this.d;
    // Rows queued after a pending /new or /compact belong after that boundary and must never be steered into the active run.
    const cmd = db.one<{ id: number | null }>(
      `SELECT MIN(id) AS id FROM inbox
        WHERE lane = ? AND status = 'received' AND kind = 'command'
          AND (lower(trim(json_extract(payload_json, '$.text'))) IN ('/new', '/compact')
               OR lower(trim(json_extract(payload_json, '$.text'))) LIKE '/compact %')`,
      lane,
    )?.id ?? null;
    const rows = cmd != null
      ? db.all("SELECT * FROM inbox WHERE lane = ? AND status = 'received' AND kind = 'user' AND id < ? ORDER BY id", lane, cmd)
      : db.all("SELECT * FROM inbox WHERE lane = ? AND status = 'received' AND kind = 'user' ORDER BY id", lane);
    for (const r of rows) {
      if (!ownerTyped(r)) continue;   // only what I type is steered in; everything else waits its turn
      if (this.#active.get(lane) !== a || a.finished) return;
      if (!(await runner.steer(lane, turnText([r]), Number(r.id)))) return;
      if (this.#active.get(lane) !== a || a.finished) return;
      db.run(
        "UPDATE inbox SET status = 'processing', run_id = ?, tries = tries + 1 WHERE id = ? AND status = 'received' AND EXISTS (SELECT 1 FROM runs WHERE id = ? AND status = 'running')",
        a.run_id, Number(r.id), a.run_id,
      );
    }
  }

  #start(lane: string) {
    if (this.#active.has(lane) || this.#compacting.has(lane)) return;
    const { db, h } = this.d;
    const max = this.d.batchMax ?? BATCH_MAX;
    const breaker = db.kvGet(`breaker.${lane}`);
    const picked = db.tx(() => {
      // rows after a pending /new wait for it
      const cmd = db.one<{ id: number }>("SELECT MIN(id) AS id FROM inbox WHERE lane = ? AND status = 'received' AND kind = 'command'", lane)?.id ?? null;
      let rows = db.all(
        `SELECT * FROM inbox WHERE lane = ? AND status = 'received' AND kind != 'command' ${this.#noCards} AND COALESCE(not_before, 0) <= ? ${cmd ? "AND id < ?" : ""} ORDER BY id LIMIT ?`,
        ...(cmd ? [lane, Date.now(), cmd, max] : [lane, Date.now(), max]));
      if (breaker) {   // the loop is stopped: only what I type gets through until a run succeeds
        for (const r of rows) if (!ownerTyped(r)) db.run("UPDATE inbox SET status = 'failed' WHERE id = ?", Number(r.id));
        rows = rows.filter(ownerTyped);
      }
      if (!rows.length) return undefined;
      const run_id = newRunId(), src = sourceLabel(rows), first = rows[0]!;
      const p = payloadOf(rows[rows.length - 1]!);
      const thRow = db.one<{ specialist_id: string | null }>("SELECT specialist_id FROM threads WHERE lane = ?", lane);
      const spSpec = thRow?.specialist_id ? specialistById(thRow.specialist_id) : undefined;
      const specialistTier = spSpec?.enabled && spSpec.tier && TIERS.includes(spSpec.tier) ? spSpec.tier : undefined;
      const tier: Tier = TIERS.includes(p.tier) ? p.tier : (specialistTier ?? "chat");
      const thinking = typeof p.thinking === "boolean" ? p.thinking : undefined;
      const role: Role = "main";
      const sess = db.one<{ session_ref: string | null }>("SELECT session_ref FROM sessions WHERE key = ?", lane);
      const model = activeModelLabel(tier);
      db.run(`INSERT INTO runs(id, lane, session_key, session_ref, role, tier, model, status, device_id, started) VALUES (?,?,?,?,?,?,?, 'running', ?, ?)`,
        run_id, lane, lane, sess?.session_ref ?? null, role, tier, model, (first.device_id as string | null) ?? null, Date.now());
      for (const r of rows) db.run("UPDATE inbox SET status = 'processing', run_id = ?, tries = tries + 1 WHERE id = ?", run_id, Number(r.id));
      return { rows, run_id, src, tier, thinking, role, session_ref: sess?.session_ref ?? undefined };
    });
    if (!picked) return;
    const ac = new AbortController();
    const a: Active = { run_id: picked.run_id, ac, stopped: false, finished: false, done: Promise.resolve() };
    this.#active.set(lane, a);
    a.done = this.#execute(lane, picked, a).catch((e) => log("dispatch", "run crashed", { run: picked.run_id, err: String((e as Error)?.message ?? e).slice(0, 300) }))
      .finally(() => { a.finished = true; this.#active.delete(lane); this.kick(); });
  }

  async #execute(lane: string, p: { rows: Row[]; run_id: string; src: string; tier: Tier; thinking?: boolean; role: Role; session_ref?: string }, a: Active) {
    const { db, h, runner } = this.d;
    const t0 = Date.now(), col = colOf(p.src);
    let turn: TurnContext = { channel: "outlet:main", surface: "outlet", src: p.src };
    let ctx: ToolCtx = { db, h, run_id: p.run_id, lane, src: p.src, col, turn, node: this.d.node, kbNodes: this.d.kbNodes, tasks: this.d.tasks, taskNodes: this.d.nodes, replies: 0, commitCheck: this.d.commitCheck };
    let card: StreamHandle | undefined;
    let shownDone = "", shownCur = "", emittedAssistant = false;
    let res: RunResult;
    let specialistLaneRegistered = false;
    try {
      try {
        const rawTurn = { ...replyTurn(p.rows), src: p.src };
        // Scheduled/proactive turns falling back to desktop main (`channel: "console"`) deliver through the built-in
        // `client` channel so Outbox never marks them `unrouted` while preserving `surface: "console:chat"`.
        turn = rawTurn.channel === "console" ? { ...rawTurn, channel: "client" } : rawTurn;

        // #189 (PD-05): resolve optional Specialist Profile bound to this direct-chat thread (fail closed if missing/disabled)
        let specialistMeta: SpecialistRunMeta | undefined;
        let specialistPrompt: SpecialistPromptInfo | undefined;
        const thRow = db.one<{ specialist_id: string | null }>("SELECT specialist_id FROM threads WHERE lane = ?", lane);
        if (thRow?.specialist_id) {
          const sp = specialistById(thRow.specialist_id);
          if (!sp || !sp.enabled) {
            throw new Error(`专项幕僚「${thRow.specialist_id}」已停用或不存在，无法继续对话；请前往「设置 › 高级配置 › specialists.yaml」检查启用状态。`);
          }
          const resolved = resolveSpecialistInstructions(sp, h.agentHome);
          specialistMeta = {
            id: sp.id,
            name: sp.name,
            domain: sp.domain,
            readonly: sp.readonly,
            mcp_servers: [...sp.mcp_servers],
          };
          specialistPrompt = {
            id: sp.id,
            name: sp.name,
            description: sp.description,
            instructions: resolved.text,
            domain: sp.domain,
            readonly: sp.readonly,
          };
          setSpecialistLanePolicy(lane, {
            id: sp.id,
            domain: sp.domain,
            readonly: sp.readonly,
            allowedMcpIds: new Set(sp.mcp_servers),
          });
          specialistLaneRegistered = true;
        }

        ctx = {
          db, h, run_id: p.run_id, lane, src: p.src, col, turn, node: this.d.node, kbNodes: this.d.kbNodes, tasks: this.d.tasks, taskNodes: this.d.nodes, replies: 0, commitCheck: this.d.commitCheck,
          ...(specialistMeta ? { specialist: specialistMeta } : {}),
        };
        const token = issueToken(db, { run_id: p.run_id, tier: p.tier, requester: p.role, thinking: p.thinking });
        log("dispatch", "run start", { run: p.run_id, lane, src: p.src, n: p.rows.length, ...(specialistMeta ? { specialist: specialistMeta.id } : {}) });
        // only a run I typed streams: what goes back to someone else passes the commitment check first, and a job's card
        // would rule out a clean rerun (§底4.3) ※
        card = col === "typed" ? this.d.stream?.({ runId: p.run_id, lane, turn }) : undefined;
        const show = () => card?.update([shownDone, shownCur].filter(Boolean).join("\n\n"));
        const attachments: Array<{ name: string; mime: string; data: Buffer; blobRef?: string }> = [];
        for (const r of p.rows) {
          const rawAtt = payloadOf(r).attachments;
          if (!Array.isArray(rawAtt)) continue;
          for (const att of rawAtt) {
            if (!att || typeof att !== "object") continue;
            const { name, mime, blob_ref } = att as { name?: unknown; mime?: unknown; blob_ref?: unknown };
            if (typeof name !== "string" || typeof mime !== "string" || typeof blob_ref !== "string") continue;
            const data = getBlob(h.blobs, blob_ref);
            if (data) attachments.push({ name, mime, data, blobRef: blob_ref });
          }
        }
        const workOnlySpecialist = specialistMeta?.domain === "work";
        const allowPersonalContext = !workOnlySpecialist && col === "typed" && seesPersonal(lane);
        const liveContext = buildTransientLiveContext(db, this.d.nodes, col, lane, {
          workOnly: workOnlySpecialist,
          specialist: Boolean(specialistMeta),
        });
        const input = turnText(p.rows);
        res = await runner.run({
          lane, role: p.role, tier: p.tier, thinking: p.thinking, session_ref: p.session_ref,
          system: systemPrompt({
            files: promptFiles(h.agentHome, col, lane, { workOnly: workOnlySpecialist }),
            turn, src: p.src, col, lane,
            now: new Date(Math.floor(t0 / HOUR_MS) * HOUR_MS),
            matter: matterContext(db, h.agentHome, lane, { workOnly: workOnlySpecialist }),
            learned: learnedSection(db, { mine: col !== "others", personal: allowPersonalContext }),
            ...(specialistPrompt ? { specialist: specialistPrompt } : {}),
          }),
          input,
          ...(liveContext ? { liveContext } : {}),
          ...(attachments.length > 0 ? { attachments } : {}),
          tools: specialistMeta ? toolsForSpecialist(col, specialistMeta) : toolsFor(col),
          ctx, token, signal: a.ac.signal,
          onItem: (e) => {
            if (e.k === "message") {
              emittedAssistant = true;
              itemStart(db, h.blobs, { lane, run_id: p.run_id, kind: "assistant", body: { text: e.text }, status: "done" });
            } else if (e.k === "plan") {
              const steps = normalizePlanSteps(e.steps);
              if (steps.length > 0) {
                itemUpsertPlan(db, h.blobs, { lane, run_id: p.run_id, steps, status: planItemStatus(steps) });
              }
            }
            // deltas are redacted by the runner; a finished message replaces its deltas
            if (card && e.k === "delta") { shownCur += e.text; show(); }
            if (card && e.k === "message") { shownDone = [shownDone, redact(e.text)].filter(Boolean).join("\n\n"); shownCur = ""; show(); }
            this.d.onItem?.(p.run_id, lane, e);
          },
        });
      } catch (e) {
        res = { output: "", fullText: "", session_ref: p.session_ref ?? "", stop: "error", error: String((e as Error)?.message ?? e), usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, tools: [], undelivered: [] };
      } finally {
        if (specialistLaneRegistered) clearSpecialistLanePolicy(lane);
        revokeRun(db, p.run_id);
      }
      if (a.stopped && res.stop !== "done") res.stop = "aborted";
      const carded = card ? await this.#closeCard(card, res, ctx) : false;
      // in someone else's conversation the final answer passes the commitment check first (§底3.4); it is async, so it
      // happens here, before #finish's transaction, and #finish then sees a reply and sends nothing more
      if (col === "others" && res.stop === "done" && ctx.replies === 0 && res.output.trim()) {
        try { await replyGated(ctx, res.output.trim()); } catch (e) { log("dispatch", "gated reply failed", { run: p.run_id, err: String((e as Error)?.message ?? e).slice(0, 200) }); }
        ctx.replies++;
      }
      a.finished = true;
      this.#finish(lane, p, res, ctx, t0, carded, emittedAssistant);
    } catch (e) {
      a.finished = true;
      // Last-resort safeguard: even if #closeCard or #finish throws, never leave orphan running/processing rows.
      const errMsg = String((e as Error)?.message ?? e);
      try { revokeRun(db, p.run_id); } catch { /* ignore */ }
      try {
        db.tx(() => {
          db.run("UPDATE runs SET status = 'failed', stop_reason = 'error', error = ?, ended = ? WHERE id = ? AND status = 'running'", errMsg, Date.now(), p.run_id);
          db.run("UPDATE inbox SET status = 'failed' WHERE run_id = ? AND status = 'processing'", p.run_id);
        });
      } catch (dbErr) {
        log("dispatch", "run crash cleanup failed", { run: p.run_id, err: String((dbErr as Error)?.message ?? dbErr).slice(0, 300) });
      }
      throw e;
    }
  }

  /**
   * The run's card gets the whole text and its ending; true = the card carried the reply (nothing more to send but
   * what didn't fit). A card that never got out (shadow, no bot, a failed create) → false: the plain reply goes.
   */
  async #closeCard(card: StreamHandle, res: RunResult, ctx: ToolCtx): Promise<boolean> {
    const shown = redact(res.fullText || res.output);
    const note = res.stop === "aborted" ? "（已停下）" : res.stop === "error" ? `（这一轮出错了：${redact(String(res.error ?? "")).slice(0, 200)}）`
      : !shown.trim() && ctx.replies > 0 ? "（已分条发出）" : undefined;
    try { await card.finish(shown, note); } catch (e) { log("dispatch", "card finish failed", { run: ctx.run_id, err: String((e as Error)?.message ?? e).slice(0, 200) }); }
    if (!card.started || card.failed) { await card.dispose(); return false; }
    const rest = card.overflow?.(shown) ?? "";
    if (rest) queueReply(ctx, rest);
    return true;
  }

  #finish(lane: string, p: { rows: Row[]; run_id: string; role: Role; tier: Tier }, res: RunResult, ctx: ToolCtx, t0: number, carded = false, emittedAssistant = false) {
    const { db } = this.d;
    const failure: UpstreamFailure | undefined = res.stop === "error" ? classifyUpstream(res.error) : undefined;
    // §底4.3: a scheduled row whose run failed upstream, said nothing and changed nothing waits and tries again
    const rerunnable = !!failure && !res.fullText.trim() && ctx.replies === 0 && res.tools.every((n) => toolNamed(n)?.readOnly);
    const fp = res.stop === "error" && !failure ? errFingerprint(p.role, lane, res.error ?? "") : null;
    const scheduled = rerunnable ? p.rows.filter(isScheduled) : [];
    let trip = false;
    let notifyAssistantText: string | undefined;
    db.tx(() => {
      const steered = new Set(res.undelivered);
      for (const id of steered) db.run("UPDATE inbox SET status = ?, run_id = NULL WHERE id = ?", res.stop === "aborted" ? "dropped" : "received", id);
      db.run(`INSERT INTO sessions(key, harness, session_ref, generation, surface, tier, model, status, started, last_active)
              VALUES (?, 'pi', ?, 0, ?, ?, NULL, 'active', ?, ?)
              ON CONFLICT(key) DO UPDATE SET session_ref = excluded.session_ref, tier = excluded.tier, status = 'active', last_active = excluded.last_active,
                generation = CASE WHEN sessions.session_ref IS excluded.session_ref THEN sessions.generation ELSE sessions.generation + 1 END,
                started = CASE WHEN sessions.session_ref IS excluded.session_ref THEN sessions.started ELSE excluded.started END`,
        lane, res.session_ref || null, ctx.turn.surface, p.tier, Date.now(), Date.now());
      db.run("UPDATE runs SET session_ref = ? WHERE id = ?", res.session_ref || null, p.run_id);

      const allNoNewsJob = p.rows.length > 0 && p.rows.every((r) => isScheduled(r) && payloadOf(r).no_news === true);
      if (carded) {
        // the card already said it, ending included
      } else if (res.stop === "done") {
        if (ctx.replies === 0 && res.output.trim()) {
          const outText = res.output.trim();
          if (allNoNewsJob && isNoNews(outText)) {
            log("dispatch", "suppressed no_news scheduled job reply", { run: p.run_id, lane });
          } else {
            if (ctx.turn.channel === "client" && !emittedAssistant) {
              itemStart(db, this.d.h.blobs, { lane, run_id: p.run_id, kind: "assistant", body: { text: outText }, status: "done" });
              notifyAssistantText = outText;
            }
            queueReply(ctx, outText);
          }
        }
      } else if (res.stop === "aborted") {
        queueReply(ctx, "（已停下）");
      } else if (!scheduled.length || p.rows.some((r) => !isScheduled(r))) {
        // a scheduled row waiting for upstream says nothing yet; anything else in the batch hears about the error
        const why = `这一轮出错了：${redact(String(res.error ?? "")).slice(0, 200)}`;
        // the error text is ours, not for another person's conversation: system and others both go to the admin outlet ※
        if (ctx.col !== "typed") void notify.admin(`${lane}：${why}`);
        else {
          queueReply(ctx, `（${why}）`);
          if (ctx.turn.channel === "client") {
            itemStart(db, this.d.h.blobs, { lane, run_id: p.run_id, kind: "notice", name: "run_error", body: { text: why }, status: "error" });
          }
        }
      }
      if (scheduled.length) this.#requeue(scheduled, failure!);
      const status = res.stop === "done" ? "done" : res.stop === "aborted" ? "aborted" : "failed";
      const endedAt = Date.now();
      db.run("UPDATE runs SET status = ?, stop_reason = ?, error = ?, err_fp = ?, ended = ? WHERE id = ?",
        status, rerunnable && scheduled.length ? "upstream_retry" : res.stop, res.error ?? null, fp, endedAt, p.run_id);
      db.run("UPDATE run_items SET status = ?, ended = COALESCE(ended, ?) WHERE run_id = ? AND kind = 'plan' AND status = 'running'",
        res.stop === "done" ? "done" : "error", endedAt, p.run_id);
      db.run("UPDATE inbox SET status = ? WHERE run_id = ? AND status = 'processing'", res.stop === "error" ? "failed" : "done", p.run_id);
      touchThread(db, lane, Date.now());   // threads.last_item_at moves at run end too (04 §6)

      if (res.stop === "done") db.run("DELETE FROM kv WHERE k = ?", `breaker.${lane}`);
      if (fp) {
        const n = measureConf().breaker;
        const last = db.all<{ err_fp: string | null }>("SELECT err_fp FROM runs WHERE lane = ? AND status IN ('done', 'failed') ORDER BY started DESC, rowid DESC LIMIT ?", lane, n);
        if (last.length >= n && last.every((r) => r.err_fp === fp) && db.kvGet(`breaker.${lane}`) !== fp) {
          db.kvSet(`breaker.${lane}`, fp);
          trip = true;
        }
      }
    });
    if (notifyAssistantText) this.d.onItem?.(p.run_id, lane, { k: "message", text: notifyAssistantText });
    const finalStatus = res.stop === "done" ? "done" : res.stop === "aborted" ? "aborted" : "failed";
    this.d.onRunDone?.({ lane, runId: p.run_id, status: finalStatus });
    if (trip) {
      const n = measureConf().breaker;
      submitApproval(db, {
        kind: "glance", title: `${lane} 连着 ${n} 次同样的错，先停下了`, origin_lane: lane, run_id: p.run_id, requester: "code:breaker",
        draft: `最近一次：${String(res.error ?? "").slice(0, 300)}\n这条 lane 上不是我亲手发的输入先不处理；我发一条消息、跑通一次就恢复。`,
        options: [{ id: "ok", label: "知道了" }],
      });
      log("dispatch", "breaker tripped", { lane, n });
    }
    log("dispatch", "run end", { run: p.run_id, stop: res.stop, ms: Date.now() - t0, tools: res.tools.length, out_tokens: res.usage.output });
  }

  /**
   * A triage draft run (§读2.4): work tier, a fresh session, only the chat's context triage put in `text`, the others
   * column's tools cut to the read-only ones, and a turn no channel routes. Its only way out is the returned text,
   * which triage files as a send approval as me (底线). Throws on failure or nothing written.
   */
  runDraft(j: DraftJob): Promise<string> {
    const p = this.#draft(j);
    this.#drafts.add(p);
    void p.catch(() => {}).finally(() => this.#drafts.delete(p));
    return p;
  }

  async #draft(j: DraftJob): Promise<string> {
    const { db, h, runner } = this.d;
    if (this.#closed) throw new Error("hub is stopping");
    const surface = j.surface === "feishu:p2p" ? "feishu:p2p" : "feishu:group";
    const tier: Tier = "work", src = `${surface === "feishu:p2p" ? "p2p" : "group"}:${j.chat}`, col = colOf(src);
    const model = activeModelLabel(tier);
    db.run(`INSERT INTO runs(id, lane, session_key, role, tier, model, status, input_ref, versions_json, started) VALUES (?,?,NULL,'draft',?,?, 'running', ?, ?, ?)`,
      j.runId, j.lane, tier, model, putBlob(h.blobs, j.text), JSON.stringify({ ...j.versions, model }), Date.now());
    // channel "draft" has no plugin: even if something tried to reply, the outbox would mark it unrouted
    const turn: TurnContext = { channel: "draft", surface, lane: j.lane, chat: j.chat, msg_id: j.msgId, thread: j.thread, src };
    const ctx: ToolCtx = { db, h, run_id: j.runId, lane: j.lane, src, col, turn, node: this.d.node, kbNodes: this.d.kbNodes, replies: 0 };
    const token = issueToken(db, { run_id: j.runId, tier, requester: "draft" });
    log("dispatch", "draft run start", { run: j.runId, lane: j.lane });
    let res: RunResult;
    try {
      res = await runner.run({
        lane: j.lane, role: "draft", tier, system: j.system, input: j.text, ctx, token, signal: new AbortController().signal,
        tools: toolsForDraft(col),
        onItem: (e) => { if (e.k === "message") itemStart(db, h.blobs, { lane: j.lane, run_id: j.runId, kind: "assistant", body: { text: e.text }, status: "done" }); },
      });
    } catch (e) {
      res = { output: "", fullText: "", session_ref: "", stop: "error", error: String((e as Error)?.message ?? e), usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, tools: [], undelivered: [] };
    } finally {
      revokeRun(db, j.runId);
    }
    const ok = res.stop === "done" && !!res.output.trim();
    db.run("UPDATE runs SET status = ?, stop_reason = ?, error = ?, session_ref = ?, ended = ? WHERE id = ?",
      ok ? "done" : "failed", res.stop, res.error ?? (ok ? null : "empty draft"), res.session_ref || null, Date.now(), j.runId);
    log("dispatch", "draft run end", { run: j.runId, stop: res.stop, tools: res.tools.length });
    if (!ok) throw new Error(res.error ?? "empty draft");
    return redact(res.output.trim());
  }

  #requeue(rows: Row[], f: UpstreamFailure) {
    const { db } = this.d;
    for (const r of rows) {
      const pl = payloadOf(r), retry = (pl.retry ?? { n: 0, first: Date.now() }) as { n: number; first: number };
      const n = retry.n + 1, at = nextAttempt(f, n, retryDeadline(retry.first, undefined, Number(pl.retry_hours) || undefined));
      if (at === undefined) {
        db.run("UPDATE inbox SET status = 'failed' WHERE id = ?", Number(r.id));
        void notify.admin(`${String(pl.job ?? r.lane)}：上游一直不通，这次不跑了。`);
        continue;
      }
      db.run("UPDATE inbox SET status = 'received', run_id = NULL, not_before = ?, payload_json = ? WHERE id = ?", at, JSON.stringify({ ...pl, retry: { n, first: retry.first } }), Number(r.id));
    }
  }
}
