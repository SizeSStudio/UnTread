// S3 「全部重试」: the client posts the batch's ids to retry-stuck and nothing else; it is a confirmed write the
// button can watch, and it never goes through decide (no approval happens here).
import assert from "node:assert/strict";
import { test } from "node:test";
import type { Req, Res } from "../../../protocol/frames.ts";
import { makeActions, RETRY_STUCK_TARGET } from "../src/conn/actions.ts";
import { routeOf, Writes, type WriteConn } from "../src/conn/writes.ts";
import { Store } from "../src/store/store.ts";

type Sent = { method: Req["method"]; path: string; body?: unknown; resolve: (r: Res) => void };
class FakeConn implements WriteConn {
  live = true; sent: Sent[] = [];
  request(method: Req["method"], path: string, opts?: { body?: unknown }): Promise<Res> {
    return new Promise<Res>((resolve) => this.sent.push({ method, path, body: opts?.body, resolve }));
  }
  subscribe(): () => void { return () => {}; }
}

test("retryStuck posts only the batch ids (at most 200) to retry-stuck, as a confirmed write", async () => {
  assert.equal(routeOf("POST", "/api/v1/approvals/retry-stuck")?.kind, "confirmed");
  const store = new Store();
  const conn = new FakeConn();
  let n = 0;
  const writes = new Writes({ conn, store, newId: () => `op_retry_00000${++n}` });
  const a = makeActions(writes, store, () => "dev_self");

  const ids = Array.from({ length: 205 }, (_, i) => String(i + 1));
  const p = a.retryStuck(ids);
  assert.equal(conn.sent.length, 1);
  assert.equal(conn.sent[0]!.method, "POST");
  assert.equal(conn.sent[0]!.path, "/api/v1/approvals/retry-stuck");
  assert.deepEqual(Object.keys(conn.sent[0]!.body as object), ["ids"]);
  assert.equal((conn.sent[0]!.body as { ids: string[] }).ids.length, 200);
  assert.equal(writes.busy(RETRY_STUCK_TARGET)?.state, "sent");

  const summary = { sent: 1, in_flight: 2, stuck: 0, retryable: 0, reasons: [], items: [] };
  conn.sent[0]!.resolve({ t: "res", id: 1, status: 200, body: { retried: ["2", "3"], skipped: [], summary } } as Res);
  const r = await p;
  assert.ok(r.ok);
  assert.deepEqual((r.body as { retried: string[] }).retried, ["2", "3"]);
});
