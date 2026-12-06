// Pure Task DAG & Hierarchy Graph (v0.27, inspired by Eta apps/eta/src/tasks/graph.ts).
//
// Owns every rule about task dependencies and parent-child hierarchies in one pure module:
// - `depends_on` edges (`task_deps` table: `task_id`, `depends_on_task_id`, `require_done`)
// - Full cycle detection across direct edges AND parent-child inherited edges
// - `isReady(taskId)` & `gate(taskId)`: `require_done = false` satisfied by `in_review` or `done`;
//   `require_done = true` requires `done` (not `in_review` or `changes_requested`)
// - `brokenByCancelled(cancelledTaskId)`: downstream tasks blocked by a cancelled upstream dependency
// - `chainedBaseBranch(taskId)`: suggests upstream worktree branch when a task has 1 same-repo unfinished worktree dep
// - `topologicalLevels()`: step columns & critical path IDs for server/client consistency
import type { Db, Row } from "../db/db.ts";

export interface GraphTask {
  id: string;
  goal?: string;
  status: string;
  review_state?: string | null;
  repo?: string | null;
  parent_id: string | null;
  base_branch?: string | null;
  /** Active or kept worktree branch belonging to this task, if any. */
  worktree_branch?: string | null;
}

export interface GraphEdge {
  task_id: string;
  depends_on_id: string;
  require_done: boolean;
}

export interface HeldEdge extends GraphEdge {
  /** True when the edge belongs to an ancestor task and is inherited by this subtask. */
  inherited: boolean;
}

export type EdgeState = "resolved" | "waiting" | "cancelled" | "failed" | "missing";

export type TaskGate =
  | { state: "resolved" }
  | { state: "waiting"; waiting_on: GraphTask[] }
  | {
      state: "broken";
      cancelled: GraphTask[];
      failed: GraphTask[];
      missing: string[];
      waiting_on: GraphTask[];
    };

export type ChainedBaseResult =
  | { kind: "none" }
  | { kind: "branch"; task_id: string; branch: string }
  | { kind: "head"; task_id: string };

export interface TopologicalLevelsResult {
  /** Map from task id to 0-indexed step column (0 = no upstream dependencies). */
  levels: Map<string, number>;
  /** Step columns ordered from level 0 to max level, each sorted deterministically. */
  columns: string[][];
  /** Task IDs along the longest dependency chain (critical path), ordered upstream → downstream. */
  criticalPath: string[];
}

export interface ValidateTaskMutationInput {
  task_id: string;
  /** Optional new `parent_id` (`undefined` = keep existing, `null` = detach from parent). */
  parent_id?: string | null;
  /** Optional full replacement list of dependencies (`undefined` = keep existing). */
  depends_on?: readonly { task_id: string; require_done?: boolean }[];
}

const TREE_HINT =
  "（子任务继承父任务的全部依赖，且依赖父任务等价于等待其全部子任务）";

function taskOrderCompare(a: string, b: string): number {
  const ma = /^t(\d+)$/.exec(a);
  const mb = /^t(\d+)$/.exec(b);
  if (ma && mb) return Number(ma[1]) - Number(mb[1]);
  return a.localeCompare(b);
}

function labelOf(task: Pick<GraphTask, "id" | "goal">): string {
  const g = task.goal?.trim();
  return g ? `${task.id}「${g.slice(0, 32)}」` : task.id;
}

function pushToMap<K, V>(map: Map<K, V[]>, key: K, value: V): void {
  const list = map.get(key);
  if (list) list.push(value);
  else map.set(key, [value]);
}

/** Whether a leaf task is in `in_review` (awaiting review, satisfying `require_done = false`). */
function isLeafInReview(task: Pick<GraphTask, "status" | "review_state">): boolean {
  if (task.status === "cancelled" || task.status === "failed") return false;
  if (task.review_state === "changes_requested") return false;
  return task.review_state === "in_review" || task.status === "in_review";
}

/** Whether a leaf task is fully `done` (satisfying both `require_done = false` and `require_done = true`). */
function isLeafDone(task: Pick<GraphTask, "status" | "review_state">): boolean {
  if (task.status !== "done") return false;
  if (task.review_state === "in_review" || task.review_state === "changes_requested") return false;
  return true;
}

export class TaskGraph {
  readonly #tasks: Map<string, GraphTask>;
  readonly #edges: GraphEdge[] = [];
  /** Outgoing dependency edges: `task_id` waits for `depends_on_id`. */
  readonly #out = new Map<string, GraphEdge[]>();
  /** Incoming dependent edges: `depends_on_id` is waited on by `task_id`. */
  readonly #in = new Map<string, GraphEdge[]>();
  /** Direct children grouped by `parent_id`, sorted deterministically. */
  readonly #children = new Map<string, GraphTask[]>();

  constructor(tasks: Iterable<GraphTask>, edges: Iterable<GraphEdge>) {
    const sorted = [...tasks].sort((a, b) => taskOrderCompare(a.id, b.id));
    this.#tasks = new Map(sorted.map((t) => [t.id, t]));

    for (const task of sorted) {
      if (task.parent_id !== null && this.#tasks.has(task.parent_id)) {
        pushToMap(this.#children, task.parent_id, task);
      }
    }

    for (const edge of edges) {
      if (!this.#tasks.has(edge.task_id)) continue;
      const normalized: GraphEdge = {
        task_id: edge.task_id,
        depends_on_id: edge.depends_on_id,
        require_done: Boolean(edge.require_done),
      };
      this.#edges.push(normalized);
      pushToMap(this.#out, normalized.task_id, normalized);
      if (this.#tasks.has(normalized.depends_on_id)) {
        pushToMap(this.#in, normalized.depends_on_id, normalized);
      }
    }
  }

  tasks(): GraphTask[] {
    return [...this.#tasks.values()];
  }

  edges(): GraphEdge[] {
    return [...this.#edges];
  }

  task(id: string): GraphTask | undefined {
    return this.#tasks.get(id);
  }

  // ── Hierarchy (Parent / Subtasks) ───────────────────────────────────────────────────────────────────────────

  childrenOf(id: string): GraphTask[] {
    return this.#children.get(id) ?? [];
  }

  hasChildren(id: string): boolean {
    return this.childrenOf(id).length > 0;
  }

  ancestorsOf(id: string): GraphTask[] {
    const out: GraphTask[] = [];
    const seen = new Set<string>([id]);
    let cur = this.#tasks.get(id)?.parent_id ?? null;
    while (cur !== null && !seen.has(cur)) {
      const parent = this.#tasks.get(cur);
      if (!parent) break;
      out.push(parent);
      seen.add(cur);
      cur = parent.parent_id;
    }
    return out;
  }

  descendantsOf(id: string): GraphTask[] {
    const out: GraphTask[] = [];
    const seen = new Set<string>([id]);
    const walk = (at: string): void => {
      for (const child of this.childrenOf(at)) {
        if (seen.has(child.id)) continue;
        seen.add(child.id);
        out.push(child);
        walk(child.id);
      }
    };
    walk(id);
    return out;
  }

  // ── Edges & Effective Readiness ─────────────────────────────────────────────────────────────────────────────

  dependenciesOf(id: string): GraphEdge[] {
    return this.#out.get(id) ?? [];
  }

  dependentsOf(id: string): GraphEdge[] {
    return this.#in.get(id) ?? [];
  }

  /**
   * Every edge a task waits on: its own direct edges plus all ancestor-inherited edges.
   * Deduplicated by `depends_on_id`; if both direct and ancestor edges target the same task,
   * `require_done` is OR'd so the stricter requirement always holds.
   */
  heldBy(id: string): HeldEdge[] {
    const byTarget = new Map<string, HeldEdge>();
    const owners: Array<[string, boolean]> = [
      [id, false],
      ...this.ancestorsOf(id).map((a): [string, boolean] => [a.id, true]),
    ];
    for (const [ownerId, inherited] of owners) {
      for (const edge of this.dependenciesOf(ownerId)) {
        const existing = byTarget.get(edge.depends_on_id);
        if (!existing) {
          byTarget.set(edge.depends_on_id, { ...edge, inherited });
        } else if (edge.require_done && !existing.require_done) {
          existing.require_done = true;
        }
      }
    }
    return [...byTarget.values()];
  }

  /** Effective completion posture of a task, deriving from subtasks when it is a parent. */
  #effectiveCompletion(
    id: string,
    visiting = new Set<string>(),
  ): "missing" | "cancelled" | "failed" | "done" | "in_review" | "waiting" {
    const task = this.#tasks.get(id);
    if (!task) return "missing";
    if (task.status === "cancelled") return "cancelled";

    const children = this.childrenOf(id);
    if (children.length === 0 || visiting.has(id)) {
      if (task.status === "failed") return "failed";
      if (isLeafDone(task)) return "done";
      if (isLeafInReview(task)) return "in_review";
      return "waiting";
    }

    visiting.add(id);
    const childStates = children.map((c) => this.#effectiveCompletion(c.id, visiting));
    visiting.delete(id);

    const live = childStates.filter((s) => s !== "cancelled");
    if (live.length === 0) return "cancelled";
    if (live.some((s) => s === "failed")) return "failed";
    if (live.every((s) => s === "done")) return "done";
    if (live.every((s) => s === "done" || s === "in_review")) return "in_review";
    return "waiting";
  }

  /** Evaluate a single dependency edge against the upstream task's effective state. */
  stateOf(edge: Pick<GraphEdge, "depends_on_id" | "require_done">): EdgeState {
    const eff = this.#effectiveCompletion(edge.depends_on_id);
    if (eff === "missing") return "missing";
    if (eff === "cancelled") return "cancelled";
    if (eff === "failed") return "failed";
    if (eff === "done") return "resolved";
    if (eff === "in_review" && !edge.require_done) return "resolved";
    return "waiting";
  }

  /** Evaluate all direct and inherited dependencies for `taskId`. */
  gate(taskId: string): TaskGate {
    if (!this.#tasks.has(taskId)) {
      return { state: "broken", cancelled: [], failed: [], missing: [taskId], waiting_on: [] };
    }
    const waitingOn: GraphTask[] = [];
    const cancelled: GraphTask[] = [];
    const failed: GraphTask[] = [];
    const missing: string[] = [];
    for (const edge of this.heldBy(taskId)) {
      const st = this.stateOf(edge);
      const target = this.#tasks.get(edge.depends_on_id);
      if (!target || st === "missing") {
        missing.push(edge.depends_on_id);
        continue;
      }
      if (st === "waiting") waitingOn.push(target);
      else if (st === "cancelled") cancelled.push(target);
      else if (st === "failed") failed.push(target);
    }
    if (cancelled.length > 0 || failed.length > 0 || missing.length > 0) {
      return { state: "broken", cancelled, failed, missing, waiting_on: waitingOn };
    }
    if (waitingOn.length > 0) return { state: "waiting", waiting_on: waitingOn };
    return { state: "resolved" };
  }

  /** True iff `taskId` exists and every direct and ancestor-inherited dependency of `taskId` is resolved. */
  isReady(taskId: string): boolean {
    return this.#tasks.has(taskId) && this.gate(taskId).state === "resolved";
  }

  // ── Cancellation / Failure Impact & Chained Worktree Branch ─────────────────────────────────────────────────

  #affectedByState(taskId: string, state: "cancelled" | "failed"): Set<string> {
    const affected = new Set<string>([taskId]);
    for (const anc of this.ancestorsOf(taskId)) {
      if (this.#effectiveCompletion(anc.id) === state) {
        affected.add(anc.id);
      }
    }
    return affected;
  }

  /**
   * Downstream tasks (excluding already-done/cancelled ones) whose direct or inherited dependency
   * was broken because `cancelledTaskId` (or an ancestor parent whose subtasks are all cancelled) was cancelled.
   */
  brokenByCancelled(cancelledTaskId: string): GraphTask[] {
    const affected = this.#affectedByState(cancelledTaskId, "cancelled");
    const out: GraphTask[] = [];
    for (const task of this.#tasks.values()) {
      if (affected.has(task.id)) continue;
      if (task.status === "cancelled" || task.status === "done") continue;
      if (this.heldBy(task.id).some((e) => affected.has(e.depends_on_id))) {
        out.push(task);
      }
    }
    return out;
  }

  /**
   * Downstream tasks (excluding already-done/cancelled ones) whose direct or inherited dependency
   * is blocked because `failedTaskId` (or an ancestor parent containing it) entered `failed`.
   */
  brokenByFailed(failedTaskId: string): GraphTask[] {
    const affected = this.#affectedByState(failedTaskId, "failed");
    const out: GraphTask[] = [];
    for (const task of this.#tasks.values()) {
      if (affected.has(task.id)) continue;
      if (task.status === "cancelled" || task.status === "done") continue;
      if (this.heldBy(task.id).some((e) => affected.has(e.depends_on_id))) {
        out.push(task);
      }
    }
    return out;
  }

  /**
   * If `taskId` has exactly 1 direct dependency in the same repo with an active/kept worktree branch
   * (and neither task is a parent with subtasks):
   * - when the dependency is unfinished (e.g. `in_review`, `running`, `queued`), returns `{ kind: "branch", branch }`
   * - when the dependency is fully `done`, returns `{ kind: "head" }`
   * - otherwise returns `{ kind: "none" }`.
   */
  chainedBaseBranch(taskId: string): ChainedBaseResult {
    const task = this.#tasks.get(taskId);
    const deps = this.dependenciesOf(taskId);
    if (!task || deps.length !== 1 || this.hasChildren(taskId)) {
      return { kind: "none" };
    }
    const dep = this.#tasks.get(deps[0]!.depends_on_id);
    if (!dep || this.hasChildren(dep.id)) {
      return { kind: "none" };
    }
    if (!task.repo || !dep.repo || task.repo !== dep.repo) {
      return { kind: "none" };
    }
    if (!dep.worktree_branch) {
      return { kind: "none" };
    }
    if (isLeafDone(dep)) {
      return { kind: "head", task_id: dep.id };
    }
    return { kind: "branch", task_id: dep.id, branch: dep.worktree_branch };
  }

  // ── Validation & Cycle Detection ────────────────────────────────────────────────────────────────────────────

  /** Validate adding a dependency edge `taskId -> dependsOnId` (throws on invalid/cyclic graph). */
  checkEdge(taskId: string, dependsOnId: string): void {
    const task = this.#tasks.get(taskId);
    const target = this.#tasks.get(dependsOnId);
    if (!task) throw new Error(`没有这个任务：${taskId}`);
    if (!target) throw new Error(`依赖的目标任务不存在：${dependsOnId}`);
    if (taskId === dependsOnId) {
      throw new Error(`任务 ${labelOf(task)} 不能依赖自己`);
    }
    if (this.dependenciesOf(taskId).some((e) => e.depends_on_id === dependsOnId)) {
      return;
    }
    if (target.status === "cancelled" || this.#effectiveCompletion(dependsOnId) === "cancelled") {
      throw new Error(`任务 ${labelOf(target)} 已取消，${labelOf(task)} 不能依赖它`);
    }
    if (this.ancestorsOf(taskId).some((t) => t.id === dependsOnId)) {
      throw new Error(`任务 ${labelOf(task)} 不能依赖自己的父任务 ${labelOf(target)}${TREE_HINT}`);
    }
    if (this.descendantsOf(taskId).some((t) => t.id === dependsOnId)) {
      throw new Error(`任务 ${labelOf(task)} 不能依赖自己的子任务 ${labelOf(target)}${TREE_HINT}`);
    }

    const simulated = new TaskGraph(this.#tasks.values(), [
      ...this.#edges,
      { task_id: taskId, depends_on_id: dependsOnId, require_done: false },
    ]);
    const cycle = simulated.#findCycle(taskId);
    if (cycle) {
      const involvesTree =
        this.hasChildren(taskId) ||
        this.hasChildren(dependsOnId) ||
        task.parent_id !== null ||
        target.parent_id !== null;
      throw new Error(
        `任务 ${labelOf(task)} 依赖 ${labelOf(target)} 会形成循环依赖：${cycle}${involvesTree ? TREE_HINT : ""}`,
      );
    }
  }

  /** Validate assigning `parentId` as the parent of `taskId` (throws on ancestor cycle or wait cycle). */
  checkParent(taskId: string, parentId: string): void {
    const task = this.#tasks.get(taskId);
    const parent = this.#tasks.get(parentId);
    if (!task) throw new Error(`没有这个任务：${taskId}`);
    if (!parent) throw new Error(`父任务不存在：${parentId}`);
    if (task.parent_id === parentId) return;
    if (taskId === parentId || this.descendantsOf(taskId).some((t) => t.id === parentId)) {
      throw new Error(`任务 ${labelOf(parent)} 不能成为 ${labelOf(task)} 的父任务：任务不能成为自己的祖先`);
    }

    const simulated = new TaskGraph(
      [...this.#tasks.values()].map((t) => (t.id === taskId ? { ...t, parent_id: parentId } : t)),
      this.#edges,
    );
    const cycle = simulated.#findCycle(taskId);
    if (cycle) {
      throw new Error(
        `任务 ${labelOf(task)} 挂载到父任务 ${labelOf(parent)} 下会形成循环依赖：${cycle}${TREE_HINT}`,
      );
    }
  }

  /**
   * Validate creating or patching a task's `parent_id` and/or full `depends_on` list atomically.
   * Works both for brand-new tasks (not yet in the graph) and existing tasks.
   */
  validateMutation(input: ValidateTaskMutationInput): void {
    const id = input.task_id;
    const existing = this.#tasks.get(id);
    const nextParentId = input.parent_id !== undefined ? input.parent_id : (existing?.parent_id ?? null);

    if (nextParentId !== null) {
      if (nextParentId === id) {
        throw new Error(`任务 ${id} 不能成为自己的父任务`);
      }
      if (!this.#tasks.has(nextParentId)) {
        throw new Error(`父任务不存在：${nextParentId}`);
      }
      if (existing && this.descendantsOf(id).some((t) => t.id === nextParentId)) {
        throw new Error(`任务 ${nextParentId} 是 ${id} 的子任务，不能反向设为父任务`);
      }
    }

    const nextDeps: GraphEdge[] = input.depends_on !== undefined
      ? input.depends_on.map((d) => ({
          task_id: id,
          depends_on_id: d.task_id,
          require_done: d.require_done !== false,
        }))
      : this.dependenciesOf(id);

    const seenDep = new Set<string>();
    for (const dep of nextDeps) {
      if (dep.depends_on_id === id) {
        throw new Error(`任务 ${id} 不能依赖自己`);
      }
      if (seenDep.has(dep.depends_on_id)) continue;
      seenDep.add(dep.depends_on_id);
      const target = this.#tasks.get(dep.depends_on_id);
      if (!target) {
        throw new Error(`依赖的目标任务不存在：${dep.depends_on_id}`);
      }
      // Reject brand-new edges pointing at cancelled tasks (existing unchanged edges are allowed to remain until removed).
      const alreadyExisted = existing && this.dependenciesOf(id).some((e) => e.depends_on_id === dep.depends_on_id);
      if (!alreadyExisted && (target.status === "cancelled" || this.#effectiveCompletion(dep.depends_on_id) === "cancelled")) {
        throw new Error(`任务 ${labelOf(target)} 已取消，${id} 不能依赖它`);
      }
    }

    const nextTasks: GraphTask[] = existing
      ? [...this.#tasks.values()].map((t) => (t.id === id ? { ...t, parent_id: nextParentId } : t))
      : [
          ...this.#tasks.values(),
          { id, status: "queued", parent_id: nextParentId },
        ];

    const nextEdges: GraphEdge[] = [
      ...this.#edges.filter((e) => e.task_id !== id),
      ...nextDeps,
    ];

    const simulated = new TaskGraph(nextTasks, nextEdges);

    // Check explicit parent-child direct-edge contradictions cleanly.
    for (const dep of nextDeps) {
      if (simulated.ancestorsOf(id).some((a) => a.id === dep.depends_on_id)) {
        throw new Error(`任务 ${id} 不能依赖自己的父任务 ${dep.depends_on_id}${TREE_HINT}`);
      }
      if (simulated.descendantsOf(id).some((d) => d.id === dep.depends_on_id)) {
        throw new Error(`任务 ${id} 不能依赖自己的子任务 ${dep.depends_on_id}${TREE_HINT}`);
      }
    }

    const cycle = simulated.#findCycle(id);
    if (cycle) {
      throw new Error(`任务依赖更新会形成循环依赖：${cycle}${TREE_HINT}`);
    }
  }

  // ── Topological Step Columns & Critical Path ────────────────────────────────────────────────────────────────

  /**
   * Compute step columns (0-indexed DAG depth) and critical path (longest dependency chain)
   * across all tasks in this graph.
   */
  topologicalLevels(): TopologicalLevelsResult {
    const ids = [...this.#tasks.keys()];
    if (ids.length === 0) {
      return { levels: new Map(), columns: [], criticalPath: [] };
    }

    // Build effective upstream prerequisites per task (direct + ancestor-inherited edges).
    const prereqs = new Map<string, string[]>();
    const dependents = new Map<string, string[]>();
    const inDegree = new Map<string, number>();

    for (const id of ids) {
      const deps = new Set<string>();
      for (const edge of this.heldBy(id)) {
        if (edge.depends_on_id !== id && this.#tasks.has(edge.depends_on_id)) {
          deps.add(edge.depends_on_id);
          // If the upstream is a parent with subtasks, also respect its subtasks completing before this node.
          for (const desc of this.descendantsOf(edge.depends_on_id)) {
            if (desc.id !== id) deps.add(desc.id);
          }
        }
      }
      const depList = [...deps].sort(taskOrderCompare);
      prereqs.set(id, depList);
      inDegree.set(id, depList.length);
      for (const d of depList) {
        pushToMap(dependents, d, id);
      }
    }

    const levels = new Map<string, number>();
    const bestPrev = new Map<string, string | null>();
    const queue: string[] = ids.filter((id) => (inDegree.get(id) ?? 0) === 0);

    for (const id of queue) {
      levels.set(id, 0);
      bestPrev.set(id, null);
    }

    const processed: string[] = [];
    while (queue.length > 0) {
      const cur = queue.shift()!;
      processed.push(cur);
      const curLevel = levels.get(cur) ?? 0;

      for (const next of (dependents.get(cur) ?? []).sort(taskOrderCompare)) {
        const candidateLevel = curLevel + 1;
        const prevLevel = levels.get(next);
        if (prevLevel === undefined || candidateLevel > prevLevel) {
          levels.set(next, candidateLevel);
          bestPrev.set(next, cur);
        }
        const rem = (inDegree.get(next) ?? 1) - 1;
        inDegree.set(next, rem);
        if (rem === 0) {
          queue.push(next);
          queue.sort(taskOrderCompare);
        }
      }
    }

    // Defensive fallback if an external caller constructed a graph with a pre-existing cycle.
    if (processed.length < ids.length) {
      const maxSoFar = levels.size > 0 ? Math.max(...levels.values()) : -1;
      for (const id of ids) {
        if (!levels.has(id)) {
          levels.set(id, maxSoFar + 1);
          bestPrev.set(id, null);
        }
      }
    }

    const maxLevel = Math.max(...levels.values());
    const columns: string[][] = Array.from({ length: maxLevel + 1 }, () => []);
    for (const id of ids) {
      columns[levels.get(id)!]!.push(id);
    }

    // Critical path: trace back from the deepest node (deterministic tie-break by task order).
    let endNode = ids[0]!;
    let endDepth = levels.get(endNode) ?? 0;
    for (const id of ids) {
      const d = levels.get(id) ?? 0;
      if (d > endDepth) {
        endDepth = d;
        endNode = id;
      }
    }
    const criticalPath: string[] = [];
    const seen = new Set<string>();
    let cursor: string | null = endNode;
    while (cursor !== null && !seen.has(cursor)) {
      seen.add(cursor);
      criticalPath.unshift(cursor);
      cursor = bestPrev.get(cursor) ?? null;
    }

    return { levels, columns, criticalPath };
  }

  // ── Internal Cycle Search ───────────────────────────────────────────────────────────────────────────────────

  /** Effective execution waits: direct + inherited dependencies, expanded to leaf subtasks for parent targets. */
  #effectiveWaits(id: string): string[] {
    const out = new Set<string>();
    for (const edge of this.heldBy(id)) {
      if (!this.#tasks.has(edge.depends_on_id)) continue;
      const leaves = this.descendantsOf(edge.depends_on_id).filter((t) => !this.hasChildren(t.id));
      if (leaves.length === 0) {
        out.add(edge.depends_on_id);
      } else {
        for (const leaf of leaves) out.add(leaf.id);
      }
    }
    return [...out];
  }

  #findCycle(startFrom: string): string | undefined {
    const done = new Set<string>();
    const onPath = new Set<string>();
    const path: string[] = [];

    const walk = (id: string): string[] | undefined => {
      if (onPath.has(id)) {
        return [...path.slice(path.indexOf(id)), id];
      }
      if (done.has(id)) return undefined;
      path.push(id);
      onPath.add(id);
      for (const next of this.#effectiveWaits(id)) {
        const found = walk(next);
        if (found) return found;
      }
      path.pop();
      onPath.delete(id);
      done.add(id);
      return undefined;
    };

    const order = [startFrom, ...this.#tasks.keys()];
    for (const id of order) {
      if (!this.#tasks.has(id)) continue;
      const found = walk(id);
      if (found) return found.join(" → ");
    }
    return undefined;
  }
}

/** Pure convenience function matching `TaskGraph.topologicalLevels()` for server/client callers. */
export function topologicalLevels(
  tasks: Iterable<GraphTask>,
  edges: Iterable<GraphEdge> = [],
): TopologicalLevelsResult {
  return new TaskGraph(tasks, edges).topologicalLevels();
}

/** Load the live task DAG and active worktree branches from SQLite into a pure `TaskGraph`. */
export function loadTaskGraph(db: Db): TaskGraph {
  const worktrees = db.all<{ task_id: string; branch: string }>(
    "SELECT task_id, branch FROM worktrees WHERE state IN ('in_use', 'kept') ORDER BY created_at DESC",
  );
  const branchByTask = new Map<string, string>();
  for (const w of worktrees) {
    if (!branchByTask.has(w.task_id)) {
      branchByTask.set(w.task_id, String(w.branch));
    }
  }

  const taskRows = db.all<Row>(
    "SELECT id, goal, status, review_state, repo, parent_id, base_branch FROM tasks",
  );
  const tasks: GraphTask[] = taskRows.map((r) => ({
    id: String(r.id),
    goal: r.goal == null ? undefined : String(r.goal),
    status: String(r.status),
    review_state: r.review_state == null ? null : String(r.review_state),
    repo: r.repo == null ? null : String(r.repo),
    parent_id: r.parent_id == null ? null : String(r.parent_id),
    base_branch: r.base_branch == null ? null : String(r.base_branch),
    worktree_branch: branchByTask.get(String(r.id)) ?? null,
  }));

  const depRows = db.all<{ task_id: string; depends_on_task_id: string; require_done: number }>(
    "SELECT task_id, depends_on_task_id, require_done FROM task_deps ORDER BY created_at ASC",
  );
  const edges: GraphEdge[] = depRows.map((d) => ({
    task_id: String(d.task_id),
    depends_on_id: String(d.depends_on_task_id),
    require_done: Number(d.require_done) !== 0,
  }));

  return new TaskGraph(tasks, edges);
}
