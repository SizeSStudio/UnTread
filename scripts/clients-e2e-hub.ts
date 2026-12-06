// The hub side of the clients' end-to-end test (clients/app/test/e2e.test.ts), as a child process because clients/
// may not import hub/. Nothing here is a stand-in: W2a's relay (relay/src/relay.ts) on a loopback port, the hub's
// RelayLink and Session (hub/src/link/), W2b's /api/v1 dispatcher and pump, on a throwaway home. The test's client
// connects with a real WebSocket to ws://127.0.0.1:<port>/v1/peer (06: ws:// only on loopback). Fictional data only.
// W4: W4a's task engine and node registry are real too; only the node is a fake (FakeNode below, as in hub/test/
// tasks.test.ts): it registers with /node/v1/hello, answers the hub's requests down, and posts its events and
// permission requests through the same dispatcher a node's connection would.
//
// stdin / stdout: one JSON per line. The test sends { id, cmd, ... }; this answers { id, ... }. First line out:
// { ready: true, port }.
import { createHash, randomBytes } from "node:crypto";
import { createInterface } from "node:readline";
import { startRelay, type Relay } from "../relay/src/relay.ts";
import { DEFAULT_LIMITS, type RelayConf } from "../relay/src/config.ts";
import { createApi } from "../hub/src/api/index.ts";
import { authorize } from "../hub/src/link/roles.ts";
import { loadOrCreateHubKey } from "../hub/src/link/keys.ts";
import { RelayLink } from "../hub/src/link/relay-link.ts";
import { createInvite } from "../hub/src/link/pairing.ts";
import { removeDevice } from "../hub/src/link/devices.ts";
import { ingest } from "../hub/src/inbox.ts";
import { itemEnd, itemStart, itemUpsertPlan } from "../hub/src/items.ts";
import { handleApprovalDeliverySettled, submitApproval } from "../hub/src/approvals.ts";
import { Outbox } from "../hub/src/outbox.ts";
import { registerChannel, unregisterChannel } from "../hub/src/channels/registry.ts";
import { ensureMainThread } from "../hub/src/api/writes.ts";
import { ambientHome } from "../hub/test/helpers.ts";
import type { Req, Res } from "../protocol/frames.ts";
import { PROTOCOL } from "../protocol/version.ts";
import { normalizePlanSteps } from "../protocol/plan.ts";
import type { DispatchCaller } from "../hub/src/api/index.ts";
import type { NodePeer } from "../hub/src/link/session.ts";
import { NodeRegistry } from "../hub/src/tasks/nodes.ts";
import { TaskEngine } from "../hub/src/tasks/engine.ts";
import { nodeRoutes } from "../hub/src/tasks/node-api.ts";
import { nodeTools } from "../hub/src/tasks/tools.ts";
import { allTools } from "../hub/src/tools/registry.ts";
import { registerBuiltinTools } from "../hub/src/tools/builtin.ts";
import { loadAll, useConfigDir } from "../hub/src/config/load.ts";
import { refreshKnown } from "../hub/src/tools/redact.ts";
import { setAdminSink } from "../hub/src/notify.ts";
import { refreshAgyDetection } from "../hub/src/runner/agy-acp.ts";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { crc32, deflateSync } from "node:zlib";
import { Dispatcher } from "../hub/src/dispatch.ts";
import { callTool, toolNamed } from "../hub/src/tools/registry.ts";
import { registerTaskTools, setTaskRuntime } from "../hub/src/tools/tasks.ts";
import type { Runner, RunOpts, RunResult } from "../hub/src/runner/types.ts";

const { h, db } = await ambientHome("clients-e2e", { "people.yaml": "owner:\n  name: 小测\n  ids:\n    github: demo-owner\n" });
useConfigDir(h.config); loadAll(); refreshKnown();
if (!allTools().length) registerBuiltinTools();
setAdminSink(() => {}); // admin notices would go to a channel; there is none here
ensureMainThread(db); // as hub/src/main.ts does on start: the desktop's sidebar shows 主对话 from the first bootstrap
let pumpItem: ((run: string, lane: string, e: never) => void) | null = null;
const nodes = new NodeRegistry({ db, hubSha: () => "e2esha", tools: nodeTools });
const engine = new TaskEngine({ db, h, nodes, onItem: (run, lane, e) => pumpItem?.(run, lane, e as never) });
// 设置 › 主节点 › 加一台 reads GET /api/v1/status; `relay_remote` adds S7-M2's relay.remote (#211) to it the way a hub
// with a remote relay reports it. The invite route below is this repo's (it does not know `device` yet).
let relayRemote: { enabled: boolean; connected: boolean } | null = null;
const startedAt = Date.now();
const api = createApi({
  db, blobs: h.blobs, home: h, hubSha: () => "e2esha", authorize, pump: { tickMs: 20, beatMs: 200 },
  tasks: engine, node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
  // the settings' config writes (S5's 模型与档位 saves models.yaml through them), on the throwaway home
  itself: { writes: { agentHome: h.agentHome, secretsFile: h.secrets, keysDir: h.keys } },
  status: () => ({
    version: "e2e", hub_sha: "e2esha", protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
    hub_key_fingerprint: hubKey.fingerprint, hub_pk: hubKey.publicB64u, started_at: startedAt, db_version: db.userVersion(),
    relay: { enabled: true, connected: link?.connected ?? false, ...(relayRemote ? { remote: relayRemote } : {}) },
  }),
  devices: {
    invite: (role, by) => createInvite(db, { role, created_by: by, hubPk: hubKey.publicB64u, relayUrl: peer, relayEnabled: true }),
    remove: (id, by) => removeDevice(db, id, by, { dropChannels: (d) => link?.dropDevice(d) ?? 0, stopRun: () => {} }),
  },
});
pumpItem = (run, lane, e) => api.pump.onItem(run, lane, e);
api.start();
engine.startLoop(50); // as main.ts does (every second there): answers, steers and timers go out from the loop

type Handler = (body: any, path: string) => { status: number; body?: unknown };
/** The node on the hub's own machine (`local`), faked: answers what the hub asks, posts what a node would. */
class FakeNode implements NodePeer {
  readonly id = "local";
  readonly got: { method: string; path: string; body: any }[] = [];
  steerApplied = true;
  #n = 1;
  #seq = new Map<string, number>();
  on: Record<string, Handler> = {
    "POST /node/v1/sessions": (b) => ({ status: 200, body: {
      session_ref: b.resume_ref ?? `s-${b.task_id}-${b.attempt}`, workdir: b.worktree ? `${b.cwd}/.sbot-wt/${b.task_id}` : b.cwd,
      ...(b.worktree ? { worktree: { path: `${b.cwd}/.sbot-wt/${b.task_id}`, repo: b.worktree.repo, branch: b.worktree.branch } } : {}),
    } }),
    "POST turns": () => ({ status: 200, body: {} }),
    "POST steer": () => ({ status: 200, body: { applied: this.steerApplied } }),
    "POST interrupt": () => ({ status: 200, body: {} }),
    "POST permission": () => ({ status: 200, body: { ok: true } }),
    "DELETE session": () => ({ status: 200, body: { released: true } }),
    "POST /node/v1/worktrees/cleanup": () => ({ status: 200, body: { removed: true } }),
  };
  async request(method: Req["method"], path: string, body: unknown): Promise<Res> {
    this.got.push({ method, path, body });
    const key = this.on[`${method} ${path}`] ? `${method} ${path}`
      : /\/turns$/.test(path) ? "POST turns" : /\/steer$/.test(path) ? "POST steer" : /\/interrupt$/.test(path) ? "POST interrupt"
      : /^\/node\/v1\/permissions\//.test(path) ? "POST permission" : method === "DELETE" ? "DELETE session" : `${method} ${path}`;
    const r = this.on[key]?.(body, path) ?? { status: 404, body: { error: "fake: no route" } };
    return { t: "res", id: 0, status: r.status, ...(r.body === undefined ? {} : { body: r.body }) } as Res;
  }
  caller(): DispatchCaller { return { device_id: this.id, role: "node", peer: this }; }
  post(path: string, body: unknown) { return api.dispatch({ t: "req", id: this.#n++, method: "POST", path, body } as Req, this.caller()); }
  hello(steer: boolean) {
    return this.post("/node/v1/hello", {
      version: PROTOCOL.current, sha: "nodesha0000", os: "linux", agents: [{ kind: "claude", version: "0.0.1" }, { kind: "codex", version: "0.0.2" }],
      capabilities: { claude: { steer, resume: true, permissions: true, ask: true }, codex: { steer: false, resume: true } },
      quotas: { claude: { left: "80%" } }, cwd: "/home/demo", app_version: "0.4.0", sessions: [],
    });
  }
  events(task: string, attempt: number, es: unknown[]) {
    const k = `${task}:${attempt}`, from = this.#seq.get(k) ?? 0;
    this.#seq.set(k, from + es.length);
    return this.post(`/node/v1/tasks/${task}/events`, { attempt, from_seq: from, events: es.map((e, i) => ({ seq: from + i, ts: Date.now(), e })) });
  }
}
const fake = new FakeNode();
const taskRow = (id: string) => db.one<Record<string, unknown>>("SELECT * FROM tasks WHERE id = ?", id);
const hubKey = loadOrCreateHubKey(h.keys);
const token = randomBytes(24).toString("base64url");

const quiet = () => {}; // the relay's log lines would mix into our stdout
const relayConf = (port: number): RelayConf => ({
  listen: { host: "127.0.0.1", port },
  hubs: [{ hub_pk: hubKey.publicB64u, token_hash: createHash("sha256").update(token).digest("hex") }],
  // a test reconnects a lot from one IP and sends a forged code on purpose: don't let the relay's guards ban it
  limits: { ...DEFAULT_LIMITS, conn_per_min: 100_000, auth_fail_max: 1000 },
  trust_proxy: false,
});
let relay: Relay = await startRelay(relayConf(0), quiet);
const port = relay.port;
const peer = `ws://127.0.0.1:${port}/v1/peer`;

let link: RelayLink | null = null;
function linkUp() {
  link = new RelayLink({
    db, hubKey, url: `ws://127.0.0.1:${port}/v1/hub`, token,
    handle: (req, caller, conn) => api.dispatch(req, { ...caller, conn }),
    closed: (conn) => api.closeConn(conn),
  });
  link.start();
}
async function linkDown() { await link?.close(); link = null; }
linkUp();
const until = async (f: () => boolean) => { while (!f()) await new Promise((r) => setTimeout(r, 10)); };
await until(() => link!.connected);

/** A PNG drawn here (no image library): two colour bands and a white square, so a zoom and a tapped point show. */
function demoPng(w: number, hgt: number): Buffer {
  const raw = Buffer.alloc((w * 3 + 1) * hgt);
  for (let y = 0; y < hgt; y++) {
    raw[y * (w * 3 + 1)] = 0;
    for (let x = 0; x < w; x++) {
      const sq = Math.abs(x - w / 2) < w / 8 && Math.abs(y - hgt / 2) < hgt / 8;
      const [r, g, b] = sq ? [255, 255, 255] : y < hgt / 2 ? [40, 90, 200] : [240, 140, 40];
      raw.set([r, g, b], y * (w * 3 + 1) + 1 + x * 3);
    }
  }
  const chunk = (type: string, data: Buffer) => {
    const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
    const td = Buffer.concat([Buffer.from(type, "latin1"), data]);
    const crc = Buffer.alloc(4); crc.writeUInt32BE(crc32(td) >>> 0);
    return Buffer.concat([len, td, crc]);
  };
  const ihdr = Buffer.alloc(13); ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(hgt, 4); ihdr.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", ihdr), chunk("IDAT", deflateSync(raw)), chunk("IEND", Buffer.alloc(0))]);
}

let files: Record<string, string> | null = null;
function demoFiles(): Record<string, string> {
  if (files) return files;
  const dir = mkdtempSync(join(tmpdir(), "ut-e2e-files-"));
  const f = { dir, png: join(dir, "shot.png"), md: join(dir, "notes.md"), html: join(dir, "page.html"), txt: join(dir, "log.txt") };
  writeFileSync(f.png, demoPng(320, 200));
  writeFileSync(f.md, "# 虚构周报（测试用）\n\n本周完成了看文件的演示稿，这一段用来测试点段落引用。\n\n![截图](shot.png)\n\n另见 [演示网页](page.html)。\n");
  writeFileSync(f.html, `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>虚构仪表盘</title>
<h1>虚构仪表盘</h1><p id="js">脚本没运行</p>
<script>const n = Number(localStorage.getItem("opens") || 0) + 1; localStorage.setItem("opens", String(n)); document.getElementById("js").textContent = "脚本已运行，第 " + n + " 次打开";</script>
`);
  writeFileSync(f.txt, "第一段：虚构的运行日志。\n\n第二段：一切正常。\n");
  files = f;
  return f;
}

type Ctl = { id: number; cmd: string; [k: string]: unknown };
const say = (v: unknown) => process.stdout.write(JSON.stringify(v) + "\n");

async function control(c: Ctl): Promise<object> {
  switch (c.cmd) {
    case "invite": return createInvite(db, { role: "client", created_by: "cli", hubPk: hubKey.publicB64u, relayUrl: peer, relayEnabled: true });
    case "relay_remote": relayRemote = c.on ? { enabled: true, connected: c.connected !== false } : null; return {};
    case "say":
      ingest(db, { lane: String(c.lane), kind: "user", source: "feishu", source_msg_id: `om_${randomBytes(6).toString("hex")}`, payload: { text: String(c.text), owner: true } });
      api.pump.kick();
      return {};
    case "run": {
      const run = `r_${Date.now().toString(36)}_${randomBytes(3).toString("hex")}`;
      db.run("INSERT INTO runs(id, lane, role, tier, status, started) VALUES (?, ?, 'main', 'chat', 'running', ?)", run, String(c.lane), Date.now());
      api.pump.kick();
      return { run };
    }
    case "delta": api.pump.onItem(String(c.run), String(c.lane), { k: "delta", text: String(c.text) }); return {};
    case "message":
      itemStart(db, h.blobs, { lane: String(c.lane), run_id: String(c.run), kind: "assistant", status: "done", body: { text: String(c.text) } });
      api.pump.onItem(String(c.run), String(c.lane), { k: "message", text: String(c.text) });
      api.pump.kick();
      return {};
    case "tool_start":
      return { item: itemStart(db, h.blobs, { lane: String(c.lane), run_id: String(c.run), kind: "tool", name: String(c.name), call_id: `call_${randomBytes(3).toString("hex")}`, body: { args: { cmd: "ls" } }, status: "running" }), kick: api.pump.kick() };
    case "tool_end": itemEnd(db, h.blobs, Number(c.item), "done", { args: { cmd: "ls" }, result: "exit 0" }); api.pump.kick(); return {};
    /** a run's plan steps, upserted in place as the dispatcher does (#195); steps: [{ title, status }] */
    case "plan": {
      const steps = normalizePlanSteps(c.steps);
      const status = steps.some((x) => x.status === "pending" || x.status === "in_progress") ? "running" : steps.some((x) => x.status === "failed") ? "error" : "done";
      const item = itemUpsertPlan(db, h.blobs, { lane: String(c.lane), run_id: String(c.run), steps, status });
      api.pump.kick();
      return { item };
    }
    case "end_run": db.run("UPDATE runs SET status = 'done', ended = ? WHERE id = ?", Date.now(), String(c.run)); api.pump.kick(); return {};
    // the network drops: the relay goes away and comes back on the same port; the hub's link re-registers by itself
    case "drop": await relay.close(); relay = await startRelay(relayConf(port), quiet); return {};
    // the hub goes offline (devices get 4404 from the relay) and comes back
    case "offline": if (c.on) await linkDown(); else { linkUp(); await until(() => link!.connected); } return {};
    case "remove": return { removed: !!removeDevice(db, String(c.device_id), "cli", { dropChannels: (d) => link?.dropDevice(d) ?? 0, stopRun: () => {} }) };
    /** S5: put the hub on the agy harness, with a fake `agy` on disk that prints a fictional model list (`agy models`
     *  is what fills the 模型与档位 table's choices). Nothing calls it beyond --version and models: runs here are faked */
    case "agy_harness": {
      const bin = join(h.root, "fake-agy");
      const list = ["fic-alpha\tFiction Alpha", "fic-beta\tFiction Beta", "fic-gamma\tFiction Gamma"].join("\\n");
      writeFileSync(bin, `#!/bin/sh\ncase "$1" in\n  --version) echo "agy 0.0.0-e2e" ;;\n  models) printf '${list}\\n' ;;\nesac\n`, { mode: 0o755 });
      writeFileSync(join(h.config, "models.yaml"), [
        "harness:", "  kind: agy-acp", `  binary: ${bin}`, "  model: fic-alpha", "  thought_level: high",
        "  triage_model: fic-gamma-low", "  tier_models:", "    chat: fic-alpha", "    light: fic-gamma-low", "",
      ].join("\n"));
      loadAll();
      const det = await refreshAgyDetection(bin);
      return { available: det.available, models: det.models.map((m) => m.id) };
    }
    // ── clients/e2e seeds (fictional): an outbound card waiting for me, a task asking me something ────────────
    /** a send card (外发卡) as triage drafts one: as me (user identity) into a fictional group, pending. The hub's
     *  real outbox starts with the first card (not before, so flows that never make one run as they always did); with
     *  no feishu channel here an approved card settles as unrouted, which the clients' delivery line has to say */
    case "send_card": {
      if (!outbox) {
        outbox = new Outbox(db);
        outbox.onSettled((row, st, detail) => handleApprovalDeliverySettled(db, h.blobs, row, st, detail));
        outbox.start(200);
      }
      const chat = String(c.chat_name ?? "演示项目群"), sender = String(c.sender_name ?? "林演示");
      const n = randomBytes(4).toString("hex");
      const id = submitApproval(db, {
        kind: "send", title: String(c.title ?? `回复 · ${chat}`), draft: String(c.draft ?? "收到，周五下午三点前发最终版。"),
        channel: "feishu", as_identity: c.as_identity === "bot" ? "bot" : "user", origin_lane: String(c.lane ?? "triage"), requester: "e2e",
        target: { channel: "feishu", chat_id: `oc_demo_${n}`, message_id: `om_demo_${n}`, in_thread: false, surface: "feishu:group" },
        context: { chat_name: chat, sender_name: sender, trigger_text: String(c.trigger_text ?? "方案什么时候发？"), link: `https://example.invalid/msg/${n}` },
        trigger: { chat: `oc_demo_${n}`, msg_id: `om_demo_${n}`, ts: Date.now() },
      });
      api.pump.kick();
      return { approval_id: id };
    }
    /** a fake feishu channel for approved send cards (nothing leaves the machine): `ok` sends after `delay_ms`,
     *  `awaiting_auth` parks the row as sending-as-me-not-authorised, `off` (default before this command) is no plugin,
     *  so a card settles as unrouted */
    case "feishu_channel": {
      unregisterChannel("feishu");
      const mode = String(c.mode ?? "ok"), delay = Math.max(0, Number(c.delay_ms ?? 0));
      if (mode !== "off") registerChannel({
        id: "feishu", caps: { cards: true },
        async send(o) {
          if (delay) await new Promise((r) => setTimeout(r, delay));
          if (mode === "awaiting_auth") return { ok: false, error: "awaiting_auth:user_auth_missing: 演示：个人身份未授权", await_auth: true };
          return { ok: true, msg_id: `om_demo_sent_${o.id}` };
        },
      });
      return { mode };
    }
    /** 派活 on the fake node as if I had (the node must have said hello) */
    case "task_start": {
      const t = engine.start({ goal: String(c.goal), node: "local", agent: String(c.agent ?? "claude"), ...(c.repo ? { repo: String(c.repo) } : {}), ...(c.origin_lane ? { origin_lane: String(c.origin_lane) } : {}) });
      api.pump.kick();
      return { task: String(t.id) };
    }
    /** 看文件 (08 §触6.4): fictional files in a fresh dir under the system temp dir (an allowed root of local-file) */
    case "files": return demoFiles();
    /** a finished tool call naming files (its args), as a coding agent's Write would leave it */
    case "tool_file": {
      const args = (c.args ?? {}) as Record<string, unknown>;
      const item = itemStart(db, h.blobs, { lane: String(c.lane), run_id: String(c.run), kind: "tool", name: String(c.name ?? "Write"), call_id: `call_${randomBytes(3).toString("hex")}`, body: { args }, status: "running" });
      itemEnd(db, h.blobs, item, "done", { args, result: "ok" });
      api.pump.kick();
      return { item };
    }
    case "state": return {
      online: link?.connected ?? false,
      threads: db.all<{ id: string; lane: string }>("SELECT id, lane FROM threads"),
      devices: db.all<{ id: string; name: string; platform: string }>("SELECT id, name, platform FROM devices"),
      invites_used: db.one<{ n: number }>("SELECT count(*) AS n FROM device_invites WHERE used_at IS NOT NULL")!.n,
    };
    // ── W4: the fake node ────────────────────────────────────────────────────────────────────────────────
    case "node_hello": { const r = await fake.hello(c.steer !== false); api.pump.kick(); return { status: r.status }; }
    case "node_steer": fake.steerApplied = c.applied !== false; return {};
    case "node_events": {
      const t = taskRow(String(c.task));
      const r = await fake.events(String(c.task), Number(t?.attempt ?? 1), c.events as unknown[]);
      api.pump.kick();
      return { status: r.status };
    }
    case "node_permission": {
      const t = taskRow(String(c.task));
      const r = await fake.post("/node/v1/permissions", { task_id: String(c.task), attempt: Number(t?.attempt ?? 1), request_id: String(c.request_id),
        ...(c.kind ? { kind: c.kind } : {}), title: String(c.title), detail: c.detail ?? {}, options: c.options ?? [] });
      api.pump.kick();
      return { status: r.status, ...(r.body as object) };
    }
    /** what the hub sent down to the node, whose `METHOD path` matches */
    case "node_sent": { const re = new RegExp(String(c.re)); return { got: fake.got.filter((g) => re.test(`${g.method} ${g.path}`)) }; }
    // the task id is `task`: `id` is the command's own (it was read from `id` before, which no caller could send)
    case "task": { await engine.idle(); return { task: taskRow(String(c.task)) ?? null }; }
    /** a worktree I can clean, of a task that is over (cancel makes one cleanable in the engine; this is the row) */
    case "worktree_cleanable":
      db.run("INSERT INTO worktrees(node, path, task_id, repo, branch, state, cleanable_at, created_at) VALUES ('local', ?, ?, '/home/demo/repo', ?, 'cleanable', ?, ?)",
        String(c.path), String(c.task), `sbot/${String(c.task)}`, Date.now(), Date.now());
      db.emit("task", String(c.task));
      api.pump.kick();
      return {};
    /** the scripted main agent answers 主对话 from now on (see scriptedRunner) */
    case "main_agent": mainAgentOn(); return {};
    /** tasks, newest first: what the main agent dispatched */
    case "tasks": { await engine.idle(); return { tasks: db.all<Record<string, unknown>>("SELECT id, status, origin_lane, goal, session_ref FROM tasks ORDER BY ts DESC") }; }
    case "quit": await quit(); return {};
    default: return (await s3Control(c)) ?? { error: `unknown ${c.cmd}` };
  }
}

let outbox: Outbox | null = null;

// ── the main agent, scripted (PD-04 派活 / 回告, #186) ─────────────────────────────────────────────────────────────
// The hub's real Dispatcher takes what I type in 主对话 and the engine's task_done wake-ups; only the model is a
// script. It calls the real task_start tool (same column check, origin lane, item rows as a live run), so what the
// client shows comes from the hub's own writes. Off until `main_agent`: other scenes keep their inbox rows unrun.
const ZERO = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
/** 「帮我跑一下演示仓库的测试」→ task_start; a task_done wake-up → a one-line report; anything else → a short echo */
function scriptedReply(input: string): { dispatch?: string; text: string } {
  const done = /【后台任务(完成|失败)】任务 (\S+?)（/.exec(input);
  if (done) {
    const summary = /- (?:交付|错误)摘要：\n([^\n]+)/.exec(input)?.[1]?.trim() ?? "";
    return { text: `后台任务 ${done[2]} ${done[1] === "完成" ? "跑完了" : "失败了"}：${summary}` };
  }
  // turnText: "[hh:mm]<label> text" per row; the last row is what I just said
  const said = (input.trim().split("\n").pop() ?? "").replace(/^\[\d{2}:\d{2}\][^\s]*\s*/, "").trim();
  if (/帮我|派/.test(said)) return { dispatch: said, text: "已经派给后台去跑了，跑完我在这里告诉你。" };
  return { text: `收到：${said}` };
}
const scriptedRunner: Runner = {
  async run(o: RunOpts): Promise<RunResult> {
    const r = scriptedReply(o.input);
    const tools: string[] = [];
    if (r.dispatch) {
      const call_id = `call_${randomBytes(3).toString("hex")}`;
      o.onItem({ k: "tool_start", name: "task_start", call_id });
      const out = await callTool(toolNamed("task_start")!, { goal: r.dispatch, repo: "/home/demo/repo", agent: "claude" }, { ...o.ctx, call_id });
      o.onItem({ k: "tool_end", name: "task_start", call_id, error: out.startsWith("error:") });
      tools.push("task_start");
    }
    o.onItem({ k: "message", text: r.text });
    return { output: r.text, fullText: r.text, session_ref: o.session_ref ?? `s-main-${randomBytes(3).toString("hex")}`, stop: "done", usage: ZERO, tools, undelivered: [] };
  },
  async steer() { return false; },   // a line I type during a run waits for the next round, as with a model that can't take it
};
let dispatcher: Dispatcher | null = null;
function mainAgentOn() {
  if (dispatcher) return;
  registerTaskTools();
  setTaskRuntime({ tasks: engine, nodes });
  dispatcher = new Dispatcher({ db, h, runner: scriptedRunner, nodes, tasks: engine, onItem: (run, lane, e) => api.pump.onItem(run, lane, e) });
  dispatcher.start(100);
}

async function quit() {
  await dispatcher?.stop(2_000);
  outbox?.stop();
  engine.stopLoop();
  await linkDown();
  await relay.close();
  api.stop();
  db.close();
  process.exit(0);
}

// one at a time, in order
let chain = Promise.resolve();
createInterface({ input: process.stdin }).on("line", (line) => {
  const c = JSON.parse(line) as Ctl;
  chain = chain.then(async () => { try { say({ id: c.id, ...(await control(c)) }); } catch (e) { say({ id: c.id, error: String((e as Error).message) }); } });
}).on("close", () => void quit());
say({ ready: true, port });

// ── S3 外发卡可信 (clients/e2e/tests/e3-*): the personal identity and failing sends, all fictional ───────────────
// GET /api/v1/connectors/feishu/status asks lark-cli; here it is a stand-in script (UT_LARK_CLI) that answers
// `--version` and `auth status` from a file, so the harness never runs a real lark-cli and a scene can say whether
// sending as me is authorised. Set before the first command is read (this runs right after the ready line).
const fakeLarkDir = join(h.root, "fake-lark-cli"); // inside the throwaway home
mkdirSync(fakeLarkDir, { recursive: true });
const fakeLarkState = join(fakeLarkDir, "auth-status.json");
const fakeLarkBin = join(fakeLarkDir, "lark-cli");
const larkStatus = (ready: boolean) => JSON.stringify({
  identities: { bot: { status: "ready" }, ...(ready ? { user: { status: "ready", userName: "小测" } } : {}) },
});
writeFileSync(fakeLarkState, larkStatus(true));
writeFileSync(fakeLarkBin, [
  "#!/bin/sh",
  "# clients/e2e stand-in for lark-cli: answers only --version and auth status; sends nothing anywhere",
  'case "$1 $2" in',
  '  "--version "*) echo "lark-cli 0.0.0-e2e" ;;',
  `  "auth status") cat '${fakeLarkState.replace(/'/g, "'\\''")}' ;;`,
  '  *) echo "fake lark-cli: $1 $2 not supported" >&2; exit 1 ;;',
  "esac",
  "",
].join("\n"), { mode: 0o755 });
process.env.UT_LARK_CLI = fakeLarkBin;

/** feishu channels for the batch scenes: a send whose text matches `fail` fails for good (retry: false). */
function flakyFeishu(fail: RegExp | null) {
  unregisterChannel("feishu");
  registerChannel({
    id: "feishu", caps: { cards: true },
    async send(o) {
      if (fail && fail.test(o.payload)) return { ok: false, error: "演示：飞书接口返回 500", retry: false };
      return { ok: true, msg_id: `om_demo_sent_${o.id}` };
    },
  });
}

async function s3Control(c: Ctl): Promise<object | null> {
  switch (c.cmd) {
    /** sending as me: `ready` (default true) whether the personal identity is authorised; `cli: false` no lark-cli */
    case "feishu_user": {
      const ready = c.ready !== false, cli = c.cli !== false;
      writeFileSync(fakeLarkState, larkStatus(ready));
      process.env.UT_LARK_CLI = cli ? fakeLarkBin : join(fakeLarkDir, "missing-lark-cli");
      return { ready, cli };
    }
    /** approved send cards whose text matches `fail` (a regex source) fail for good; the rest go out */
    case "feishu_flaky": flakyFeishu(c.fail ? new RegExp(String(c.fail)) : null); return { fail: c.fail ?? null };
    /** the outbox status of an approval's row (what the card's delivery line reads) */
    case "delivery": {
      const r = db.one<{ status: string; error: string | null }>("SELECT status, error FROM outbox WHERE approval_id = ?", Number(c.approval));
      return { delivery: r ?? null };
    }
    default: return null;
  }
}
