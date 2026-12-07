// The task engine (03 「tasks 和 nodes」, §办3.3, §办3.4): a task is a lane `task:<id>` plus the session on a node.
// The hub is the only scheduler (§底4.1): every request to a node is single-shot, every later thing is a `timers` row
// (kind task: resume | ci | release) that comes back as a `task` inbox row in the task's lane.
//
// Compatibility facade orchestrating four flat sibling modules:
// - `engine-types.ts`: shared constants, types, TaskError, runtime context & DB/wire helpers
// - `engine-session.ts`: worker resolution, #145 external MCP assembly, handoff, session open & turn dispatch
// - `engine-events.ts`: event ingestion, permission/ask cards, MCP tool-call routing & push notifications
// - `engine-finish.ts`: turn completion, stop/cancel/worktree cleanup, timers/CI checks & node reconcile
import type { Row } from "../db/db.ts";
import type { Out } from "../api/index.ts";
import type { Hello } from "../../../protocol/node/hello.ts";
import { SteerRes } from "../../../protocol/node/v1.ts";
import type { TaskPatchReq, TaskStart } from "../../../protocol/api/tasks.ts";
import type { TurnContext } from "../turn.ts";
import type { SpecialistRunMeta } from "../tools/registry.ts";
import { ingest } from "../inbox.ts";
import { itemStart } from "../items.ts";
import { touchThread } from "../api/threads.ts";
import { isFeishuGroupOrSharedLane } from "../api/project-routes.ts";
import { voidTaskCards } from "../approvals.ts";
import { redact } from "../tools/redact.ts";
import { log } from "../log.ts";
import { recordTrace } from "../audit/traces.ts";
import {
  CI_RED_NOTIFY, errText, expectNodeResponse, getTask, lane, mustTask, parseJson, runId, TaskError, TIMES,
  type EngineContext, type EngineDeps, type RoomTaskBridge, type TaskProfile,
} from "./engine-types.ts";
import {
  deliverTaskTurn, openTaskSession, reopenPendingTasks, resolveWorkerAgent, sendTaskTurn, unblockReadyTasks,
} from "./engine-session.ts";
import {
  answerFor, deliverApprovalAnswer, handlePermissionPost, handleTaskEvents, handleToolCall, permissionOf, pushNotice,
  refuseOpenCards,
} from "./engine-events.ts";
import {
  cancelTask, cleanupTaskWorktree, flushCoalescedNotifications, handleNodeOffline, handleNodeReconcile,
  handleTimerOp, handleTurnEnd, notifyFailedDependents, stopTaskTurn,
} from "./engine-finish.ts";
import { loadTaskGraph } from "./graph.ts";
import { TaskWatcher, type ExternalWatchSpec, type TaskWatchState } from "./watcher.ts";

export {
  TIMES,
  CI_RED_NOTIFY,
  TaskError,
  resolveWorkerAgent,
  permissionOf,
  answerFor,
  pushNotice,
};
export type { EngineDeps, RoomTaskBridge, TaskProfile, ExternalWatchSpec, TaskWatchState };

export class TaskEngine {
  readonly #ctx: EngineContext;
  #timer: NodeJS.Timeout | undefined;
  #busy = false;
  #again = false;

  constructor(d: EngineDeps) {
    const watcher = new TaskWatcher({
      db: d.db,
      nodes: d.nodes,
      probe: d.watchProbe,
      now: d.now,
    });
    this.#ctx = {
      d,
      stopping: new Set(),
      inFlightOps: new Set(),
      text: new Map(),
      profiles: new Map(),
      watcher,
      coalesce: new Map(),
      onKick: () => this.kick(),
    };
    d.nodes.onReconcile = (dev, hello) => this.reconcile(dev, hello);
    d.nodes.onOnline = (dev, hello) => this.online(dev, hello);
    d.nodes.onOffline = (dev) => this.offline(dev);
  }

  /** W5d: a task kind with its own tools (lens/runner.ts). */
  registerProfile(name: string, p: TaskProfile | undefined) {
    if (p) this.#ctx.profiles.set(name, p);
    else this.#ctx.profiles.delete(name);
  }

  startLoop(everyMs = 1000) {
    this.#timer = setInterval(() => this.kick(), everyMs);
    this.#timer.unref();
  }
  stopLoop() {
    if (this.#timer) clearInterval(this.#timer);
    this.#timer = undefined;
    flushCoalescedNotifications(this.#ctx);
  }

  /** Flush any pending coalesced sibling-completion notifications immediately. */
  flushCoalesced(): number {
    return flushCoalescedNotifications(this.#ctx);
  }

  /** Work through the task lanes now (also every second). Never overlaps itself. */
  kick() {
    if (this.#busy) { this.#again = true; return; }
    this.#busy = true;
    void this.#tick().catch((e) => log("tasks", "tick failed", { err: errText(e) })).finally(() => {
      this.#busy = false;
      if (this.#again) { this.#again = false; this.kick(); }
    });
  }

  /** For tests: until nothing is left to deliver now. */
  async idle(ms = 5000) {
    const end = Date.now() + ms;
    for (;;) {
      while (this.#busy) await new Promise((r) => setTimeout(r, 5));
      await this.#tick();
      if (!this.#deliverable().length) return;
      if (Date.now() > end) throw new Error("task engine not idle");
      await new Promise((r) => setTimeout(r, 20));
    }
  }

  // ── client side (03 task_start; protocol/api/tasks.ts) ──────────────────────────────────────────────────────

  /** 派活. The task row is written first (status queued); opening the session follows unless DAG dependencies hold it. */
  start(o: TaskStart & { device_id?: string; profile?: string; origin_turn?: TurnContext; specialist?: SpecialistRunMeta; room_mentions?: string[] }): Row {
    const { db, nodes } = this.#ctx.d;
    if (o.profile && !this.#ctx.profiles.has(o.profile)) throw new TaskError(400, `没有这种任务：${o.profile}`);

    // PD-08 M1 (#307): resolve explicit or inherited Project container and optional defaults (never overrides explicit args).
    type ProjectDefaultsRow = {
      id: string;
      domain: string;
      status: string;
      workspace_path: string | null;
      node_id: string | null;
      default_executor: string | null;
    };
    const originIsFeishuShared = Boolean(o.origin_lane && isFeishuGroupOrSharedLane(o.origin_lane));
    const allowPersonalProject = !originIsFeishuShared && o.specialist?.domain !== "work";
    let projectRow: ProjectDefaultsRow | undefined;
    if (o.project_id !== undefined) {
      if (o.project_id !== null) {
        const found = db.one<ProjectDefaultsRow>(
          "SELECT id, domain, status, workspace_path, node_id, default_executor FROM projects WHERE id = ?",
          o.project_id,
        );
        if (!found) throw new TaskError(404, "没有找到对应项目");
        if (found.status === "archived") throw new TaskError(409, "该项目已归档，不能派发新任务");
        if (found.domain === "personal" && !allowPersonalProject) {
          throw new TaskError(
            409,
            o.specialist?.domain === "work"
              ? `工作域专项幕僚「${o.specialist.name}」不可关联私人项目（§读5.1）`
              : "飞书群或共享会话不可关联私人项目（§读5.1）",
          );
        }
        projectRow = found;
      }
    } else {
      let inheritedId: string | null = null;
      if (o.origin_lane) {
        const th = db.one<{ project_id: string | null }>("SELECT project_id FROM threads WHERE lane = ?", o.origin_lane);
        if (th?.project_id) inheritedId = String(th.project_id);
      }
      if (!inheritedId && o.parent_id) {
        const parent = db.one<{ project_id: string | null }>("SELECT project_id FROM tasks WHERE id = ?", o.parent_id);
        if (parent?.project_id) inheritedId = String(parent.project_id);
      }
      if (inheritedId) {
        const found = db.one<ProjectDefaultsRow>(
          "SELECT id, domain, status, workspace_path, node_id, default_executor FROM projects WHERE id = ?",
          inheritedId,
        );
        if (found && found.status === "active" && (found.domain !== "personal" || allowPersonalProject)) {
          projectRow = found;
        }
      }
    }

    const projectId = projectRow?.id ?? null;
    const projectNode = projectRow?.node_id && nodes.known(projectRow.node_id) ? projectRow.node_id : undefined;
    const node = o.node ?? projectNode ?? nodes.defaultNode();
    if (o.node && !nodes.known(o.node)) throw new TaskError(404, "没有这台节点");
    const effectiveRepo = o.repo ?? projectRow?.workspace_path ?? undefined;
    const effectiveCwd = o.cwd ?? effectiveRepo ?? null;
    const hello = nodes.online(node) && nodes.acceptsWork(node) ? nodes.helloOf(node) : undefined;
    const projectExec = projectRow?.default_executor?.trim();
    let picked = resolveWorkerAgent(o.agent, hello);
    if (!o.agent && projectExec && projectExec !== "auto") {
      const fromProject = resolveWorkerAgent(projectExec, hello);
      // Use Project default_executor when valid/offline; gracefully fall back to global resolution if unavailable on online node.
      if (!fromProject.error) picked = fromProject;
    }
    if (hello && picked.error) {
      recordTrace(db, {
        trace_id: `task:rejected:${Date.now()}`,
        category: "task",
        actor: o.agent ?? "auto",
        stage: "dispatch",
        status: "blocked",
        summary: `任务派发被拒：执行器不可用（${o.agent ?? "auto"} @ ${nodes.name(node)}）`,
        blocker_reason: picked.error,
        action_hint: "settings:models",
        detail: { node, requested_agent: o.agent ?? null, repo: effectiveRepo ?? null },
      });
      throw new TaskError(422, picked.error);
    }
    const agent = picked.agent;
    const now = Date.now();
    const originTurnJson = o.origin_turn && typeof o.origin_turn.channel === "string"
      ? JSON.stringify({
          channel: o.origin_turn.channel,
          surface: o.origin_turn.surface,
          ...(o.origin_turn.lane ? { lane: o.origin_turn.lane } : {}),
          ...(o.origin_turn.chat ? { chat: o.origin_turn.chat } : {}),
          ...(o.origin_turn.thread ? { thread: o.origin_turn.thread } : {}),
          ...(o.origin_turn.msg_id ? { msg_id: o.origin_turn.msg_id } : {}),
          ...(o.origin_turn.device_id ? { device_id: o.origin_turn.device_id } : {}),
        })
      : null;

    const { id, ready } = db.tx(() => {
      const n = Number(db.kvGet("task.seq") ?? "0") + 1;
      const id = `t${n}`;

      // v0.27 DAG validation (cycles, missing targets, cancelled deps, ancestor/descendant conflicts) before commit.
      if (o.parent_id !== undefined || (o.depends_on && o.depends_on.length > 0)) {
        try {
          loadTaskGraph(db).validateMutation({
            task_id: id,
            parent_id: o.parent_id ?? null,
            depends_on: o.depends_on,
          });
        } catch (err) {
          throw new TaskError(400, errText(err));
        }
      }

      db.kvSet("task.seq", String(n));
      let matterId: number | null = null;
      if (o.matter_id != null) {
        const exists = db.one<Row>("SELECT id FROM matters WHERE id = ?", o.matter_id);
        if (exists) matterId = Number(exists.id);
      } else if (o.origin_lane) {
        const th = db.one<Row>("SELECT matter_id FROM threads WHERE lane = ?", o.origin_lane);
        if (th?.matter_id != null) {
          const mid = Number(th.matter_id);
          if (Number.isFinite(mid) && mid > 0) matterId = mid;
        }
      }
      db.run(
        `INSERT INTO tasks(id, origin_lane, origin_turn_json, goal, context, status, repo, node, agent, workdir, mode, matter_id, parent_id, base_branch, room_id, project_id, ts)
         VALUES (?,?,?,?,?, 'queued', ?,?,?,?,?,?,?,?,?,?,?)`,
        id, o.origin_lane ?? null, originTurnJson, redact(o.goal), o.context != null ? redact(o.context) : null, effectiveRepo ?? null, node, agent,
        effectiveCwd, o.mode ?? null, matterId, o.parent_id ?? null, o.base_branch ?? null, o.room_id ?? null, projectId, now,
      );

      if (o.depends_on?.length) {
        const seenDep = new Set<string>();
        for (const dep of o.depends_on) {
          if (seenDep.has(dep.task_id)) continue;
          seenDep.add(dep.task_id);
          db.run(
            "INSERT INTO task_deps(task_id, depends_on_task_id, require_done, created_at) VALUES (?,?,?,?)",
            id,
            dep.task_id,
            dep.require_done ? 1 : 0,
            now,
          );
        }
      }

      if (matterId != null) {
        db.run("UPDATE matters SET last_activity_at = ? WHERE id = ?", now, matterId);
        db.emit("matter", matterId);
      }
      if (o.profile) db.kvSet(`task.profile:${id}`, o.profile);
      // #94: no column for it (like the profile); every attempt opens with the same policy
      if (o.permission) db.kvSet(`task.permission:${id}`, o.permission);
      // #189 (PD-05): persist specialist runtime policy (readonly + MCP allowlist) across resumes & turns
      if (o.specialist) {
        db.kvSet(`task.specialist:${id}`, JSON.stringify(o.specialist));
        if (o.specialist.readonly) db.kvSet(`task.permission:${id}`, "strict");
      }
      if (o.room_mentions?.length) {
        db.kvSet(`task.room_mentions:${id}`, JSON.stringify(o.room_mentions));
      }
      touchThread(db, lane(id), now, {
        project_id: projectId,
        ...(projectRow?.domain === "personal" ? { domain: "personal" as const } : {}),
      });

      const graph = loadTaskGraph(db);
      const gate = graph.gate(id);
      const isReady = gate.state === "resolved";
      if (!isReady) {
        const blocking = gate.state === "broken"
          ? [...gate.cancelled.map((x) => x.id), ...gate.failed.map((x) => x.id), ...gate.missing]
          : gate.waiting_on.map((x) => x.id);
        db.kvSet(`task.waiting_deps:${id}`, JSON.stringify(blocking));
        recordTrace(db, {
          trace_id: `task:${id}`,
          category: "task",
          actor: agent ?? "auto",
          stage: "waiting_deps",
          status: "blocked",
          summary: `任务 ${id} 已入队，等待前置依赖完成（${blocking.join("、")}）`,
          blocker_reason: `等待前置依赖：${blocking.join("、")}`,
          refs: [`task:${id}`, ...blocking.map((b) => `task:${b}`)],
          detail: { node, agent, repo: effectiveRepo ?? null, project_id: projectId, waiting_on: blocking, parent_id: o.parent_id ?? null },
          ts: now,
        });
      } else {
        // 限1 (§办3.3): work on a machine other than the hub's own → tell user once, don't wait
        if (node !== "local") pushNotice(db, `task:${id}:dispatched`, lane(id), `任务 ${id} 派到了「${nodes.name(node)}」：${redact(o.goal).slice(0, 80)}`);
        recordTrace(db, {
          trace_id: `task:${id}`,
          category: "task",
          actor: agent ?? "auto",
          stage: "dispatch",
          status: "queued",
          summary: `任务 ${id} 已入队（${nodes.name(node)} · ${agent ?? "自动选择"}）：${redact(o.goal).slice(0, 80)}`,
          blocker_reason: `等待节点「${nodes.name(node)}」开启执行会话`,
          refs: [`task:${id}`],
          detail: { node, agent, repo: effectiveRepo ?? null, project_id: projectId, profile: o.profile ?? null },
          ts: now,
        });
      }
      return { id, ready: isReady };
    });

    log("tasks", "started", { task: id, node: node.slice(0, 8), agent, ready });
    if (ready) {
      void openTaskSession(this.#ctx, id).catch((e) => log("tasks", "open failed", { task: id, err: errText(e) }));
    }
    return mustTask(db, id);
  }

  /**
   * Update task status, review_state, DAG parent/dependencies (with cycle validation), or leave a review comment.
   * `wake_worker` defaults to `false` for plain review notes and `true` when requesting rework (`changes_requested`).
   * Requesting `status: "cancelled"` delegates to `cancelTask()` so live sessions, cards, timers, watches & worktrees are never leaked.
   */
  async patchTask(id: string, patch: TaskPatchReq): Promise<Row> {
    const { db } = this.#ctx.d;
    const before = mustTask(db, id);
    const now = Date.now();

    if (patch.parent_id !== undefined || patch.depends_on !== undefined) {
      try {
        loadTaskGraph(db).validateMutation({
          task_id: id,
          ...(patch.parent_id !== undefined ? { parent_id: patch.parent_id } : {}),
          ...(patch.depends_on !== undefined ? { depends_on: patch.depends_on } : {}),
        });
      } catch (err) {
        throw new TaskError(400, errText(err));
      }
    }

    if (patch.project_id !== undefined && patch.project_id !== null) {
      const prj = db.one<{ id: string; domain: string; status: string }>(
        "SELECT id, domain, status FROM projects WHERE id = ?",
        patch.project_id,
      );
      if (!prj) throw new TaskError(404, "没有找到对应项目");
      if (prj.status === "archived") throw new TaskError(409, "该项目已归档");
      const originLane = before.origin_lane ? String(before.origin_lane) : "";
      if (prj.domain === "personal" && originLane && isFeishuGroupOrSharedLane(originLane)) {
        throw new TaskError(409, "飞书群或共享会话发起的任务不可关联私人项目（§读5.1）");
      }
    }

    const cancelling = patch.status === "cancelled";
    const shouldWake = !cancelling && (
      patch.wake_worker !== undefined
        ? patch.wake_worker
        : patch.review_state === "changes_requested"
    );

    db.tx(() => {
      const sets: string[] = [];
      const params: (string | number | null)[] = [];
      if (patch.status !== undefined && !cancelling) {
        sets.push("status = ?");
        params.push(patch.status);
        if (patch.status === "done" || patch.status === "failed") {
          sets.push("ended = COALESCE(ended, ?)");
          params.push(now);
        }
      }
      if (patch.review_state !== undefined) {
        sets.push("review_state = ?");
        params.push(patch.review_state);
      }
      if (patch.parent_id !== undefined) {
        sets.push("parent_id = ?");
        params.push(patch.parent_id);
      }
      if (patch.base_branch !== undefined) {
        sets.push("base_branch = ?");
        params.push(patch.base_branch);
      }
      if (patch.room_id !== undefined) {
        sets.push("room_id = ?");
        params.push(patch.room_id);
      }
      if (patch.project_id !== undefined) {
        sets.push("project_id = ?");
        params.push(patch.project_id);
        const prjDomain = patch.project_id
          ? db.one<{ domain: string }>("SELECT domain FROM projects WHERE id = ?", patch.project_id)?.domain
          : undefined;
        if (prjDomain === "personal") {
          db.run("UPDATE threads SET project_id = ?, domain = 'personal' WHERE lane = ?", patch.project_id, lane(id));
        } else {
          db.run("UPDATE threads SET project_id = ? WHERE lane = ?", patch.project_id, lane(id));
        }
      }
      if (sets.length > 0) {
        db.run(`UPDATE tasks SET ${sets.join(", ")} WHERE id = ?`, ...params, id);
      }

      if (patch.depends_on !== undefined) {
        db.run("DELETE FROM task_deps WHERE task_id = ?", id);
        const seen = new Set<string>();
        for (const dep of patch.depends_on) {
          if (seen.has(dep.task_id)) continue;
          seen.add(dep.task_id);
          db.run(
            "INSERT INTO task_deps(task_id, depends_on_task_id, require_done, created_at) VALUES (?,?,?,?)",
            id,
            dep.task_id,
            dep.require_done ? 1 : 0,
            now,
          );
        }
      }

      if (patch.comment !== undefined) {
        const cleanComment = redact(patch.comment.trim());
        if (cleanComment) {
          const rId = runId(id, Number(before.attempt ?? 0), Number(before.turn ?? 0));
          itemStart(db, this.#ctx.d.h.blobs, {
            lane: lane(id),
            run_id: rId,
            kind: "notice",
            name: "review_comment",
            body: {
              text: cleanComment,
              review_state: patch.review_state ?? before.review_state ?? null,
              wake_worker: shouldWake,
            },
            status: "done",
          });
        }
      }

      if (!cancelling) {
        const graph = loadTaskGraph(db);
        const latest = mustTask(db, id);
        if (latest.status === "queued" && Number(latest.attempt) === 0) {
          const gate = graph.gate(id);
          if (gate.state === "resolved") {
            db.run("DELETE FROM kv WHERE k = ?", `task.broken_deps:${id}`);
          } else {
            const blocking = gate.state === "broken"
              ? [...gate.cancelled.map((x) => x.id), ...gate.failed.map((x) => x.id), ...gate.missing]
              : gate.waiting_on.map((x) => x.id);
            db.kvSet(`task.waiting_deps:${id}`, JSON.stringify(blocking));
          }
        }
      }

      db.emit("task", id);
    });

    if (cancelling) {
      return await cancelTask(this.#ctx, id);
    }

    if (patch.status === "failed" && before.status !== "failed") {
      notifyFailedDependents(this.#ctx, id);
    }

    const updated = mustTask(db, id);
    if (shouldWake && updated.status !== "cancelled") {
      const wakeText = patch.comment?.trim()
        ? (patch.review_state === "changes_requested" ? `【评审要求修改】${patch.comment.trim()}` : patch.comment.trim())
        : "【评审要求修改】请根据评审意见继续完善此任务。";
      await this.steer(id, wakeText, { source: "review", refuseWaiting: false });
    }

    unblockReadyTasks(this.#ctx, id);
    return mustTask(db, id);
  }

  /** Register a declarative external watch on `id` (releases live node session to 0 slots, schedules `watch` timer). */
  setWatch(id: string, spec: ExternalWatchSpec): Promise<TaskWatchState> {
    return this.#ctx.watcher!.register(id, spec);
  }

  /** Cancel an active external watch on `id`. */
  clearWatch(id: string): void {
    this.#ctx.watcher!.clear(id);
  }

  /**
   * User or main-agent message to a task (§办3.4). Always an inbox row in its lane (the thread shows it); then:
   * - when `refuseWaiting` is true (default, direct user message): an open card is refused first so the message enters the same turn;
   * - when `refuseWaiting` is false (main-agent `task_steer`): open permission/ask cards are never refused (§办3.3/§办3.4); the message queues for after the user answers.
   */
  async steer(id: string, text: string, o: { device_id?: string; source?: string; msg_id?: string; refuseWaiting?: boolean } = {}): Promise<{ applied: boolean; queued: boolean }> {
    const { db, nodes } = this.#ctx.d;
    const t = mustTask(db, id);
    if (t.status === "cancelled") throw new TaskError(409, "这个任务已经取消了");
    const src = o.source ?? "client";
    const refuseWaiting = o.refuseWaiting !== false;
    const row = ingest(db, {
      lane: lane(id), kind: "user", source: src, source_msg_id: o.msg_id ?? `${id}:${Date.now()}:${Math.random().toString(36).slice(2, 8)}`,
      payload: { text: redact(text), ts: Date.now(), owner: refuseWaiting }, device_id: o.device_id,
    });
    if (row.dup) return { applied: false, queued: true };
    if (t.status === "waiting") {
      if (!refuseWaiting) {
        // §办3.3 / §办3.4: main agent must never answer or refuse a user's pending permission/ask card via steer.
        db.run("UPDATE inbox SET payload_json = json_set(payload_json, '$.next_turn', 1) WHERE id = ?", row.id);
        db.tx(() => db.emit("task", id));
        return { applied: false, queued: true };
      }
      // a card is open: refuse it, the message goes into the same turn (not after the stuck request)
      await refuseOpenCards(this.#ctx, t, "owner_message");
    }
    const cur = mustTask(db, id);
    if ((cur.status === "running" || cur.status === "waiting") && cur.session_ref && nodes.online(String(cur.node))) {
      try {
        const r = await expectNodeResponse(
          nodes.request(String(cur.node), "POST", `/node/v1/sessions/${encodeURIComponent(String(cur.session_ref))}/steer`,
            { text: redact(text), attempt: Number(cur.attempt) }),
          SteerRes,
          "插话",
        );
        if (r.applied) {
          db.run("UPDATE inbox SET status = 'done' WHERE id = ? AND status = 'received'", row.id);
          db.tx(() => {
            const upd = db.run("UPDATE tasks SET status = 'running' WHERE id = ? AND status = 'waiting'", id);
            if (Number(upd.changes) === 1) db.emit("task", id);
          });
          return { applied: true, queued: false };
        }
      } catch (e) { log("tasks", "steer failed", { task: id, err: errText(e) }); }
      db.run("UPDATE inbox SET payload_json = json_set(payload_json, '$.next_turn', 1) WHERE id = ?", row.id);
      db.tx(() => db.emit("task", id));
      return { applied: false, queued: true };
    }
    this.kick();
    return { applied: false, queued: true };
  }

  /** 停: cancel this turn; messages not yet read go with it (§办3.4). The task stays. */
  stopTurn(id: string): Promise<Row> { return stopTaskTurn(this.#ctx, id); }

  /** 取消: the task is not wanted. Its worktree becomes cleanable (user still presses 清理, §0.7). */
  cancel(id: string): Promise<Row> { return cancelTask(this.#ctx, id); }

  /**
   * 换机器 / 换家 (§办3.4 失联): a new session elsewhere with a handoff the code assembles (no model summary). The old
   * session row stays, so moving back can resume it.
   */
  async move(id: string, to: { node?: string; agent?: string }): Promise<Row> {
    const { db, nodes } = this.#ctx.d;
    const t = mustTask(db, id);
    if (t.status === "cancelled") throw new TaskError(409, "这个任务已经取消了");
    if (["running", "waiting"].includes(String(t.status))) throw new TaskError(409, "这一轮还在跑，先停");
    const node = to.node ?? String(t.node);
    if (!nodes.known(node)) throw new TaskError(404, "没有这台节点");
    const hello = nodes.online(node) && nodes.acceptsWork(node) ? nodes.helloOf(node) : undefined;
    const reqAgent = to.agent ?? (to.node ? undefined : (t.agent ? String(t.agent) : undefined));
    const picked = resolveWorkerAgent(reqAgent, hello);
    if (hello && picked.error) throw new TaskError(422, picked.error);
    const agent = picked.agent ?? (t.agent ? String(t.agent) : null);
    voidTaskCards(db, id, { status: "invalidated", by: "code:move" });
    // an older session of this task on that node and agent: resume it instead of a handoff
    const back = db.one<Row>("SELECT * FROM task_sessions WHERE task_id = ? AND node = ? AND agent = ? AND proc != 'lost' ORDER BY opened_at DESC LIMIT 1", id, node, agent);
    db.tx(() => {
      db.run("UPDATE tasks SET node = ?, agent = ?, status = 'queued', quota_until = NULL, session_ref = ? WHERE id = ?", node, agent, back ? String(back.session_ref) : null, id);
      db.run("UPDATE timers SET status = 'cancelled' WHERE task_id = ? AND kind = 'task' AND status = 'pending' AND json_extract(payload_json, '$.op') IN ('resume','release')", id);
    });
    void openTaskSession(this.#ctx, id, back ? { resume: String(back.session_ref), prompt: "（换回这个 session，接着做）" } : { handoff: true })
      .catch((e) => log("tasks", "move: open failed", { task: id, err: errText(e) }));
    return mustTask(db, id);
  }

  /** 清理 a worktree the user pressed (§0.7: never automatic). The branch stays (it may carry a PR) ※. */
  cleanupWorktree(node: string, path: string, by: string): Promise<Row> {
    return cleanupTaskWorktree(this.#ctx, node, path, by);
  }

  // ── node → hub (/node/v1, tasks/node-api.ts) ──────────────────────────────────────────────────────────────

  /** POST /node/v1/tasks/:id/events. Idempotent on task:attempt:seq; an old attempt is dropped whole. */
  events(device: string, id: string, body: unknown): Out {
    return handleTaskEvents(this.#ctx, device, id, body, {
      onTurnEnd: (t, attempt, stop, error) => handleTurnEnd(this.#ctx, t, attempt, stop, error),
      onEvents: () => this.kick(),
    });
  }

  /** POST /node/v1/permissions → a glance / ask card (§办3.3). Idempotent on the request id; waits without a timeout. */
  permission(device: string, body: unknown): Out { return handlePermissionPost(this.#ctx, device, body); }

  /** POST /node/v1/tool-calls: the sbot MCP (02 Y2). tools.ts holds the gate; here only who may call for which task. */
  toolCall(device: string, body: unknown, mcpOpen: boolean): Promise<Out> {
    return handleToolCall(this.#ctx, device, body, mcpOpen);
  }

  // ── node presence (nodes.ts hooks) ────────────────────────────────────────────────────────────────────────

  /** The node is gone: its tasks wait for it (§办3.4 失联: no automatic move). Cards stay; the process may live. */
  offline(device: string) { handleNodeOffline(this.#ctx, device); }

  /** Node said hello: reconcile live vs lost sessions. */
  reconcile(device: string, hello: Hello) { handleNodeReconcile(this.#ctx, device, hello); }

  /** After the hello's answer: what waited for this node goes out. */
  online(device: string, _hello?: Hello) {
    const { db } = this.#ctx.d;
    this.reopenPending(device);
    const graph = loadTaskGraph(db);
    for (const t of db.all<{ id: string }>("SELECT id FROM tasks WHERE node = ? AND status = 'queued' AND quota_until IS NULL AND attempt = 0", device)) {
      if (!graph.isReady(t.id)) continue;
      void openTaskSession(this.#ctx, t.id).catch((e) => log("tasks", "open failed", { task: t.id, err: errText(e) }));
    }
    this.kick();
  }

  /** A reopen that waited for the node (move / resume while it was away): done when it says hello (online → kick). */
  reopenPending(device: string) { reopenPendingTasks(this.#ctx, device); }

  // ── the lane ─────────────────────────────────────────────────────────────────────────────────────────────

  #deliverable(): Row[] {
    return this.#ctx.d.db.all("SELECT * FROM inbox WHERE status = 'received' AND lane LIKE 'task:%' AND COALESCE(not_before, 0) <= ? ORDER BY id", Date.now());
  }

  async #tick() {
    const { db } = this.#ctx.d;
    unblockReadyTasks(this.#ctx);
    const rows = this.#deliverable();
    const seen = new Set<string>();
    for (const r of rows) {
      const id = String(r.lane).slice(5);
      if (seen.has(id)) continue;          // one step per task per tick, in order
      const t = getTask(db, id);
      const done = (status = "done") => db.run("UPDATE inbox SET status = ? WHERE id = ? AND status = 'received'", status, Number(r.id));
      if (!t || t.status === "cancelled") { done("dropped"); continue; }
      const p = parseJson(r.payload_json);
      try {
        if (r.kind === "approval") { seen.add(id); await deliverApprovalAnswer(this.#ctx, t, Number(p.approval_id), done); continue; }
        if (r.kind === "task" && p.op && p.op !== "turn") {
          await handleTimerOp(this.#ctx, t, String(p.op), p, done, {
            openSession: (tid, o) => openTaskSession(this.#ctx, tid, o),
            sendTurn: (taskRow, text, opts) => sendTaskTurn(this.#ctx, taskRow, text, opts),
          });
          continue;
        }
        // a message or a wake-up turn: only between turns (a running turn got it as a steer, or it waits)
        if (r.kind === "user" || (r.kind === "task" && p.op === "turn")) {
          seen.add(id);
          await deliverTaskTurn(this.#ctx, t);
          continue;
        }
        done("dropped");
      } catch (e) {
        log("tasks", "lane step failed", { task: id, kind: r.kind, err: errText(e) });
        db.run("UPDATE inbox SET not_before = ? WHERE id = ?", Date.now() + TIMES.retryMs, Number(r.id));
      }
    }
  }
}
