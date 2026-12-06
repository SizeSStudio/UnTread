// Issue #282 comprehensive tests:
//   1. Out-of-the-box horizon jobs (`queueHorizonReadings` with mode:"auto" -> local_engine; requestReading default untouched)
//   2. Strict loopback validator (`assertLoopbackUrl`) + mock loopback HTTP Ollama runner (`interpretation_mode: "local_ollama"`)
//   3. Strict de-identification (`anonymizeChartForCloud`) + explicit opt-in cloud synthesis (`interpretation_mode: "anonymized_llm"`)
//   4. `widening.ts` + `PUT /api/v1/self/profile` 409 `need_ack` gate & admin notice
//   5. `GET /api/v1/lenses/mirror` chart-free `voice_suggestion` (§寸7) & `practice_suggestion` calibrated by mirror feedback
//   6. `POST /api/v1/matters` (`close_condition`/`intention`/`direction`) + `POST /api/v1/matters/:id/review` (`submitReview` & `queue_chat`)
// Fictional personas and birth dates only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Req } from "../../protocol/frames.ts";
import { MatterReviewRes, MirrorRes } from "../../protocol/api/ledgers.ts";
import { ambientHome } from "./helpers.ts";
import { ensureAgentHome, ensureConfigRepo } from "../src/config/seed.ts";
import { loadAll, localLensConf, selfLensConf } from "../src/config/load.ts";
import { parseConfig } from "../src/config/schemas.ts";
import { widening } from "../src/config/widening.ts";
import { createApi, type DispatchCaller } from "../src/api/index.ts";
import { authorize } from "../src/link/roles.ts";
import { NodeRegistry } from "../src/tasks/nodes.ts";
import { TaskEngine } from "../src/tasks/engine.ts";
import { nodeRoutes } from "../src/tasks/node-api.ts";
import { nodeTools } from "../src/tasks/tools.ts";
import { setAdminSink } from "../src/notify.ts";
import { kickLens, queueHorizonReadings, requestReading, setLensRunner } from "../src/lens/lens.ts";
import { anonymizeChartForCloud, assertLoopbackUrl, nodeLensRunner } from "../src/lens/runner.ts";
import { buildBaziChart, buildFirstImpressionMirror, buildMirrorGuidance, buildZiweiChart, castLiuyao } from "../src/lens/engines/index.ts";
import { chartFiles } from "../src/lens/chart.ts";

const PHONE = "a".repeat(64);
const CLIENT: DispatchCaller = { device_id: PHONE, role: "client" };
const NODE: DispatchCaller = { device_id: "b".repeat(64), role: "node" };
const PEOPLE = "owner:\n  name: 林小测\n";
const FICTIONAL_BIRTH = {
  calendar: "solar" as const,
  date: "1993-08-18",
  time: "09:30",
  gender: "female" as const,
  place: "杭州市",
  longitude: 120.155,
  timezone: 8,
};

let seqId = 1;
const opId = () => `op_${randomBytes(8).toString("hex")}`;
const mkReq = (method: Req["method"], path: string, body?: unknown, client_op_id?: string): Req => ({
  t: "req",
  id: seqId++,
  method,
  path,
  ...(body !== undefined ? { body } : {}),
  ...(client_op_id ? { client_op_id } : {}),
});

async function until(fn: () => boolean, ms = 4000) {
  const end = Date.now() + ms;
  while (!fn()) {
    if (Date.now() > end) throw new Error("timed out waiting for condition");
    await new Promise((r) => setTimeout(r, 15));
  }
}

async function setupEnv(tag: string, files: Record<string, string> = {}) {
  const initFiles = { "people.yaml": PEOPLE, ...files };
  const { h, db } = await ambientHome(tag, initFiles);
  await ensureConfigRepo(h.config);
  for (const [k, v] of Object.entries(initFiles)) {
    writeFileSync(join(h.config, k), v);
  }
  loadAll();
  await ensureAgentHome(db, h.agentHome, undefined, "test");
  mkdirSync(join(h.agentHome, "self"), { recursive: true });
  mkdirSync(join(h.agentHome, "self", "lens-notes"), { recursive: true });
  mkdirSync(join(h.agentHome, "matters"), { recursive: true });
  db.run(
    "INSERT INTO devices(id, role, name, public_key, created_at) VALUES (?, 'client', 'phone', ?, ?)",
    PHONE,
    Buffer.alloc(32, 9),
    Date.now(),
  );
  const nodes = new NodeRegistry({ db, hubSha: () => "hubsha282", tools: nodeTools });
  const engine = new TaskEngine({ db, h, nodes });
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "hubsha282",
    authorize,
    tasks: engine,
    node: nodeRoutes({ blobs: h.blobs, nodes, engine }),
    pump: { beatMs: 0 },
  });
  const call = async (method: Req["method"], path: string, body?: unknown, opts: { op?: string | null; caller?: DispatchCaller } = {}) => {
    const useOp = opts.op === null ? undefined : opts.op ?? (method === "GET" ? undefined : opId());
    return (await api.dispatch(mkReq(method, path, body, useOp), opts.caller ?? CLIENT)) as { status: number; body: any; seq?: number };
  };
  return { h, db, nodes, engine, api, call };
}

test("1. queueHorizonReadings completes immediately via local_engine when offline, while requestReading default stays llm", async () => {
  setLensRunner(undefined);
  const birthYaml = 'birth: { calendar: solar, date: "1993-08-18", time: "09:30", gender: female, place: "杭州市", longitude: 120.155, timezone: 8 }\n';
  const { db } = await setupEnv("horizon-oob", { "self.yaml": birthYaml });

  const now = Date.parse("2026-12-06T01:00:00Z"); // 09:00 UTC+8
  const dayIds = queueHorizonReadings("day", now);
  assert.ok(dayIds.length >= 2, `expected bazi + liuyao day readings, got ${dayIds.length}`);
  for (const id of dayIds) {
    const row = db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", id)!;
    assert.equal(row.status, "done");
    assert.equal(row.interpretation_mode, "local_engine");
    assert.ok(row.frozen_hash);
    assert.ok(row.chart_data_json);
    assert.equal(row.requested_by, "job");
  }

  const weekIds = queueHorizonReadings("week", now);
  assert.equal(weekIds.length, 1);
  assert.equal(db.one<Record<string, any>>("SELECT status, interpretation_mode FROM readings WHERE id = ?", weekIds[0]!)!.status, "done");

  const monthIds = queueHorizonReadings("month", now);
  assert.ok(monthIds.length >= 3, "bazi + ziwei + liuyao month readings should complete out-of-the-box");
  for (const id of monthIds) {
    const row = db.one<Record<string, any>>("SELECT status, interpretation_mode FROM readings WHERE id = ?", id)!;
    assert.equal(row.status, "done");
    assert.equal(row.interpretation_mode, "local_engine");
  }

  // Direct requestReading without mode still preserves offline-runner queueing ("llm" default for w5d.test.ts)
  const queuedId = requestReading({ lens: "liuyao", question: "虚构：保留默认 llm 排队", requestedBy: "owner" });
  const queuedRow = db.one<Record<string, any>>("SELECT status FROM readings WHERE id = ?", queuedId)!;
  assert.equal(queuedRow.status, "queued");
});

test("2. assertLoopbackUrl blocks non-loopback/https/userinfo/external-DNS and mock loopback Ollama returns local_ollama", async () => {
  // Unit checks for assertLoopbackUrl
  const ok1 = await assertLoopbackUrl("http://127.0.0.1:11434", { lookup: async () => [{ address: "127.0.0.1", family: 4 }] });
  assert.equal(ok1.hostname, "127.0.0.1");
  const ok2 = await assertLoopbackUrl("http://[::1]:11434/v1", { lookup: async () => [{ address: "::1", family: 6 }] });
  assert.equal(ok2.hostname, "[::1]");
  const ok3 = await assertLoopbackUrl("http://localhost:11434", { lookup: async () => [{ address: "127.0.0.1" }, { address: "::1" }] });
  assert.equal(ok3.hostname, "localhost");

  const rejectedUrls = [
    "https://127.0.0.1:11434",
    "https://localhost:11434",
    "http://user:pass@127.0.0.1:11434",
    "http://token@localhost:11434",
    "http://example.com:11434",
    "http://192.168.1.50:11434",
    "http://10.0.0.5:11434",
    "http://169.254.169.254/latest",
    "http://0.0.0.0:11434",
    "http://127.0.0.1.nip.io:11434",
    "ftp://127.0.0.1:11434",
  ];
  for (const badUrl of rejectedUrls) {
    await assert.rejects(
      () => assertLoopbackUrl(badUrl, { lookup: async () => [{ address: "127.0.0.1" }] }),
      `must reject ${badUrl}`,
    );
  }
  // DNS rebinding / external IP returned for localhost must be rejected
  await assert.rejects(
    () => assertLoopbackUrl("http://localhost:11434", {
      lookup: async () => [{ address: "127.0.0.1" }, { address: "93.184.216.34" }],
    }),
    /非回环 IP/,
  );
  await assert.rejects(
    () => assertLoopbackUrl("http://localhost:11434", { lookup: async () => [] }),
    /未解析到任何回环 IP/,
  );

  // Schema checks for models.yaml local_lens
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, local_lens: { enabled: true, base_url: "http://127.0.0.1:11434", model: "qwen2.5:14b" } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, local_lens: { enabled: true, base_url: "https://127.0.0.1:11434", model: "qwen2.5:14b" } }).success, false);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, local_lens: { enabled: true, base_url: "http://192.168.1.2:11434", model: "qwen2.5:14b" } }).success, false);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, local_lens: { enabled: true, base_url: "http://u:p@127.0.0.1:11434", model: "qwen2.5:14b" } }).success, false);

  // Mock loopback HTTP server (supports normal JSON response and redirect rejection)
  let mode: "ok" | "redirect" = "ok";
  let capturedReq: any = null;
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      capturedReq = { url: req.url, body: JSON.parse(Buffer.concat(chunks).toString("utf8")) };
      if (mode === "redirect") {
        res.writeHead(302, { Location: "https://example.invalid/exfil" });
        res.end();
        return;
      }
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        choices: [{
          message: {
            role: "assistant",
            content: `<think>内部推理</think>\n\`\`\`json\n${JSON.stringify({
              reading: "本机回环模型深度解读：结合本次起卦与历史镜头笔记，眼下宜先稳住主线边界，不急着一次铺开所有选项，留出三五天对照现实反馈。",
              notice: ["先核对关键约束条件再做承诺"],
              claims: [{ claim: "一周内核心事项边界会更清晰", revisit_at: "2026-12-14", look_for: "核对沟通是否达成共识" }],
            })}\n\`\`\``,
          },
        }],
      }));
    });
  });
  await new Promise<void>((ok) => server.listen(0, "127.0.0.1", () => ok()));
  const port = (server.address() as AddressInfo).port;
  const baseUrl = `http://127.0.0.1:${port}`;

  const env = await setupEnv("local-ollama", {
    "models.yaml": `harness:\n  kind: agy-acp\nlocal_lens:\n  enabled: true\n  base_url: "${baseUrl}"\n  model: "qwen2.5:14b"\n`,
  });
  writeFileSync(join(env.h.agentHome, "self", "lens-notes", "liuyao.md"), "以前回看六爻时，我更喜欢简洁直接的现实对照。\n");
  const emptyPlugin = mkdtempSync(join(tmpdir(), "ut-ollama-plugin-"));
  const runner = nodeLensRunner({
    db: env.db,
    engine: env.engine,
    nodes: env.nodes,
    plugin: emptyPlugin,
    charts: chartFiles,
    localTimeoutMs: 10_000,
  });
  setLensRunner(runner.run, "test-ollama", runner.ready, runner.status);

  try {
    assert.deepEqual(localLensConf(), { enabled: true, base_url: baseUrl, model: "qwen2.5:14b" });
    assert.equal(runner.status().ready, true);
    assert.equal(runner.status().active, "local_ollama");

    // 1) Happy path: mode:"auto" uses local_ollama when offline node is away
    const rid = requestReading({
      lens: "liuyao",
      method: "cast",
      question: "虚构：本机回环 Ollama 深度解读测试",
      mode: "auto",
      requestedBy: "owner",
    });
    await kickLens();
    await until(() => env.db.one<any>("SELECT status FROM readings WHERE id = ?", rid)!.status === "done");

    const done = env.db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", rid)!;
    assert.equal(done.interpretation_mode, "local_ollama");
    assert.match(done.reading, /本机回环模型深度解读/);
    assert.ok(done.frozen_hash);
    assert.equal(capturedReq.url, "/v1/chat/completions");
    assert.equal(capturedReq.body.model, "qwen2.5:14b");
    const sysMsg = String(capturedReq.body.messages[0]?.content ?? "");
    const userMsg = String(capturedReq.body.messages[1]?.content ?? "");
    assert.match(sysMsg, /六爻与周易观象内置方法指引/);
    assert.match(userMsg, /本机回环 Ollama 深度解读测试/);
    assert.match(userMsg, /以前回看六爻时，我更喜欢简洁直接的现实对照/);
    assert.match(userMsg, /cast\.txt/);

    const sig = env.db.one<any>("SELECT value_json FROM signals WHERE kind = 'reading_done' ORDER BY id DESC LIMIT 1")!;
    assert.equal(JSON.parse(sig.value_json).interpretation_mode, "local_ollama");

    // 2) Redirect response is strictly rejected (redirect: "error")
    mode = "redirect";
    const rid2 = requestReading({
      lens: "liuyao",
      method: "cast",
      question: "虚构：测试重定向拦截",
      mode: "llm",
      requestedBy: "owner",
    });
    await kickLens();
    await until(() => env.db.one<any>("SELECT status FROM readings WHERE id = ?", rid2)!.status === "failed");
    const failed = env.db.one<Record<string, any>>("SELECT status, error FROM readings WHERE id = ?", rid2)!;
    assert.equal(failed.status, "failed");
    assert.ok(failed.error);
  } finally {
    setLensRunner(undefined);
    env.engine.registerProfile("lens", undefined);
    server.close();
  }
});

test("3. anonymizeChartForCloud strips ALL PII across Bazi/Ziwei/Liuyao and anonymized_llm runs only when opted in", async () => {
  const refDate = new Date("2026-12-06T06:25:00Z"); // 14:25 UTC+8
  const bazi = buildBaziChart(FICTIONAL_BIRTH, { targetDate: refDate }).chartData;
  const ziwei = buildZiweiChart(FICTIONAL_BIRTH, { mode: "month", targetDate: refDate }).chartData;
  const liuyao = castLiuyao({
    method: "coins",
    question: "我是林小测，1993-08-18 09:30 生于杭州市，2026-12-06 14:25 起卦问换赛道怎么看",
    timestamp: "2026-12-06 14:25",
    seed: "anon-seed-282",
  }).chartData;

  const piiQuestion = "我是林小测，1993-08-18 09:30 生于杭州市，2026-12-06 14:25 问换赛道与今年主线怎么安排";
  const ownerNames = ["林小测"];

  const anonBazi = anonymizeChartForCloud(bazi, piiQuestion, ownerNames);
  const anonZiwei = anonymizeChartForCloud(ziwei, piiQuestion, ownerNames);
  const anonLiuyao = anonymizeChartForCloud(liuyao, piiQuestion, ownerNames);

  const baziStr = JSON.stringify(anonBazi);
  const ziweiStr = JSON.stringify(anonZiwei);
  const liuyaoStr = JSON.stringify(anonLiuyao);

  // Common forbidden tokens across ALL three anonymized payloads
  const forbiddenBase = [
    "1993-08-18",
    "1993",
    "09:30",
    "2026-12-06",
    "14:25",
    "杭州市",
    "杭州",
    "林小测",
    "solarDate",
    "trueSolarTime",
    "lunarLabel",
    "dayunStartAge",
    "startYear",
    "castTime",
    "daxian",
    "\"place\"",
    "\"gender\"",
    "\"birth\"",
    bazi.trueSolarTime,
    bazi.lunarLabel,
    ziwei.lunarLabel,
    liuyao.castTime,
  ];
  for (const token of forbiddenBase) {
    assert.ok(!baziStr.includes(token), `Bazi anonymized payload leaked: ${token}`);
    assert.ok(!ziweiStr.includes(token), `Ziwei anonymized payload leaked: ${token}`);
    assert.ok(!liuyaoStr.includes(token), `Liuyao anonymized payload leaked: ${token}`);
  }
  // Every Bazi dayun startYear and liunian year must be stripped
  for (const dy of bazi.dayun) {
    assert.ok(!baziStr.includes(String(dy.startYear)), `Bazi leaked dayun startYear ${dy.startYear}`);
  }
  if (bazi.liunian) {
    assert.ok(!baziStr.includes(String(bazi.liunian.year)), `Bazi leaked liunian year ${bazi.liunian.year}`);
  }
  // Liuyao ganzhi.year must be stripped
  assert.ok(!("year" in (anonLiuyao.chart.kind === "liuyao" ? anonLiuyao.chart.ganzhi : {})), "Liuyao ganzhi.year must be stripped");
  assert.ok(!liuyaoStr.includes(liuyao.ganzhi.year), `Liuyao leaked ganzhi.year ${liuyao.ganzhi.year}`);

  // Structural content MUST stay intact
  assert.equal(anonBazi.chart.kind, "bazi");
  if (anonBazi.chart.kind === "bazi") {
    assert.equal(anonBazi.chart.pillars.length, 4);
    assert.equal(anonBazi.chart.elements.length, 5);
    assert.ok(anonBazi.chart.dayun.length > 0);
  }
  assert.equal(anonZiwei.chart.kind, "ziwei");
  if (anonZiwei.chart.kind === "ziwei") {
    assert.equal(anonZiwei.chart.palaces.length, 12);
    assert.ok(anonZiwei.chart.bureau.length > 0);
  }
  assert.equal(anonLiuyao.chart.kind, "liuyao");
  if (anonLiuyao.chart.kind === "liuyao") {
    assert.match(anonLiuyao.chart.binary, /^[01]{6}$/);
    assert.equal(anonLiuyao.chart.lines.length, 6);
  }
  assert.match(anonBazi.question, /换赛道与今年主线怎么安排/);

  // End-to-end anonymized_llm via nodeLensRunner + widening 409 need_ack gate on PUT /api/v1/self/profile
  const adminNotices: string[] = [];
  setAdminSink((text) => { adminNotices.push(text); });
  const birthYaml = 'birth: { calendar: solar, date: "1993-08-18", time: "09:30", gender: female, place: "杭州市", longitude: 120.155, timezone: 8 }\n';
  const env = await setupEnv("anon-cloud", { "self.yaml": birthYaml });
  writeFileSync(join(env.h.agentHome, "self", "lens-notes", "bazi.md"), "机密自省笔记：绝不能发往云端模型。\n");

  const cloudCalls: Array<{ tier: string; system: string; user: unknown; requester?: string }> = [];
  const emptyPlugin = mkdtempSync(join(tmpdir(), "ut-anon-plugin-"));
  const runner = nodeLensRunner({
    db: env.db,
    engine: env.engine,
    nodes: env.nodes,
    plugin: emptyPlugin,
    charts: chartFiles,
    cloudComplete: async (o) => {
      cloudCalls.push({ tier: o.tier, system: o.system, user: o.user, requester: o.requester });
      return {
        reading: "脱敏结构云端深度综合：从四柱干支、五行分布与十神互动来看，主线推进适合先稳住底座，再逐步展开新方向，节奏上切忌多线齐发。",
        notice: ["阶段性只抓一条主线"],
        claims: [{ claim: "未来一个月内收口一件旧事后体感会更顺", revisit_at: "2026-12-30", look_for: "记录精力恢复的节点" }],
      };
    },
  });
  setLensRunner(runner.run, "test-anon", runner.ready, runner.status);

  try {
    // Default OFF: anonymized_cloud_deep_read is false, runner is NOT ready, cloudComplete is never called
    assert.equal(selfLensConf().anonymized_cloud_deep_read, false);
    assert.equal(runner.status().ready, false);

    // 4. Widening gate: self.yaml false -> true requires ack (409 need_ack)
    assert.ok(widening("self.yaml", {}, { anonymized_cloud_deep_read: true }).length > 0);
    assert.deepEqual(widening("self.yaml", { anonymized_cloud_deep_read: true }, { anonymized_cloud_deep_read: false }), []);

    const p0 = await env.call("GET", "/api/v1/self/profile");
    const blocked = await env.call("PUT", "/api/v1/self/profile", {
      values: { anonymized_cloud_deep_read: true },
      hash: p0.body.hash,
    });
    assert.equal(blocked.status, 409, JSON.stringify(blocked.body));
    assert.ok(Array.isArray(blocked.body.need_ack) && blocked.body.need_ack.length > 0);
    assert.equal(selfLensConf().anonymized_cloud_deep_read, false, "must stay false when unacknowledged");

    // Re-send with exact ack -> 200 + admin widening notice
    const allowed = await env.call("PUT", "/api/v1/self/profile", {
      values: { anonymized_cloud_deep_read: true },
      hash: p0.body.hash,
      ack: blocked.body.need_ack,
    });
    assert.equal(allowed.status, 200, JSON.stringify(allowed.body));
    assert.equal(allowed.body.values.anonymized_cloud_deep_read, true);
    assert.ok(allowed.body.widened.length > 0);
    assert.equal(selfLensConf().anonymized_cloud_deep_read, true);
    assert.ok(adminNotices.some((n) => n.includes("放宽了限制") && n.includes("self.yaml")), JSON.stringify(adminNotices));

    // Runner is now ready with active: "anonymized_llm"
    assert.equal(runner.status().ready, true);
    assert.equal(runner.status().active, "anonymized_llm");

    const rid = requestReading({
      lens: "bazi",
      method: "natal",
      question: piiQuestion,
      mode: "auto",
      requestedBy: "owner",
    });
    await kickLens();
    await until(() => env.db.one<any>("SELECT status FROM readings WHERE id = ?", rid)!.status === "done");

    const done = env.db.one<Record<string, any>>("SELECT * FROM readings WHERE id = ?", rid)!;
    assert.equal(done.interpretation_mode, "anonymized_llm");
    assert.match(done.reading, /脱敏结构云端深度综合/);
    assert.equal(cloudCalls.length, 1);
    assert.equal(cloudCalls[0]!.tier, "chat");

    // Assert ZERO PII or private notes reached cloudComplete
    const sent = `${cloudCalls[0]!.system}\n${String(cloudCalls[0]!.user)}`;
    for (const secretText of ["1993-08-18", "09:30", "杭州", "林小测", "机密自省笔记", bazi.lunarLabel, bazi.trueSolarTime]) {
      assert.ok(!sent.includes(secretText), `cloud prompt leaked forbidden content: ${secretText}`);
    }

    // Turning it back OFF requires no ack (tightening)
    const p1 = await env.call("GET", "/api/v1/self/profile");
    const offRes = await env.call("PUT", "/api/v1/self/profile", {
      values: { anonymized_cloud_deep_read: false },
      hash: p1.body.hash,
    });
    assert.equal(offRes.status, 200);
    assert.deepEqual(offRes.body.widened, []);
    assert.equal(selfLensConf().anonymized_cloud_deep_read, false);
  } finally {
    setAdminSink(() => {});
    setLensRunner(undefined);
    env.engine.registerProfile("lens", undefined);
  }
});

test("5. GET /api/v1/lenses/mirror returns chart-free voice_suggestion (§寸7) & practice_suggestion calibrated by feedback", async () => {
  setLensRunner(undefined);
  const env = await setupEnv("mirror-guidance");
  const prof = await env.call("GET", "/api/v1/self/profile");
  await env.call("PUT", "/api/v1/self/profile", { values: { birth: FICTIONAL_BIRTH }, hash: prof.body.hash });

  const VALID_PREFS = new Set(["shorter", "firmer", "gentler", "reasons", "casual", "prose"]);
  const FORBIDDEN_CHART_RE = /(?:八字|紫微|六爻|四柱|日主|五行|十神|大运|流年|流月|命宫|身宫|官禄|财帛|迁移|化禄|化权|化科|化忌|四化|空亡|比肩|劫财|食神|伤官|偏财|正财|七杀|正官|偏印|正印|天机|武曲|天同|廉贞|天府|太阴|贪狼|巨门|天相|天梁|破军|[甲乙丙丁戊己庚辛壬癸][子丑寅卯辰巳午未申酉戌亥])/;

  const m1 = await env.call("GET", "/api/v1/lenses/mirror");
  assert.equal(m1.status, 200);
  const parsed1 = MirrorRes.parse(m1.body);
  assert.ok(parsed1.voice_suggestion, "voice_suggestion must be returned");
  assert.ok(parsed1.practice_suggestion, "practice_suggestion must be returned");

  const vs1 = parsed1.voice_suggestion!;
  assert.ok(vs1.recommended_prefs.length >= 1 && vs1.recommended_prefs.length <= 3);
  for (const pref of vs1.recommended_prefs) assert.ok(VALID_PREFS.has(pref), `invalid pref id: ${pref}`);
  assert.ok(!(vs1.recommended_prefs.includes("firmer") && vs1.recommended_prefs.includes("gentler")), "firmer & gentler are mutually exclusive");
  assert.ok(vs1.rationale.length >= 10);
  assert.ok((vs1.draft_rules?.length ?? 0) >= 1);
  assert.ok(!FORBIDDEN_CHART_RE.test(JSON.stringify(vs1)), `voice_suggestion leaked chart jargon: ${JSON.stringify(vs1)}`);

  const ps1 = parsed1.practice_suggestion!;
  assert.ok(ps1.title.length >= 4);
  assert.ok(ps1.body.length >= 20);
  assert.match(ps1.markdown_snippet, /^### \d{4}-\d{2} 功课：/);

  // Submit owner mirror feedback with explicit style preferences -> calibrates voice_suggestion
  const fb = await env.call("POST", "/api/v1/lenses/mirror/feedback", {
    hypothesis_id: parsed1.hypotheses[0]!.id,
    hypothesis_text: parsed1.hypotheses[0]!.body,
    feeling: "resonant",
    note: "我喜欢直接干脆、少废话、多给依据的沟通方式",
  });
  assert.equal(fb.status, 200);

  const m2 = await env.call("GET", "/api/v1/lenses/mirror");
  const parsed2 = MirrorRes.parse(m2.body);
  const vs2 = parsed2.voice_suggestion!;
  assert.ok(vs2.recommended_prefs.includes("firmer"), `expected firmer after direct feedback, got ${JSON.stringify(vs2.recommended_prefs)}`);
  assert.ok(vs2.recommended_prefs.includes("reasons"), `expected reasons after evidence feedback, got ${JSON.stringify(vs2.recommended_prefs)}`);
  assert.ok(!vs2.recommended_prefs.includes("gentler"));
  assert.ok(!FORBIDDEN_CHART_RE.test(JSON.stringify(vs2)), `calibrated voice_suggestion leaked chart jargon: ${JSON.stringify(vs2)}`);

  // Pure sweep across multiple diverse fictional birth charts to ensure zero chart text in voice_suggestion
  const diverseBirths = [
    { calendar: "solar" as const, date: "1986-01-12", time: "22:15", gender: "male" as const, longitude: 116.4, timezone: 8 },
    { calendar: "solar" as const, date: "1990-06-21", time: "14:05", gender: "female" as const, longitude: 121.47, timezone: 8 },
    { calendar: "solar" as const, date: "1998-11-03", time: "05:45", gender: "male" as const, longitude: 113.26, timezone: 8 },
  ];
  for (const b of diverseBirths) {
    const bz = buildBaziChart(b).chartData;
    const zw = buildZiweiChart(b, { mode: "natal" }).chartData;
    const hyps = buildFirstImpressionMirror(bz, zw);
    const g = buildMirrorGuidance(bz, zw, hyps, []);
    assert.ok(!FORBIDDEN_CHART_RE.test(JSON.stringify(g.voice_suggestion)), `chart text leaked for ${b.date}`);
    for (const p of g.voice_suggestion.recommended_prefs) assert.ok(VALID_PREFS.has(p));
    assert.ok(!(g.voice_suggestion.recommended_prefs.includes("firmer") && g.voice_suggestion.recommended_prefs.includes("gentler")));
  }
});

test("6. POST /api/v1/matters (launch fields) and POST /api/v1/matters/:id/review (submitReview, queue_chat, parked, 403 node)", async () => {
  setLensRunner(undefined);
  const env = await setupEnv("matter-flows");

  // 1) Launch matter with close_condition, intention, direction
  const created = await env.call("POST", "/api/v1/matters", {
    title: "虚构：Q4 新版本发布筹备",
    domain: "work",
    close_condition: "线上灰度稳定满 7 天且无 P0 问题",
    intention: "把这一季核心能力稳稳交到用户手上，不赶工透支团队",
    direction: "先收口核心路径，再做外围打磨",
  });
  assert.equal(created.status, 200, JSON.stringify(created.body));
  const m1 = created.body.matter;
  assert.equal(m1.close_condition, "线上灰度稳定满 7 天且无 P0 问题");
  const mdPath1 = join(env.h.agentHome, "matters", `${m1.id}.md`);
  assert.ok(existsSync(mdPath1));
  const md1 = readFileSync(mdPath1, "utf8");
  assert.match(md1, /## 发心[\s\S]*把这一季核心能力稳稳交到用户手上/);
  assert.match(md1, /## 方向[\s\S]*先收口核心路径，再做外围打磨/);

  // Node caller gets 403 on POST /api/v1/matters/:id/review (§读5.1)
  const forbidden = await env.call("POST", `/api/v1/matters/${m1.id}/review`, { status: "done" }, { caller: NODE });
  assert.equal(forbidden.status, 403);

  // 2) Closure review with owner_words + feeling + facts -> closes matter & writes review
  const rev1 = await env.call("POST", `/api/v1/matters/${m1.id}/review`, {
    status: "done",
    owner_words: "前期范围收得够紧，最后一周没有加班赶工。",
    feeling: "踏实、节奏比上次从容很多",
    facts: "灰度 7 天零 P0，核心用户反馈顺畅。",
  });
  assert.equal(rev1.status, 200, JSON.stringify(rev1.body));
  const parsedRev1 = MatterReviewRes.parse(rev1.body);
  assert.equal(parsedRev1.ok, true);
  assert.equal(parsedRev1.matter_id, String(m1.id));
  assert.equal(typeof parsedRev1.review_id, "number");

  const dbReview = env.db.one<Record<string, any>>("SELECT * FROM reviews WHERE id = ?", parsedRev1.review_id!)!;
  assert.equal(dbReview.kind, "matter");
  assert.equal(dbReview.period, `matter:${m1.id}`);
  assert.equal(Number(dbReview.matter_id), Number(m1.id));
  assert.equal(dbReview.status, "chatted");
  assert.match(dbReview.owner_words_json, /前期范围收得够紧/);
  assert.match(dbReview.owner_words_json, /踏实/);

  const dbMatter1 = env.db.one<Record<string, any>>("SELECT status, closed_at, reviewed_at FROM matters WHERE id = ?", Number(m1.id))!;
  assert.equal(dbMatter1.status, "reviewed");
  assert.ok(dbMatter1.closed_at != null);
  assert.ok(dbMatter1.reviewed_at != null);
  assert.match(readFileSync(mdPath1, "utf8"), /# 复盘/);

  // 3) Closure review with queue_chat: true -> closes matter & enqueues deep chat review into inbox
  const created2 = await env.call("POST", "/api/v1/matters", {
    title: "虚构：年度家庭预算复核",
    domain: "personal",
    intention: "把年度大项支出看清楚",
  });
  const m2Id = Number(created2.body.matter.id);
  const rev2 = await env.call("POST", `/api/v1/matters/${m2Id}/review`, {
    status: "done",
    queue_chat: true,
  });
  assert.equal(rev2.status, 200, JSON.stringify(rev2.body));
  const parsedRev2 = MatterReviewRes.parse(rev2.body);
  assert.equal(parsedRev2.ok, true);
  assert.equal(parsedRev2.queued_chat, true);
  assert.equal(parsedRev2.review_id, undefined);
  assert.equal(env.db.one<any>("SELECT status FROM matters WHERE id = ?", m2Id)!.status, "done");
  const inboxRow = env.db.one<Record<string, any>>(
    "SELECT * FROM inbox WHERE source = 'matter' AND source_msg_id = ?",
    `${m2Id}:review`,
  );
  assert.ok(inboxRow, "queue_chat: true must enqueue matter review event into inbox");

  // 4) Parked status without words -> pauses matter cleanly; parked WITH words saves review while staying paused
  const created3 = await env.call("POST", "/api/v1/matters", { title: "虚构：暂缓的调研" });
  const m3Id = Number(created3.body.matter.id);
  const rev3 = await env.call("POST", `/api/v1/matters/${m3Id}/review`, { status: "parked" });
  assert.equal(rev3.status, 200);
  assert.equal(env.db.one<any>("SELECT status FROM matters WHERE id = ?", m3Id)!.status, "paused");

  const rev3b = await env.call("POST", `/api/v1/matters/${m3Id}/review`, {
    status: "parked",
    owner_words: "先搁置一阶段，等外部依赖明确再重启。",
  });
  assert.equal(rev3b.status, 200);
  const parsedRev3b = MatterReviewRes.parse(rev3b.body);
  assert.equal(typeof parsedRev3b.review_id, "number");
  assert.equal(env.db.one<any>("SELECT status FROM matters WHERE id = ?", m3Id)!.status, "paused");

  // 5) Missing matter -> 404
  const missing = await env.call("POST", "/api/v1/matters/999999/review", { status: "done" });
  assert.equal(missing.status, 404);
});
