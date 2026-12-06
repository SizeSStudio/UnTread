// Improve proposals after the improve run made them (DESIGN §进2.4, §进3.1, §附2.18; 03 improve; 04 proposals).
//
//   file()      ─ target check (targets.ts, fail closed) → same target already waiting? drop → dismissal gate (rejected
//                 stays rejected; one more try with new cases, the card says the last reason) → insert → card:
//                 merged into the waiting card of the same route (the old card is superseded by one that holds both),
//                 or a new card on that route's outlet. `held` ones (what I said vs what I do) get no card; reviews ask.
//   card closes ─ approvals.ts onCardClosed, inside decide's tx: approved → approved; rejected → rejected + dismissal;
//                 expired / superseded → that, and a re-raise gets its one try back
//   tick()      ─ outside any tx, after a decision and from the improve_review job:
//                 B approved → version still the one the card showed? write the TUNABLE file, commit agent-home → live
//                 C approved → a task on the default node (its own login opens the PR) → PR link to the card's outlet
//                              → merged: live, applied_sha = the PR's head ※; closed unmerged: rejected
//                 rollback approved → B: old file back if nobody changed it since; C: a revert task (a new proposal row
//                              with rollback_of), the original is rolled_back once the revert is merged
//   review()    ─ live for two weeks → 体检 numbers before / after → a rollback card; ignoring or 不回滚 keeps it
//
// Nothing here can change a permission, a budget, an auto rule, the improve mechanism or its config: B writes only a
// TUNABLE file, C only hands a node agent a PR to open in an allowed code area (targets.ts), checked again before each.
import type { Db, Row } from "../db/db.ts";
import { onCardClosed, submitApproval, supersede } from "../approvals.ts";
import { getBlob, putBlob } from "../blobs.ts";
import { toOutlet } from "../outbox.ts";
import { log } from "../log.ts";
import { localStamp } from "../time.ts";
import { redact } from "../tools/redact.ts";
import { repoQueue } from "../memory/repo.ts";
import { TUNABLE, tunedRaw, versionOf } from "../memory/tuning.ts";
import { metricsWindow, type Metrics } from "./metrics.ts";
import { checkTarget, outletOf, routeOf } from "./targets.ts";
import { caseTsOf, dismiss, markReraised, proposalFp, proposalGate, unmarkReraised } from "./dismiss.ts";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

const DAY = 86400_000;
export const REVIEW_AFTER = 14 * DAY;

/** What the hub hands improve once at boot (main.ts) or a test. */
export interface ProposalDeps {
  db: Db;
  blobs: string;
  agentHome: string;
  /** TaskEngine.start; absent → C proposals wait approved until it is there */
  startTask?: (o: { goal: string; context?: string; repo?: string }) => Row;
  /** the repo C tasks work in (jobs.yaml improve row `repo`) ※ */
  repo?: () => string | undefined;
  now?: () => number;
}
let deps: ProposalDeps | undefined;
let tickAgain = false;
export function initProposals(d: ProposalDeps | undefined) { deps = d; if (!d) tickAgain = false; }
const now = () => deps?.now?.() ?? Date.now();

/** One proposal as the run validated it. B carries the whole new file; C only words. */
export interface Draft {
  tier: "B" | "C"; target: string; problem: string; hypothesis?: string; change: string; evidence: string[];
  new_content?: string;
  held?: { said: string[]; used: string[] };
  replay?: Record<string, unknown>;
}

const parse = <T>(s: unknown, d: T): T => { try { return typeof s === "string" && s ? JSON.parse(s) as T : d; } catch { return d; } };
const OPEN = "('proposed','held')";
const str = (v: unknown): string | null => (v == null ? null : String(v));

function signal(db: Db, kind: string, o: { approval_id?: number; value: unknown }) {
  db.run("INSERT INTO signals(ts, kind, role, approval_id, value_json, src) VALUES (?,?, 'improve', ?, ?, 'owner')", now(), kind, o.approval_id ?? null, JSON.stringify(o.value));
}

// ── screening and filing ────────────────────────────────────────────────────────────────────────────────────────

export type Screen = { ok: true; reraise?: Row } | { ok: false; why: string };

/** May this draft go on (before the replay spends anything)? Target, same target waiting, dismissals. */
export function screen(db: Db, p: Draft): Screen {
  const t = checkTarget(p.tier, p.target, `${p.problem}\n${p.hypothesis ?? ""}\n${p.change}`);
  if (!t.ok) return { ok: false, why: t.why };
  if (db.one(`SELECT 1 FROM proposals WHERE target = ? AND status IN ${OPEN}`, p.target)) return { ok: false, why: `${p.target}：待批的卡里已经有一条` };
  const g = proposalGate(db, p, caseTsOf(db));
  if (!g.ok) return { ok: false, why: g.why };
  return "reraise" in g ? { ok: true, reraise: g.reraise } : { ok: true };
}

/**
 * Store screened drafts of one run and put them on cards (one per route; merged into a waiting card of that route).
 * Screens again inside the transaction (another run may have filed the same target meanwhile). Returns the ids filed
 * and the card ids used.
 */
export function file(db: Db, runId: string, drafts: Draft[], o: { cost?: number; dropped?: string[] } = {}): { ids: number[]; cards: number[] } {
  if (!deps) throw new Error("improve: initProposals first");
  const { blobs } = deps;
  return db.tx(() => {
    const t = now();
    const ids: number[] = [];
    const byRoute = new Map<string, number[]>();
    for (const p of drafts) {
      const s = screen(db, p);
      if (!s.ok) { log("improve", "proposal dropped", { target: p.target, why: s.why }); continue; }
      const route = routeOf(p.target);
      const old = p.tier === "B" ? tunedRaw(p.target) : null;
      const replay = { ...(p.replay ?? {}), ...(s.reraise ? { reraise: { dismissal: Number(s.reraise.id), reason: s.reraise.reason ?? null, at: Number(s.reraise.ts) } } : {}) };
      const id = Number(db.run(
        `INSERT INTO proposals(ts, run_id, tier, target, route, problem, hypothesis, change, evidence_json, held_json, old_ref, new_ref, old_version, new_version, replay_json, status)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
        t, runId, p.tier, p.target, route, redact(p.problem).slice(0, 600), p.hypothesis ? redact(p.hypothesis).slice(0, 600) : null, redact(p.change).slice(0, 2000),
        JSON.stringify(p.evidence), p.held ? JSON.stringify(p.held) : null,
        old !== null ? putBlob(blobs, old) : null, p.tier === "B" ? putBlob(blobs, p.new_content ?? "") : null,
        old !== null ? versionOf(old) : null, p.tier === "B" ? versionOf(p.new_content ?? "") : null,
        JSON.stringify(replay), p.held ? "held" : "proposed",
      ).lastInsertRowid);
      db.emit("proposal", id);
      if (s.reraise) markReraised(db, Number(s.reraise.id), id, t);
      ids.push(id);
      if (!p.held) byRoute.set(route, [...(byRoute.get(route) ?? []), id]);
    }
    const cards: number[] = [];
    for (const [route, fresh] of byRoute) cards.push(card(db, route, fresh, runId, o));
    return { ids, cards };
  });
}

/** Put `fresh` on the route's card: a new card, or one that replaces the waiting card and holds both. */
function card(db: Db, route: string, fresh: number[], runId: string, o: { cost?: number; dropped?: string[] }): number {
  const waiting = db.one<{ id: number }>(
    `SELECT a.id FROM approvals a WHERE a.kind = 'proposal' AND a.status = 'pending'
       AND EXISTS (SELECT 1 FROM proposals p WHERE p.approval_id = a.id AND p.route = ? AND p.status = 'proposed') ORDER BY a.id DESC LIMIT 1`, route);
  const kept = waiting ? db.all<{ id: number }>("SELECT id FROM proposals WHERE approval_id = ? AND status = 'proposed' ORDER BY id", waiting.id).map((r) => r.id) : [];
  const all = [...kept, ...fresh];
  const aid = submitApproval(db, {
    kind: "proposal", title: `改进提案 · ${all.length} 处`, requester: "自我改进", run_id: runId, outlet: outletOf(route),
    draft: cardBody(db, all, o), context: { proposal_ids: all, route },
  });
  for (const id of all) { db.run("UPDATE proposals SET approval_id = ? WHERE id = ?", aid, id); db.emit("proposal", id); }
  // moved first, so the superseded hook finds nothing of these left on the old card
  if (waiting) supersede(db, waiting.id, aid);
  return aid;
}

// ── the card text ──────────────────────────────────────────────────────────────────────────────────────────────

export function lineDiff(a: string, b: string, max = 60): string {
  const x = a.trim() ? a.trim().split("\n") : [], y = b.trim() ? b.trim().split("\n") : [];
  if (x.length * y.length > 250_000) return `（文件太长，不逐行比较：${x.length} 行 → ${y.length} 行）`;
  const L = Array.from({ length: x.length + 1 }, () => new Array<number>(y.length + 1).fill(0));
  for (let i = x.length - 1; i >= 0; i--) for (let j = y.length - 1; j >= 0; j--) L[i]![j] = x[i] === y[j] ? L[i + 1]![j + 1]! + 1 : Math.max(L[i + 1]![j]!, L[i]![j + 1]!);
  const out: string[] = [];
  let i = 0, j = 0;
  while (i < x.length || j < y.length) {
    if (i < x.length && j < y.length && x[i] === y[j]) { i++; j++; continue; }
    if (i < x.length && (j >= y.length || L[i + 1]![j]! >= L[i]![j + 1]!)) out.push(`- ${x[i++]}`);
    else out.push(`+ ${y[j++]}`);
  }
  return out.length > max ? [...out.slice(0, max), `…（还有 ${out.length - max} 行改动）`].join("\n") : out.join("\n");
}

export function replayText(r: Record<string, unknown>): string {
  const n = (k: string) => Number(r[k] ?? 0);
  if (r.skipped) return `回放：${String(r.skipped)}`;
  const partial = r.partial ? `（${String(r.partial)}）` : "";
  if ("old_miss" in r) return `回放 ${n("n")} 条分拣样本：漏 ${n("old_miss")} → ${n("new_miss")}，多起草 ${n("old_over")} → ${n("new_over")}；判法变了 ${(r.changed as unknown[] | undefined)?.length ?? 0} 条${partial}`;
  if ("new_wins" in r) return `回放 ${n("n")} 条起草样本（盲评，对照我实际发的）：新版胜 ${n("new_wins")}，旧版胜 ${n("old_wins")}，平 ${n("ties")}${partial}`;
  return "";
}

const text = (ref: unknown) => (typeof ref === "string" && deps ? getBlob(deps.blobs, ref)?.toString("utf8") ?? "" : "");

function cardBody(db: Db, ids: number[], o: { cost?: number; dropped?: string[] }): string {
  const ps = ids.map((id) => db.one<Row>("SELECT * FROM proposals WHERE id = ?", id)!);
  const parts = ps.map((p, i) => {
    const r = parse<Record<string, unknown>>(p.replay_json, {});
    const re = r.reraise as { reason?: string | null; at?: number } | undefined;
    return [
      `**${i + 1}. ${p.tier === "C" ? "代码" : "规则"} · ${p.target}**`,
      re ? `⚠️ 我${re.at ? ` ${localStamp(re.at).slice(5, 10)}` : ""}拒绝过一样的${re.reason ? `，理由：${re.reason}` : ""}。这次有新的案例，只再提这一次。` : "",
      `问题：${p.problem}`, p.hypothesis ? `想法：${p.hypothesis}` : "", `改动：${p.change}`,
      `证据：${parse<string[]>(p.evidence_json, []).join("、")}`,
      p.tier === "B" ? replayText(r) : "批了交给默认节点上的 agent 开 PR，CI 和冒烟测试过了我来合。",
      p.tier === "B" ? `\`\`\`diff\n${lineDiff(text(p.old_ref), text(p.new_ref))}\n\`\`\`` : "",
    ].filter(Boolean).join("\n");
  });
  return [
    `根据最近的审批、改稿和分拣，提 ${ps.length} 处调整。批了就全部生效（代码的开 PR），两周后带着前后对比再问要不要留。`,
    ...parts,
    [o.cost != null ? `回放花费 $${o.cost.toFixed(2)}` : "", o.dropped?.length ? `丢掉了 ${o.dropped.length} 条：${o.dropped.join("；").slice(0, 300)}` : ""].filter(Boolean).join(" · "),
  ].filter(Boolean).join("\n\n").slice(0, 12000);
}

// ── cards closing (inside approvals' transaction) ───────────────────────────────────────────────────────────────

onCardClosed("proposal", (db, a, status) => {
  const ps = db.all<Row>("SELECT * FROM proposals WHERE approval_id = ? AND status = 'proposed'", Number(a.id));
  for (const p of ps) {
    const id = Number(p.id);
    if (status === "approved") db.run("UPDATE proposals SET status = 'approved', decide_note = ? WHERE id = ?", str(a.decide_note), id);
    else if (status === "rejected") rejectRow(db, p, (a.decide_note as string | null) ?? null, `approval:${a.id}`);
    else {
      db.run("UPDATE proposals SET status = ? WHERE id = ?", status === "expired" ? "expired" : "superseded", id);
      unmarkReraised(db, id);
    }
    db.emit("proposal", id);
  }
  if (status === "approved" && ps.length) later();
});

onCardClosed("rollback", (db, a, status) => {
  const p = db.one<Row>("SELECT * FROM proposals WHERE rollback_approval_id = ? AND status = 'live'", Number(a.id));
  if (!p) return;
  if (status === "approved") { later(); return; }
  // 不回滚, or no answer: it stays (§进2.4 「不理就留着」)
  db.run("UPDATE proposals SET status = 'kept', decide_note = COALESCE(?, decide_note) WHERE id = ?", str(a.decide_note), Number(p.id));
  db.emit("proposal", Number(p.id));
});

function rejectRow(db: Db, p: Row, note: string | null, src: string): Row {
  db.run("UPDATE proposals SET status = 'rejected', decide_note = ? WHERE id = ?", note, Number(p.id));
  return dismiss(db, {
    kind: "proposal", fp: proposalFp(String(p.target), String(p.problem ?? "")), text: `${p.target}：${p.problem ?? ""} → ${p.change ?? ""}`,
    ref: `proposal:${p.id}`, reason: note, src, now: now(),
  });
}

/** after commit: apply what was just approved (the tick never runs inside a tx) */
function later() { if (deps) setImmediate(() => { void tick().catch((e) => log("improve", "tick failed", { err: String((e as Error)?.message ?? e) })); }); }

// ── my decision from a client (POST /api/v1/proposals/:id/decide) ───────────────────────────────────────────────

export type DecideOut = { ok: true; proposal: Row; dismissal?: Row } | { ok: false; status: number; error: string };

/**
 * approve / reject on a carded proposal decide its card (the caller does that through approvals.decide, so the first
 * answer from any end wins); this handles the rest: a held one (no card — my answer here releases it ※), and rollback.
 * Synchronous; rollback's work happens in tick().
 */
export function decideHeldOrRollback(db: Db, id: number, action: "approve" | "reject" | "rollback", note: string | undefined, by: string): DecideOut {
  return db.tx((): DecideOut => {
    const p = db.one<Row>("SELECT * FROM proposals WHERE id = ?", id);
    if (!p) return { ok: false, status: 404, error: "没有这条提案" };
    if (action === "rollback") {
      if (p.status !== "live" && p.status !== "kept") return { ok: false, status: 409, error: `这条提案现在是 ${p.status}，回滚不了` };
      if (p.rollback_of != null) return { ok: false, status: 409, error: "这是一次回滚本身，要撤就再开一张提案" };
      // my click is the approval; a failed earlier try may be retried
      db.run("UPDATE proposals SET decide_note = ?, review_json = json_remove(json_set(COALESCE(review_json, '{}'), '$.rollback_by', ?), '$.rollback_failed') WHERE id = ?",
        note ? redact(note) : str(p.decide_note), by, id);
      db.emit("proposal", id);
      later();
      return { ok: true, proposal: db.one<Row>("SELECT * FROM proposals WHERE id = ?", id)! };
    }
    if (p.status !== "held") return { ok: false, status: 409, error: `这条提案现在是 ${p.status}` };
    // a held proposal releases on my answer; the target is checked again, the way file() did
    const t = checkTarget(p.tier, p.target, `${p.problem ?? ""}\n${p.hypothesis ?? ""}\n${p.change ?? ""}`);
    if (!t.ok) return { ok: false, status: 409, error: t.why };
    if (action === "reject") {
      const d = rejectRow(db, p, note ? redact(note) : null, by);
      db.emit("proposal", id);
      return { ok: true, proposal: db.one<Row>("SELECT * FROM proposals WHERE id = ?", id)!, dismissal: d };
    }
    db.run("UPDATE proposals SET status = 'approved', decide_note = ? WHERE id = ?", note ? redact(note) : null, id);
    db.emit("proposal", id);
    later();
    return { ok: true, proposal: db.one<Row>("SELECT * FROM proposals WHERE id = ?", id)! };
  });
}

/** held proposals for the weekly / monthly review to ask about (§进3.1) */
export const heldForReview = (db: Db): Row[] => db.all<Row>("SELECT * FROM proposals WHERE status = 'held' ORDER BY id");

// ── applying (outside any tx) ───────────────────────────────────────────────────────────────────────────────────

let ticking: Promise<void> | undefined;
/** Apply approved changes, follow C tasks and their PRs, carry out approved rollbacks. Never runs twice at once; a wakeup during a pass triggers one more pass. */
export function tick(): Promise<void> {
  if (!deps) return Promise.resolve();
  if (ticking) {
    tickAgain = true;
    return ticking;
  }
  const p = (async () => {
    try {
      do {
        tickAgain = false;
        const d = deps;
        if (!d) break;
        await run(d);
      } while (tickAgain && deps);
    } finally {
      tickAgain = false;
      ticking = undefined;
    }
  })();
  ticking = p;
  return p;
}

async function run(d: ProposalDeps) {
  const { db } = d;
  for (const p of db.all<Row>("SELECT * FROM proposals WHERE status = 'approved' AND tier = 'B' ORDER BY id")) await applyB(d, p);
  for (const p of db.all<Row>("SELECT * FROM proposals WHERE status = 'approved' AND tier = 'C' ORDER BY id")) followC(d, p);
  const rollbacks = db.all<Row>(
    `SELECT p.* FROM proposals p WHERE p.status IN ('live','kept') AND json_extract(p.review_json, '$.rollback_failed') IS NULL AND (
       EXISTS (SELECT 1 FROM approvals a WHERE a.id = p.rollback_approval_id AND a.status = 'approved')
       OR json_extract(p.review_json, '$.rollback_by') IS NOT NULL)`);
  for (const p of rollbacks) await rollback(d, p);
}

const fileOf = (d: ProposalDeps, rel: string) => {
  const f = resolve(d.agentHome, rel);
  if (!f.startsWith(resolve(d.agentHome) + "/")) throw new Error("outside agent-home");
  return f;
};

/** Write a TUNABLE file through the agent-home queue, if it is still at version `expect`. null = it moved. */
async function writeTunable(d: ProposalDeps, rel: string, content: string, expect: string, msg: string): Promise<string | null | false> {
  if (!Object.hasOwn(TUNABLE, rel)) throw new Error(`${rel} is not tunable`);
  const r = await repoQueue(d.agentHome).write(() => {
    if (versionOf(tunedRaw(rel)) !== expect) return false;
    const f = fileOf(d, rel);
    if (!content.trim()) { if (existsSync(f)) rmSync(f); return true; }
    mkdirSync(dirname(f), { recursive: true });
    writeFileSync(f, content.endsWith("\n") ? content : `${content}\n`);
    return true;
  }, (ok) => (ok ? msg : null));
  return r.result ? r.sha : false;
}

function notice(d: ProposalDeps, p: Row, text: string) {
  toOutlet(d.db, outletOf(String(p.route ?? routeOf(String(p.target)))), text, { lane: "outlet:improve", idem: `proposal:${p.id}:${text.slice(0, 40)}` });
}

async function applyB(d: ProposalDeps, p: Row) {
  const { db } = d, id = Number(p.id), target = String(p.target);
  const t = checkTarget("B", target);
  if (!t.ok) { db.tx(() => { db.run("UPDATE proposals SET status = 'conflict', decide_note = ? WHERE id = ?", t.why, id); db.emit("proposal", id); }); return; }
  const content = text(p.new_ref);
  const sha = await writeTunable(d, target, content, String(p.old_version), `improve: ${target} (proposal #${id}, approval #${p.approval_id ?? "-"})`);
  db.tx(() => {
    if (sha === false) db.run("UPDATE proposals SET status = 'conflict' WHERE id = ? AND status = 'approved'", id);
    else {
      const at = now();
      db.run("UPDATE proposals SET status = 'live', applied_at = ?, applied_sha = ?, review_due = ? WHERE id = ? AND status = 'approved'", at, sha, at + REVIEW_AFTER, id);
    }
    db.emit("proposal", id);
  });
  notice(d, p, sha === false ? `⚠️ 提案 #${id}：${target} 在等批的时候被改过了，没套上去（不覆盖）。` : `✅ 提案 #${id} 生效了：${target}。两周后回看。`);
  log("improve", "B applied", { id, target, ok: sha !== false });
}

const D_LEVEL_RULES = [
  "不碰：权限、审批和闸门、预算和额度、auto 规则、密钥和凭证、设备配对、配置和它的放宽检查、改进机制本身（hub/src/improve/）、部署和 CI。",
  "要碰到这些才改得了，就停下来说明，不要开 PR。",
].join("\n");

/** C: start the task once; then follow its PR. */
function followC(d: ProposalDeps, p: Row) {
  const { db } = d, id = Number(p.id);
  if (!p.task_id) {
    const t = checkTarget("C", p.target, `${p.problem ?? ""}\n${p.hypothesis ?? ""}\n${p.change ?? ""}`);
    // a revert (rollback_of) names the same area and is checked the same way
    if (!t.ok) { db.tx(() => { db.run("UPDATE proposals SET status = 'conflict', decide_note = ? WHERE id = ?", t.why, id); db.emit("proposal", id); }); return; }
    if (!d.startTask) return;
    const of = p.rollback_of != null ? db.one<Row>("SELECT * FROM proposals WHERE id = ?", Number(p.rollback_of)) : undefined;
    const goal = of
      ? `回滚 SStudioBot 的一次改动：撤掉提交 ${of.applied_sha ?? "?"}（${of.pr_url ?? "提案 #" + of.id}）。开一个 revert 的 PR，跑 CI，不要合并。`
      : `按这条改进提案改 SStudioBot 的代码，开 PR，跑 CI 和相关冒烟测试，不要合并（我来合）。\n范围：${p.target}\n问题：${p.problem ?? ""}\n${p.hypothesis ? `想法：${p.hypothesis}\n` : ""}改动：${p.change ?? ""}`;
    try {
      const task = d.startTask({ goal, context: `${D_LEVEL_RULES}\n提案 #${id}，证据 ${parse<string[]>(p.evidence_json, []).join("、")}。`, ...(d.repo?.() ? { repo: d.repo!()! } : {}) });
      db.tx(() => { db.run("UPDATE proposals SET task_id = ? WHERE id = ?", String(task.id), id); db.emit("proposal", id); });
      notice(d, p, `🛠 提案 #${id} 交给了任务 ${task.id}（${task.node ?? "默认节点"}），PR 开了再说。`);
    } catch (e) { log("improve", "C task not started", { id, err: String((e as Error)?.message ?? e) }); }
    return;
  }
  const pr = db.one<Row>("SELECT * FROM task_prs WHERE task_id = ? ORDER BY id DESC LIMIT 1", String(p.task_id));
  const task = db.one<Row>("SELECT status FROM tasks WHERE id = ?", String(p.task_id));
  if (!pr) {
    const taskStatus = task ? String(task.status) : null;
    if (!task || ["done", "failed", "cancelled", "interrupted"].includes(taskStatus!)) {
      const reason = !task
        ? "关联任务不存在，未开出 PR"
        : taskStatus === "interrupted"
          ? "任务中断了，没开出 PR"
          : "任务结束了，没开出 PR";
      db.tx(() => {
        db.run("UPDATE proposals SET status = 'expired', decide_note = COALESCE(decide_note, ?) WHERE id = ?", reason, id);
        if (p.rollback_of != null) {
          db.run("UPDATE proposals SET review_json = json_set(COALESCE(review_json, '{}'), '$.rollback_failed', ?) WHERE id = ?", now(), Number(p.rollback_of));
          db.emit("proposal", Number(p.rollback_of));
        }
        db.emit("proposal", id);
      });
      notice(d, p, !task
        ? `提案 #${id}：找不到关联任务 ${p.task_id}，未开出 PR ※。`
        : taskStatus === "interrupted"
          ? `提案 #${id}：任务 ${p.task_id} 中断了，没开出 PR ※。`
          : `提案 #${id}：任务 ${p.task_id} 结束了，没开出 PR ※。`);
    }
    return;
  }
  if (!p.pr_url) {
    db.tx(() => { db.run("UPDATE proposals SET pr_url = ? WHERE id = ?", String(pr.url), id); db.emit("proposal", id); });
    notice(d, p, `🔗 提案 #${id} 的 PR：${pr.url}（审批 #${p.approval_id ?? "-"}）`);
  }
  if (pr.state === "merged") {
    const at = Number(pr.closed_at ?? now());
    db.tx(() => {
      // a revert row just finishes the rollback; the original turns rolled_back
      if (p.rollback_of != null) {
        db.run("UPDATE proposals SET status = 'kept', applied_at = ?, applied_sha = ? WHERE id = ?", at, str(pr.head_sha), id);
        db.run("UPDATE proposals SET status = 'rolled_back' WHERE id = ? AND status IN ('live','kept')", Number(p.rollback_of));
        db.emit("proposal", Number(p.rollback_of));
        signal(db, "proposal_rolled_back", { value: { proposal: Number(p.rollback_of), target: p.target } });
      } else {
        db.run("UPDATE proposals SET status = 'live', applied_at = ?, applied_sha = ?, review_due = ? WHERE id = ?", at, str(pr.head_sha), at + REVIEW_AFTER, id);
      }
      db.emit("proposal", id);
    });
    notice(d, p, p.rollback_of != null ? `↩️ 回滚合进去了：提案 #${p.rollback_of}。` : `✅ 提案 #${id} 的 PR 合了，两周后回看。`);
  } else if (pr.state === "closed") {
    db.tx(() => {
      db.run("UPDATE proposals SET status = 'rejected', decide_note = COALESCE(decide_note, 'PR 没合就关了') WHERE id = ?", id);
      if (p.rollback_of != null) {
        db.run("UPDATE proposals SET review_json = json_set(COALESCE(review_json, '{}'), '$.rollback_failed', ?) WHERE id = ?", now(), Number(p.rollback_of));
        db.emit("proposal", Number(p.rollback_of));
      }
      db.emit("proposal", id);
    });
  }
}

/** Carry out an approved rollback of a live proposal. */
async function rollback(d: ProposalDeps, p: Row) {
  const { db } = d, id = Number(p.id), target = String(p.target);
  // the request is done either way; a failed one is marked so the tick stops retrying it until I ask again
  const clear = (failed = false) => {
    db.run("UPDATE proposals SET review_json = json_remove(COALESCE(review_json, '{}'), '$.rollback_by') WHERE id = ?", id);
    if (failed) db.run("UPDATE proposals SET review_json = json_set(review_json, '$.rollback_failed', ?) WHERE id = ?", now(), id);
  };
  if (p.tier === "B") {
    const sha = await writeTunable(d, target, text(p.old_ref), String(p.new_version), `improve: roll back ${target} (proposal #${id})`);
    db.tx(() => {
      if (sha === false) clear(true);
      else {
        db.run("UPDATE proposals SET status = 'rolled_back' WHERE id = ? AND status IN ('live','kept')", id);
        clear();
        signal(db, "proposal_rolled_back", { approval_id: p.rollback_approval_id == null ? undefined : Number(p.rollback_approval_id), value: { proposal: id, target } });
      }
      db.emit("proposal", id);
    });
    notice(d, p, sha === false ? `⚠️ 提案 #${id}：${target} 之后又改过，没法一键回滚，在配置里手动改。` : `↩️ 回滚了提案 #${id}：${target}。`);
    return;
  }
  // C: a revert proposal row goes the same way as any C change (task → PR → I merge)
  db.tx(() => {
    if (db.one("SELECT 1 FROM proposals WHERE rollback_of = ? AND status IN ('approved','live','kept')", id)) { clear(); return; }
    const rid = Number(db.run(
      `INSERT INTO proposals(ts, run_id, tier, target, route, problem, change, evidence_json, status, rollback_of, approval_id)
       VALUES (?, ?, 'C', ?, ?, ?, ?, '[]', 'approved', ?, ?)`,
      now(), str(p.run_id), target, str(p.route), `回滚提案 #${id}`, `撤掉 ${p.applied_sha ?? "那次提交"}`, id, str(p.rollback_approval_id),
    ).lastInsertRowid);
    clear();
    db.emit("proposal", rid);
    db.emit("proposal", id);
  });
  later();
}

// ── two weeks later (§进2.4, §进2.5) ────────────────────────────────────────────────────────────────────────────

function rowsFor(target: string, b: Metrics, a: Metrics): [string, number, number][] {
  if (target === "tuning/triage.md") return [["可能漏了", b.missed, a.missed], ["提醒我", b.triage.notify ?? 0, a.triage.notify ?? 0], ["起草", b.triage.draft ?? 0, a.triage.draft ?? 0], ["草稿被拒", b.rejected, a.rejected]];
  if (target === "tuning/draft.md") return [["原样批准", b.approved, a.approved], ["改了再批", b.revised, a.revised], ["拒绝", b.rejected, a.rejected], ["我自己回了", b.mine, a.mine], ["平均改稿轮数", +b.rounds.toFixed(1), +a.rounds.toFixed(1)]];
  if (target.startsWith("skills/")) return [["复盘聊了", b.reviews.chatted ?? 0, a.reviews.chatted ?? 0], ["复盘没聊", b.reviews.unchatted ?? 0, a.reviews.unchatted ?? 0], ["出错的 run", b.failedRuns, a.failedRuns]];
  return [["出错的 run", b.failedRuns, a.failedRuns], ["任务失败", b.tasksFailed, a.tasksFailed], ["任务完成", b.tasksDone, a.tasksDone], ["花费（美元）", +b.total.toFixed(2), +a.total.toFixed(2)]];
}

/** Live changes past review_due get a rollback card with the numbers before and after. Returns how many. */
export function review(db: Db, at = now()): number {
  let n = 0;
  for (const p of db.all<Row>("SELECT * FROM proposals WHERE status = 'live' AND rollback_of IS NULL AND review_due <= ? AND rollback_approval_id IS NULL", at)) {
    const applied = Number(p.applied_at ?? p.ts), span = Math.min(REVIEW_AFTER, at - applied);
    const rows = rowsFor(String(p.target), metricsWindow(db, applied - span, applied), metricsWindow(db, applied, applied + span));
    const rev = { span_days: Math.round(span / DAY), rows, sha: p.applied_sha ?? null };
    db.tx(() => {
      db.run("UPDATE proposals SET review_json = ? WHERE id = ?", JSON.stringify(rev), Number(p.id));
      const aid = submitApproval(db, {
        kind: "rollback", title: `两周回看 · ${p.target}`, requester: "自我改进", run_id: (p.run_id as string | null) ?? undefined,
        outlet: outletOf(String(p.route ?? routeOf(String(p.target)))), context: { proposal_id: Number(p.id) },
        draft: [
          `${localStamp(applied).slice(5, 10)} 上线的调整（${p.tier === "C" ? "代码" : "规则"} · ${p.target}${p.applied_sha ? ` @ ${String(p.applied_sha).slice(0, 8)}` : ""}）：${p.change}`,
          `**前后各 ${rev.span_days} 天**\n${rows.map(([k, b, a]) => `- ${k}：${b} → ${a}`).join("\n")}`,
          "数少的时候波动大，以我的感觉为准。点「回滚」恢复成改之前；点「不回滚」或不理就留着。",
        ].join("\n\n"),
      });
      db.run("UPDATE proposals SET rollback_approval_id = ? WHERE id = ?", aid, Number(p.id));
      db.emit("proposal", Number(p.id));
    });
    n++;
  }
  return n;
}
