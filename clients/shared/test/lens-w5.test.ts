// Issue #268 clients/shared W5 lens actions, read/preview helpers, and Chinese label helpers.
// Fictional fixtures only.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { Req, Res } from "../../../protocol/frames.ts";
import type { BootstrapRes } from "../../../protocol/api/stream.ts";
import { routeOf, Writes, type WriteConn } from "../src/conn/writes.ts";
import { Store } from "../src/store/store.ts";
import {
  fetchCities, fetchMirror, makeW5Actions, previewLens, type PostConn, type ReadConn,
} from "../src/w5/actions.ts";
import * as fetchMod from "../src/w5/fetch.ts";
import {
  castMethodName, feelingName, interpretationModeLabel, lensMethodName, lensName, sourceSlotName,
} from "../src/w5/labels.ts";

type Sent = {
  method: Req["method"];
  path: string;
  query?: Record<string, string>;
  body?: unknown;
  client_op_id?: string;
  resolve: (r: Res) => void;
  reject: (e: Error) => void;
};

class FakeConn implements WriteConn, ReadConn, PostConn {
  live = true;
  sent: Sent[] = [];
  #subs = new Set<(s: { s: string }) => void>();
  #id = 1;
  request(
    method: Req["method"],
    path: string,
    opts?: { query?: Record<string, string>; body?: unknown; client_op_id?: string },
  ): Promise<Res> {
    if (!this.live) return Promise.reject(new Error("offline"));
    return new Promise<Res>((resolve, reject) => {
      this.sent.push({
        method, path, query: opts?.query, body: opts?.body, client_op_id: opts?.client_op_id, resolve, reject,
      });
    });
  }
  subscribe(fn: (s: { s: string }) => void): () => void {
    this.#subs.add(fn);
    return () => this.#subs.delete(fn);
  }
  answer(i: number, status: number, body?: unknown, seq?: number): void {
    this.sent[i]!.resolve({
      t: "res", id: this.#id++, status, ...(body !== undefined ? { body } : {}), ...(seq !== undefined ? { seq } : {}),
    });
  }
}

const boot = (seq: number): BootstrapRes => ({
  seq, threads: [], runs: [], approvals: [], tasks: [], devices: [], timelines: {}, ease: { on: false, since: null, day: null }, reads: [],
});

const SAMPLE_LIUYAO = {
  kind: "liuyao" as const,
  castMethod: "coins",
  castTime: "2030-03-15 10:00",
  ganzhi: { year: "庚戌", month: "己卯", day: "甲子", hour: "己巳" },
  voidBranches: ["戌", "亥"] as [string, string],
  question: "本周安排",
  primary: {
    name: "水火既济",
    shortName: "既济",
    number: 63,
    palace: "坎宫",
    palaceElement: "水",
    upperTrigram: "坎",
    lowerTrigram: "离",
    guaCi: "亨，小利贞，初吉终乱。",
    xiangCi: "水在火上，既济；君子以思患而预防之。",
    plainSummary: "重点在稳住收尾节奏。",
  },
  lines: [
    {
      position: 1, label: "初九", value: 7, yinYang: "yang", moving: false,
      branch: "卯", element: "木", relative: "子孙", spirit: "青龙", isYing: true, yaoCi: "曳其轮，濡其尾，无咎。",
    },
  ],
  movingPositions: [],
  ruleHint: "六爻安静，参看本卦卦辞与大象辞。",
};

function setup() {
  const store = new Store();
  store.bootstrap(boot(10));
  const conn = new FakeConn();
  let n = 0;
  const writes = new Writes({ conn, store, newId: () => `op_lens_${String(++n).padStart(4, "0")}` });
  const w5 = makeW5Actions(writes, store, () => 9_000);
  return { store, conn, writes, w5 };
}

test("W5 write actions: askReading (extended), submitMirrorFeedback, createCrosscheck", async () => {
  assert.equal(routeOf("POST", "/api/v1/readings")?.kind, "confirmed");
  assert.equal(routeOf("POST", "/api/v1/lenses/mirror/feedback")?.kind, "confirmed");
  assert.equal(routeOf("POST", "/api/v1/crosschecks")?.kind, "confirmed");
  assert.equal(routeOf("POST", "/api/v1/lenses/preview"), null);

  const { store, conn, writes, w5 } = setup();

  // 1. Extended askReading with cast_method, mode, revisit_at, changed_because, matter_id, method
  const pAsk = w5.askReading({
    lens: "liuyao",
    question: "这周要不要推进新方案",
    method: "cast",
    cast_method: "coins",
    mode: "instant",
    revisit_at: "2030-03-22",
    changed_because: "前置约束有变",
    matter_id: 14,
  });
  assert.equal(conn.sent[0]!.method, "POST");
  assert.equal(conn.sent[0]!.path, "/api/v1/readings");
  assert.deepEqual(conn.sent[0]!.body, {
    lens: "liuyao",
    question: "这周要不要推进新方案",
    method: "cast",
    cast_method: "coins",
    mode: "instant",
    revisit_at: "2030-03-22",
    changed_because: "前置约束有变",
    matter_id: 14,
  });
  assert.equal(writes.busy("reading-ask")?.state, "sent");
  conn.answer(0, 200, { seq: 11, reading: { id: "42" } }, 11);
  store.beat(11);
  const rAsk = await pAsk;
  assert.equal(rAsk.ok, true);

  // 2. submitMirrorFeedback
  const pFb = w5.submitMirrorFeedback({
    hypothesis_id: "h1",
    hypothesis_text: "倾向先搭骨架再填细节。",
    feeling: "resonant",
    note: "很贴近我的习惯",
    reading_id: "15",
    seed_self: true,
  });
  assert.equal(conn.sent[1]!.method, "POST");
  assert.equal(conn.sent[1]!.path, "/api/v1/lenses/mirror/feedback");
  assert.equal(writes.busy("mirror:h1")?.state, "sent");
  conn.answer(1, 200, { ok: true, self_item_id: "8", revisit_id: "2" }, 12);
  store.beat(12);
  const rFb = await pFb;
  assert.equal(rFb.ok, true);
  assert.deepEqual(rFb.body, { ok: true, self_item_id: "8", revisit_id: "2" });

  // 3. createCrosscheck
  const pCc = w5.createCrosscheck({
    kind: "matter",
    question: "是否提前发布",
    matter_id: "14",
    reading_id: "42",
    facts_summary: "核心单测全过，但灰度预案未演练。",
    lens_summary: "先稳收尾再切换。",
    agreements: "都不建议仓促提速。",
    suggestion: "先演练回滚再决定日期。",
  });
  assert.equal(conn.sent[2]!.method, "POST");
  assert.equal(conn.sent[2]!.path, "/api/v1/crosschecks");
  assert.equal(writes.busy("crosscheck-create")?.state, "sent");
  conn.answer(2, 200, { seq: 13, crosscheck: { id: "9" } }, 13);
  store.beat(13);
  const rCc = await pCc;
  assert.equal(rCc.ok, true);
});

test("previewLens, fetchCities, and fetchMirror parse valid responses and handle errors cleanly", async () => {
  assert.equal(previewLens, fetchMod.previewLens);
  assert.equal(fetchCities, fetchMod.fetchCities);
  assert.equal(fetchMirror, fetchMod.fetchMirror);

  const conn = new FakeConn();

  // previewLens (read-only POST, no client_op_id)
  const pPrev = previewLens(conn, { lens: "liuyao", method: "cast", cast_method: "coins", question: "本周安排" });
  assert.equal(conn.sent[0]!.method, "POST");
  assert.equal(conn.sent[0]!.path, "/api/v1/lenses/preview");
  assert.equal(conn.sent[0]!.client_op_id, undefined);
  conn.answer(0, 200, {
    lens: "liuyao",
    method: "cast",
    chart_data: SAMPLE_LIUYAO,
    chart_text: "水火既济",
    summary: "稳住收尾节奏。",
  });
  const rPrev = await pPrev;
  assert.equal(rPrev.ok, true);
  if (rPrev.ok) {
    assert.equal(rPrev.data.chart_data.kind, "liuyao");
    assert.equal(rPrev.data.summary, "稳住收尾节奏。");
  }

  // fetchCities with string query, blank string, and object query
  const pCity1 = fetchCities(conn, "上海");
  assert.equal(conn.sent[1]!.method, "GET");
  assert.equal(conn.sent[1]!.path, "/api/v1/lenses/cities");
  assert.deepEqual(conn.sent[1]!.query, { q: "上海" });
  conn.answer(1, 200, {
    cities: [{ name: "上海", province: "上海", lon: 121.47, tz: 8 }],
    shichen: [{ id: "si", label: "巳时", range: "09:00-11:00", midpoint: "10:00" }],
  });
  const rCity1 = await pCity1;
  assert.equal(rCity1.ok, true);
  if (rCity1.ok) assert.equal(rCity1.data.cities[0]?.name, "上海");

  const pCity2 = fetchCities(conn, "   ");
  assert.equal(conn.sent[2]!.query, undefined);
  conn.answer(2, 200, { cities: [], shichen: [] });
  assert.equal((await pCity2).ok, true);

  const pCity3 = fetchCities(conn, { q: "北京", limit: 5 });
  assert.deepEqual(conn.sent[3]!.query, { q: "北京", limit: "5" });
  conn.answer(3, 200, { cities: [{ name: "北京", lon: 116.4, tz: 8 }], shichen: [] });
  assert.equal((await pCity3).ok, true);

  // fetchMirror
  const pMir = fetchMirror(conn);
  assert.equal(conn.sent[4]!.method, "GET");
  assert.equal(conn.sent[4]!.path, "/api/v1/lenses/mirror");
  conn.answer(4, 200, {
    birth_ready: true,
    hypotheses: [{ id: "h1", index: 0, title: "先看全局", body: "习惯先理清脉络。", source_cue: "示例线索" }],
    intro: "照镜参考",
    voice_ready: false,
  });
  const rMir = await pMir;
  assert.equal(rMir.ok, true);
  if (rMir.ok) {
    assert.equal(rMir.data.birth_ready, true);
    assert.equal(rMir.data.hypotheses[0]?.id, "h1");
  }

  // Schema mismatch fails cleanly instead of returning unvalidated data
  const pBad = fetchMirror(conn);
  conn.answer(5, 200, { birth_ready: "not-a-boolean" });
  const rBad = await pBad;
  assert.equal(rBad.ok, false);

  // Offline handling
  conn.live = false;
  const rOff = await previewLens(conn, { lens: "bazi" });
  assert.equal(rOff.ok, false);
  if (!rOff.ok) assert.equal(rOff.status, 0);
});

test("W5 Chinese display label helpers for lenses, methods, casting, interpretation mode, and crosscheck slots", () => {
  assert.equal(lensName("bazi"), "八字");
  assert.equal(lensName("ziwei"), "紫微");
  assert.equal(lensName("liuyao"), "六爻");
  assert.equal(lensName("agent"), "只看事实");
  assert.equal(lensName("future_lens"), "future_lens");
  assert.equal(lensName(null), "");

  assert.equal(lensMethodName("bazi", "natal"), "四柱本命");
  assert.equal(lensMethodName("bazi", "year"), "流年运势");
  assert.equal(lensMethodName("bazi", "month"), "流月运势");
  assert.equal(lensMethodName("bazi", "day"), "日运");
  assert.equal(lensMethodName("ziwei", "natal"), "本命盘");
  assert.equal(lensMethodName("ziwei", "month"), "流月盘");
  assert.equal(lensMethodName("ziwei", "zhanbu"), "紫占");
  assert.equal(lensMethodName("liuyao", "cast"), "观象系辞");
  assert.equal(lensMethodName("liuyao", "day"), "日运");
  assert.equal(lensMethodName("liuyao", "week"), "周运");
  assert.equal(lensMethodName("liuyao", "month"), "月运");
  assert.equal(lensMethodName(null, "zhanbu"), "紫占");
  assert.equal(lensMethodName("bazi", "unknown_method"), "unknown_method");
  assert.equal(lensMethodName("bazi", undefined), "");

  assert.equal(castMethodName("coins"), "三钱法");
  assert.equal(castMethodName("dayan"), "大衍筮法");
  assert.equal(castMethodName("time"), "时间起卦");
  assert.equal(castMethodName("random"), "随机起卦");
  assert.equal(castMethodName("custom"), "custom");

  assert.equal(interpretationModeLabel("offline_llm"), "离线深度解读");
  assert.equal(interpretationModeLabel("local_ollama"), "本机模型深解");
  assert.equal(interpretationModeLabel("anonymized_llm"), "脱敏结构深解");
  assert.equal(interpretationModeLabel("local_engine"), "本地排盘初解");
  assert.equal(interpretationModeLabel("future_mode"), "future_mode");

  assert.equal(sourceSlotName("ai"), "模型判断");
  assert.equal(sourceSlotName("lens"), "镜头视角");
  assert.equal(sourceSlotName("facts"), "客观事实");
  assert.equal(sourceSlotName("body"), "身体信号");
  assert.equal(sourceSlotName("others"), "他人反馈");
  assert.equal(sourceSlotName("mine"), "我的直觉");
  assert.equal(sourceSlotName("other_slot"), "other_slot");

  assert.equal(feelingName("resonant"), "说中了");
  assert.equal(feelingName("not_quite"), "不太像");
});

test("Issue #281 W5 actions: createMatter launch fields, submitMatterReview, and fetchMirror suggestions", async () => {
  assert.deepEqual(routeOf("POST", "/api/v1/matters/42/review"), {
    route: "POST /api/v1/matters/:id/review",
    kind: "confirmed",
    locked: false,
  });

  const { store, conn, writes, w5 } = setup();

  // 1. createMatter with additive launch fields (close_condition, intention, direction)
  const pCreate = w5.createMatter({
    title: "秋季工具箱整理",
    domain: "work",
    why: "起局向导",
    close_condition: "核心流程跑通并归档旧草稿",
    intention: "减少重复摩擦",
    direction: "先理清主线再逐项收尾",
  });
  assert.equal(conn.sent[0]!.method, "POST");
  assert.equal(conn.sent[0]!.path, "/api/v1/matters");
  assert.deepEqual(conn.sent[0]!.body, {
    title: "秋季工具箱整理",
    domain: "work",
    why: "起局向导",
    close_condition: "核心流程跑通并归档旧草稿",
    intention: "减少重复摩擦",
    direction: "先理清主线再逐项收尾",
  });
  assert.equal(writes.busy("matters")?.state, "sent");
  conn.answer(0, 200, { matter: { id: "42", title: "秋季工具箱整理" }, op: { id: "1" } }, 11);
  store.beat(11);
  const rCreate = await pCreate;
  assert.equal(rCreate.ok, true);

  // 2. submitMatterReview with full review payload
  const pReview = w5.submitMatterReview("42", {
    status: "done",
    owner_words: "按计划收口，整体平稳。",
    feeling: "grounded",
    facts: "三项关键检查点均按期完成。",
    queue_chat: true,
  });
  assert.equal(conn.sent[1]!.method, "POST");
  assert.equal(conn.sent[1]!.path, "/api/v1/matters/42/review");
  assert.ok(conn.sent[1]!.client_op_id);
  assert.deepEqual(conn.sent[1]!.body, {
    status: "done",
    owner_words: "按计划收口，整体平稳。",
    feeling: "grounded",
    facts: "三项关键检查点均按期完成。",
    queue_chat: true,
  });
  assert.equal(writes.busy("matter:42")?.state, "sent");
  conn.answer(1, 200, { ok: true, matter_id: "42", review_id: 9, queued_chat: true }, 12);
  store.beat(12);
  const rReview = await pReview;
  assert.equal(rReview.ok, true);
  assert.deepEqual(rReview.body, { ok: true, matter_id: "42", review_id: 9, queued_chat: true });

  // 3. submitMatterReview with default empty body
  const pEmpty = w5.submitMatterReview("42");
  assert.equal(conn.sent[2]!.path, "/api/v1/matters/42/review");
  assert.deepEqual(conn.sent[2]!.body, {});
  conn.answer(2, 200, { ok: true, matter_id: "42" }, 13);
  store.beat(13);
  assert.equal((await pEmpty).ok, true);

  // 4. fetchMirror parses additive voice_suggestion & practice_suggestion
  const pMir = fetchMirror(conn);
  conn.answer(3, 200, {
    birth_ready: true,
    hypotheses: [{ id: "h1", index: 0, title: "先定结构", body: "习惯先看边界再动手。", source_cue: "测试线索" }],
    voice_suggestion: {
      recommended_prefs: ["direct", "calm"],
      rationale: "直接先给要点更省心。",
      draft_rules: ["不堆砌客套"],
    },
    practice_suggestion: {
      title: "收尾前复核一次",
      body: "每次收事前停两分钟回顾发心。",
      markdown_snippet: "## 收尾复核\n- 对照发心与事实\n",
    },
  });
  const rMir = await pMir;
  assert.equal(rMir.ok, true);
  if (rMir.ok) {
    assert.deepEqual(rMir.data.voice_suggestion?.recommended_prefs, ["direct", "calm"]);
    assert.equal(rMir.data.practice_suggestion?.title, "收尾前复核一次");
  }
});
