// Android/Expo lens cards & screens logic tests: w5 re-exports (previewLens, fetchCities, fetchMirror, labels),
// Bazi/Ziwei/Liuyao pure chart helpers, reading summary/freeze/revisit badges, city quick-fill & birth preview
// readiness, and morning due-revisit filtering. Strictly fictional test data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { Req, Res } from "../../../protocol/frames.ts";
import type { BaziChartData, LiuyaoChartData, Reading, ZiweiChartData } from "../../../protocol/api/entities.ts";
import type { DueRevisit } from "../../../protocol/api/ledgers.ts";
import type { BootstrapRes } from "../../../protocol/api/stream.ts";
import { Store } from "../src/store/store.ts";
import { Writes, type WriteConn } from "../src/conn/writes.ts";
import {
  fetchCities as fetchCitiesFromActions,
  fetchMirror as fetchMirrorFromActions,
  makeW5Actions,
  previewLens as previewLensFromActions,
} from "../src/w5/actions.ts";
import { fetchCities, fetchMirror, previewLens, type PostConn, type ReadConn } from "../src/w5/fetch.ts";
import {
  castMethodName,
  interpretationModeLabel,
  lensMethodName,
  lensName,
  sourceSlotName,
} from "../src/w5/labels.ts";
import {
  CAST_METHOD_CHOICES,
  FALLBACK_CITIES,
  REVISIT_QUICK_OPTIONS,
  activeDayunOf,
  applyCityToProfileValues,
  buildLensSummaryForCrosscheck,
  computeRevisitDate,
  computeSanfang,
  defaultMethodForLens,
  defaultQuestionFor,
  elementTone,
  extractBirthDraft,
  filterCities,
  filterDueRevisits,
  findMingPalace,
  findShenPalace,
  formatCalendarLabel,
  formatCastMethod,
  formatFrozenSeal,
  formatGenderLabel,
  formatInterpretationLabel,
  formatLongitude,
  formatTimezone,
  formatVoidLabel,
  getSanfangRelation,
  horizonForMethod,
  isBirthPreviewReady,
  isOverdueRevisit,
  isReadingFrozen,
  mergeCityResults,
  methodsForLens,
  movingMarker,
  normalizeElementBars,
  readingChartTag,
  readingRevisitPending,
  resolveLineYang,
  resolveTransformedYang,
  shortMethodLabel,
  sihuaShortChar,
  sihuaSlug,
  sihuaTone,
  sortDueRevisits,
  sortLinesTopToBottom,
  sortPalacesFromMing,
  ziweiModeLabel,
} from "../src/components/lens/helpers.ts";

// ── Fictional Fixtures ────────────────────────────────────────────────────────────────────────────────────────

const SAMPLE_BAZI: BaziChartData = {
  kind: "bazi",
  calendar: "solar",
  solarDate: "1992-08-15 09:30",
  trueSolarTime: "1992-08-15 09:31",
  lunarLabel: "壬申年七月十七 巳时",
  gender: "female",
  place: "杭州",
  dayMaster: {
    stem: "丙",
    element: "火",
    polarity: "阳",
    strength: "身中偏弱",
    favorable: ["木", "火"],
  },
  pillars: [
    {
      key: "year", label: "年柱", stem: "壬", branch: "申", stemElement: "水", branchElement: "金",
      tenGod: "七杀", hiddenStems: [{ stem: "庚", element: "金", tenGod: "偏财" }], nayin: "剑锋金", lifeStage: "病",
    },
    {
      key: "month", label: "月柱", stem: "戊", branch: "申", stemElement: "土", branchElement: "金",
      tenGod: "食神", hiddenStems: [{ stem: "庚", element: "金", tenGod: "偏财" }], nayin: "大驿土", lifeStage: "病",
    },
    {
      key: "day", label: "日柱", stem: "丙", branch: "寅", stemElement: "火", branchElement: "木",
      tenGod: "日主", hiddenStems: [{ stem: "甲", element: "木", tenGod: "偏印" }], nayin: "炉中火", lifeStage: "长生",
    },
    {
      key: "hour", label: "时柱", stem: "癸", branch: "巳", stemElement: "水", branchElement: "火",
      tenGod: "正官", hiddenStems: [{ stem: "丙", element: "火", tenGod: "比肩" }], nayin: "长流水", lifeStage: "临官",
    },
  ],
  elements: [
    { element: "火", count: 2, percent: 25 },
    { element: "木", count: 1, percent: 12.5 },
    { element: "水", count: 2, percent: 25 },
    { element: "金", count: 2, percent: 25 },
    { element: "土", count: 1, percent: 12.5 },
  ],
  voidBranches: ["戌", "亥"],
  dayunStartAge: 3,
  dayun: [
    { stem: "己", branch: "酉", startAge: 3, endAge: 12, startYear: 1995, tenGod: "伤官", active: false },
    { stem: "庚", branch: "戌", startAge: 13, endAge: 22, startYear: 2005, tenGod: "偏财", active: false },
    { stem: "辛", branch: "亥", startAge: 23, endAge: 32, startYear: 2015, tenGod: "正财", active: false },
    { stem: "壬", branch: "子", startAge: 33, endAge: 42, startYear: 2025, tenGod: "七杀", active: true },
  ],
  liunian: { year: 2026, stem: "丙", branch: "午", tenGod: "比肩" },
  liuyue: { month: 5, term: "芒种", stem: "甲", branch: "午", tenGod: "偏印" },
};

const SAMPLE_ZIWEI: ZiweiChartData = {
  kind: "ziwei",
  mode: "natal",
  solarDate: "1992-08-15 09:30",
  trueSolarTime: "1992-08-15 09:31",
  lunarLabel: "壬申年七月十七 巳时",
  gender: "female",
  place: "杭州",
  bureau: "火六局",
  mingBranch: "寅",
  shenBranch: "午",
  mingMaster: "禄存",
  shenMaster: "天同",
  yearStem: "壬",
  sihua: { lu: "天梁", quan: "紫微", ke: "左辅", ji: "武曲" },
  palaces: [
    {
      branch: "寅", stem: "壬", name: "命宫", isMing: true, daxian: "6-15",
      majorStars: [{ name: "紫微", brightness: "旺", sihua: "化权" }, { name: "天府", brightness: "庙" }],
      auxStars: [{ name: "左辅", kind: "lucun", sihua: "化科" }],
      sanfang: ["寅", "午", "戌", "申"],
    },
    {
      branch: "卯", stem: "癸", name: "父母", daxian: "16-25",
      majorStars: [{ name: "太阴", brightness: "陷" }],
      auxStars: [],
      sanfang: ["卯", "未", "亥", "酉"],
    },
    {
      branch: "午", stem: "丙", name: "官禄", isShen: true, daxian: "46-55",
      majorStars: [{ name: "廉贞", brightness: "庙" }],
      auxStars: [{ name: "文昌", kind: "auspicious" }],
      sanfang: ["午", "戌", "寅", "子"],
    },
    {
      branch: "申", stem: "戊", name: "迁移", daxian: "66-75",
      majorStars: [{ name: "七杀", brightness: "庙" }],
      auxStars: [],
      sanfang: ["申", "子", "辰", "寅"],
    },
    {
      branch: "戌", stem: "庚", name: "财帛", daxian: "86-95",
      majorStars: [{ name: "武曲", brightness: "庙", sihua: "化忌" }],
      auxStars: [],
      sanfang: ["戌", "寅", "午", "辰"],
    },
  ],
};

const SAMPLE_LIUYAO: LiuyaoChartData = {
  kind: "liuyao",
  castMethod: "coins",
  castTime: "2026-06-07 10:15",
  ganzhi: { year: "丙午", month: "甲午", day: "戊辰", hour: "丁巳" },
  voidBranches: ["戌", "亥"],
  question: "推进这个阶段方案节奏如何",
  primary: {
    name: "水火既济",
    shortName: "既济",
    number: 63,
    palace: "坎宫",
    palaceElement: "水",
    upperTrigram: "坎",
    lowerTrigram: "离",
    guaCi: "亨，小利贞，初吉终乱。",
    xiangCi: "水在火上，既济；君子以思患而豫防之。",
    plainSummary: "局势已成，宜守成防微。",
  },
  transformed: {
    name: "泽火革",
    shortName: "革",
    number: 49,
    upperTrigram: "兑",
    lowerTrigram: "离",
    guaCi: "巳日乃孚，元亨利贞，悔亡。",
    plainSummary: "顺势微调，择机更新。",
  },
  nuclear: { name: "火水未济", shortName: "未济", number: 64 },
  lines: [
    { position: 1, label: "初九", value: 7, yinYang: "yang", moving: false, branch: "卯", element: "木", relative: "子孙", spirit: "朱雀", yaoCi: "曳其轮，濡其尾，无咎。" },
    { position: 2, label: "六二", value: 8, yinYang: "yin", moving: false, branch: "丑", element: "土", relative: "官鬼", spirit: "勾陈", yaoCi: "妇丧其茀，勿逐，七日得。" },
    { position: 3, label: "九三", value: 7, yinYang: "yang", moving: false, branch: "亥", element: "水", relative: "兄弟", spirit: "螣蛇", isShi: true, yaoCi: "高宗伐鬼方，三年克之，小人勿用。" },
    { position: 4, label: "六四", value: 6, yinYang: "yin", moving: true, changedTo: "yang", branch: "亥", element: "水", relative: "兄弟", spirit: "白虎", isVoid: true, yaoCi: "繻有衣袽，终日戒。" },
    { position: 5, label: "九五", value: 9, yinYang: "yang", moving: true, changedTo: "yin", branch: "戌", element: "土", relative: "官鬼", spirit: "玄武", yaoCi: "东邻杀牛，不如西邻之禴祭。" },
    { position: 6, label: "上六", value: 8, yinYang: "yin", moving: false, branch: "子", element: "水", relative: "兄弟", spirit: "青龙", isYing: true, yaoCi: "濡其首，厉。" },
  ],
  movingPositions: [4, 5],
  ruleHint: "二爻动，以本卦二动爻辞并参，以上动爻为主。",
};

const SAMPLE_READING = (extra: Partial<Reading> = {}): Reading => ({
  id: "r101",
  ts: 1_780_000_000_000,
  lens: "liuyao",
  lens_name: "六爻",
  method: "cast",
  profile_version: null,
  question: "推进这个阶段方案节奏如何",
  horizon: null,
  period: null,
  matter_id: null,
  outlook_id: null,
  reading: "局势已经成形，先把边界和验收收紧再往前走。",
  notice: ["留出缓冲时间"],
  claims: [{ claim: "一周内可见阶段反馈", revisit_at: "2026-06-14", look_for: "是否收到明确回复" }],
  chart_ref: null,
  frozen_hash: "a1b2c3d4e5f60708",
  status: "done",
  error: null,
  requested_by: "owner",
  done_at: 1_780_000_010_000,
  revisits: [],
  chart_data: SAMPLE_LIUYAO,
  interpretation_mode: "local_engine",
  method_label: "观象系辞",
  ...extra,
});

// ── FakeConn for w5 re-export & action checks ─────────────────────────────────────────────────────────────────

type SentReq = { method: Req["method"]; path: string; body?: unknown; query?: Record<string, string>; client_op_id?: string; resolve: (r: Res) => void };

class FakeConn implements WriteConn, ReadConn, PostConn {
  live = true;
  sent: SentReq[] = [];
  #subs = new Set<(s: { s: string }) => void>();
  #id = 1;
  request(method: Req["method"], path: string, opts?: { body?: unknown; query?: Record<string, string>; client_op_id?: string }): Promise<Res> {
    return new Promise<Res>((resolve) => {
      this.sent.push({ method, path, body: opts?.body, query: opts?.query, client_op_id: opts?.client_op_id, resolve });
    });
  }
  subscribe(fn: (s: { s: string }) => void): () => void { this.#subs.add(fn); return () => this.#subs.delete(fn); }
  answer(i: number, status: number, body?: unknown, seq?: number): void {
    this.sent[i]!.resolve({ t: "res", id: this.#id++, status, ...(body !== undefined ? { body } : {}), ...(seq !== undefined ? { seq } : {}) });
  }
}

const boot = (seq: number): BootstrapRes => ({
  seq, threads: [], runs: [], approvals: [], tasks: [], devices: [], timelines: {}, ease: { on: false, since: null, day: null }, reads: [],
});

// ── 1. w5 re-exports & client wire checks ─────────────────────────────────────────────────────────────────────

test("app w5 labels & fetch/actions re-export all lens helpers", () => {
  assert.equal(previewLensFromActions, previewLens);
  assert.equal(fetchCitiesFromActions, fetchCities);
  assert.equal(fetchMirrorFromActions, fetchMirror);

  assert.equal(lensName("bazi"), "八字");
  assert.equal(lensName("ziwei"), "紫微");
  assert.equal(lensName("liuyao"), "六爻");
  assert.equal(lensMethodName("bazi", "natal"), "四柱本命");
  assert.equal(lensMethodName("ziwei", "zhanbu"), "紫占");
  assert.equal(lensMethodName("liuyao", "cast"), "观象系辞");
  assert.equal(castMethodName("coins"), "三钱法");
  assert.equal(castMethodName("dayan"), "大衍筮法");
  assert.equal(castMethodName("time"), "时间起卦");
  assert.equal(interpretationModeLabel("offline_llm"), "离线深度解读");
  assert.equal(interpretationModeLabel("local_engine"), "本地排盘初解");
  assert.equal(sourceSlotName("facts"), "客观事实");
  assert.equal(sourceSlotName("lens"), "镜头视角");
});

test("previewLens, fetchCities, fetchMirror parse protocol responses cleanly", async () => {
  const conn = new FakeConn();

  const pPreview = previewLens(conn, { lens: "bazi", method: "natal", birth: { date: "1992-08-15", time: "09:30", gender: "female", longitude: 120.155 } });
  assert.equal(conn.sent[0]!.method, "POST");
  assert.equal(conn.sent[0]!.path, "/api/v1/lenses/preview");
  conn.answer(0, 200, { lens: "bazi", method: "natal", chart_data: SAMPLE_BAZI, chart_text: "四柱文本", summary: "丙火日主" });
  const rPreview = await pPreview;
  assert.equal(rPreview.ok, true);
  if (rPreview.ok) assert.equal(rPreview.data.chart_data.kind, "bazi");

  const pCities = fetchCities(conn, "杭州");
  assert.equal(conn.sent[1]!.method, "GET");
  assert.equal(conn.sent[1]!.path, "/api/v1/lenses/cities");
  assert.deepEqual(conn.sent[1]!.query, { q: "杭州" });
  conn.answer(1, 200, {
    cities: [{ name: "杭州", province: "浙江", lon: 120.155, tz: 8 }],
    shichen: [{ id: "si", label: "巳时", range: "09:00–11:00", midpoint: "10:00" }],
  });
  const rCities = await pCities;
  assert.equal(rCities.ok, true);
  if (rCities.ok) assert.equal(rCities.data.cities[0]!.name, "杭州");

  const pMirror = fetchMirror(conn);
  assert.equal(conn.sent[2]!.path, "/api/v1/lenses/mirror");
  conn.answer(2, 200, { birth_ready: true, bazi: SAMPLE_BAZI, hypotheses: [] });
  const rMirror = await pMirror;
  assert.equal(rMirror.ok, true);
});

test("w5.askReading and w5.createCrosscheck send full lens payloads", async () => {
  const store = new Store();
  store.bootstrap(boot(1));
  const conn = new FakeConn();
  const writes = new Writes({ conn, store, newId: () => "op_lens_0001" });
  const a = makeW5Actions(writes, store, () => 10_000);

  const pAsk = a.askReading({
    lens: "liuyao",
    method: "cast",
    cast_method: "coins",
    mode: "auto",
    revisit_at: "2026-06-14",
    question: "看下周合作推进",
  });
  assert.equal(conn.sent[0]!.path, "/api/v1/readings");
  assert.deepEqual(conn.sent[0]!.body, {
    lens: "liuyao",
    method: "cast",
    cast_method: "coins",
    mode: "auto",
    revisit_at: "2026-06-14",
    question: "看下周合作推进",
  });
  conn.answer(0, 200, { seq: 2, reading: SAMPLE_READING() }, 2);
  store.beat(2);
  assert.equal((await pAsk).ok, true);

  const pCross = a.createCrosscheck({
    kind: "ad_hoc",
    question: "推进这个阶段方案节奏如何",
    reading_id: "r101",
    facts_summary: "核心里程碑已对齐，待确认两项边界",
    lens_summary: buildLensSummaryForCrosscheck(SAMPLE_READING()),
  });
  assert.equal(conn.sent[1]!.path, "/api/v1/crosschecks");
  assert.equal((conn.sent[1]!.body as { reading_id?: string }).reading_id, "r101");
  conn.answer(1, 200, { ok: true }, 3);
  store.beat(3);
  assert.equal((await pCross).ok, true);
});

// ── 2. Bazi helpers ───────────────────────────────────────────────────────────────────────────────────────────

test("Bazi helpers: element normalization, active DaYun, labels", () => {
  const bars = normalizeElementBars(SAMPLE_BAZI.elements);
  assert.deepEqual(bars.map((b) => b.element), ["木", "火", "土", "金", "水"]);
  assert.equal(bars[0]!.percent, 12.5);
  assert.equal(bars[1]!.tone.slug, "fire");
  assert.equal(elementTone("未知").slug, "neutral");

  // fallback percent calculation from counts when percents are zero
  const derived = normalizeElementBars([
    { element: "木", count: 3, percent: 0 },
    { element: "水", count: 1, percent: 0 },
  ]);
  assert.equal(derived[0]!.percent, 75);
  assert.equal(derived[4]!.percent, 25);

  const cur = activeDayunOf(SAMPLE_BAZI);
  assert.equal(cur?.stem, "壬");
  assert.equal(cur?.branch, "子");
  assert.equal(formatCalendarLabel("solar"), "公历");
  assert.equal(formatCalendarLabel("lunar"), "农历");
  assert.equal(formatGenderLabel("female"), "女");
  assert.equal(formatVoidLabel(["戌", "亥"]), "戌亥");
});

// ── 3. Ziwei helpers ──────────────────────────────────────────────────────────────────────────────────────────

test("Ziwei helpers: 命宫/身宫 lookup, 12-palace ordering, 三方四正 & 四化 tones", () => {
  assert.equal(findMingPalace(SAMPLE_ZIWEI)?.branch, "寅");
  assert.equal(findShenPalace(SAMPLE_ZIWEI)?.branch, "午");
  assert.equal(sortPalacesFromMing(SAMPLE_ZIWEI)[0]?.branch, "寅");

  assert.deepEqual(computeSanfang("寅", findMingPalace(SAMPLE_ZIWEI)), ["寅", "午", "戌", "申"]);
  // deterministic fallback when payload omits sanfang
  assert.deepEqual(computeSanfang("子", null), ["子", "辰", "申", "午"]);

  assert.equal(getSanfangRelation("寅", "寅", SAMPLE_ZIWEI.palaces), "self");
  assert.equal(getSanfangRelation("寅", "申", SAMPLE_ZIWEI.palaces), "opposite");
  assert.equal(getSanfangRelation("寅", "午", SAMPLE_ZIWEI.palaces), "trine");
  assert.equal(getSanfangRelation("寅", "卯", SAMPLE_ZIWEI.palaces), null);

  assert.equal(sihuaSlug("化禄"), "lu");
  assert.equal(sihuaShortChar("化忌"), "忌");
  assert.equal(sihuaTone("权")?.text, "text-warning");
  assert.equal(ziweiModeLabel("zhanbu"), "紫占盘");
});

// ── 4. Liuyao helpers ─────────────────────────────────────────────────────────────────────────────────────────

test("Liuyao helpers: top-to-bottom line order, moving markers, transformed polarity", () => {
  const ordered = sortLinesTopToBottom(SAMPLE_LIUYAO.lines);
  assert.deepEqual(ordered.map((l) => l.position), [6, 5, 4, 3, 2, 1]);

  const pos5 = ordered.find((l) => l.position === 5)!; // 老阳 9 -> 阴
  const pos4 = ordered.find((l) => l.position === 4)!; // 老阴 6 -> 阳
  const pos3 = ordered.find((l) => l.position === 3)!; // 少阳 7 -> 静

  assert.equal(resolveLineYang(pos5), true);
  assert.equal(resolveTransformedYang(pos5), false);
  assert.equal(movingMarker(pos5), "○");

  assert.equal(resolveLineYang(pos4), false);
  assert.equal(resolveTransformedYang(pos4), true);
  assert.equal(movingMarker(pos4), "×");

  assert.equal(movingMarker(pos3), null);
  assert.equal(resolveTransformedYang(pos3), true);
  assert.equal(formatCastMethod("coins"), "三钱法");
});

// ── 5. Can tab & Reading summary helpers ──────────────────────────────────────────────────────────────────────

test("Can helpers: methods, cast choices, revisit date presets, chart tags & freeze/revisit badges", () => {
  assert.deepEqual(methodsForLens("bazi").map((m) => m.label), ["本命", "流月", "流年"]);
  assert.deepEqual(methodsForLens("ziwei").map((m) => m.label), ["本命", "流月", "紫占"]);
  assert.deepEqual(methodsForLens("liuyao").map((m) => m.label), ["起卦", "日运", "周运", "月运"]);
  assert.equal(shortMethodLabel("liuyao", "month"), "月运");
  assert.equal(defaultMethodForLens("liuyao"), "cast");
  assert.equal(defaultMethodForLens("bazi"), "natal");
  assert.equal(CAST_METHOD_CHOICES.length, 3);
  assert.equal(REVISIT_QUICK_OPTIONS.length, 4);

  assert.equal(computeRevisitDate("", "2026-06-07"), undefined);
  assert.equal(computeRevisitDate("3d", "2026-06-07"), "2026-06-10");
  assert.equal(computeRevisitDate("7d", "2026-06-07"), "2026-06-14");
  assert.equal(computeRevisitDate("30d", "2026-06-07"), "2026-07-07");
  assert.equal(horizonForMethod("month"), "month");
  assert.equal(horizonForMethod("cast"), undefined);
  assert.ok(defaultQuestionFor("liuyao", "cast").includes("六爻"));

  assert.equal(readingChartTag(SAMPLE_LIUYAO), "水火既济 → 泽火革");
  assert.equal(readingChartTag({ ...SAMPLE_LIUYAO, transformed: undefined }), "水火既济");
  assert.equal(readingChartTag(SAMPLE_ZIWEI), "火六局 · 命宫紫微天府");
  assert.ok(readingChartTag(SAMPLE_BAZI)?.startsWith("丙火 · 身中偏弱"));
  assert.equal(readingChartTag(undefined), null);

  const rd = SAMPLE_READING();
  assert.equal(isReadingFrozen(rd), true);
  assert.equal(isReadingFrozen({ ...rd, status: "running" }), false);
  assert.equal(formatFrozenSeal(rd.frozen_hash), "原文已冻结 · #a1b2c3d4");
  assert.equal(formatInterpretationLabel(rd.interpretation_mode), "本地排盘初解");

  // Pending revisit checks
  assert.equal(readingRevisitPending(rd, "2026-06-13"), false);
  assert.equal(readingRevisitPending(rd, "2026-06-14"), true);
  assert.equal(
    readingRevisitPending({ ...rd, revisits: [{ id: "v1", claim_idx: 0, ts: 1, text: "已复盘", feeling: "resonant", src: "owner" }] }, "2026-06-14"),
    false,
  );
});

// ── 6. City quick-fill & Birth preview readiness (`du/chart.tsx`) ─────────────────────────────────────────────

test("City quick-fill search, merge, profile patching, and birth preview readiness", () => {
  assert.equal(filterCities(FALLBACK_CITIES, "hz")[0]?.name, "杭州");
  assert.equal(filterCities(FALLBACK_CITIES, "成都")[0]?.name, "成都");
  assert.equal(formatLongitude(120.155), "120.16°E");
  assert.equal(formatLongitude(-74.006), "74.01°W");
  assert.equal(formatTimezone(8), "UTC+8");
  assert.equal(formatTimezone(-5), "UTC-5");

  const merged = mergeCityResults(
    [{ name: "大理", province: "云南", lon: 100.226, tz: 8 }, { name: "杭州", province: "浙江", lon: 120.155, tz: 8 }],
    FALLBACK_CITIES,
    "",
    6,
  );
  assert.equal(merged[0]!.name, "大理");
  assert.equal(merged.filter((c) => c.name === "杭州").length, 1);

  const original = {
    birth: { date: "1992-08-15", time: "09:30", gender: "female", calendar: "solar" },
    lenses: { bazi: { enabled: true } },
  };
  const patched = applyCityToProfileValues(original, { name: "杭州", lon: 120.155, tz: 8 });
  assert.equal((original.birth as Record<string, unknown>).place, undefined, "original values untouched");
  const birth = extractBirthDraft(patched);
  assert.equal(birth?.place, "杭州");
  assert.equal(birth?.longitude, 120.155);
  assert.equal(birth?.timezone, 8);
  assert.equal(birth?.date, "1992-08-15");
  assert.deepEqual(patched.lenses, original.lenses);

  assert.equal(isBirthPreviewReady(birth), true);
  assert.equal(isBirthPreviewReady(extractBirthDraft({ birth: { date: "1992-08-15", gender: "female" } })), false);
  assert.equal(isBirthPreviewReady(extractBirthDraft({ birth: { date: "1992-08-15", birth_time_uncertain: true, gender: "male", longitude: 116.407 } })), true);
});

// ── 7. Morning due-revisit filtering & sorting (`today.tsx`) ──────────────────────────────────────────────────

test("filterDueRevisits & sortDueRevisits: overdue first, excludes future, deduplicates", () => {
  const rows: DueRevisit[] = [
    { reading_id: "r3", lens: "bazi", method: "month", question: "下周节奏", claim_idx: 0, claim: "未来断语", revisit_at: "2026-06-20", created_ts: "2026-06-01" },
    { reading_id: "r2", lens: "liuyao", method: "cast", question: "合作推进", claim_idx: 0, claim: "今日到期断语", revisit_at: "2026-06-14", frozen_hash: "11223344", created_ts: "2026-06-07" },
    { reading_id: "r1", lens: "ziwei", method: "zhanbu", question: "行程安排", claim_idx: 1, claim: "已逾期断语", revisit_at: "2026-06-12", created_ts: "2026-06-05" },
    // duplicate reading_id + claim_idx should be dropped
    { reading_id: "r1", lens: "ziwei", method: "zhanbu", question: "行程安排", claim_idx: 1, claim: "已逾期断语", revisit_at: "2026-06-12", created_ts: "2026-06-05" },
  ];

  const due = filterDueRevisits(rows, "2026-06-14");
  assert.equal(due.length, 2);
  assert.equal(due[0]!.reading_id, "r1");
  assert.equal(isOverdueRevisit(due[0]!, "2026-06-14"), true);
  assert.equal(due[1]!.reading_id, "r2");
  assert.equal(isOverdueRevisit(due[1]!, "2026-06-14"), false);

  const sorted = sortDueRevisits([rows[1]!, rows[2]!], "2026-06-14");
  assert.deepEqual(sorted.map((x) => x.reading_id), ["r1", "r2"]);
});

// ── 8. Static purity guardrails: pure React Native Views, zero WebView / raw HTML / clients/web imports ──────

test("lens components and screens stay pure React Native (no WebView, raw HTML, inline SVG, or web imports)", async () => {
  const { readFileSync } = await import("node:fs");
  const { resolve, dirname } = await import("node:path");
  const { fileURLToPath } = await import("node:url");
  const appRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const files = [
    "src/components/lens/helpers.ts",
    "src/components/lens/BaziSummaryCard.tsx",
    "src/components/lens/ZiweiSummaryCard.tsx",
    "src/components/lens/HexagramVisualCard.tsx",
    "src/components/lens/LensChartView.tsx",
    "src/components/lens/index.ts",
    "app/(tabs)/can.tsx",
    "app/can/reading/[id].tsx",
    "app/du/chart.tsx",
    "app/today.tsx",
  ];
  for (const rel of files) {
    const src = readFileSync(resolve(appRoot, rel), "utf8");
    assert.ok(!/react-native-webview|WebView|dangerouslySetInnerHTML|innerHTML|<iframe|<svg\b/i.test(src), `${rel} must not use WebView, raw HTML, or inline SVG`);
    assert.ok(!/clients\/web|\.\.\/web\//.test(src), `${rel} must not import from clients/web`);
  }
});

