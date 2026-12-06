// Regression tests for BUG-15 (Issue #179):
// Tier-C rollback child proposals ending in 'rejected' (closed unmerged PR) or 'expired' (task ended without PR)
// must stamp $.rollback_failed on the parent proposal so subsequent tick() calls never spawn infinite rollback tasks.
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ambientHome } from "./helpers.ts";
import { ensureConfigRepo } from "../src/config/seed.ts";
import { loadAll } from "../src/config/load.ts";
import { ensureRepo } from "../src/memory/repo.ts";
import { setAdminSink } from "../src/notify.ts";
import { decideHeldOrRollback, initProposals, tick } from "../src/improve/proposals.ts";
import type { Db, Row } from "../src/db/db.ts";

const T0 = Date.parse("2026-10-01T10:00:00+08:00");

async function setup(tag: string) {
  const { h, db } = await ambientHome(tag);
  await ensureConfigRepo(h.config);
  loadAll();
  await ensureRepo(h.agentHome);
  setAdminSink(() => {});

  let clock = T0;
  let taskSeq = 0;
  const startedTasks: Array<{ id: string; goal: string }> = [];
  const startTask = ({ goal }: { goal: string }) => {
    const id = `t_revert_${++taskSeq}`;
    db.run(
      "INSERT INTO tasks(id, goal, node, status, ts) VALUES (?, ?, 'local', 'running', ?)",
      id,
      goal,
      clock,
    );
    startedTasks.push({ id, goal });
    return { id, node: "local" } as Row;
  };

  initProposals({ db, blobs: h.blobs, agentHome: h.agentHome, startTask, now: () => clock });
  return {
    db,
    startedTasks,
    at: (t: number) => { clock = t; },
    done() {
      initProposals(undefined);
      db.close();
    },
  };
}

function seedLiveTierCWithApprovedRollback(db: Db, target: string): number {
  const rbApprovalId = Number(
    db.run(
      "INSERT INTO approvals(kind, title, status, decided_by, decided_at, ts) VALUES ('rollback', '两周回看', 'approved', 'device:cli', ?, ?)",
      T0,
      T0,
    ).lastInsertRowid,
  );
  return Number(
    db.run(
      `INSERT INTO proposals(ts, run_id, tier, target, route, problem, change, evidence_json, status, applied_at, applied_sha, review_json, rollback_approval_id)
       VALUES (?, 'r_seed_c', 'C', ?, 'admin', '超时偏短', '调长超时', '["e1"]', 'live', ?, 'deadbeef1234', '{"span_days":14}', ?)`,
      T0,
      target,
      T0 - 14 * 86400_000,
      rbApprovalId,
    ).lastInsertRowid,
  );
}

test("BUG-15: closed unmerged rollback PR marks parent $.rollback_failed and terminates infinite revert loop", async () => {
  const s = await setup("bug15-rejected");
  try {
    const parentId = seedLiveTierCWithApprovedRollback(s.db, "hub/src/tools/web.ts");

    // Tick 1: spawns rollback child proposal R1; Tick 2: starts task for R1
    await tick();
    await tick();
    assert.equal(s.startedTasks.length, 1);

    const children1 = s.db.all<Row>("SELECT * FROM proposals WHERE rollback_of = ? ORDER BY id", parentId);
    assert.equal(children1.length, 1);
    const childId = Number(children1[0]!.id);
    const taskId = String(children1[0]!.task_id);
    const seqBefore = Number(s.db.one<{ m: number | null }>("SELECT MAX(seq) AS m FROM change_log")?.m ?? 0);

    // Simulate revert PR closed without merging
    s.db.run(
      "INSERT INTO task_prs(task_id, node, url, state, head_sha, opened_at, closed_at) VALUES (?, 'local', 'https://example.invalid/pr/99', 'closed', 'abc123', ?, ?)",
      taskId,
      T0 + 1000,
      T0 + 2000,
    );

    s.at(T0 + 3000);
    await tick();

    const childAfter = s.db.one<Row>("SELECT status FROM proposals WHERE id = ?", childId)!;
    assert.equal(childAfter.status, "rejected");

    const parentAfter = s.db.one<Row>("SELECT status, review_json FROM proposals WHERE id = ?", parentId)!;
    assert.equal(parentAfter.status, "live");
    const rev = JSON.parse(String(parentAfter.review_json ?? "{}")) as Record<string, unknown>;
    assert.equal(rev.rollback_failed, T0 + 3000, "parent review_json must record rollback_failed");
    const emittedParent = s.db.one(
      "SELECT 1 FROM change_log WHERE seq > ? AND entity = 'proposal' AND ref = ?",
      seqBefore,
      String(parentId),
    );
    assert.ok(emittedParent, "parent proposal change_log event must be emitted");

    // Repeated ticks must NOT spawn another rollback child or task
    await tick();
    await tick();
    await tick();
    assert.equal(s.db.all("SELECT * FROM proposals WHERE rollback_of = ?", parentId).length, 1);
    assert.equal(s.startedTasks.length, 1);

    // Manual owner retry via decideHeldOrRollback clears rollback_failed and allows one explicit new attempt
    const retry = decideHeldOrRollback(s.db, parentId, "rollback", "再试一次", "device:cli");
    assert.equal(retry.ok, true);
    await tick();
    await tick();
    assert.equal(s.db.all("SELECT * FROM proposals WHERE rollback_of = ?", parentId).length, 2);
    assert.equal(s.startedTasks.length, 2);
  } finally {
    s.done();
  }
});

test("BUG-15: rollback task finishing without opening a PR ('expired') marks parent $.rollback_failed and stops loop", async () => {
  const s = await setup("bug15-expired");
  try {
    const parentId = seedLiveTierCWithApprovedRollback(s.db, "node/src/adapters/quota.ts");

    await tick();
    await tick();
    assert.equal(s.startedTasks.length, 1);

    const child = s.db.one<Row>("SELECT * FROM proposals WHERE rollback_of = ?", parentId)!;
    const childId = Number(child.id);
    const taskId = String(child.task_id);

    // Task fails without opening any PR
    s.db.run("UPDATE tasks SET status = 'failed' WHERE id = ?", taskId);

    s.at(T0 + 5000);
    await tick();

    assert.equal(s.db.one<Row>("SELECT status FROM proposals WHERE id = ?", childId)!.status, "expired");
    const parentRev = JSON.parse(
      String(s.db.one<Row>("SELECT review_json FROM proposals WHERE id = ?", parentId)!.review_json ?? "{}"),
    ) as Record<string, unknown>;
    assert.equal(parentRev.rollback_failed, T0 + 5000);

    // Repeated ticks must NOT spawn additional rollback children or tasks
    await tick();
    await tick();
    await tick();
    assert.equal(s.db.all("SELECT * FROM proposals WHERE rollback_of = ?", parentId).length, 1);
    assert.equal(s.startedTasks.length, 1);
  } finally {
    s.done();
  }
});

test("followC() handles interrupted and missing tasks so Tier-C and rollback child proposals never hang in approved", async () => {
  const s = await setup("improve-followc-interrupted-missing");
  try {
    // 1) Rollback child whose task becomes 'interrupted' without opening a PR
    const parent1 = seedLiveTierCWithApprovedRollback(s.db, "hub/src/tools/web.ts");
    await tick();
    await tick();
    const child1 = s.db.one<Row>("SELECT * FROM proposals WHERE rollback_of = ?", parent1)!;
    s.db.run("UPDATE tasks SET status = 'interrupted' WHERE id = ?", String(child1.task_id));

    s.at(T0 + 6000);
    await tick();
    const child1After = s.db.one<Row>("SELECT status, decide_note FROM proposals WHERE id = ?", Number(child1.id))!;
    assert.equal(child1After.status, "expired");
    assert.match(String(child1After.decide_note), /中断/);
    const parent1Rev = JSON.parse(
      String(s.db.one<Row>("SELECT review_json FROM proposals WHERE id = ?", parent1)!.review_json ?? "{}"),
    ) as Record<string, unknown>;
    assert.equal(parent1Rev.rollback_failed, T0 + 6000);

    // 2) Rollback child whose task row is missing from `tasks` table
    const parent2 = seedLiveTierCWithApprovedRollback(s.db, "node/src/adapters/quota.ts");
    await tick();
    await tick();
    const child2 = s.db.one<Row>("SELECT * FROM proposals WHERE rollback_of = ?", parent2)!;
    s.db.run("DELETE FROM tasks WHERE id = ?", String(child2.task_id));

    s.at(T0 + 7000);
    await tick();
    const child2After = s.db.one<Row>("SELECT status, decide_note FROM proposals WHERE id = ?", Number(child2.id))!;
    assert.equal(child2After.status, "expired");
    assert.match(String(child2After.decide_note), /不存在/);
    const parent2Rev = JSON.parse(
      String(s.db.one<Row>("SELECT review_json FROM proposals WHERE id = ?", parent2)!.review_json ?? "{}"),
    ) as Record<string, unknown>;
    assert.equal(parent2Rev.rollback_failed, T0 + 7000);

    // 3) Regular Tier-C proposal whose task is interrupted also exits 'approved' cleanly
    const regId = Number(
      s.db.run(
        `INSERT INTO proposals(ts, run_id, tier, target, route, problem, change, evidence_json, status, task_id)
         VALUES (?, 'r_reg_c', 'C', 'hub/src/tools/web.ts', 'admin', '问题', '改动', '["e1"]', 'approved', 't_reg_int')`,
        T0,
      ).lastInsertRowid,
    );
    s.db.run("INSERT INTO tasks(id, goal, node, status, ts) VALUES ('t_reg_int', 'g', 'local', 'interrupted', ?)", T0);
    await tick();
    assert.equal(s.db.one<Row>("SELECT status FROM proposals WHERE id = ?", regId)!.status, "expired");
  } finally {
    s.done();
  }
});

test("proposals.tick() re-runs when a wakeup arrives mid-tick instead of losing newly approved work", async () => {
  const { h, db } = await ambientHome("improve-tick-again");
  await ensureConfigRepo(h.config);
  loadAll();
  await ensureRepo(h.agentHome);
  setAdminSink(() => {});
  const { repoQueue } = await import("../src/memory/repo.ts");
  const { putBlob } = await import("../src/blobs.ts");
  const { tunedRaw, versionOf } = await import("../src/memory/tuning.ts");

  let taskSeq = 0;
  const started: string[] = [];
  initProposals({
    db,
    blobs: h.blobs,
    agentHome: h.agentHome,
    now: () => T0,
    startTask: ({ goal }) => {
      const id = `t_again_${++taskSeq}`;
      db.run("INSERT INTO tasks(id, goal, node, status, ts) VALUES (?, ?, 'local', 'running', ?)", id, goal, T0);
      started.push(id);
      return { id, node: "local" } as Row;
    },
  });

  try {
    // Seed an approved Tier-B proposal so tick() awaits repoQueue(h.agentHome).write(...)
    const oldRaw = tunedRaw("tuning/triage.md");
    const newRaw = `${oldRaw}\n# tick-again test line\n`;
    const bId = Number(
      db.run(
        `INSERT INTO proposals(ts, run_id, tier, target, route, problem, change, evidence_json, old_ref, new_ref, old_version, new_version, status)
         VALUES (?, 'r_b1', 'B', 'tuning/triage.md', 'admin', 'p', 'c', '["e1"]', ?, ?, ?, ?, 'approved')`,
        T0,
        putBlob(h.blobs, oldRaw),
        putBlob(h.blobs, newRaw),
        versionOf(oldRaw),
        versionOf(newRaw),
      ).lastInsertRowid,
    );

    // Hold repoQueue briefly so tick() is definitely suspended mid-pass when the second proposal arrives
    let releaseQueue!: () => void;
    let queueHeld!: () => void;
    const queueHeldP = new Promise<void>((r) => { queueHeld = r; });
    const queueHoldP = repoQueue(h.agentHome).write(async () => {
      queueHeld();
      await new Promise<void>((r) => { releaseQueue = r; });
      return false;
    }, () => null);
    await queueHeldP;

    const firstTick = tick();
    // While tick() is suspended awaiting applyB (after its Tier-B SELECT already ran),
    // insert a second approved Tier-B proposal and call tick()! Only a second pass via tickAgain will apply it.
    const oldDraft = tunedRaw("tuning/draft.md");
    const newDraft = `${oldDraft}\n# tick-again second tier-B line\n`;
    const bId2 = Number(
      db.run(
        `INSERT INTO proposals(ts, run_id, tier, target, route, problem, change, evidence_json, old_ref, new_ref, old_version, new_version, status)
         VALUES (?, 'r_b2', 'B', 'tuning/draft.md', 'admin', 'p2', 'c2', '["e2"]', ?, ?, ?, ?, 'approved')`,
        T0,
        putBlob(h.blobs, oldDraft),
        putBlob(h.blobs, newDraft),
        versionOf(oldDraft),
        versionOf(newDraft),
      ).lastInsertRowid,
    );
    const secondTick = tick();

    releaseQueue();
    await queueHoldP;
    await Promise.all([firstTick, secondTick]);

    assert.equal(db.one<Row>("SELECT status FROM proposals WHERE id = ?", bId)!.status, "live");
    assert.equal(
      db.one<Row>("SELECT status FROM proposals WHERE id = ?", bId2)!.status,
      "live",
      "mid-tick wakeup must re-run tick() and apply the second Tier-B proposal",
    );
    assert.equal(started.length, 0);
  } finally {
    initProposals(undefined);
    db.close();
  }
});

