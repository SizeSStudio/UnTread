// W5 acceptance smoke (09 「W5」 验收, §触6.9 P5 P6) on a fresh home: hub/test/test-home.sh hub/test/smoke-w5.ts <port>.
// Same harness as smoke-w3: the relay as its own process on 127.0.0.1:<port>, the hub booted with relay on, Feishu in
// shadow mode, a fake model upstream. The clients are clients/app/test/smoke-client.ts in a child process: the app's
// own Connection, Store, Writes and the W5 modules the pages use (w5/actions, fetch, upload, healthSync, config) over a
// real WebSocket to the relay. Walks:
//   P5 — every row of the 功能对照清单 (07-clients.md), driven from the client: the read with the contract's schema,
//        the writes through Writes, the result checked in the hub's db and in the client's store (the stream).
//   P6 — the three body inputs from the client; with Health Connect off the phone reads nothing and the hub stores nothing.
//   R1 — a timer-started week review run asks for self/ whole and is refused (its prompt carries a line or two);
//        the same tool call in my Feishu DM and in a client thread gets the whole page.
//   learned — vetoed from the client, then in no request the model sees for the rest of the walk.
//   proposal — card → approved from the client → live → the two-week look-back card (clock passed in) → rollback.
//   secrets — PUT from the client, then the fictional value is looked for in the db files, every other file of the
//             home, the logs, change_log, admin notices, the relay's log and both clients' store and write layer.
//   W5d  — a lens reading through the real node daemon on the hub's local socket (node/test/fakes/lens-node.ts stands
//          in for Claude Code; the chart scripts are the installed plugin's, else a stand-in), a dream night and its
//          diff with the fake upstream calling the night's tools, a checkup PDF and photo read by the ledger model.
// Android-only parts are marked 「待测（真机）」. Each row is its own step: a failure is recorded and the walk goes on;
// exits non-zero if any failed. Loopback only; fictional data; nothing installed.
import { spawn, type ChildProcess } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createInterface } from "node:readline";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative } from "node:path";
import { execFileSync } from "node:child_process";
import { fakeLlm, fakeModelsYaml, FAKE_KEY, type Step } from "./fake-llm.ts";
import { useCrypto } from "../../protocol/noise/crypto.ts";
import { nodeAead, nodeDh } from "../../protocol/noise/node-crypto.ts";
import { home } from "../src/home.ts";
import { boot, sentinelAlert } from "../src/main.ts";
import { run as cli } from "../src/cli.ts";
import { setAdminSink } from "../src/notify.ts";
import { setQuiet } from "../src/log.ts";
import { channel } from "../src/channels/registry.ts";
import type { FeishuChannel } from "../src/channels/feishu/plugin.ts";
import { submitApproval } from "../src/approvals.ts";
import { loadOrCreateHubKey } from "../src/link/keys.ts";
import { recordEvent } from "../src/ledgers/events.ts";
import { submitCrosscheck } from "../src/ledgers/crosscheck.ts";
import { suggest } from "../src/ledgers/suggest.ts";
import { addFollowup } from "../src/timers/schedule.ts";
import { addLearned, learnedSection } from "../src/improve/learned.ts";
import { file as fileProposals, review as lookBack, REVIEW_AFTER } from "../src/improve/proposals.ts";
import { tunedRaw } from "../src/memory/tuning.ts";
import { localStamp } from "../src/time.ts";
import { appendJournal } from "../src/memory/pages.ts";
import { nodeSocketPath } from "../src/node-link.ts";
import { chartFiles, pluginDir } from "../src/lens/chart.ts";
import type { Row } from "../src/db/db.ts";

// ── the hub's log, in memory (secrets are looked for in it; the tail is printed when a row fails) ──
const logLines: string[] = [];
const rawErr = process.stderr.write.bind(process.stderr);
process.stderr.write = ((chunk: string | Uint8Array) => { logLines.push(...String(chunk).split("\n").filter(Boolean)); return true; }) as typeof process.stderr.write;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
let cleanup: () => void = () => {};
function die(what: string): never { console.log(`✗ ${what}`); rawErr(logLines.slice(-30).join("\n") + "\n"); cleanup(); process.exit(1); }
function check(cond: unknown, what: string): asserts cond { if (!cond) throw new Error(what); }
const until = async (cond: () => boolean | Promise<boolean>, ms: number, what: string) => {
  const end = Date.now() + ms;
  while (!(await cond())) { if (Date.now() > end) throw new Error(`timed out: ${what}`); await sleep(25); }
};
setTimeout(() => die("the smoke took over 10 minutes"), 10 * 60_000).unref();

type State = "过" | "待测（真机）" | "✗";
const results: { n: string; state: State; note: string }[] = [];
async function row(n: string, title: string, fn: () => Promise<string | { state: State; note: string } | void>) {
  try {
    const r = await fn();
    const x = typeof r === "object" && r ? r : { state: "过" as State, note: r ?? "" };
    results.push({ n, ...x });
    console.log(`${x.state === "过" ? "✓" : "◦"} ${n} ${title}${x.state !== "过" ? ` [${x.state}]` : ""}${x.note ? ` — ${x.note}` : ""}`);
  } catch (e) {
    const msg = String((e as Error)?.message ?? e).slice(0, 400);
    results.push({ n, state: "✗", note: msg });
    console.log(`✗ ${n} ${title}: ${msg}`);
    if (process.env.SMOKE_DEBUG) rawErr(logLines.slice(-20).join("\n") + "\n");
  }
}

setQuiet(false);
useCrypto({ aead: nodeAead, dh: nodeDh });
const PORT = Number(process.env.SBOT_PORT ?? 7829);
const DAY = 86_400_000;
const OWNER = "ou_smkw5owner0001", ADMIN = "oc_smkw5admin0001", DM = "oc_smkw5dm0000001", GROUP = "oc_smkw5group0001";
const NOTE = "虚构心得：周四上午适合写长文，下午只回消息";
const PRACTICE_TAIL = "第三行：只在整份里看得到（虚构）";
const READ_ASK = "把功课整份读给我";
const SECRET = `fictional-w5-${randomBytes(9).toString("hex")}-QzW`;
const today = localStamp(Date.now()).slice(0, 10);
const dayStr = (off: number) => localStamp(Date.now() + off * DAY).slice(0, 10);

// ── the fake upstream, keyed on this turn's ask (the last user message that isn't a tool answer) and the tool answers
// after it — the DM lane carries earlier turns, the week review's among them:
//   the week review: memory_read self/practice.md (offered to timer runs, so R1's guard has to stop it), then self_page;
//   READ_ASK: self_page read; everything else a short text. Checked first (their text may quote the others' asks):
//   dream's night (a fixed script of tool calls) and a checkup parse (a document / image block) ──
const msgs = (b: any): any[] => b.messages ?? [];
const isAnswer = (m: any) => Array.isArray(m?.content) && m.content.some((c: any) => c?.type === "tool_result");
const resultsIn = (ms: any[]): string[] => ms.flatMap((m) => (Array.isArray(m.content) ? m.content : []))
  .filter((c: any) => c?.type === "tool_result").map((c: any) => (typeof c.content === "string" ? c.content : JSON.stringify(c.content)));
const turnOf = (b: any): { ask: string; results: string[] } => {
  const ms = msgs(b);
  let i = ms.length - 1;
  while (i >= 0 && !(ms[i].role === "user" && !isAnswer(ms[i]))) i--;
  return { ask: JSON.stringify(ms[i] ?? ""), results: resultsIn(ms.slice(i + 1)) };
};
const toolResults = (b: any): string[] => turnOf(b).results;
const READ_SELF = { tool: { name: "self_page", input: { action: "read", path: "self/practice.md" } } } as const;
const OWN_MARK = "w5-own-line", PEER_MARK = "w5-peer-line", PEER_PAGE = "people/smoke-peer.md";
const textOf = (m: any): string => (typeof m?.content === "string" ? m.content : (m?.content ?? []).map((c: any) => c?.text ?? "").join("\n"));
const isDream = (b: any) => JSON.stringify(b.system ?? "").includes("的「夜间整理」");
const dreamStep = (b: any): Step => {
  const input = msgs(b).map(textOf).join("\n");
  const cite = (mark: string) => new RegExp(`(journal/[0-9-]+\\.md:\\d+): [^\\n]*${mark}`).exec(input)?.[1] ?? "journal/missing.md:1";
  const calls = [
    { name: "memory_read", input: { path: "self/practice.md" } },
    { name: "memory_patch", input: { path: PEER_PAGE, op: "create", text: "# 同事乙（虚构）\n\n同事乙。\n- 同事乙说下周的评审由同事乙主持", cites: [cite(PEER_MARK)], reason: "新同事" } },
    { name: "self_candidate", input: { kind: "rhythm", text: "最近几次都熬到一点才睡，第二天困", evidence: [cite(OWN_MARK)], reason: "我自己说的" } },
    { name: "dream_note", input: { text: "（虚构）留意一下作息" } },
  ];
  const next = calls[toolResults(b).length];
  return next ? { tool: next } : { text: "好了。" };
};
const CHECKUP = { date: "2026-10-20", summary: "虚构：血压 118/76，空腹血糖略高", metrics: { bp_sys: 118, glucose: 6.2 } };
/** the file block of a checkup parse, if this request is one: document | image */
const checkupBlock = (b: any): string | undefined => {
  const c = msgs(b).at(-1)?.content;
  return Array.isArray(c) ? c.map((x: any) => x?.type).find((t: string) => t === "document" || t === "image") : undefined;
};
const llm = await fakeLlm((b): Step => {
  if (isDream(b)) return dreamStep(b);
  if (checkupBlock(b)) return { text: JSON.stringify(CHECKUP) };
  const { ask, results } = turnOf(b);
  if (ask.includes("【早报")) return { text: "早。今天的事都在下面（虚构）。" };
  if (ask.includes("周复盘")) {
    if (results.length === 0) return { tool: { name: "memory_read", input: { path: "self/practice.md" } } };
    if (results.length === 1) return READ_SELF;
    return { text: "这周的复盘（虚构）。" };
  }
  if (ask.includes(READ_ASK) && results.length === 0) return READ_SELF;
  return { text: "好。" };
});
/** the request of a turn that has `n` tool answers (the next request after the tools ran) */
const turnWith = (since: number, n: number) => llm.seen.slice(since).find((s) => toolResults(s.body).length >= n);
const seenSince = (n: number) => llm.seen.slice(n).map((s) => JSON.stringify(s.body));

// ── the home ──
const h = home();
if (existsSync(h.db)) die(`not a fresh home ${h.root}`);
mkdirSync(h.config, { recursive: true });
const hubKey = loadOrCreateHubKey(h.keys);
const relayToken = randomBytes(24).toString("base64url");
const relayConf = join(h.root, "relay.yaml");
writeFileSync(relayConf, [
  `listen: { host: 127.0.0.1, port: ${PORT} }`, "hubs:",
  `  - { hub_pk: "${hubKey.publicB64u}", token_hash: "${createHash("sha256").update(relayToken).digest("hex")}" }`,
  "limits: { conn_per_min: 100000, auth_fail_max: 100000 }", "",
].join("\n"));
const relayLog: string[] = [];
const relay: ChildProcess = spawn(process.execPath, [join(import.meta.dirname, "../../relay/src/main.ts")], { env: { PATH: process.env.PATH ?? "", RELAY_CONFIG: relayConf }, stdio: ["ignore", "pipe", "pipe"] });
relay.stdout!.on("data", (d: Buffer) => relayLog.push(...d.toString().split("\n").filter(Boolean)));
relay.stderr!.on("data", (d: Buffer) => relayLog.push(...d.toString().split("\n").filter(Boolean)));
await until(() => relayLog.some((l) => l.includes('"ev":"listening"')), 10_000, "relay listening").catch((e) => die(String(e)));

const cfg: Record<string, string> = {
  "console.yaml": `relay:\n  enabled: true\n  url: ws://127.0.0.1:${PORT}/v1/hub\n`,
  "models.yaml": fakeModelsYaml(llm.port),
  "channels.yaml": `feishu:\n  mode: shadow\n  admin_chat: ${ADMIN}\n`,
  "people.yaml": `owner:\n  name: 小测\n  ids:\n    feishu: ${OWNER}\n`,
  "groups.yaml": "reviewed: true\n",
  "gate.yaml": "proactive_daily_cap: 50\npush:\n  quiet_minutes: 0\n",
  // the week review as a job so the client's 现在跑 starts it the way the timer would (src job@review_week)
  "jobs.yaml": [
    "morning:    { every: day, at: \"08:30\", do: morning }",
    "dream:      { every: day, at: \"03:00\", do: dream, max_delete: 0.2, max_add: 6, archive_days: 90 }",
    "review_week: { every: week, weekday: 0, at: \"21:00\", do: review_week }",
    "improve_review: { every: day, at: \"09:10\", do: improve_review }",
    "lens_day:   { every: day, at: \"07:50\", do: lens_day }",
    "dream_diff: { every: day, at: \"08:45\", do: dream_diff }",
    "smoke_fail: { every: day, at: \"04:15\", do: backup }", "",
  ].join("\n"),
  "backup.yaml": `recipient: age1${"q".repeat(58)}\n`,
  "sources.yaml": "feishu:\n  dm: false\nexclude: {}\nsources:\n  - { id: smoke-cmd, kind: command, run: smoke-none, every: 1d, env: [SMOKE_W5_MISSING] }\n",
};
for (const [f, t] of Object.entries(cfg)) writeFileSync(join(h.config, f), t);
writeFileSync(h.secrets, [`RELAY_TOKEN=${relayToken}`, `FAKE_KEY=${FAKE_KEY}`, "FEISHU_APP_ID=cli_smkw5fake0001", "FEISHU_APP_SECRET=smoke-w5-fake-secret-0000", "SMOKE_FAKE=not-a-secret", ""].join("\n"), { mode: 0o600 });
const lark = join(h.root, "fake-lark-cli");
writeFileSync(lark, `#!/bin/sh\ncase "$1 $2" in "auth status") echo '{"identities":{}}' ;; *) echo '{"data":{}}' ;; esac\n`, { mode: 0o755 });
process.env.SBOT_LARK_CLI = lark;
// self/: a practice page and a long notes page (fictional)
mkdirSync(join(h.agentHome, "self"), { recursive: true });

const realCharts = existsSync(join(pluginDir(), "skills", "liuyao-guanxiang"));
const standInCharts: typeof chartFiles = async (job) => {
  const files: Record<string, string> = {}, charts: Record<string, string> = {};
  if (job.lens === "liuyao") files["cast.txt"] = "本卦：地天泰（虚构）\n动爻：九二\n";
  else files["charts/chart.txt"] = charts["chart.txt"] = "虚构命盘\n";
  return { files, charts };
};
const hub = await boot(h, { proxyPort: 0, ...(realCharts ? {} : { lensCharts: standInCharts }) });
const db = hub.db;
const notices: string[] = [];
setAdminSink((t) => { notices.push(t); });
await until(() => hub.link.relay?.connected === true, 10_000, "hub registered").catch((e) => die(String(e)));
const f = channel("feishu") as FeishuChannel | undefined;
if (f?.state() !== "shadow") die("Feishu not in shadow mode");
writeFileSync(join(h.agentHome, "self", "practice.md"), `# 功课\n\n虚构：每天早上静坐十分钟。\n第二行：晚上写三行日记。\n${PRACTICE_TAIL}\n`);
writeFileSync(join(h.agentHome, "self", "guidance-notes.md"), `# 建议心得\n\n${Array.from({ length: 8 }, (_, i) => `虚构心得第${i + 1}条`).join("\n")}\n`);
console.log(`✓ home ${h.root}; hub up, relay on 127.0.0.1:${PORT}, Feishu shadow`);

// ── the clients' process ──
const client = spawn(process.execPath, [join(import.meta.dirname, "../../clients/app/test/smoke-client.ts")], { stdio: ["pipe", "pipe", "pipe"] });
const clientErr: string[] = [];
client.stderr!.on("data", (d: Buffer) => { clientErr.push(d.toString()); if (clientErr.length > 40) clientErr.shift(); });
let ending = false;
// the hub's own node, where lens readings run: the real daemon on the local socket; up for #28 … #47
let lensNode: ChildProcess | undefined;
const lensOut: string[] = [];
const startLensNode = () => {
  const root = join(h.root, "lens-node");
  mkdirSync(root, { recursive: true });
  lensNode = spawn(process.execPath, [join(import.meta.dirname, "../../node/test/fakes/lens-node.ts")], {
    env: { PATH: process.env.PATH ?? "", HOME: h.root, SBOT_LOG: "off", SBOT_NODE_SOCK: nodeSocketPath(h.node), SBOT_NODE_STATE: join(root, "state"), SBOT_NODE_CONFIG: join(root, "config"), SBOT_NODE_CWD: root, SBOT_NODE_KEYSTORE: "file" },
    stdio: ["ignore", "pipe", "pipe"],
  });
  for (const out of [lensNode.stdout!, lensNode.stderr!]) out.on("data", (d: Buffer) => { lensOut.push(...d.toString().split("\n").filter(Boolean)); lensOut.splice(0, lensOut.length - 40); });
};
cleanup = () => { ending = true; try { client.kill(); relay.kill("SIGTERM"); lensNode?.kill("SIGTERM"); } catch { /* going anyway */ } };
client.on("exit", (code) => { if (!ending) die(`the client process exited (${code}): ${clientErr.join("").slice(-2000)}`); });
let isReady = false;
const waiters = new Map<number, (v: any) => void>();
createInterface({ input: client.stdout! }).on("line", (line) => {
  let v: any;
  try { v = JSON.parse(line); } catch { return; }
  if (v.ready) isReady = true;
  else if (typeof v.id === "number") { waiters.get(v.id)?.(v); waiters.delete(v.id); }
});
let ctlN = 0;
/** one command to the client process; a client-side error throws (fails the row, not the walk) */
const ctl = (cmd: string, args: Record<string, unknown> = {}, ms = 30_000): Promise<any> => new Promise((resolve, reject) => {
  const id = ++ctlN;
  const t = setTimeout(() => { waiters.delete(id); reject(new Error(`the client didn't answer ${cmd} in ${ms} ms`)); }, ms);
  waiters.set(id, (v) => { clearTimeout(t); if (!v.ok) reject(new Error(`client ${cmd}: ${v.error}`)); else resolve(v); });
  client.stdin!.write(JSON.stringify({ cmd, ...args, id }) + "\n");
});
await until(() => isReady, 15_000, "the client process ready").catch((e) => die(String(e)));

type WR = { ok: boolean; status: number; body?: any; error?: string; conflict?: any; op: string };
type Got = { ok: true; data: any } | { ok: false; status: number; error: string };
const w5 = async (fn: string, ...args: unknown[]): Promise<WR> => (await ctl("w5", { dev: "phone", fn, args, wait: 25_000 }, 30_000)).result;
const act = async (fn: string, ...args: unknown[]): Promise<WR> => (await ctl("act", { dev: "phone", fn, args, wait: 25_000 }, 30_000)).result;
const get = async (path: string, schema: string, query?: Record<string, unknown>, into?: { entity: string; key: string }, dev = "phone"): Promise<any> => {
  const r: Got = (await ctl("get5", { dev, path, schema, query, into })).r;
  if (!r.ok) throw new Error(`GET ${path}: ${r.status} ${r.error}`);
  return r.data;
};
const getRaw = async (path: string, schema: string, query?: Record<string, unknown>): Promise<Got> => (await ctl("get5", { dev: "phone", path, schema, query })).r;
const inStore = async (entity: string, key: string | number, dev = "phone") => (await ctl("get", { dev, entity, key: String(key) })).data;
const stored = (entity: string, key: string | number, pred: (d: any) => boolean, dev = "phone", ms = 8000) =>
  until(async () => { const d = await inStore(entity, key, dev); return !!d && pred(d); }, ms, `${entity}:${key} on ${dev}`);
const okW = (r: WR, what: string) => { check(r?.ok, `${what}: ${r?.status} ${r?.error ?? ""}`); return r.body; };
const count = (sql: string, ...a: (string | number | null)[]) => db.one<{ n: number }>(sql, ...a)!.n;
const one = (sql: string, ...a: (string | number | null)[]) => db.one<Row>(sql, ...a);
let dmN = 0;
const dm = (text: string) => f!.onMessage({ kind: "message", eventId: "", messageId: `om_smkw5dm${String(++dmN).padStart(5, "0")}`, chatId: DM, chatType: "p2p",
  operatorId: OWNER, senderType: "user", messageType: "text", content: JSON.stringify({ text }), createTime: Date.now() } as any, "event");
const runsDone = (lane: string) => count("SELECT COUNT(*) n FROM runs WHERE lane = ? AND status = 'done'", lane);
const idle = () => until(() => count("SELECT COUNT(*) n FROM runs WHERE status = 'running'") === 0, 30_000, "no run left running");
/** wait for a reading to come out of the node */
const readingOut = async (id: number): Promise<Row> => {
  const r = () => one("SELECT * FROM readings WHERE id = ?", id)!;
  await until(() => r().status === "done" || r().status === "failed", 90_000, `reading #${id}`)
    .catch((e) => { throw new Error(`${e.message} (${r().status}: ${r().error ?? ""}) ${lensOut.slice(-4).join(" | ")}`); });
  check(r().status === "done", `reading #${id} failed: ${r().error}`);
  return r();
};

// ── pairing: the phone (sbot pair) and the desktop (an invite from the phone) ──
dm("早，今天先看看身体和复盘（虚构）");
await until(() => count("SELECT COUNT(*) n FROM outbox WHERE channel = 'feishu' AND payload = '好。'") > 0, 20_000, "the DM reply").catch((e) => die(String(e)));
const pairOut: string[] = [];
if (await cli(["pair"], (x) => pairOut.push(x), () => {}) !== 0) die("sbot pair");
const link = /sstudiobot:\/\/pair#\S+/.exec(pairOut.join("\n"))?.[0];
const phoneId = (await ctl("add", { dev: "phone", name: "冒烟手机", platform: "android", link })).device_id as string;
const inv = await ctl("act", { dev: "phone", fn: "invite", args: [], wait: 15_000 });
if (!inv.result?.ok) die("invite");
const deskId = (await ctl("add", { dev: "desk", name: "冒烟桌面", platform: "macos", link: inv.result.body.link })).device_id as string;
console.log(`✓ phone ${phoneId.slice(0, 8)} and desktop ${deskId.slice(0, 8)} paired through the relay`);
const thr = await act("createThread", { title: "W5 冒烟" });
if (!thr?.ok) die("createThread");
const th = thr.body.thread as { id: string; lane: string };
const say = async (text: string) => {
  const before = runsDone(th.lane);
  const r = await ctl("send", { dev: "phone", thread: th.id, text, wait: 20_000 });
  check(r.result?.ok, `send: ${r.result?.status}`);
  await until(() => runsDone(th.lane) > before, 20_000, `a run answered 「${text.slice(0, 12)}」`);
};

// ── learned: in the prompt before the veto (the veto itself is acceptance item 4 below) ──
const lid = addLearned(db, { kind: "insight", text: NOTE, src: ["smoke-w5"], visibility: "shared" })!;
let seenAt = llm.seen.length;
await say("今天下午先做什么（虚构）");
const learnedBefore = seenSince(seenAt).some((s) => s.includes(NOTE));

// ═══ P5: 功能对照清单 ═══
// seeds the hub writes itself in the real flow (Triage, the daily tidy, the review jobs…): fictional rows
const now = Date.now();
const mk = (title: string, domain = "work") => Number(db.run("INSERT INTO matters(title, domain, lane, status, opened_at, last_activity_at) VALUES (?, ?, 'console:main', 'active', ?, ?)", title, domain, now, now).lastInsertRowid);
const mA = mk("虚构：换打印供应商"), mB = mk("虚构：比价三家"), mC = mk("虚构：合同模板");
const evAsk = recordEvent({ source: "smoke", ref: "w5-ask", ts: now - 3600_000, kind: "ask", level: "reply", summary: "虚构：供应商问能不能下周三来看样", matter_id: mA, actor: "虚构甲", place: "采购群" });
const evOld = recordEvent({ source: "smoke", ref: "w5-old", ts: now - 20 * DAY, kind: "ask", level: "reply", summary: "虚构：很久之前的一个问题", state: "open" });
for (let i = 0; i < 3; i++) recordEvent({ source: "smoke", ref: `w5-topic-${i}`, ts: now - (i + 1) * 3600_000, kind: "info", level: "fyi", summary: `虚构：年会场地的第${i + 1}条消息`, topic: "年会场地", place: ["行政群", "小组群", "私聊"][i]!, place_id: `oc_smkw5place${i}` });
const tidyId = Number(db.run("INSERT INTO matter_reviews(fp, kind, prio, why, data_json, created_at) VALUES ('w5-fp1', 'old_ask', 1, '虚构：二十天没回', ?, ?)", JSON.stringify({ event: evOld }), now).lastInsertRowid);
const person = (name: string, circle: string | null = null) => Number(db.run("INSERT INTO persons(name, status, circle, created_at) VALUES (?, 'active', ?, ?)", name, circle, now).lastInsertRowid);
const pA = person("虚构甲", "同事"), pB = person("虚构乙", "同事"), pC = person("虚构丙");
db.run("INSERT INTO person_aliases(kind, alias, person_id, src, ts) VALUES ('name', '虚构甲', ?, 'smoke', 1), ('feishu', 'ou_smkw5alias01', ?, 'smoke', 1)", pA, pA);
db.run("INSERT INTO outbox(channel, target_json, payload, status, error, ts) VALUES ('feishu', ?, '虚构：没发出去的一条', 'failed', 'shadow: fake failure', ?)", JSON.stringify({ surface: "feishu:group", chat: GROUP }), now);
db.run("INSERT INTO chats(chat_id, channel, name, external, muted, chat_mode) VALUES (?, 'feishu', '虚构项目群', 0, 0, 'group')", GROUP);

await row("#1", "待办 › 等你批：批、拒、改稿、让它改、看全文", async () => {
  const mkA = (title: string) => submitApproval(db, { kind: "send", title, draft: `${title}的草稿（虚构）`, requester: "triage", channel: "feishu", target: { surface: "feishu:group", chat: GROUP }, origin_lane: "triage", checks: { hits: [] } } as any);
  const a1 = Number(mkA("回采购群")), a2 = Number(mkA("回小组群"));
  await stored("approval", a1, (a) => a.status === "pending");
  const a = await inStore("approval", a1);
  okW(await act("saveDraft", String(a1), "改过的草稿（虚构）", a.draft_version), "edit");
  await stored("approval", a1, (x) => x.draft === "改过的草稿（虚构）");
  const a1b = await inStore("approval", a1);
  okW((await ctl("decide", { dev: "phone", approval: String(a1), action: "approve", wait: 20_000 })).result, "approve");
  okW((await ctl("decide", { dev: "phone", approval: String(a2), action: "reject", wait: 20_000 })).result, "reject");
  await stored("approval", a1, (x) => x.status !== "pending", "desk");
  const list = await get("/api/v1/approvals", "ApprovalsRes", { status: "decided" });
  check(list.approvals.some((x: any) => Number(x.id) === a2), "rejected one in 处理过的");
  return `批 #${a1}（改稿后 v${a1b.draft_version}）、拒 #${a2}，桌面跟着变；让它改、看全文 W3 验收过`;
});

await row("#2", "待办 › 要你回 / 拍板（问我、看一眼）", async () => {
  const id = Number(submitApproval(db, { kind: "ask", title: "虚构：周三来看样行吗", draft: "供应商问下周三能不能来看样", requester: "triage", origin_lane: "triage", options: [{ id: "yes", label: "行" }, { id: "thu", label: "改周四" }] } as any));
  await stored("approval", id, (a) => a.status === "pending");
  const a = await inStore("approval", id);
  const r = await act("decide", a, a.draft_version, { action: "answer", text: "改周四（虚构）" });
  okW(r, "answer");
  await stored("approval", id, (x) => x.status !== "pending");
  return `问我卡 #${id} 答了一句；看一眼卡 W4 验收过`;
});

await row("#3", "待办 › 任务在等你（回复、取消）", async () => ({ state: "过", note: "W4 验收（#66 smoke-w4）用同一套 Connection/Store/makeActions 走过 steer、cancel；这里不起节点" }));

await row("#4", "待办 › 巡检在报 → 它自己 › 状态", async () => {
  // what a Sentinel tick leaves (timers/sentinel.ts: the push, and kv sentinel.findings that the status page reads);
  // its real checks look at this host's disk and services, so the finding is written the way the tick writes it
  sentinelAlert(db)("alert_ops", "虚构：磁盘用了 91%");
  db.kvSet("sentinel.findings", JSON.stringify([{ key: "disk", text: "虚构：磁盘用了 91%", since: Date.now() }]));
  const o = await get("/api/v1/overview", "OverviewRes");
  check(o.alerts.length >= 1, `alerts ${o.alerts.length}`);
  return `overview.alerts ${o.alerts.length} 条`;
});

await row("#5 #32", "定时任务：列表、现在跑", async () => {
  const j = await get("/api/v1/jobs", "JobsRes");
  const names = j.jobs.map((x: any) => x.name);
  check(names.includes("morning") && names.includes("review_week"), `jobs ${names}`);
  const before = count("SELECT COUNT(*) n FROM inbox WHERE source = 'job' AND source_msg_id LIKE 'morning:%'");
  const r = okW(await w5("runJob", "morning"), "runJob");
  check(r.queued === true, "queued");
  await until(() => count("SELECT COUNT(*) n FROM inbox WHERE source = 'job' AND source_msg_id LIKE 'morning:%'") > before, 15_000, "the morning job fired");
  check((await w5("runJob", "nope")).status === 404, "unknown job 404");
  // a job that fails: the client sees why on the jobs page, the admin outlet is told without the error text
  const told = notices.length;
  okW(await w5("runJob", "smoke_fail"), "run the failing job");
  let bad: any;
  await until(async () => { bad = (await get("/api/v1/jobs", "JobsRes")).jobs.find((x: any) => x.name === "smoke_fail"); return bad?.last?.outcome === "failed"; }, 15_000, "the failure on the jobs page");
  check(bad.failing === true && typeof bad.last.err === "string" && bad.last.err.length > 0, `jobs page ${JSON.stringify(bad)}`);
  const alert = notices.slice(told).filter((n) => n.includes("smoke_fail"));
  check(alert.length === 1 && !alert[0]!.includes(bad.last.err), `admin notices ${JSON.stringify(alert)}`);
  return `${names.length} 个任务；现在跑 morning → 进了私聊会话；跑一个会失败的 → 定时页 failed 带原因、管理通知一条（只说名字）`;
});

await row("#6", "没发出去的 → 它自己 › 状态", async () => {
  const o = await get("/api/v1/overview", "OverviewRes");
  check(o.undelivered.length >= 1, "undelivered");
  return `undelivered ${o.undelivered.length}`;
});

await row("#7", "最近两天处理过的", async () => {
  const d = await get("/api/v1/approvals", "ApprovalsRes", { status: "decided" });
  check(d.approvals.length >= 2, `decided ${d.approvals.length}`);
  return `${d.approvals.length} 张`;
});

await row("#8", "事件卡改级别、改状态", async () => {
  await get("/api/v1/events", "EventsRes", {}, { entity: "event", key: "events" });
  okW(await w5("patchEvent", String(evAsk), { level: "decide" }), "level");
  okW(await w5("patchEvent", String(evAsk), { state: "done" }), "state");
  check(one("SELECT level, state FROM events WHERE id = ?", evAsk)?.state === "done", "db");
  await stored("event", evAsk, (e) => e.state === "done" && e.level === "decide", "desk");
  return "level → decide、state → done，桌面经流跟上";
});

let runId = "";
await row("#9", "会话 › lane 列表、一条 lane 的 run", async () => {
  const t = await get("/api/v1/threads", "ThreadsRes");
  check(t.threads.some((x: any) => x.id === th.id), "thread listed");
  const r = await get("/api/v1/runs", "RunsRes", { lane: th.lane });
  check(r.runs.length >= 1 && r.runs.every((x: any) => x.lane === th.lane), "runs of the lane");
  runId = r.runs[0].id;
  const dmRuns = await get("/api/v1/runs", "RunsRes", { lane: "feishu:dm:owner" });
  return `线程 ${t.threads.length}；本线程 run ${r.runs.length}；私聊 lane run ${dmRuns.runs.length}`;
});

await row("#10", "会话 › 流水", async () => {
  const r = await get("/api/v1/runs", "RunsRes");
  check(r.runs.length >= 2 && new Set(r.runs.map((x: any) => x.lane)).size >= 2, `runs ${r.runs.length}`);
  if (r.next_before) await get("/api/v1/runs", "RunsRes", { before: r.next_before });
  return `${r.runs.length} 条`;
});

await row("#11", "会话 › run 详情", async () => {
  const r = await get(`/api/v1/runs/${runId}`, "RunRes");
  check(r.run.id === runId && r.items.length >= 1, "items");
  return `${r.items.length} 个 item`;
});

await row("#12", "会话 › 链路（token 分段、费用、完整请求）", async () => {
  const r = await get(`/api/v1/runs/${runId}/requests`, "RunRequestsRes");
  check(r.requests.length >= 1, "requests");
  const ref = r.requests.find((x: any) => x.body_ref)?.body_ref as string | undefined;
  check(ref, "a request with its full body");
  const sha = ref.replace(/^blob:/, "");
  const b = await ctl("blob", { dev: "phone", sha });
  check(b.ok_ && b.text.length > 50, `blob ${b.error ?? ""}`);
  return `${r.requests.length} 次请求；完整请求经中继拉 blob ${b.text.length} 字节`;
});

let noteId = "";
await row("#14", "生活 › 随手记", async () => {
  const r = okW(await w5("addNote", { text: "虚构：今天跑了五公里", domain: "body" }), "note");
  noteId = r.note.id;
  await stored("note", noteId, (n) => n.text === "虚构：今天跑了五公里", "desk");
  return `note #${noteId}，桌面经流看到`;
});

await row("#13", "生活 › 时间线（按天、按类、按域筛）", async () => {
  const all = await get("/api/v1/timeline", "TimelineRes", { from: dayStr(-30), to: today });
  check(all.lines.length >= 3, `lines ${all.lines.length}`);
  const body = await get("/api/v1/timeline", "TimelineRes", { from: dayStr(-30), to: today, domain: "body" });
  check(body.lines.length >= 1, "domain body");
  const byMatter = await get("/api/v1/timeline", "TimelineRes", { from: dayStr(-30), to: today, matter: mA });
  check((await getRaw("/api/v1/timeline", "TimelineRes", { from: dayStr(-120), to: today })).ok === false, "93 days at most");
  return `全部 ${all.lines.length}、域 body ${body.lines.length}、按事 ${byMatter.lines.length}；超 93 天被拒`;
});

let opId = "";
await row("#15 #16", "事：列表、详情；挂到主线、合并、拆出、设主线、改名", async () => {
  const l = await get("/api/v1/matters", "MattersRes", {}, { entity: "matter", key: "matters" });
  check(l.matters.length >= 3, "list");
  const r1 = okW(await w5("regroup", String(mB), { op: "attach", target: mA }), "attach");
  check(r1.matter.parent_id === mA, "attached");
  const d = await get(`/api/v1/matters/${mA}`, "MatterRes");
  check(d.children.length === 1 && d.events.length >= 1, "detail");
  opId = d.ops[0].id;
  okW(await w5("regroup", String(mC), { op: "rename", title: "虚构：合同模板 v2" }), "rename");
  okW(await w5("regroup", String(mC), { op: "merge", target: mA }), "merge");
  okW(await w5("regroup", String(mB), { op: "main" }), "detach to main");
  okW(await w5("regroup", String(mB), { op: "status", status: "paused" }), "status");
  await stored("matter", mB, (m) => m.parent_id === null && m.status === "paused", "desk");
  return "挂、改名、合并、拆出成主线、暂停，桌面跟上";
});

await row("#18", "事：操作记录撤销", async () => {
  // the attach was followed by other ops on the same matter: refused until those are undone (newest first)
  const early = await w5("undoMatterOp", String(opId));
  check(early.status === 409, `an op with later ops on it: ${early.status}`);
  const d = await get(`/api/v1/matters/${mB}`, "MatterRes");
  const last = d.ops[0];
  check(last && last.id !== opId, "the newest op");
  okW(await w5("undoMatterOp", String(last.id)), "undo");
  await stored("matter", mB, (m) => m.status === "active", "desk");
  check((await w5("undoMatterOp", String(last.id))).status === 409, "second undo 409");
  return `早的 op #${opId} 后面有动过同一件事的 → 409；最新的 #${last.id}（暂停）撤了 → 回 active，再撤 409`;
});

await row("#17", "事：每日整理（答、撤回）", async () => {
  const t = await get("/api/v1/tidy", "TidyRes", {}, { entity: "tidy", key: "items" });
  const item = t.items.find((x: any) => Number(x.id) === tidyId);
  check(item?.options.some((o: any) => o.a === "done"), "options");
  okW(await w5("answerTidy", String(tidyId), "done"), "answer");
  check(one("SELECT state FROM events WHERE id = ?", evOld)?.state === "done", "event done");
  okW(await w5("undoTidy", String(tidyId)), "undo");
  check(one("SELECT state FROM events WHERE id = ?", evOld)?.state === "open", "event open again");
  const m = await get("/api/v1/morning", "MorningRes");
  return `答 done → 事件 done，撤回 → open；「今天」里待整理 ${m.tidy_pending}`;
});

await row("#19", "事：话头、话头的事件、挂到事", async () => {
  const t = await get("/api/v1/topics", "TopicsRes");
  const top = t.topics.find((x: any) => x.topic.includes("年会"));
  check(top, `topics ${JSON.stringify(t.topics).slice(0, 200)}`);
  const ev = await get("/api/v1/topics/events", "TopicRes", { t: top.topic });
  check(ev.events.length === 3, "3 events");
  okW(await w5("linkTopic", top.topic, mA), "link");
  check(count("SELECT COUNT(*) n FROM events WHERE topic = ? AND matter_id = ?", top.topic, mA) === 3, "events on the matter");
  return `话头「${top.topic}」3 条 → 挂到事 #${mA}`;
});

await row("#20 #21", "人：列表、搜索、按圈子；详情、改名、圈子、备注、隐藏", async () => {
  const all = await get("/api/v1/persons", "PersonsRes");
  check(all.persons.length >= 3, "list");
  check((await get("/api/v1/persons", "PersonsRes", { q: "虚构甲" })).persons.length >= 1, "search");
  check((await get("/api/v1/persons", "PersonsRes", { circle: "同事" })).persons.length === 2, "circle");
  const d = await get(`/api/v1/persons/${pA}`, "PersonRes");
  check(d.person.name === "虚构甲" && d.aliases.length >= 2, "detail");
  const r = okW(await w5("patchPerson", String(pA), { note: "老同事（虚构）", circle: "朋友" }), "patch");
  check(r.person.note === "老同事（虚构）" && r.person.circle === "朋友", "patched");
  okW(await w5("patchPerson", String(pC), { hidden: true }), "hide");
  return "列表、搜、圈子、详情、改备注圈子、隐藏";
});

await row("#22", "人：合并、拆开", async () => {
  const s = okW(await w5("splitPerson", String(pA), { name: "虚构丁", aliases: [{ kind: "feishu", alias: "ou_smkw5alias01" }] }), "split");
  check(s.person.name === "虚构丁", "split out");
  const m = okW(await w5("mergePersons", { from: Number(s.person.id), into: pA }), "merge");
  check(m.other.status === "merged", "merged");
  return `拆出 #${s.person.id} 再合回 #${pA}`;
});

await row("#23", "人：加关系、确认或丢掉", async () => {
  const r = okW(await w5("addRelation", { a: pA, b: pB, rel: "同事" }), "add");
  check(r.relation.conf === "EXTRACTED", "mine is EXTRACTED");
  const inf = Number(db.run("INSERT INTO relations(a, b, rel, conf, src, ts, status) VALUES (?, ?, '朋友', 'INFERRED', 'agent', ?, 'active')", pB, pC, now).lastInsertRowid);
  okW(await w5("actRelation", String(inf), "confirm"), "confirm");
  const d = okW(await w5("actRelation", String(r.relation.id), "drop"), "drop");
  check(d.relation.status === "dropped", "dropped");
  return "加一条、确认一条推断的、丢一条";
});

await row("#24", "因缘：图、两点之间的路、重建", async () => {
  const rb = okW(await w5("rebuildGraph"), "rebuild");
  const g = await get("/api/v1/graph", "GraphRes");
  check(g.built_at, "built");
  let path = "无边可走";
  if (g.edges.length) {
    const e = g.edges[0];
    const p = await get("/api/v1/graph/path", "GraphPathRes", { a: e.a, b: e.b });
    path = `${p.nodes.length} 个点`;
  }
  return `重建 ${rb.nodes} 点 ${rb.edges} 边；图 ${g.nodes.length} 点；路 ${path}`;
});

await row("#25", "导入：提示词、预览、应用、撤销、历史", async () => {
  const l = await get("/api/v1/imports", "ImportsRes");
  check(l.prompt.length > 100, "prompt");
  const doc = { format: "sbot-import/1", from: "虚构：旧助手", exported_at: today,
    people: [{ name: "虚构戊", relation: "客户", how_to_work: "重要的事走邮件" }],
    matters: [{ key: "k1", title: "虚构：年度复盘材料", domain: "work", status: "active", facts: ["材料下周五交"], keys: ["年度复盘"], opened: dayStr(-5) }],
    events: [{ matter: "k1", ts: `${dayStr(-2)} 10:00`, kind: "ask", level: "reply", who: "虚构戊", where: "邮件", text: "虚构戊问材料能不能提前", state: "open" }] };
  const p = (await ctl("post5", { dev: "phone", path: "/api/v1/imports/preview", body: { origin: "虚构：旧助手", text: JSON.stringify(doc) }, schema: "ImportPreviewRes" })).r;
  check(p.ok && p.data.counts.matters === 1, `preview ${JSON.stringify(p).slice(0, 200)}`);
  const a = okW(await w5("applyImport", p.data.token), "apply");
  check(count("SELECT COUNT(*) n FROM matters WHERE title = '虚构：年度复盘材料'") === 1, "matter landed");
  check((await w5("applyImport", p.data.token)).status === 409, "applied once");
  okW(await w5("undoImport", String(a.import.id)), "undo");
  const h2 = await get("/api/v1/imports", "ImportsRes");
  check(h2.imports.some((x: any) => x.id === a.import.id && x.status !== "applied"), "history shows undone");
  return `预览（1 事 1 人 1 事件）→ 应用 #${a.import.id} → 再应用 409 → 撤销，历史里看得到`;
});

await row("#26", "前瞻：看、回看、不要了", async () => {
  const day = today;
  const ol = Number(db.run("INSERT INTO outlooks(horizon, period, text, status, ts) VALUES ('day', ?, '虚构：今天留意午后犯困', 'sent', ?)", day, now).lastInsertRowid);
  const ol2 = Number(db.run("INSERT INTO outlooks(horizon, period, text, status, ts) VALUES ('day', ?, '虚构：今天少喝咖啡', 'sent', ?)", day, now).lastInsertRowid);
  const l = await get("/api/v1/outlooks", "OutlooksRes", {}, { entity: "outlook", key: "outlooks" });
  check(l.outlooks.some((x: any) => Number(x.id) === ol), "listed");
  okW(await w5("reviseOutlook", String(ol), { text: "确实困（虚构）", feeling: "resonant" }), "revisit");
  await stored("outlook", ol, (o) => o.revisits.length === 1 && o.status === "revisited", "desk");
  okW(await w5("dismiss", `outlook:${ol2}`, "不需要"), "dismiss");
  const m = await get("/api/v1/morning", "MorningRes");
  check(m.outlooks.some((x: any) => Number(x.id) === ol), "today's in 今天");
  return "列表、回看（桌面跟上）、不要了；今天的在「今天」里";
});

await row("#27", "习气与节律：看、认可、不要、改、删、自己加", async () => {
  const cand = Number(db.run("INSERT INTO self_items(kind, text, status, evidence_json, owner_said, first_seen, last_seen, updated_at) VALUES ('rhythm', '虚构：周一下午最累', 'candidate', ?, 0, ?, ?, ?)", JSON.stringify([{ ref: "note:1", date: today }]), now, now, now).lastInsertRowid);
  const cand2 = Number(db.run("INSERT INTO self_items(kind, text, status, evidence_json, owner_said, first_seen, last_seen, updated_at) VALUES ('habit', '虚构：睡前刷手机', 'candidate', '[]', 0, ?, ?, ?)", now, now, now).lastInsertRowid);
  const l = await get("/api/v1/self/items", "SelfItemsRes", {}, { entity: "self_item", key: "items" });
  check(l.items.some((x: any) => Number(x.id) === cand && x.evidence.length === 1), "with evidence");
  okW(await w5("markSelfItem", String(cand), { status: "endorsed", note: "是这样（虚构）" }), "endorse");
  okW(await w5("patchSelfItem", String(cand), { text: "虚构：周一下午两点后最累" }), "edit");
  okW(await w5("dismiss", `self_item:${cand2}`, "不是我"), "drop candidate");
  const mine = okW(await w5("createSelfItem", { kind: "habit", text: "虚构：每天走一万步" }), "create");
  okW(await w5("deleteSelfItem", String(mine.item.id)), "delete");
  await stored("self_item", cand, (x) => x.status === "endorsed" && x.text.includes("两点"), "desk");
  return "带依据的看法：认可、改、候选不要、自己加、删";
});

await row("#28", "解读：列表、一条、可回看的断语；问一卦", async () => {
  const seeded = Number(db.run("INSERT INTO readings(ts, lens, method, profile_version, question, horizon, period, status, reading, requested_by) VALUES (?,?,?,?,?,?,?,?,?,?)",
    now, "liuyao", "day", "v1", "虚构：今天怎么样", "day", today, "done", "虚构：上午宜整理，下午宜少说。", "job").lastInsertRowid);
  const l = await get("/api/v1/readings", "ReadingsRes", {}, { entity: "reading", key: "readings" });
  check(l.readings.some((x: any) => Number(x.id) === seeded), "list");
  await get(`/api/v1/readings/${seeded}`, "ReadingRes");
  const off = await get("/api/v1/lenses", "LensesRes");
  check(/节点不在线/.test(off.lenses.find((x: any) => x.id === "liuyao")?.unavailable ?? ""), "the lens list says why it can't run yet");
  const ask = okW(await w5("askReading", { lens: "liuyao", question: "虚构：这次搬家顺不顺", method: "cast" }), "ask");
  check(ask.reading.status === "queued", "queued");
  const id = Number(ask.reading.id);
  startLensNode();
  await readingOut(id);
  await stored("reading", id, (x) => x.status === "done" && x.claims.length === 1, "desk");
  const got = (await get(`/api/v1/readings/${id}`, "ReadingRes")).reading;
  check(got.reading.includes("地天泰") && got.frozen_hash, "the reading, frozen");
  // I asked, so the result comes back as a turn of its own
  await until(() => !!one("SELECT run_id FROM inbox WHERE source = 'lens' AND source_msg_id = ?", `${id}:done`)?.run_id, 20_000, "the result told where I asked");
  await idle();
  okW(await w5("reviseReading", String(id), { claim_idx: 0, text: "面谈约上了（虚构）", feeling: "resonant" }), "revisit");
  await stored("reading", id, (x) => x.revisits.length === 1, "desk");
  return `列表、一条；节点不在时说明原因、问一卦排着 → 节点连上后经断网 session 出结果（${realCharts ? "插件的起卦脚本" : "替身起卦"}、Claude Code 替身），桌面经流跟上，第 1 条断语回看`;
});

await row("#29", "复盘：列表、一篇（全文、上期对照）", async () => {
  const rv = Number(db.run("INSERT INTO reviews(kind, period, facts, owner_words_json, status, ts) VALUES ('week', '2026-W47', '虚构的上周事实', '[]', 'chatted', ?)", now - 7 * DAY).lastInsertRowid);
  const l = await get("/api/v1/reviews", "ReviewsRes", {}, { entity: "review", key: "reviews" });
  check(l.reviews.some((x: any) => Number(x.id) === rv), "list");
  const one_ = await get(`/api/v1/reviews/${rv}`, "ReviewRes");
  check(one_.review.facts.includes("上周"), "full text");
  return `${l.reviews.length} 篇，一篇带 ${one_.outlooks.length} 条同期前瞻`;
});

await row("#30", "出生信息：表单、改、回滚；盘面", async () => {
  const f0 = await get("/api/v1/self/profile", "ProfileRes");
  const s = await w5("saveProfile", { birth: { calendar: "solar", date: "1991-03-14", time: "07:20", gender: "female", place: "杭州" } }, f0.hash);
  const o = okW(s, "save");
  check(o.changed === true, "changed");
  check(!JSON.stringify(db.all("SELECT diff FROM config_changes WHERE file = 'self.yaml'")).includes("1991"), "config_changes says only that it changed");
  const stale = await w5("saveProfile", { birth: { time: "08:00" } }, f0.hash);
  check(stale.status === 409, `stale ${stale.status}`);
  const f1 = await get("/api/v1/self/profile", "ProfileRes");
  const sha = f1.history?.[f1.history.length - 1]?.sha;
  let back = "没有可回滚的版本";
  if (sha) { const b = await w5("rollbackProfile", sha); back = `回滚 ${b.status}`; check(b.ok || b.status === 404 || b.status === 409, `rollback ${b.status}`); }
  const f2 = await get("/api/v1/self/profile", "ProfileRes");
  okW(await w5("saveProfile", { birth: { calendar: "solar", date: "1991-03-14", time: "07:20", gender: "female", place: "杭州" } }, f2.hash), "save the birth again");
  const ask = okW(await w5("askReading", { lens: "ziwei", question: "虚构：看看工作上的节奏", method: "natal" }), "ask natal");
  const natal = await readingOut(Number(ask.reading.id));
  await idle();
  const charts = await get("/api/v1/self/charts", "ChartsRes");
  const chart = charts.charts.find((c: any) => c.lens === "ziwei" && c.profile_version === natal.profile_version);
  check(chart, `charts ${JSON.stringify(charts).slice(0, 300)}`);
  // what the chart page links to: each file under the chart's directory
  const files = (await get("/api/v1/self/pages", "SelfPagesRes")).pages.map((p: any) => p.path as string).filter((p: string) => p.startsWith(`${chart.path}/`));
  check(files.includes(`${chart.path}/README.md`) && files.length >= 2, `chart files ${files}`);
  for (const path of files) check((await get("/api/v1/self/page", "SelfPageRes", { path })).text.trim().length > 0, `empty ${path}`);
  // the birth data stays out of the task rows and lanes
  const tasks = db.all<{ id: string; goal: string }>("SELECT t.id, t.goal FROM tasks t JOIN kv ON kv.k = 'task.profile:' || t.id WHERE kv.v = 'lens'");
  check(tasks.length >= 2 && tasks.every((t) => !JSON.stringify([t.goal, db.all("SELECT * FROM run_items WHERE lane = ?", `task:${t.id}`)]).includes("1991-03-14")), "no birth date in lens tasks");
  return `存（虚构生日）、旧 hash 409、${back}；问本命盘 → 冻结事实盘（${realCharts ? "插件的排盘脚本" : "替身排盘"}），客户端逐个打开 ${files.length} 个文件；任务行和 lane 里没有生日`;
});

await row("#31", "它自己 › 状态", async () => {
  const o = await get("/api/v1/overview", "OverviewRes");
  const s = await get("/api/v1/status", "StatusRes");
  check(o.today.calls >= 1 && s.relay.connected === true, "numbers");
  return `今天 ${o.today.calls} 次调用、待批 ${o.today.approvals_pending}、健康 ${o.health.length} 行；relay connected`;
});

await row("#33", "dream 上次做了什么", async () => {
  const d0 = await get("/api/v1/dream", "DreamRes");
  check(d0.limits.max_delete === 0.2 && d0.limits.max_add === 6 && d0.limits.archive_days === 90, "limits from jobs.yaml");
  check(!db.kvGet("dream.last"), "no night yet");
  await appendJournal(`虚构：我最近总是熬到一点才睡，第二天很困 ${OWN_MARK}`, { src: "owner@feishu:dm" });
  await appendJournal(`虚构：下周的评审我来主持 ${PEER_MARK}`, { src: `feishu:group:${GROUP}@ou_smkw5peer00001` });
  await idle();
  const at = llm.seen.length;
  okW(await w5("runJob", "dream"), "run dream");
  await until(() => !!db.kvGet("dream.last"), 60_000, "the night recorded");
  const got = toolResults(llm.seen.slice(at).filter((s) => isDream(s.body)).at(-1)?.body ?? {});
  check(got.length === 4, `tool answers ${got.length}`);
  check(!got[0]!.includes(PRACTICE_TAIL) && !got[0]!.includes("静坐"), "R1: dream can't read self/");
  check(got[1]!.includes("好了") && existsSync(join(h.agentHome, PEER_PAGE)), `the person page: ${got[1]!.slice(0, 200)}`);
  check(count("SELECT COUNT(*) n FROM self_items WHERE status = 'candidate' AND text LIKE '%熬到一点%'") === 1, `the candidate: ${got[2]!.slice(0, 200)}`);
  const d = await get("/api/v1/dream", "DreamRes");
  check(d.last && d.last.commits.length === 1 && d.last.notes.length === 1 && d.last.added > 0 && d.last.sent === false, `the night ${JSON.stringify(d.last)}`);
  await until(async () => (await get("/api/v1/jobs", "JobsRes")).jobs.find((x: any) => x.name === "dream")?.last?.outcome === "done", 15_000, "the jobs page says done");
  check((await get("/api/v1/memory/page", "MemoryPageRes", { path: PEER_PAGE })).text.includes("同事乙说"), "the page on the client");
  const told = notices.length;
  okW(await w5("runJob", "dream_diff"), "run dream_diff");
  await until(() => notices.slice(told).some((n) => n.includes("记忆整理")), 15_000, "the morning diff");
  const diff = notices.slice(told).find((n) => n.includes("记忆整理"))!;
  check(!diff.includes(PRACTICE_TAIL) && !diff.includes("熬到一点") && diff.includes("1 处习气"), `the diff: ${diff.slice(0, 400)}`);
  await until(async () => (await get("/api/v1/dream", "DreamRes")).last.sent === true, 15_000, "marked sent");
  return `三个数；现在跑 dream：读 self/ 被拒、建一页人物（「X 说」）、一条节律候选、一条留言 → 客户端看到 ${d.last.commits.length} 提交 +${d.last.added} 行、定时页 done；dream_diff 进管理通知（只有条数，没有 self/ 和候选内容）后 sent`;
});

await row("#34", "体检（周指标）", async () => {
  const r = await get("/api/v1/health", "HealthRes", { weeks: 4 });
  check(r.weeks.length === 4 && r.metrics.length >= 10, "weeks");
  return `${r.weeks.length} 周 × ${r.metrics.length} 项`;
});

await row("#36 #37", "记忆：提交记录、某次提交、回滚；页面、一页、搜索", async () => {
  mkdirSync(join(h.agentHome, "matters"), { recursive: true });
  const g = (...a: string[]) => execFileSync("git", ["-C", h.agentHome, ...a], { encoding: "utf8" });
  writeFileSync(join(h.agentHome, "matters", "smoke-w5.md"), "# 虚构的事\n\n第一版 alpha\n");
  g("add", "-A"); g("-c", "user.name=smoke", "-c", "user.email=smoke@localhost", "commit", "-q", "-m", "matters: smoke-w5 (via console)");
  writeFileSync(join(h.agentHome, "matters", "smoke-w5.md"), "# 虚构的事\n\n第二版 alpha 改过\n");
  g("add", "-A"); g("-c", "user.name=smoke", "-c", "user.email=smoke@localhost", "commit", "-q", "-m", "matters: smoke-w5 again (via dream)");
  const log = await get("/api/v1/memory/log", "MemoryLogRes");
  const sha = log.commits[0].sha;
  const c = await get(`/api/v1/memory/commits/${sha}`, "MemoryCommitRes");
  check(/\+第二版/.test(c.diff ?? ""), "diff");
  const pages = await get("/api/v1/memory/pages", "MemoryPagesRes");
  check(pages.pages.some((p: any) => p.path === "matters/smoke-w5.md"), "pages");
  const page = await get("/api/v1/memory/page", "MemoryPageRes", { path: "matters/smoke-w5.md" });
  check(page.text.includes("第二版"), "page");
  const s = await get("/api/v1/memory/search", "MemorySearchRes", { q: "改过" });
  okW(await w5("rollbackMemory", sha), "rollback");
  check(readFileSync(join(h.agentHome, "matters", "smoke-w5.md"), "utf8").includes("第一版"), "rolled back");
  return `${log.commits.length} 次提交、diff、页面 ${pages.pages.length}、搜到 ${s.hits.length}、回滚生效`;
});

await row("#38", "用量：按天按档、按请求方、按模型、按设备和来源", async () => {
  const u = await get("/api/v1/usage", "UsageRes", { days: 7 });
  check(JSON.stringify(u).includes("claude-fake-chat"), "by model");
  return "按天按档、按模型有数";
});

await row("#39", "模型：各档、端点、预算；换某档模型", async () => {
  const m = await get("/api/v1/models", "ModelsRes");
  check(!JSON.stringify(m).includes(FAKE_KEY), "no key value");
  const r = okW(await w5("setTierModel", "light", "claude-fake-light-2", m.hash), "set tier");
  check(readFileSync(join(h.config, "models.yaml"), "utf8").includes("claude-fake-light-2"), "written");
  okW(await w5("setTierModel", "light", "claude-fake-light", (await get("/api/v1/models", "ModelsRes")).hash), "set back");
  return `${m.tiers.length} 档、${m.endpoints.length} 个端点、钥匙只给名字；换 light 档再换回${r.widened?.length ? `（放宽 ${r.widened}）` : ""}`;
});

await row("#41 #42 #44", "配置：文件列表、原文编辑（比 hash）、回滚、改动记录", async () => {
  const l = await get("/api/v1/config", "ConfigListRes");
  check(l.files.some((x: any) => x.file === "jobs.yaml" || x.name === "jobs.yaml"), `files ${JSON.stringify(l.files).slice(0, 200)}`);
  const raw = await get("/api/v1/config/gate.yaml", "ConfigRawRes");
  const narrower = raw.yaml.replace("proactive_daily_cap: 50", "proactive_daily_cap: 40");
  const s = await ctl("cfgsave", { dev: "phone", file: "gate.yaml", yaml: narrower, hash: raw.hash });
  check(s.first.kind === "saved", `save ${JSON.stringify(s.first)}`);
  const stale = await ctl("cfgsave", { dev: "phone", file: "gate.yaml", yaml: narrower, hash: raw.hash });
  check(stale.first.kind === "stale", `stale ${stale.first.kind}`);
  const ch = await get("/api/v1/config/changes", "ConfigChangesRes");
  check(ch.changes.some((x: any) => x.file === "gate.yaml"), "changes");
  const after = await get("/api/v1/config/gate.yaml", "ConfigRawRes");
  check(Array.isArray(after.history) && after.history.length > 0, `gate.yaml history missing: ${JSON.stringify(after.history)}`);
  const sha = after.history[1]?.sha ?? after.history.at(-1)?.sha;
  check(typeof sha === "string" && sha.length > 0, "gate.yaml rollback target sha missing");
  const b = await w5("rollbackConfig", "gate.yaml", sha);
  let rb: string;
  if (b.ok) {
    rb = "回滚 200";
  } else {
    check(b.status === 409 && Array.isArray(b.body?.need_ack) && b.body.need_ack.length > 0, `rollback failed: ${b.status} ${b.error ?? JSON.stringify(b.body)}`);
    okW(await w5("rollbackConfig", "gate.yaml", sha, b.body.need_ack), "rollback with ack");
    rb = "回滚 409（放宽要确认）→ 确认后 200";
  }
  return `${l.files.length} 个文件；原文存、旧 hash → stale；改动记录有 gate.yaml；${rb}`;
});

await row("#43", "配置：表单（预览、放宽要确认）", async () => {
  // ProfileRes is aliased to FormPayload in protocol/api/ledgers.ts (smoke-client.ts registers *Res schemas)
  const form = await get("/api/v1/config/jobs.yaml/form", "ProfileRes");
  check(form.file === "jobs.yaml" && form.spec?.file === "jobs.yaml", `jobs.yaml form invalid: ${JSON.stringify(form).slice(0, 200)}`);
  const raw = await get("/api/v1/config/jobs.yaml", "ConfigRawRes");
  const wider = raw.yaml.replace("max_delete: 0.2", "max_delete: 0.6");
  const s = await ctl("cfgsave", { dev: "phone", file: "jobs.yaml", yaml: wider, hash: raw.hash, tick: true });
  check(s.first.kind === "need_ack" && s.first.keys.length >= 1, `first ${JSON.stringify(s.first)}`);
  check(s.second?.kind === "saved", `second ${JSON.stringify(s.second)}`);
  const fp = await getRaw("/api/v1/config/gate.yaml/form", "ProfileRes");
  check(fp.ok, `gate.yaml form GET failed: ${fp.ok ? "" : `${fp.status} ${fp.error}`}`);
  check(fp.data?.file === "gate.yaml" && fp.data?.spec?.file === "gate.yaml", `gate.yaml form invalid`);
  return `放宽 max_delete → 409 need_ack [${s.first.keys}] → 勾上再发 → 存了；表单 GET 过`;
});

await row("#45", "群：列表、开关（放宽要确认）", async () => {
  const g = await get("/api/v1/groups", "GroupsRes");
  check(g.groups.some((x: any) => x.id === GROUP), "listed");
  // a group not in groups.yaml already listens at the default (always): narrow it first, then widening needs the tick
  okW(await w5("setGroupMode", GROUP, "off"), "narrow");
  check(/activation: disabled/.test(readFileSync(join(h.config, "groups.yaml"), "utf8")), "groups.yaml off");
  const r1 = await w5("setGroupMode", GROUP, "always");
  check(r1.status === 409, `widening refused first (${r1.status})`);
  const r2 = okW(await w5("setGroupMode", GROUP, "always", true), "with ack");
  check(r2.widened === true, "widened");
  okW(await w5("setGroupMode", GROUP, "mention"), "narrow again");
  return "列表；关掉不用确认；再开到 always 先 409、勾了再发生效；收回到 @ 不用确认";
});

await row("#46", "信息源：列表、上次结果、现在跑", async () => {
  const s = await get("/api/v1/sources", "SourcesRes");
  const src = s.sources.find((x: any) => x.id === "smoke-cmd");
  check(src && src.missing.includes("SMOKE_W5_MISSING"), "missing key names");
  okW(await w5("runSource", "smoke-cmd"), "run");
  await until(async () => (await get("/api/v1/sources", "SourcesRes")).sources.find((x: any) => x.id === "smoke-cmd")?.last != null, 15_000, "a last result");
  const after = (await get("/api/v1/sources", "SourcesRes")).sources.find((x: any) => x.id === "smoke-cmd");
  return `缺的钥匙只给名字；现在跑 → 上次结果 ok=${after.last.ok}（Linux 主上 command 源拒跑，照记）`;
});

await row("#47", "早报 → 「今天」", async () => {
  await until(async () => (await get("/api/v1/morning", "MorningRes")).brief !== null, 20_000, "the brief");
  const first = (await get("/api/v1/morning", "MorningRes")).brief.run_id;
  // the day's cast the way the morning has it: lens_day, then the brief carries the reading
  okW(await w5("runJob", "lens_day"), "run lens_day");
  const cast = () => one("SELECT id FROM readings WHERE requested_by = 'job' AND horizon = 'day' AND period = ? AND status = 'done' AND frozen_hash IS NOT NULL", today);
  await until(() => !!cast(), 90_000, `today's cast ${lensOut.slice(-4).join(" | ")}`);
  await idle();
  const at = llm.seen.length;
  okW(await w5("runJob", "morning"), "run morning");
  await until(() => llm.seen.slice(at).some((s) => { const { ask } = turnOf(s.body); return ask.includes("【早报") && ask.includes("今日一卦") && ask.includes("地天泰"); }), 30_000, "the brief's prompt carries today's cast");
  let m: any;
  await until(async () => { m = await get("/api/v1/morning", "MorningRes"); return m.brief.run_id !== first && one("SELECT status FROM runs WHERE id = ?", m.brief.run_id)?.status === "done"; }, 30_000, "the new brief in 今天");
  check(m.readings.some((x: any) => Number(x.id) === Number(cast()!.id) && x.status === "done"), "today's reading in 今天");
  const run = await get(`/api/v1/runs/${m.brief.run_id}`, "RunRes");
  check(JSON.stringify(run.items).includes("今天的事都在下面"), "the brief's text");
  lensNode?.kill("SIGTERM");
  return `现在跑 lens_day → 今日一卦进解读账本；现在跑 morning → 提示里带这一卦，「今天」换到新早报（全文可打开）、readings ${m.readings.length}、留意 ${m.outlooks.length}、待整理 ${m.tidy_pending}、建议 ${m.suggestions_new}`;
});

await row("#48 #49", "建议：去做、不要了；驳回过的：看、撤销", async () => {
  const s1 = Number(suggest({ text: "虚构：给老同学回个电话", opener: "帮我想想怎么开口" }).id);
  const s2 = Number(suggest({ text: "虚构：周末整理书架" }).id);
  const l = await get("/api/v1/suggestions", "SuggestionsRes", {}, { entity: "suggestion", key: "suggestions" });
  check(l.suggestions.length >= 2, "listed");
  const a = okW(await w5("actSuggestion", String(s1)), "act");
  check(a.input_id, "the opener went in as my input");
  okW(await w5("dismiss", `suggestion:${s2}`, "不需要"), "dismiss");
  await stored("suggestion", s2, (x) => x.status === "dismissed", "desk");
  const d = await get("/api/v1/dismissals", "DismissalsRes");
  const mine = d.dismissals.find((x: any) => x.ref === `suggestion:${s2}`);
  check(mine, "in 不再提的");
  okW(await w5("liftDismissal", String(mine.id)), "lift");
  return `去做（开场白进了主线程 input ${a.input_id}）、不要了、在「不再提的」里、撤销`;
});

await row("#51", "互参、对不上", async () => {
  const id = submitCrosscheck({ kind: "ad_hoc", question: "虚构：要不要换工作", sources: [{ slot: "facts", refs: [`note:${noteId}`] }, { slot: "mine", refs: [] }],
    agreements: "都说现在不急", disputes: [{ a: { ref: "msg:x1", date: dayStr(-20) }, b: { ref: `note:${noteId}`, date: today }, note: "说法相反" }] });
  const l = await get("/api/v1/crosschecks", "CrosschecksRes", {}, { entity: "crosscheck", key: "crosschecks" });
  check(l.crosschecks.some((x: any) => Number(x.id) === id), "listed");
  check((await get("/api/v1/disagreements", "DisagreementsRes")).disputes.length >= 1, "a dispute");
  okW(await w5("reviseCrosscheck", String(id), { feeling: "resonant", text: "对（虚构）" }), "revisit");
  check((await get("/api/v1/disagreements", "DisagreementsRes")).disputes.length === 0, "dispute settled");
  return "列表、对不上 1 条 → 回看后清掉";
});

await row("#52 #53", "功课；self/ 下其余文件", async () => {
  const pages = await get("/api/v1/self/pages", "SelfPagesRes");
  check(pages.pages.some((p: any) => p.path === "self/practice.md"), "pages");
  const p = await get("/api/v1/self/page", "SelfPageRes", { path: "self/practice.md" });
  check(p.text.includes(PRACTICE_TAIL), "whole on the client");
  const text = `${p.text}第四行：每周日晚上复盘（虚构）。\n`;
  okW(await w5("putSelfPage", "self/practice.md", text, p.hash), "put");
  const stale = await w5("putSelfPage", "self/practice.md", `${text}x\n`, p.hash);
  check(stale.status === 409, `stale ${stale.status}`);
  const g = await get("/api/v1/self/page", "SelfPageRes", { path: "self/guidance-notes.md" });
  check(g.text.includes("虚构心得第8条"), "other page whole");
  return `${pages.pages.length} 页；功课整份、改、旧 hash 409；其余页整份`;
});

await row("#55", "提醒（到点再看一眼）", async () => {
  const due = Date.now() + 60 * 60_000;
  const tid = addFollowup({ lane: "feishu:dm:owner", turn: { channel: "feishu", lane: "feishu:dm:owner", surface: "feishu:dm", chat: DM, src: "owner@feishu" } as any, due, note: "虚构：问打样到了没", by: "owner" });
  db.run("SELECT 1"); // the change_log trigger already fired
  await stored("timer", tid, (t) => t.note === "虚构：问打样到了没");
  const m = await get("/api/v1/morning", "MorningRes");
  const sameDay = localStamp(due).slice(0, 10) === today;
  check(!sameDay || m.timers.some((t: any) => Number(t.id) === tid), "today's in 今天");
  return `实体 timer 经流到手机；「今天」里 ${m.timers.length} 条`;
});

// ═══ P6: the three body inputs, from the client ═══
let bodyNoteRows = 0;
await row("#54 / P6", "身体：一句话、体检报告、Health Connect（关着一条不读）", async () => {
  // Health Connect off by default: the phone's HealthSync reads nothing, the hub stores nothing
  const b0 = await get("/api/v1/body", "BodyRes", {}, { entity: "body", key: "entries" });
  check(b0.sync.on === false, "off by default");
  const s0 = await ctl("hc", { dev: "phone", do: "sync" });
  check(s0.r.ok === false && s0.calls.permission === 0 && s0.calls.readDays === 0, `read while off ${JSON.stringify(s0)}`);
  const forced = await w5("bodySyncDays", { days: [{ date: today, metrics: { steps: 1234 } }] });
  check(forced.status === 409, `days refused while off (${forced.status})`);
  check(count("SELECT COUNT(*) n FROM body_entries") === 0, "nothing stored");
  // 1. a sentence
  const n = okW(await w5("bodyNote", { kind: "symptom", summary: "虚构：这周肩颈一直发紧" }, today), "note");
  check(n.body.confirmed === true && n.body.source === "owner_chat", "booked at once");
  await stored("body", n.body.id, (x) => x.summary.includes("肩颈"), "desk");
  // 2. a checkup PDF in three chunks (≈1.2 MB through the relay): parsed, unconfirmed until I confirm
  const parsed = () => llm.seen.map((s) => checkupBlock(s.body)).filter(Boolean);
  const pdf = Buffer.concat([Buffer.from("%PDF-1.4\n% 虚构体检报告\n"), randomBytes(1_200_000)]);
  const up = await ctl("upload", { dev: "phone", name: "checkup.pdf", mime: "application/pdf", b64: pdf.toString("base64") }, 60_000);
  check(up.r.ok && up.r.body.confirmed === false && up.chunks === 3, `upload ${JSON.stringify(up).slice(0, 300)}`);
  check(up.r.body.summary === CHECKUP.summary && parsed().at(-1) === "document", `the PDF read as a document: ${up.r.body.summary}`);
  const priv = join(h.root, "private", "body");
  check(readdirSync(priv).some((x) => !x.startsWith(".")) && (statSync(priv).mode & 0o777) === 0o700, "the original in the owner-only area 0700");
  const saved = readdirSync(priv).filter((x) => x.endsWith(".pdf")).map((x) => readFileSync(join(priv, x)));
  check(saved.some((b) => b.equals(pdf)), "the bytes arrived whole");
  check(!existsSync(join(h.agentHome, "self", "body")), "nothing in self/body/ before I confirm");
  const c = okW(await w5("confirmBody", String(up.r.body.id), {}), "confirm");
  check(c.body.confirmed === true && c.body.summary === CHECKUP.summary && readdirSync(join(h.agentHome, "self", "body")).length === 1, "booked into self/body/ as parsed");
  // a photo, the way the camera hands it over (base64), fixed before I confirm
  const png = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), randomBytes(4000)]);
  const shot = await ctl("upload", { dev: "phone", name: "checkup.png", mime: "image/png", b64: png.toString("base64") }, 60_000);
  check(shot.r.ok && shot.r.body.confirmed === false && shot.r.body.summary === CHECKUP.summary && parsed().at(-1) === "image", `photo ${JSON.stringify(shot).slice(0, 300)}`);
  const c2 = okW(await w5("confirmBody", String(shot.r.body.id), { summary: "虚构：血糖复查后正常", metrics: { glucose: 5.1 } }), "confirm the photo");
  const booked = readdirSync(join(h.agentHome, "self", "body")).map((x) => readFileSync(join(h.agentHome, "self", "body", x), "utf8"));
  check(c2.body.confirmed === true && booked.length === 2 && booked.some((t) => t.includes("血糖复查后正常")), "booked with my fix");
  // a throwaway entry deleted from the client
  const n2 = okW(await w5("bodyNote", { kind: "note", summary: "虚构：记错了的一条" }, today), "note 2");
  okW(await w5("deleteBody", String(n2.body.id)), "delete");
  // 3. Health Connect: on (the hub first, then permission, then read) → days → off → reads nothing again
  const on = await ctl("hc", { dev: "phone", do: "on" });
  check(on.r.ok && on.r.saved >= 14 && on.calls.permission === 1 && on.calls.readDays >= 1, `on ${JSON.stringify(on)}`);
  const daily = count("SELECT COUNT(*) n FROM body_entries WHERE kind = 'daily_summary'");
  const again = await ctl("hc", { dev: "phone", do: "sync" });
  check(again.r.ok && count("SELECT COUNT(*) n FROM body_entries WHERE kind = 'daily_summary'") === daily, "a resync adds no rows");
  const off = await ctl("hc", { dev: "phone", do: "off" });
  check(off.r.ok, "off");
  const reads = (await ctl("hc", { dev: "phone", do: "sync" })).calls;
  check(reads.readDays === again.calls.readDays && reads.permission === again.calls.permission, `read after off ${JSON.stringify(reads)}`);
  check((await w5("bodySyncDays", { days: [{ date: today, metrics: { steps: 1 } }] })).status === 409, "hub refuses after off");
  bodyNoteRows = count("SELECT COUNT(*) n FROM body_entries");
  return { state: "待测（真机）", note: `一句话、PDF 三片上传 → 按 document 解析 → 确认入账；照片按 image 解析 → 改过再确认；删一条；HC 关时 0 次权限 0 次读、主拒、0 行，开后 ${daily} 天、重同步不加行、关后不再读。只差安卓的选文件、拍照、Health Connect 原生模块（真机）` };
});

// ═══ acceptance items 2–6 ═══
await row("A2", "P6：三条身体输入都入账；Health Connect 关着一条不读", async () => {
  check(results.find((r) => r.n === "#54 / P6")?.state !== "✗", "see #54");
  const kinds = db.all<{ kind: string; n: number }>("SELECT kind, COUNT(*) n FROM body_entries GROUP BY kind");
  return `body_entries ${bodyNoteRows} 行：${kinds.map((k) => `${k.kind} ${k.n}`).join("、")}`;
});

await row("A3", "R1：定时任务触发的复盘读不到 self/ 全文；私聊、客户端能", async () => {
  // the week review, started from the client's 现在跑 (src job@review_week, like its timer)
  let at = llm.seen.length;
  const runsBefore = count("SELECT COUNT(*) n FROM runs");
  okW(await w5("runJob", "review_week"), "runJob review_week");
  await until(() => !!turnWith(at, 2), 30_000, "the review run's two tool answers");
  const reviewReqs = seenSince(at).filter((s) => s.includes("周复盘"));
  const [viaMemory = "", viaSelf = ""] = toolResults(turnWith(at, 2)!.body);
  check(!viaMemory.includes(PRACTICE_TAIL), `memory_read in the review run got the whole page: ${viaMemory.slice(0, 200)}`);
  check(!viaSelf.includes(PRACTICE_TAIL), `self_page in the review run got: ${viaSelf.slice(0, 200)}`);
  check(reviewReqs.length >= 1 && reviewReqs.every((s) => !s.includes("虚构心得第5条") && !s.includes(PRACTICE_TAIL)), "the review prompt has self/ only as a line or two");
  const rvTurn = one("SELECT turn_ctx_json FROM inbox WHERE source = 'job' AND source_msg_id LIKE 'review_week:%' ORDER BY id DESC LIMIT 1");
  const rv = { src: (JSON.parse(String(rvTurn?.turn_ctx_json ?? "{}")) as { src?: string }).src };
  check(rv.src === "job@review_week", `the review's turn src ${rv.src}`);
  // my Feishu DM: whole. The review ran in the DM lane; a DM while it still runs joins that turn (03 插话) and the
  // turn stays a timer one, so wait for it to end first
  await until(() => count("SELECT COUNT(*) n FROM runs WHERE lane = 'feishu:dm:owner' AND status = 'running'") === 0, 20_000, "the review run ended");
  at = llm.seen.length;
  dm(READ_ASK);
  await until(() => !!turnWith(at, 1), 20_000, "the DM run's tool answer");
  const dmGot = toolResults(turnWith(at, 1)!.body).join("\n");
  check(dmGot.includes(PRACTICE_TAIL), `DM got: ${dmGot.slice(0, 200)}`);
  // a client thread: whole
  at = llm.seen.length;
  await say(READ_ASK);
  const cGot = toolResults(turnWith(at, 1)?.body ?? {}).join("\n");
  check(cGot.includes(PRACTICE_TAIL), `client thread got: ${cGot.slice(0, 200)}`);
  return `复盘 run（src ${rv?.src ?? "?"}）：memory_read 得「${viaMemory.replace(/\s+/g, " ").slice(0, 60)}」、self_page 得「${viaSelf.replace(/\s+/g, " ").slice(0, 40)}」，提示里没有全文；私聊、客户端线程 self_page 整份（runs +${count("SELECT COUNT(*) n FROM runs") - runsBefore}）`;
});

// set by A4 once the veto went through; A4' checks every request from there to the end
let vetoAt = -1;
await row("A4", "一条学到的被我否掉后不再出现在提示里", async () => {
  check(learnedBefore, "it was in the prompt before");
  await get("/api/v1/learned", "LearnedRes", {}, { entity: "learned", key: "items" });
  const v = okW(await w5("veto", String(lid), "虚构理由"), "veto");
  check(v.learned.status === "vetoed", "vetoed");
  await stored("learned", lid, (x) => x.status === "vetoed", "desk");
  const at = llm.seen.length;
  await say("那明天上午呢（虚构）");
  dm("明天上午呢（虚构）");
  await until(() => llm.seen.length >= at + 2, 20_000, "two more requests");
  check(addLearned(db, { kind: "insight", text: NOTE, src: ["again"], visibility: "shared" }) === null, "can't be written back");
  for (const o of [{ personal: true, mine: true }, { personal: false, mine: true }, { personal: false, mine: false }]) check(!learnedSection(db, o).includes(NOTE), "no prompt section");
  vetoAt = at;
  return "否决前在主对话提示里；否决后客户端线程、私聊的请求里都没有，也写不回来（后面所有请求在收尾时再查一次）";
});

await row("A5 / #35 #50", "提案卡：出来、批、上线、两周后复查卡、一键回滚", async () => {
  const T = "tuning/triage.md";
  const before = tunedRaw(T);
  const NEW = `${before}虚构规则：周报群只起草不提醒\n`;
  const { ids } = fileProposals(db, "r_smoke_w5", [{ tier: "B", target: T, problem: "周报群提醒太多（虚构）", change: "周报群改成只起草", evidence: ["s1"], new_content: NEW }]);
  const pid = ids[0]!;
  const l = await get("/api/v1/proposals", "ProposalsRes", {}, { entity: "proposal", key: "proposals" });
  check(l.proposals.some((x: any) => Number(x.id) === pid), "the card is on the client");
  await get(`/api/v1/proposals/${pid}`, "ProposalRes");
  okW(await w5("decideProposal", String(pid), { action: "approve" }), "approve");
  const p = () => one("SELECT * FROM proposals WHERE id = ?", pid)!;
  await until(() => p().status === "live", 15_000, "live");
  check(tunedRaw(T) === NEW, "agent-home has it");
  await stored("proposal", pid, (x) => x.status === "live", "desk");
  check(lookBack(db, Number(p().applied_at) + REVIEW_AFTER - 60_000) === 0, "no look-back before two weeks");
  check(lookBack(db, Number(p().applied_at) + REVIEW_AFTER) === 1, "the two-week look-back card");
  const rbId = Number(p().rollback_approval_id);
  await stored("approval", rbId, (a) => a.kind === "rollback" && a.status === "pending");
  okW((await ctl("decide", { dev: "phone", approval: String(rbId), action: "approve", wait: 20_000 })).result, "one-click rollback");
  await until(() => p().status === "rolled_back", 15_000, "rolled back");
  check(tunedRaw(T) === before, "the file is as it was");
  const ls = await get("/api/v1/learned", "LearnedRes");
  return `提案 #${pid} 客户端批 → live（${String(p().applied_sha).slice(0, 8)}）→ 注入时钟 +14 天复查卡 #${rbId} → 手机一键回滚 → 文件复原；学到的页 ${ls.items.length} 条`;
});

await row("A6 / #40", "密钥只写不读：客户端 PUT 后到处找不到", async () => {
  const list0 = await get("/api/v1/secrets", "SecretsRes");
  const put = okW(await w5("setSecret", "SMOKE_W5_KEY", SECRET), "PUT");
  check(put.set === true && !JSON.stringify(put).includes(SECRET), "the answer has no value");
  check(readFileSync(h.secrets, "utf8").includes(`SMOKE_W5_KEY="${SECRET}"`), "secrets.env has it (written quoted)");
  check((statSync(h.secrets).mode & 0o777) === 0o600, "0600");
  const list = await get("/api/v1/secrets", "SecretsRes");
  check(list.secrets.some((s: any) => s.name === "SMOKE_W5_KEY" && s.set) && !JSON.stringify(list).includes(SECRET), "listed by name");
  await sleep(500);
  const needle = Buffer.from(SECRET);
  const hits: string[] = [];
  // every file of the home but secrets.env and the code: the db and its WAL, logs, blobs, agent-home, config, staging…
  const walk = (d: string) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      const p = join(d, e.name);
      if (e.isDirectory()) { if (p !== join(h.root, "app")) walk(p); continue; }
      if (!e.isFile() || p === h.secrets) continue;
      try { if (readFileSync(p).includes(needle)) hits.push(relative(h.root, p)); } catch { /* unreadable socket etc. */ }
    }
  };
  walk(h.root);
  const scanned = readdirSync(dirname(h.db)).filter((x) => x.startsWith(basename(h.db))).length;
  check(hits.length === 0, `found in ${hits.join(", ")}`);
  for (const { name } of db.all<{ name: string }>("SELECT name FROM sqlite_master WHERE type = 'table'"))
    check(!JSON.stringify(db.all(`SELECT * FROM "${name}"`)).includes(SECRET), `table ${name}`);
  check(!logLines.join("\n").includes(SECRET), "hub log");
  check(!relayLog.join("\n").includes(SECRET), "relay log");
  check(!notices.join("\n").includes(SECRET) && notices.some((n) => n.includes("SMOKE_W5_KEY")), "admin notice names it only");
  for (const dv of ["phone", "desk"]) check(!(await ctl("dump", { dev: dv })).text.includes(SECRET), `${dv}: store / write layer`);
  const del = okW(await w5("clearSecret", "SMOKE_W5_KEY"), "DELETE");
  void del;
  check(!readFileSync(h.secrets, "utf8").includes("SMOKE_W5_KEY"), "cleared");
  return `secrets.env 0600 有；home 里其余文件（${scanned} 个 db 文件在内）、各表、change_log、主和中继日志、管理通知、两台客户端的 store 和写层都没有；清掉生效（之前 ${list0.secrets.length} 个名字）`;
});

// the veto, once more over everything the model saw since
await row("A4'", "否决后到收尾，模型看到的每个请求里都没有那条", async () => {
  check(vetoAt >= 0, "A4 didn't get to the veto");
  // one more turn now that the proposal went live and back and a secret came and went
  await say("最后再问一句（虚构）");
  const after = seenSince(vetoAt);
  check(after.length >= 3 && after.every((s) => !s.includes(NOTE)), `${after.filter((s) => s.includes(NOTE)).length} of ${after.length} carry it`);
  return `否决后 ${after.length} 个请求（客户端线程两轮、私聊一轮），没有一个带那条`;
});

// ── the table ──
cleanup();
await hub.close().catch(() => {});
const bad = results.filter((r) => r.state === "✗");
console.log(`\n${results.length} 步：过 ${results.filter((r) => r.state === "过").length}、待测（真机）${results.filter((r) => r.state === "待测（真机）").length}、✗ ${bad.length}`);
console.log(`home ${h.root}, port ${PORT}`);
process.exit(bad.length ? 1 : 0);
