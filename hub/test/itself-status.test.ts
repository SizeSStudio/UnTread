// 它自己's read-mostly routes (itself-status.ts): every answer parses with its protocol schema, the numbers add up,
// nothing secret leaves, memory rollback undoes a commit. Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { z } from "zod";
import * as P from "../../protocol/api/itself.ts";
import type { Req } from "../../protocol/frames.ts";
import { itselfStatusRoutes, type StatusDeps } from "../src/api/itself-status.ts";
import type { Out } from "../src/api/ops.ts";
import { metricsWindow } from "../src/improve/metrics.ts";
import { ensureRepo, git } from "../src/memory/repo.ts";
import { refreshKnown } from "../src/tools/redact.ts";
import { ambientHome } from "./helpers.ts";

const NOW = Date.parse("2026-11-25T12:00:00+08:00");
const H = 3600_000, DAY = 24 * H;
const FAKE_KEY = "fake-llm-key-value-7Qx2Lm9Pz";
const caller = { device_id: "dev_test01", role: "owner" } as never;

const MODELS = `endpoints:
  ep1: { base_url: "https://llm.example.com/v1?token=zzz-not-shown", auth: bearer, key_ref: FAKE_LLM_KEY }
  ep2: { base_url: "https://other.example.com", auth: x-api-key, key_ref: FAKE_UNSET_KEY }
tiers:
  chat: { endpoint: ep1, model: model-a, price: { in: 1, out: 2 } }
  work: { endpoint: ep1, model: model-b }
  light: { endpoint: ep2, model: model-c }
budgets: { daily_cost: 5 }
`;
const SOURCES = `sources:
  - { id: rss-a, kind: fetch, url: "https://feed.example.com/a", every: 1h, env: [FAKE_FEED_TOKEN, FAKE_LLM_KEY] }
  - { id: off-b, kind: fetch, url: "https://feed.example.com/b", enabled: false }
`;
const JOBS = `brief:
  every: day
  at: "08:00"
  do: brief
weekly:
  every: week
  weekday: 1
  at: "09:00"
  do: review
  enabled: false
dream:
  every: day
  at: "03:00"
  do: dream
  max_delete: 0.2
  max_add: 40
`;
const GATE = "sensitive_words: [工资]\nproactive_daily_cap: 3\n";
const GROUPS = "reviewed: true\ngroups:\n  oc_fake_two: { name: 群二, activation: when_mentioned }\n  oc_fake_only: { name: 只在配置里 }\n";

async function setup(extra: Partial<StatusDeps> = {}) {
  const { h, db } = await ambientHome("itself", {
    "models.yaml": MODELS, "sources.yaml": SOURCES, "jobs.yaml": JOBS, "gate.yaml": GATE, "groups.yaml": GROUPS,
  }, `FAKE_LLM_KEY=${FAKE_KEY}\n`);
  refreshKnown();   // as boot does after loadSecrets
  const kicked: string[] = [];
  const routes = itselfStatusRoutes({
    db, blobs: h.blobs, now: () => NOW,
    runSource: (id) => { kicked.push(`source:${id}`); return true; },
    runJob: (n) => { kicked.push(`job:${n}`); return true; },
    channelHealth: () => [{ name: "feishu", ok: true, detail: null, at: NOW - 60_000 }],
    ...extra,
  });
  let n = 0;
  const call = async (method: Req["method"], path: string, o: { query?: Record<string, string>; body?: unknown; op?: string } = {}): Promise<Out> => {
    for (const r of routes) {
      if (r.method !== method) continue;
      const m = new RegExp(`^${r.path}$`).exec(path);
      if (m) return r.fn({ t: "req", id: ++n, method, path, query: o.query, body: o.body as never, client_op_id: o.op }, caller, m);
    }
    throw new Error(`no route ${method} ${path}`);
  };
  return { h, db, call, kicked };
}

/** status 200 and the body parses with the schema */
function okAs<S extends z.ZodType>(s: S, r: Out): z.infer<S> {
  assert.equal(r.status, 200, JSON.stringify(r.body));
  const p = s.safeParse(r.body);
  assert.ok(p.success, p.success ? "" : JSON.stringify(p.error.issues.slice(0, 3)));
  return p.data;
}
const settle = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r)); };

function seed(db: Awaited<ReturnType<typeof setup>>["db"]) {
  const u = (ts: number, o: Record<string, string | number | null>) => Number(db.run(
    `INSERT INTO usage(ts, source, device_id, run_id, tier, model, requester_id, input_tokens, output_tokens, cache_read, cache_write, cost, status, ms)
     VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)`, ts, o.source ?? "proxy", o.device ?? null, o.run ?? null, o.tier ?? null, o.model ?? null, o.who ?? null,
    o.in ?? 0, o.out ?? 0, o.cr ?? 0, o.cw ?? 0, o.cost === undefined ? null : o.cost, o.status ?? null, o.ms ?? null).lastInsertRowid);
  const u1 = u(NOW - H, { run: "r_one", tier: "chat", model: "model-a", who: "dev_test01", in: 100, out: 20, cr: 50, cw: 5, cost: 0.5, status: 200, ms: 900 });
  u(NOW - 2 * H, { source: "node", device: "node_fake1", run: "tr_t1_1_1", tier: "work", model: "agent-x", in: 10, out: 5 });   // unpriced
  u(NOW - 3 * DAY, { run: "r_one_2", tier: "expert", model: "model-e", who: "improve", in: 7, out: 3, cost: 1 });
  u(NOW - 40 * DAY, { tier: "chat", cost: 9 });   // outside every window
  db.run("INSERT INTO requests(ts, run_id, usage_id, tier, model, bytes, body_ref) VALUES (?,?,?,?,?,?,?)", NOW - H, "r_one", u1, "chat", "model-a", 120, "blob:aaa111");
  db.run("INSERT INTO requests(ts, run_id, usage_id, tier, model, bytes, body_ref) VALUES (?,?,?,?,?,?,?)", NOW - H + 5, "r_one", null, "chat", "model-a", 80, "blob:bbb222");
  db.run("INSERT INTO nodes(device_id, quota_json, status) VALUES (?,?,?)", "node_fake1", JSON.stringify({ claude: { left: 0.4, resets_at: NOW + DAY } }), "online");

  const run = (id: string, status: string, started: number, extra: Record<string, string> = {}) => db.run(
    "INSERT INTO runs(id, lane, role, tier, model, status, error, versions_json, started, ended) VALUES (?,?,?,?,?,?,?,?,?,?)",
    id, extra.lane ?? "console:main", "main", "chat", "model-a", status, extra.error ?? null, extra.versions ?? null, started, status === "running" ? null : started + 1000);
  run("r_one", "done", NOW - H, { versions: JSON.stringify({ model: "model-a", tuning: { "prompts/main.md": "3", "skills/review": "2" } }) });
  run("r_two", "running", NOW - 30 * 60_000, { lane: "console:t:fake" });
  run("r_three", "failed", NOW - 3 * DAY, { error: `upstream said ${FAKE_KEY}` });
  db.run("INSERT INTO run_items(lane, run_id, kind, status, ts, body_json) VALUES (?,?,?,?,?,?)", "console:main", "r_one", "assistant", "done", NOW - H, JSON.stringify({ text: "好的" }));

  db.run("INSERT INTO outbox(channel, target_json, payload, status, error, ts) VALUES (?,?,?,?,?,?)", "feishu",
    JSON.stringify({ surface: "feishu:group", chat_id: "oc_fake_one" }), "hi", "failed", `401 with ${FAKE_KEY}`, NOW - H);
  db.run("INSERT INTO outbox(channel, target_json, payload, status, ts) VALUES (?,?,?,?,?)", "feishu", JSON.stringify({ surface: "feishu:dm" }), "x", "sent", NOW - H);
  db.run("INSERT INTO approvals(kind, status, ts) VALUES ('send', 'pending', ?)", NOW - H);
  db.run("INSERT INTO approvals(kind, status, ts, decided_at, draft_version) VALUES ('send', 'approved', ?, ?, 3)", NOW - 2 * H, NOW - H);
  db.run("INSERT INTO tasks(id, goal, status, ts) VALUES ('t1', '虚构任务', 'waiting_node', ?)", NOW - H);
  db.run("INSERT INTO push_queue(cat, ref, quota, state, enq_at, sent_at) VALUES ('suggestion', 'x:1', 1, 'sent', ?, ?)", NOW - 2 * H, NOW - H);
  db.run("INSERT INTO signals(ts, kind, src) VALUES (?, 'draft_approved', 'owner')", NOW - H);
  db.run("INSERT INTO signals(ts, kind, src) VALUES (?, 'draft_rejected', 'owner')", NOW - 8 * DAY);
  db.run("INSERT INTO reviews(kind, period, status, ts) VALUES ('day', '2026-11-24', 'chatted', ?)", NOW - DAY);

  db.kvSet("sentinel.last", String(NOW - 60_000));
  db.kvSet("sentinel.findings", JSON.stringify([{ key: "disk", text: `磁盘快满了 ${FAKE_KEY}`, since: NOW - 2 * H }]));
  db.kvSet("source.rss-a.last", JSON.stringify({ at: NOW - 10 * 60_000, ok: false, n: 0, err: "timeout", ms: 30000 }));
  db.kvSet("job.brief.last", JSON.stringify({ at: NOW - 4 * H, due: NOW - 4 * H, outcome: "failed", err: `x ${FAKE_KEY}` }));
  db.kvSet("job.dream.last", JSON.stringify({ at: NOW - 9 * H, due: NOW - 9 * H, outcome: "skipped_by_check" }));
  db.run("INSERT INTO timers(kind, due_at, job, status, created_by) VALUES ('schedule', ?, 'brief', 'pending', 'jobs.yaml')", NOW + 20 * H);
  db.run("INSERT INTO timers(kind, due_at, job, status, created_by) VALUES ('schedule', ?, 'weekly', 'pending', 'jobs.yaml')", NOW + 2 * DAY);

  db.run("INSERT INTO chats(chat_id, channel, name, external, muted, chat_mode) VALUES ('oc_fake_one', 'feishu', '项目群', 0, 0, 'group')");
  db.run("INSERT INTO chats(chat_id, channel, name, external, muted, chat_mode) VALUES ('oc_fake_two', 'feishu', '群二', 0, 0, 'group')");
  db.run("INSERT INTO chats(chat_id, channel, name, external, muted, chat_mode) VALUES ('oc_fake_pay', 'feishu', '工资讨论', 0, 0, 'group')");
  db.run("INSERT INTO chats(chat_id, channel, name, external, muted, chat_mode) VALUES ('oc_fake_ext', 'feishu', '外部群', 1, 0, 'group')");
  db.run("INSERT INTO chats(chat_id, channel, name, external, muted, chat_mode) VALUES ('oc_fake_p2p', 'feishu', '单聊', 0, 0, 'p2p')");
  db.run("INSERT INTO messages(id, surface, chat_id, sender_kind, ts, text) VALUES ('m_fake1', 'feishu:group', 'oc_fake_one', 'other', ?, '在吗')", NOW - H);
}

test("usage: per day × tier, cache tokens, unpriced apart, today against the budget, node quotas", async () => {
  const { db, call } = await setup();
  seed(db);
  const r = okAs(P.UsageRes, await call("GET", "/api/v1/usage", { query: { days: "7" } }));
  const calls = r.days.reduce((s, d) => s + d.calls, 0);
  assert.equal(calls, 3, "the 40-day-old row is outside the window");
  assert.equal(r.by_source.node?.unpriced, 1);
  assert.equal(r.by_source.node?.cost, 0);
  assert.equal(r.by_model["model-a"]?.cache_read, 50);
  assert.equal(r.by_requester.improve?.cost, 1);
  assert.equal(r.by_device.node_fake1?.calls, 1);
  assert.deepEqual(r.today, { cost: 0.5, budget: 5 });
  assert.deepEqual((r.quotas as Record<string, unknown>).node_fake1, { claude: { left: 0.4, resets_at: NOW + DAY } });
  assert.equal((await call("GET", "/api/v1/usage", { query: { days: "lots" } })).status, 400);
});

test("runs: newest first, cursor pages, lane filter; one run with its items; request trace incl. sub-calls", async () => {
  const { db, call } = await setup();
  seed(db);
  const all = okAs(P.RunsRes, await call("GET", "/api/v1/runs"));
  assert.deepEqual(all.runs.map((x) => x.id), ["r_two", "r_one", "r_three"]);
  assert.equal(all.next_before, null);
  assert.ok(!JSON.stringify(all).includes(FAKE_KEY), "run errors are redacted");
  for (let i = 0; i < 105; i++) db.run("INSERT INTO runs(id, lane, status, started) VALUES (?, 'bulk', 'done', ?)", `r_bulk${String(i).padStart(3, "0")}`, NOW - 10 * DAY + i);
  const p1 = okAs(P.RunsRes, await call("GET", "/api/v1/runs", { query: { lane: "bulk" } }));
  assert.equal(p1.runs.length, 100);
  assert.ok(p1.next_before);
  const p2 = okAs(P.RunsRes, await call("GET", "/api/v1/runs", { query: { lane: "bulk", before: p1.next_before! } }));
  assert.equal(p2.runs.length, 5);
  assert.equal(new Set([...p1.runs, ...p2.runs].map((x) => x.id)).size, 105);
  assert.equal((await call("GET", "/api/v1/runs", { query: { before: "'; DROP TABLE runs" } })).status, 400);

  const one = okAs(P.RunRes, await call("GET", "/api/v1/runs/r_one"));
  assert.equal(one.run.id, "r_one");
  assert.equal(one.items.length, 1);
  assert.equal((await call("GET", "/api/v1/runs/r_nope")).status, 404);

  const tr = okAs(P.RunRequestsRes, await call("GET", "/api/v1/runs/r_one/requests"));
  assert.equal(tr.requests.length, 3, "own call + sub-call r_one_2 + the request with no usage row");
  const own = tr.requests.find((x) => x.body_ref === "blob:aaa111")!;
  assert.equal(own.cache_write, 5);
  assert.deepEqual(own.versions, { model: "model-a", "prompts/main.md": "3", "skills/review": "2" });
  assert.ok(tr.requests.some((x) => x.run_id === "r_one_2"));
  assert.ok(tr.requests.some((x) => x.body_ref === "blob:bbb222" && x.cost === null));
  // the _ in "r_one" must not act as a LIKE wildcard: r_oneX_1 isn't a sub-call of r_one
  db.run("INSERT INTO usage(ts, run_id, tier) VALUES (?, 'r_oneX_1', 'chat')", NOW);
  assert.equal(okAs(P.RunRequestsRes, await call("GET", "/api/v1/runs/r_one/requests")).requests.length, 3);
});

test("overview: today, running, health lines, undelivered and alerts redacted, memory", async () => {
  const { db, call } = await setup();
  seed(db);
  const o = okAs(P.OverviewRes, await call("GET", "/api/v1/overview"));
  assert.equal(o.today.cost, 0.5);
  assert.equal(o.today.calls, 2);
  assert.equal(o.today.budget, 5);
  assert.equal(o.today.approvals_pending, 1);
  assert.equal(o.today.proactive_cap, 3);
  assert.deepEqual(o.running, { runs: 1, tasks: 1 });
  const line = (n: string) => o.health.find((x) => x.name === n);
  assert.equal(line("feishu")?.ok, true);
  assert.equal(line("source:rss-a")?.ok, false);
  assert.equal(line("source:off-b"), undefined, "disabled sources aren't a health line");
  assert.equal(line("outbox")?.ok, false);
  assert.equal(line("sentinel")?.ok, true);
  assert.equal(o.undelivered.length, 1);
  assert.equal(o.undelivered[0]!.to, "feishu:group oc_fake_one");
  assert.equal(o.alerts[0]!.kind, "disk");
  assert.ok(!JSON.stringify(o).includes(FAKE_KEY));
  assert.equal(o.memory.last_commit, null, "no repo in agent-home yet");
});

test("sources: next poll, missing key names only, run now goes through client_ops", async () => {
  const { db, call, kicked } = await setup();
  seed(db);
  const s = okAs(P.SourcesRes, await call("GET", "/api/v1/sources"));
  const a = s.sources.find((x) => x.id === "rss-a")!;
  assert.deepEqual(a.missing, ["FAKE_FEED_TOKEN"]);
  assert.equal(a.last?.ok, false);
  assert.equal(a.next, NOW - 10 * 60_000 + H);
  assert.equal(s.sources.find((x) => x.id === "off-b")!.next, null);
  assert.ok(!JSON.stringify(s).includes(FAKE_KEY));

  assert.equal((await call("POST", "/api/v1/sources/rss-a/run")).status, 400, "a write needs client_op_id");
  const r = okAs(P.RunNowRes, await call("POST", "/api/v1/sources/rss-a/run", { op: "op_src_0001" }));
  assert.equal(r.queued, true);
  await settle();
  assert.deepEqual(kicked, ["source:rss-a"]);
  okAs(P.RunNowRes, await call("POST", "/api/v1/sources/rss-a/run", { op: "op_src_0001" }));
  await settle();
  assert.deepEqual(kicked, ["source:rss-a"], "a retry replays the answer and doesn't poll again");
  assert.equal((await call("POST", "/api/v1/sources/nope/run", { op: "op_src_0002" })).status, 404);
});

test("jobs: disabled listed, next from the timer, failing; run now; dream numbers", async () => {
  const { db, call, kicked } = await setup();
  seed(db);
  const j = okAs(P.JobsRes, await call("GET", "/api/v1/jobs"));
  const by = Object.fromEntries(j.jobs.map((x) => [x.name, x]));
  assert.deepEqual(Object.keys(by).sort(), ["brief", "dream", "weekly"]);
  assert.equal(by.brief!.next, NOW + 20 * H);
  assert.equal(by.brief!.failing, true);
  assert.match(by.brief!.last!.err!, /^x /, "why it failed reaches the page");
  assert.ok(!by.brief!.last!.err!.includes(FAKE_KEY), "redacted");
  assert.equal(by.brief!.when, "每天 08:00");
  assert.equal(by.weekly!.enabled, false);
  assert.equal(by.weekly!.next, null);
  assert.equal(by.weekly!.when, "每周一 09:00");
  assert.equal(by.dream!.failing, false, "skipped_by_check is nothing to do, not a failure");
  okAs(P.RunNowRes, await call("POST", "/api/v1/jobs/brief/run", { op: "op_job_0001" }));
  await settle();
  assert.deepEqual(kicked, ["job:brief"]);
  assert.equal((await call("POST", "/api/v1/jobs/nope/run", { op: "op_job_0002" })).status, 404);

  let d = okAs(P.DreamRes, await call("GET", "/api/v1/dream"));
  assert.deepEqual(d.limits, { max_delete: 0.2, max_add: 40, archive_days: d.limits.archive_days });
  assert.equal(d.last, null);
  const last = { at: NOW - 9 * H, commits: [{ sha: "abc1234", subject: "dream: tidy" }], added: 3, deleted: 1, archived: 2, notes: ["合并了两页"], sent: true };
  db.kvSet("dream.last", JSON.stringify(last));
  d = okAs(P.DreamRes, await call("GET", "/api/v1/dream"));
  assert.equal(d.last?.added, 3);
  db.kvSet("dream.last", "{\"at\":\"not a time\"}");
  assert.equal(okAs(P.DreamRes, await call("GET", "/api/v1/dream")).last, null);
});

test("health: weekly windows oldest first, the numbers from metricsWindow", async () => {
  const { db, call } = await setup();
  seed(db);
  const r = okAs(P.HealthRes, await call("GET", "/api/v1/health", { query: { weeks: "3" } }));
  assert.equal(r.weeks.length, 3);
  assert.ok(r.weeks[0]!.week < r.weeks[2]!.week);
  assert.equal(r.weeks[2]!.week, "2026-11-23", "weeks start on Monday");
  const cur = r.weeks[2]!.values;
  assert.equal(cur.approved, 1);
  assert.equal(cur.proactive, 1);
  assert.equal(cur.reviews_chatted, 1);
  assert.equal(cur.rounds, 2);
  // Sunday 11-22 and Tuesday 11-17 are last week
  assert.deepEqual([r.weeks[1]!.values.rejected, r.weeks[1]!.values.expert, r.weeks[1]!.values.failed_runs, cur.expert], [1, 1, 1, 0]);
  assert.ok(r.metrics.length > 0, "expected health metrics");
  assert.ok(r.metrics.every((m) => m.key in cur));
  const m = metricsWindow(db, NOW - DAY, NOW);
  assert.equal(m.total, 0.5);
  assert.equal(m.pushes, 1);
});

test("memory: log, pages, page (no escapes), search, commit diff, rollback", async () => {
  const { h, db, call } = await setup();
  const dir = h.agentHome;
  await ensureRepo(dir);
  writeFileSync(join(dir, "matters", "alpha.md"), "# 阿尔法\n\n第一版 hello alphabet\n");
  await git(dir, "add", "-A"); await git(dir, "commit", "-q", "-m", "matters: alpha (via console)");
  writeFileSync(join(dir, "matters", "alpha.md"), "# 阿尔法\n\n第二版 hello alphabet 改过\n");
  await git(dir, "add", "-A"); await git(dir, "commit", "-q", "-m", "matters: alpha again (via dream)");
  const second = (await git(dir, "rev-parse", "HEAD")).trim();

  const log = okAs(P.MemoryLogRes, await call("GET", "/api/v1/memory/log"));
  assert.equal(log.commits.length, 2);
  assert.equal(log.commits[0]!.by, "dream");
  assert.deepEqual(log.commits[0]!.files, ["matters/alpha.md"]);
  const older = okAs(P.MemoryLogRes, await call("GET", "/api/v1/memory/log", { query: { before: second } }));
  assert.equal(older.commits.length, 1);
  assert.equal((await call("GET", "/api/v1/memory/log", { query: { before: "HEAD; rm" } })).status, 400);

  const pages = okAs(P.MemoryPagesRes, await call("GET", "/api/v1/memory/pages"));
  assert.ok(pages.pages.some((p) => p.path === "matters/alpha.md"));
  const page = okAs(P.MemoryPageRes, await call("GET", "/api/v1/memory/page", { query: { path: "matters/alpha.md" } }));
  assert.match(page.text, /第二版/);
  assert.equal((await call("GET", "/api/v1/memory/page", { query: { path: "../config/models.yaml" } })).status, 400);
  assert.equal((await call("GET", "/api/v1/memory/page", { query: { path: "matters/none.md" } })).status, 404);
  mkdirSync(join(h.root, "outside"), { recursive: true });
  writeFileSync(join(h.root, "outside", "x.md"), "outside");
  symlinkSync(join(h.root, "outside", "x.md"), join(dir, "matters", "link.md"));
  assert.equal((await call("GET", "/api/v1/memory/page", { query: { path: "matters/link.md" } })).status, 400, "a symlink out of agent-home");

  const s1 = okAs(P.MemorySearchRes, await call("GET", "/api/v1/memory/search", { query: { q: "alphabet" } }));
  assert.equal(s1.hits[0]?.path, "matters/alpha.md");
  const s2 = okAs(P.MemorySearchRes, await call("GET", "/api/v1/memory/search", { query: { q: "改过" } }));
  assert.equal(s2.hits[0]?.path, "matters/alpha.md");
  assert.match(s2.hits[0]!.snippet, /改过/);

  const c = okAs(P.MemoryCommitRes, await call("GET", `/api/v1/memory/commits/${second.slice(0, 10)}`));
  assert.equal(c.sha, second);
  assert.match(c.diff ?? "", /\+第二版/);
  assert.equal((await call("GET", "/api/v1/memory/commits/deadbeef00")).status, 404);

  assert.equal((await call("POST", "/api/v1/memory/rollback", { body: { sha: second }, op: "op_mem_0001" })).status, 200);
  const rb = okAs(P.MemoryRollbackRes, await call("POST", "/api/v1/memory/rollback", { body: { sha: second }, op: "op_mem_0001" }));
  assert.equal(rb.reverted, second);
  const after = okAs(P.MemoryPageRes, await call("GET", "/api/v1/memory/page", { query: { path: "matters/alpha.md" } }));
  assert.match(after.text, /第一版/);
  assert.equal((await git(dir, "rev-list", "--count", "HEAD")).trim(), "3", "one revert commit; the retry didn't revert again");
  assert.equal((await call("POST", "/api/v1/memory/rollback", { body: { sha: "0123456789" }, op: "op_mem_0002" })).status, 404);

  const o = okAs(P.OverviewRes, await call("GET", "/api/v1/overview"));
  assert.equal(o.memory.last_commit?.sha, rb.sha);
  assert.ok(o.memory.pages >= 1);
  db.close();
});

test("models: tiers incl. unset expert, endpoints masked, key named and never shown", async () => {
  const { db, call } = await setup();
  seed(db);
  const r = await call("GET", "/api/v1/models");
  const m = okAs(P.ModelsRes, r);
  const text = JSON.stringify(r.body);
  assert.ok(!text.includes(FAKE_KEY), "no key value");
  assert.ok(!text.includes("zzz-not-shown"), "no base_url query");
  assert.deepEqual(m.tiers.map((t) => t.name), ["chat", "work", "light", "expert"]);
  assert.equal(m.tiers[0]!.today, 0.5);
  assert.equal(m.tiers[3]!.model, null);
  const ep1 = m.endpoints.find((e) => e.name === "ep1")!;
  assert.deepEqual([ep1.key_ref, ep1.key_set, ep1.base_url], ["FAKE_LLM_KEY", true, "https://llm.example.com"]);
  assert.equal(m.endpoints.find((e) => e.name === "ep2")!.key_set, false);
  assert.ok(m.hash);
});

test("groups: modes from groups.yaml and the default rules; p2p left out", async () => {
  const { db, call } = await setup();
  seed(db);
  const g = okAs(P.GroupsRes, await call("GET", "/api/v1/groups"));
  const by = Object.fromEntries(g.groups.map((x) => [x.id, x]));
  assert.equal(by.oc_fake_p2p, undefined);
  assert.equal(by.oc_fake_one!.mode, "always");
  assert.equal(by.oc_fake_one!.last_msg_at, NOW - H);
  assert.equal(by.oc_fake_two!.mode, "mention");
  assert.equal(by.oc_fake_pay!.mode, "off");
  assert.equal(by.oc_fake_pay!.sensitive, true);
  assert.equal(by.oc_fake_ext!.mode, "digest");
  assert.equal(by.oc_fake_ext!.external, true);
  assert.equal(by.oc_fake_only!.name, "只在配置里");
});
