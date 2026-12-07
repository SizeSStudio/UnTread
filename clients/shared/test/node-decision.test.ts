// #295: the web card's plain 批准 / 拒绝 on a node card (看一眼 · 节点授权) must send `answer` + one of the card's
// own options; a bare `approve` was refused by the hub and the worker waited forever.
import { test } from "node:test";
import assert from "node:assert/strict";
import { cardOptionsOf, nodeDecision, optionRejects } from "../src/chat/permission.ts";

const TASK = [
  { id: "allow_once", label: "允许本次", kind: "allow_once" },
  { id: "allow_task", label: "本任务允许同类", kind: "allow_task" },
  { id: "reject_once", label: "拒绝", kind: "reject_once" },
];
const ACP = [
  { id: "x-always", label: "总是允许", kind: "allow_always" },
  { id: "x-once", label: "允许一次", kind: "allow_once" },
  { id: "x-never", label: "总是拒绝", kind: "reject_always" },
  { id: "x-no", label: "拒绝", kind: "reject_once" },
];

test("approve picks the one-time allow, never the task-wide or always rule", () => {
  assert.deepEqual(nodeDecision(TASK, "approve"), { action: "answer", option_id: "allow_once" });
  assert.deepEqual(nodeDecision(ACP, "approve"), { action: "answer", option_id: "x-once" });
});

test("reject picks the one-time reject", () => {
  assert.deepEqual(nodeDecision(TASK, "reject"), { action: "answer", option_id: "reject_once" });
  assert.deepEqual(nodeDecision(ACP, "reject"), { action: "answer", option_id: "x-no" }, "not the always rule");
});

test("options without kind: reject / deny by id reject, the rest approve; only an always rule left is still used", () => {
  assert.deepEqual(nodeDecision([{ id: "ok", label: "好" }, { id: "deny", label: "不" }], "approve"), { action: "answer", option_id: "ok" });
  assert.deepEqual(nodeDecision([{ id: "ok", label: "好" }, { id: "deny", label: "不" }], "reject"), { action: "answer", option_id: "deny" });
  assert.deepEqual(nodeDecision([{ id: "a", label: "总是", kind: "allow_always" }], "approve"), { action: "answer", option_id: "a" });
});

test("no option that way or malformed options: null, the caller sends the bare action", () => {
  assert.equal(nodeDecision([{ id: "ok", label: "好" }], "reject"), null);
  assert.equal(nodeDecision([], "approve"), null);
  assert.equal(nodeDecision(null, "approve"), null);
  assert.equal(nodeDecision("allow_once", "approve"), null);
  assert.deepEqual(cardOptionsOf([null, 3, { label: "无 id" }, { id: "k", kind: 5 }]), [{ id: "k", label: "k", kind: null }]);
  assert.equal(optionRejects({ id: "r", label: "", kind: "deny_once" }), true);
});
