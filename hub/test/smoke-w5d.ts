// W5d smoke on a fresh home (hub/test/test-home.sh hub/test/smoke-w5d.ts <port>): boots the hub and, over
// hub-admin.sock the way the CLI does, checks on the real process:
//   lens  — a reading waits while the hub's node is away; the real node daemon (node/test/fakes/lens-node.ts, spawned)
//           connects on the local socket, the hub opens an offline session there; Claude Code is a stand-in query()
//           that reports the options the adapter gave it and calls lens_read / submit_reading through the node's real
//           untread MCP program; the reading goes queued → running → done, nothing of it in the task's lane.
//           The chart scripts are the plugin's own when it is installed on this machine, else a stand-in.
//   dream — journal lines (mine, someone else's) → POST /api/v1/jobs/dream/run with a scripted runner: R1 refuses a
//           self/ read, a person page and a habit candidate go in, GET /api/v1/dream shows the three numbers and the
//           night; dream_diff goes to the admin outlet without self/ content.
//   body  — a (fictional) checkup photo uploaded → parsed through the ledger model as an image block → a draft →
//           my confirm → booked in self/body/.
// Fictional data only. Prints names and counts.
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { home } from "../src/home.ts";
import { boot } from "../src/main.ts";
import { adminRequest } from "../src/admin-socket.ts";
import { setQuiet } from "../src/log.ts";
import { nodeSocketPath } from "../src/node-link.ts";
import { callTool } from "../src/tools/registry.ts";
import { appendJournal } from "../src/memory/pages.ts";
import { setLedgerComplete } from "../src/ledgers/model.ts";
import { setAdminSink } from "../src/notify.ts";
import { chartFiles, pluginDir } from "../src/lens/chart.ts";
import type { Runner, RunOpts } from "../src/runner/types.ts";

let step = 0;
function ok(cond: unknown, what: string): asserts cond {
  step++;
  if (!cond) { console.log(`✗ ${step}. ${what}`); process.exit(1); }
  console.log(`✓ ${step}. ${what}`);
}
async function until(f: () => boolean | Promise<boolean>, ms: number, what: string) {
  const end = Date.now() + ms;
  while (!(await f())) { if (Date.now() > end) ok(false, `timed out: ${what}`); await new Promise((r) => setTimeout(r, 50)); }
}

const h = home();
ok(!existsSync(h.db), `fresh home ${h.root}`);
mkdirSync(h.config, { recursive: true });
writeFileSync(join(h.config, "channels.yaml"), "feishu:\n  mode: shadow\n");
setQuiet(true);

// dream's runner: plays a fixed script through callTool, as pi would; every other role just ends
const dreamOut: string[] = [];
let dreamScript: { name: string; args: unknown }[] = [];
const runner: Runner = {
  async run(o: RunOpts) {
    if (o.role === "dream") {
      let n = 0;
      for (const c of dreamScript) {
        const def = o.tools.find((t) => t.name === c.name);
        dreamOut.push(def ? await callTool(def, c.args, { ...o.ctx, call_id: `smoke_${++n}` }) : `error: no ${c.name}`);
      }
    }
    return { output: "", fullText: "", session_ref: "", stop: "done", usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, tools: [], undelivered: [] };
  },
  async steer() { return false; },
};
const realCharts = existsSync(join(pluginDir(), "skills", "liuyao-guanxiang"));
const hub = await boot(h, {
  runner: () => runner,
  ...(realCharts ? {} : { lensCharts: async () => ({ files: { "cast.txt": "本卦：地天泰（虚构）\n动爻：九二\n" }, charts: {} }) as Awaited<ReturnType<typeof chartFiles>> }),
});
const db = hub.db;
type Method = "GET" | "POST" | "PUT" | "DELETE";
const call = async (method: Method, path: string, body?: unknown) => {
  const r = await adminRequest(h.run, method, path, body);
  return { status: r.status, body: r.body as any };
};

// ── lens ──
console.log(`  chart scripts: ${realCharts ? "the installed plugin's" : "stand-in (no plugin on this machine)"}`);
const question = "这次换工作的事怎么看（虚构）";
let r = await call("POST", "/api/v1/readings", { lens: "liuyao", question });
ok(r.status === 200, `reading asked (${r.status})`);
const rid = Number(r.body.reading.id);
const reading = () => db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", rid)!;
await new Promise((res) => setTimeout(res, 300));
ok(reading().status === "queued", "no node yet: it waits (queued)");
r = await call("GET", "/api/v1/lenses");
ok(/节点不在线/.test(r.body.lenses.find((l: any) => l.id === "liuyao").unavailable ?? ""), "the lens list says why");

const nodeRoot = join(h.root, "lens-node");
mkdirSync(nodeRoot, { recursive: true });
const out: string[] = [];
const child = spawn(process.execPath, [join(process.cwd(), "node", "test", "fakes", "lens-node.ts")], {
  env: { PATH: process.env.PATH ?? "", HOME: h.root, SBOT_LOG: "off", SBOT_NODE_SOCK: nodeSocketPath(h.node), SBOT_NODE_STATE: join(nodeRoot, "state"), SBOT_NODE_CONFIG: join(nodeRoot, "config"), SBOT_NODE_CWD: nodeRoot, SBOT_NODE_KEYSTORE: "file" },
  stdio: ["ignore", "pipe", "pipe"],
});
child.stdout.setEncoding("utf8"); child.stdout.on("data", (c: string) => out.push(...c.split("\n").filter(Boolean)));
child.stderr.setEncoding("utf8"); child.stderr.on("data", (c: string) => out.push(...c.split("\n").filter(Boolean).map((l) => `stderr: ${l}`)));
await until(() => reading().status === "done" || reading().status === "failed", 60_000, "the reading finishes");
const fin = reading();
if (fin.status !== "done") { console.log(out.slice(-20).join("\n")); console.log(`  error: ${fin.error}`); }
ok(fin.status === "done", "queued → done through the node");
const opts = JSON.parse((out.find((l) => l.startsWith("LENS-OPTS ")) ?? "LENS-OPTS null").slice(10));
ok(opts && Array.isArray(opts.tools) && opts.tools.length === 0, "the node opened Claude Code with no built-in tools");
ok(Array.isArray(opts.settingSources) && opts.settingSources.length === 0 && opts.strictMcpConfig === true, "no machine settings, only the hub's MCP");
ok(JSON.stringify(opts.allowed) === JSON.stringify(["mcp__untread__lens_read", "mcp__untread__submit_reading"]) && opts.bash === "deny", "allowed: the two lens tools; anything else denied");
const run = JSON.parse((out.find((l) => l.startsWith("LENS-RUN ")) ?? "LENS-RUN null").slice(9));
ok(run && JSON.stringify(run.names) === JSON.stringify(["lens_read", "submit_reading"]) && run.submitted, `over the untread MCP: tools ${run?.names}, ${run?.files} files, job.md ${run?.job} chars`);
ok(/地天泰/.test(fin.reading) && JSON.parse(fin.claims_json).length === 1 && !!fin.frozen_hash, "the reading is booked and frozen");
const task = db.one<{ id: string; goal: string }>("SELECT t.id, t.goal FROM tasks t JOIN kv ON kv.k = 'task.profile:' || t.id WHERE kv.v = 'lens'")!;
ok(!task.goal.includes(question), "the question isn't in the task row");
const lane = db.all<{ kind: string }>("SELECT kind FROM run_items WHERE lane = ?", `task:${task.id}`);
ok(lane.every((x) => x.kind === "tool"), `the task's lane holds step names only (${lane.length} items)`);
child.kill("SIGTERM");

// ── dream ──
await appendJournal("我最近总是熬到一点才睡，第二天很困（虚构）", { src: "owner@feishu:dm" });
await appendJournal("下周的评审我来主持（虚构）", { src: "feishu:group:oc_smoke@ou_smoke_peer" });
mkdirSync(join(h.agentHome, "self"), { recursive: true });
writeFileSync(join(h.agentHome, "self", "practice.md"), "# 功课\n\n虚构的私人功课：每晚写三行。\n");
const day = readdirSync(join(h.agentHome, "journal")).sort().pop()!;
const jl = readFileSync(join(h.agentHome, "journal", day), "utf8").split("\n");
const at = (s: string) => `journal/${day}:${jl.findIndex((l) => l.includes(s)) + 1}`;
db.kvSet("dream.last_at", String(Date.now() - 3600_000));
dreamScript = [
  { name: "memory_read", args: { path: "self/practice.md" } },
  { name: "memory_patch", args: { path: "people/smoke-peer.md", op: "create", text: "# 同事乙（虚构）\n\n同事乙。\n- 同事乙说下周的评审由他主持", cites: [at("评审")], reason: "新同事" } },
  { name: "self_candidate", args: { kind: "rhythm", text: "最近几次都熬到一点才睡，第二天困", evidence: [at("熬到一点")], reason: "我自己说的" } },
  { name: "dream_note", args: { text: "（虚构）留意一下作息" } },
];
r = await call("POST", "/api/v1/jobs/dream/run", {});
ok(r.status === 200, `dream run asked (${r.status})`);
await until(() => !!db.kvGet("dream.last"), 30_000, "dream records its night");
ok(/^error:/.test(dreamOut[0] ?? "") && !dreamOut[0]!.includes("每晚写三行"), "R1: dream can't read self/");
ok(/^好了/.test(dreamOut[1] ?? "") && existsSync(join(h.agentHome, "people", "smoke-peer.md")), "a person page, as 「X 说」");
ok(!/^error/.test(dreamOut[2] ?? "error"), `a rhythm candidate from my own line (${(dreamOut[2] ?? "").slice(0, 40)})`);
r = await call("GET", "/api/v1/dream");
ok(r.status === 200 && r.body.limits.max_delete === 0.2 && r.body.limits.max_add === 6 && r.body.limits.archive_days === 90, "the three numbers");
ok(r.body.last && r.body.last.commits.length === 1 && r.body.last.notes.length === 1 && r.body.last.sent === false, "the night: 1 commit, 1 note, not sent yet");
const admin: string[] = [];
setAdminSink((t) => { admin.push(t); });
r = await call("POST", "/api/v1/jobs/dream_diff/run", {});
await until(() => admin.some((t) => t.includes("记忆整理")), 15_000, "the morning diff");
const diff = admin.find((t) => t.includes("记忆整理"))!;
ok(!diff.includes("每晚写三行") && !diff.includes("熬到一点") && /1 处习气/.test(diff), "the diff: counts, nothing from self/ or the candidate's text");
ok((await call("GET", "/api/v1/dream")).body.last.sent === true, "marked sent");

// ── body ──
const calls: { tier: string; kind: string }[] = [];
setLedgerComplete(async (c) => {
  calls.push({ tier: c.tier, kind: Array.isArray(c.user) ? (c.user[0] as { type: string }).type : "text" });
  return { date: "2026-10-20", summary: "血压 118/76，空腹血糖略高（虚构）", metrics: { bp_sys: 118, glucose: 6.2 } };
});
const png = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), randomBytes(4000)]);
r = await call("POST", "/api/v1/body/uploads", { upload_id: `up_smoke_${Date.now().toString(36)}`, name: "checkup.png", mime: "application/octet-stream", total: png.length, offset: 0, data_b64: png.toString("base64") });
ok(r.status === 200 && r.body.body, `photo uploaded (${r.status})`);
const entry = r.body.body;
ok(calls.length === 1 && calls[0]!.kind === "image" && calls[0]!.tier === "light", "parsed as an image block on the light tier");
ok(entry.confirmed === false && /血糖/.test(entry.summary), "a draft with the parse");
ok(!existsSync(join(h.agentHome, "self", "body")), "nothing booked before confirm");
ok(readdirSync(join(h.root, "private", "body")).some((f) => f.endsWith(".png")), "the original in private/body/");
r = await call("POST", `/api/v1/body/${entry.id}/confirm`, {});
ok(r.status === 200 && r.body.body.confirmed === true, "confirmed");
ok(existsSync(join(h.agentHome, "self", "body", `2026-10-20-${entry.id}.md`)), "booked in self/body/");
setLedgerComplete(undefined);

await hub.close();
ok(true, "hub closed");
process.exit(0);
