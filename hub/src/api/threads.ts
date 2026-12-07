// threads rows for lanes a client can look at (04 §6, §触6.5). W2 is read-only, so nothing creates threads from a
// client yet; a lane gets its row the first time an input lands in it, and `last_item_at` moves on each input and
// at run end (04: 进输入、run 结束时更新). Lanes that aren't conversations (triage, draft:*, outlet:*, import, …) get none.
import { randomBytes } from "node:crypto";
import type { Db } from "../db/db.ts";

interface Spec { id?: string; kind: string; domain: string; task_id?: string }

/** ※ domains: console:main and my Feishu DM are personal (§读5.1: both may hold self/ content); the rest work. */
export function threadSpec(lane: string): Spec | null {
  if (lane === "console:main") return { kind: "general", domain: "personal" };
  if (lane === "feishu:dm:owner") return { kind: "feishu", domain: "personal" };
  if (lane.startsWith("feishu:wb:")) return { kind: "feishu", domain: "work" };
  let m = /^console:t:(th_[0-9a-z]{1,40})$/.exec(lane);
  if (m) return { id: m[1], kind: "general", domain: "work" };
  m = /^task:(t\d+)$/.exec(lane);
  if (m) return { kind: "task", domain: "work", task_id: m[1] };
  return null;
}

export const newThreadId = (now = Date.now()) => `th_${now.toString(36)}${randomBytes(2).toString("hex")}`;

export interface TouchThreadOpts {
  /** PD-08 (#307): bind newly created (or uncategorized) thread to a Project container. */
  project_id?: string | null;
  /** Optional domain override (e.g. narrow a task thread to `personal` when bound to a personal Project). */
  domain?: "work" | "personal";
}

/** The lane's thread exists and its last_item_at is at least `ts`. Call it inside the write's tx(). */
export function touchThread(db: Db, lane: string | null | undefined, ts: number, opts?: TouchThreadOpts): void {
  if (!lane) return;
  const spec = threadSpec(lane);
  if (!spec) return;
  const t = Math.round(ts);
  const cur = db.one<{ id: string; last_item_at: number | null; project_id: string | null; domain: string }>(
    "SELECT id, last_item_at, project_id, domain FROM threads WHERE lane = ?",
    lane,
  );
  if (cur) {
    const sets: string[] = [];
    const args: (string | number | null)[] = [];
    if (cur.last_item_at === null || cur.last_item_at < t) {
      sets.push("last_item_at = ?");
      args.push(t);
    }
    if (opts?.project_id && cur.project_id === null) {
      sets.push("project_id = ?");
      args.push(opts.project_id);
    }
    if (opts?.domain === "personal" && cur.domain !== "personal") {
      sets.push("domain = ?");
      args.push("personal");
    }
    if (sets.length > 0) db.run(`UPDATE threads SET ${sets.join(", ")} WHERE id = ?`, ...args, cur.id);
    return;
  }
  const domain = opts?.domain ?? spec.domain;
  const projectId = opts?.project_id ?? null;
  db.run(
    "INSERT INTO threads(id, lane, kind, domain, task_id, project_id, created_at, last_item_at) VALUES (?,?,?,?,?,?,?,?)",
    spec.id ?? newThreadId(t), lane, spec.kind, domain, spec.task_id ?? null, projectId, t, t,
  );
}
