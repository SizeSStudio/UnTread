// Issue #268 additive lens protocol contracts: ChartData union, preview, cities, mirror, quick crosscheck, and due revisits.
// Strictly fictional fixtures only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";
import {
  BaziChartData, ChartData, LiuyaoChartData, Reading, ZiweiChartData,
} from "../api/entities.ts";
import * as ledgers from "../api/ledgers.ts";
import { WRITES } from "../api/write.ts";
import { ROUTES, SCHEMAS } from "../schemas.ts";

const FICTIONAL_BAZI: BaziChartData = {
  kind: "bazi",
  calendar: "solar",
  solarDate: "2030-03-15",
  trueSolarTime: "2030-03-15 09:12",
  lunarLabel: "庚戌年二月十二 巳时",
  gender: "female",
  place: "测试城",
  dayMaster: {
    stem: "甲",
    element: "木",
    polarity: "阳",
    strength: "中和",
    favorable: ["水", "木"],
  },
  pillars: [
    {
      key: "year",
      label: "年柱",
      stem: "庚",
      branch: "戌",
      stemElement: "金",
      branchElement: "土",
      tenGod: "七杀",
      hiddenStems: [{ stem: "戊", element: "土", tenGod: "偏财" }],
      nayin: "钗钏金",
      lifeStage: "养",
    },
    {
      key: "month",
      label: "月柱",
      stem: "己",
      branch: "卯",
      stemElement: "土",
      branchElement: "木",
      tenGod: "正财",
      hiddenStems: [{ stem: "乙", element: "木", tenGod: "劫财" }],
      nayin: "城头土",
      lifeStage: "帝旺",
    },
    {
      key: "day",
      label: "日柱",
      stem: "甲",
      branch: "子",
      stemElement: "木",
      branchElement: "水",
      tenGod: "日主",
      hiddenStems: [{ stem: "癸", element: "水", tenGod: "正印" }],
      nayin: "海中金",
      lifeStage: "沐浴",
    },
    {
      key: "hour",
      label: "时柱",
      stem: "己",
      branch: "巳",
      stemElement: "土",
      branchElement: "火",
      tenGod: "正财",
      hiddenStems: [{ stem: "丙", element: "火", tenGod: "食神" }],
      nayin: "大林木",
      lifeStage: "病",
    },
  ],
  elements: [
    { element: "木", count: 2, percent: 25 },
    { element: "火", count: 1, percent: 12.5 },
    { element: "土", count: 3, percent: 37.5 },
    { element: "金", count: 1, percent: 12.5 },
    { element: "水", count: 1, percent: 12.5 },
  ],
  voidBranches: ["戌", "亥"],
  dayunStartAge: 4,
  dayun: [
    { stem: "庚", branch: "辰", startAge: 4, endAge: 13, startYear: 2034, tenGod: "七杀", active: true },
  ],
  liunian: { year: 2035, stem: "乙", branch: "卯", tenGod: "劫财" },
  liuyue: { month: 3, term: "惊蛰", stem: "己", branch: "卯", tenGod: "正财" },
};

const FICTIONAL_ZIWEI: ZiweiChartData = {
  kind: "ziwei",
  mode: "natal",
  solarDate: "2030-03-15",
  trueSolarTime: "2030-03-15 09:12",
  lunarLabel: "庚戌年二月十二 巳时",
  gender: "female",
  place: "测试城",
  bureau: "水二局",
  mingBranch: "寅",
  shenBranch: "申",
  mingMaster: "禄存",
  shenMaster: "天同",
  yearStem: "庚",
  sihua: { lu: "太阳", quan: "武曲", ke: "太阴", ji: "天同" },
  palaces: [
    {
      branch: "寅",
      stem: "戊",
      name: "命宫",
      isMing: true,
      daxian: "2-11",
      majorStars: [{ name: "紫微", brightness: "庙" }],
      auxStars: [{ name: "左辅", kind: "auspicious" }],
      sanfang: ["寅", "午", "戌", "申"],
    },
  ],
  focus: { year: 2035, month: 3, liunianBranch: "卯", liuyueBranch: "巳" },
};

const FICTIONAL_LIUYAO: LiuyaoChartData = {
  kind: "liuyao",
  castMethod: "coins",
  castTime: "2030-03-15 10:00",
  ganzhi: { year: "庚戌", month: "己卯", day: "甲子", hour: "己巳" },
  voidBranches: ["戌", "亥"],
  question: "新项目节奏怎么定",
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
    plainSummary: "格局已成，重点在稳住收尾节奏。",
  },
  transformed: {
    name: "泽火革",
    shortName: "革",
    number: 49,
    upperTrigram: "兑",
    lowerTrigram: "离",
    guaCi: "巳日乃孚，元亨利贞，悔亡。",
    plainSummary: "在条件成熟后再调整方法。",
  },
  nuclear: { name: "火水未济", shortName: "未济", number: 64 },
  lines: [
    {
      position: 1,
      label: "初九",
      value: 7,
      yinYang: "yang",
      moving: false,
      branch: "卯",
      element: "木",
      relative: "子孙",
      spirit: "青龙",
      isYing: true,
      yaoCi: "曳其轮，濡其尾，无咎。",
    },
    {
      position: 6,
      label: "上六",
      value: 6,
      yinYang: "yin",
      moving: true,
      changedTo: "yang",
      branch: "子",
      element: "水",
      relative: "兄弟",
      spirit: "玄武",
      isShi: false,
      isVoid: false,
      yaoCi: "濡其首，厉。",
    },
  ],
  movingPositions: [6],
  ruleHint: "一爻动，以本卦动爻爻辞为主参。",
};

const LEGACY_READING = {
  id: "12",
  ts: 1_700_000_000_000,
  lens: "liuyao",
  method: "cast",
  profile_version: null,
  question: "这周节奏怎么安排",
  horizon: "week",
  period: "2030-W11",
  matter_id: null,
  outlook_id: null,
  reading: "先稳住核心事项，再决定是否加项。",
  notice: ["周中避免临时扩范围"],
  claims: [{ claim: "周中会有一次排期反复", revisit_at: "2030-03-18", look_for: "需求评审是否改期" }],
  chart_ref: null,
  frozen_hash: "fakehash1234",
  status: "done",
  error: null,
  requested_by: "owner",
  done_at: 1_700_000_010_000,
  revisits: [],
};

test("Issue #268 schemas, routes, writes, and privacy are registered and JSON-schema convertible", () => {
  assert.equal(SCHEMAS["entity.chart_data"], ChartData);
  assert.equal(SCHEMAS["entity.chart_data.bazi"], BaziChartData);
  assert.equal(SCHEMAS["entity.chart_data.ziwei"], ZiweiChartData);
  assert.equal(SCHEMAS["entity.chart_data.liuyao"], LiuyaoChartData);

  const ledgerExports = [
    "LensPreviewReq",
    "LensPreviewRes",
    "CitiesQuery",
    "CityItem",
    "CitiesRes",
    "MirrorHypothesis",
    "MirrorRes",
    "MirrorFeedbackReq",
    "MirrorFeedbackRes",
    "CrosscheckCreateReq",
    "DueRevisit",
  ] as const;
  for (const name of ledgerExports) {
    const schema = ledgers[name];
    assert.ok(schema instanceof z.ZodType, `${name} is exported`);
    assert.equal(SCHEMAS[`api.ledgers.${name}`], schema, `api.ledgers.${name} registered`);
    const js = z.toJSONSchema(schema, { unrepresentable: "any", io: "input" });
    assert.equal(typeof js, "object", `${name} converts to JSON schema`);
  }

  for (const s of [ChartData, BaziChartData, ZiweiChartData, LiuyaoChartData, Reading, ledgers.MorningRes, ledgers.Lens, ledgers.ReadingAskReq]) {
    const js = z.toJSONSchema(s, { unrepresentable: "any", io: "input" });
    assert.equal(typeof js, "object");
  }

  const newRoutes = [
    "POST /api/v1/lenses/preview",
    "GET /api/v1/lenses/cities",
    "GET /api/v1/lenses/mirror",
    "POST /api/v1/lenses/mirror/feedback",
    "POST /api/v1/crosschecks",
  ];
  for (const r of newRoutes) assert.ok(ROUTES.includes(r), `route registered: ${r}`);

  assert.equal(WRITES["POST /api/v1/lenses/mirror/feedback"]?.kind, "confirmed");
  assert.equal(WRITES["POST /api/v1/crosschecks"]?.kind, "confirmed");
  // Read-only preview POST stays out of WRITES (no client_op_id)
  assert.equal(WRITES["POST /api/v1/lenses/preview"], undefined);

  assert.equal(ledgers.PRIVACY.mirror, "owner");
  assert.equal(ledgers.PRIVACY.lens_preview, "owner");
});

test("ChartData discriminated union parses bazi, ziwei, liuyao and rejects malformed payloads", () => {
  const bazi = ChartData.parse(FICTIONAL_BAZI);
  assert.equal(bazi.kind, "bazi");
  assert.equal(bazi.voidBranches.length, 2);

  const ziwei = ChartData.parse(FICTIONAL_ZIWEI);
  assert.equal(ziwei.kind, "ziwei");
  assert.equal(ziwei.palaces[0]?.isMing, true);

  const liuyao = ChartData.parse(FICTIONAL_LIUYAO);
  assert.equal(liuyao.kind, "liuyao");
  assert.deepEqual(liuyao.movingPositions, [6]);

  assert.equal(ChartData.safeParse({ kind: "unknown" }).success, false);
  assert.equal(BaziChartData.safeParse({ ...FICTIONAL_BAZI, voidBranches: ["戌"] }).success, false);
  assert.equal(BaziChartData.safeParse({ ...FICTIONAL_BAZI, gender: "other" }).success, false);
  assert.equal(LiuyaoChartData.safeParse({ ...FICTIONAL_LIUYAO, voidBranches: ["戌", "亥", "子"] }).success, false);
});

test("Reading, ReadingAskReq, Lens, and MorningRes stay backward compatible with additive fields", () => {
  // Legacy Reading parses identically
  const legacyRd = Reading.parse(LEGACY_READING);
  assert.equal(legacyRd.chart_data, undefined);
  assert.equal(legacyRd.interpretation_mode, undefined);
  assert.equal(legacyRd.method_label, undefined);

  // Extended Reading parses chart_data, interpretation_mode, method_label
  const richRd = Reading.parse({
    ...LEGACY_READING,
    chart_data: FICTIONAL_LIUYAO,
    interpretation_mode: "local_engine",
    method_label: "观象系辞",
  });
  assert.equal(richRd.chart_data?.kind, "liuyao");
  assert.equal(richRd.interpretation_mode, "local_engine");
  assert.equal(richRd.method_label, "观象系辞");

  // Legacy & extended ReadingAskReq
  assert.equal(ledgers.ReadingAskReq.safeParse({ lens: "liuyao", question: "这周推进顺不顺" }).success, true);
  const ask = ledgers.ReadingAskReq.parse({
    lens: "liuyao",
    question: "这周推进顺不顺",
    method: "cast",
    cast_method: "coins",
    mode: "instant",
    revisit_at: "2030-03-22",
    changed_because: "方案范围已经调整",
    matter_id: 7,
    horizon: "matter",
  });
  assert.equal(ask.cast_method, "coins");
  assert.equal(ask.mode, "instant");
  assert.equal(ask.revisit_at, "2030-03-22");
  assert.equal(ask.changed_because, "方案范围已经调整");

  // Legacy & extended Lens
  const legacyLens = ledgers.Lens.parse({
    id: "ziwei", name: "紫微", on: true, needs_birth: true, methods: ["natal", "zhanbu"], unavailable: null,
  });
  assert.equal(legacyLens.builtin, undefined);
  const richLens = ledgers.Lens.parse({
    id: "bazi",
    name: "八字",
    on: true,
    needs_birth: true,
    methods: ["natal", "month"],
    unavailable: null,
    builtin: true,
    methods_meta: [
      { id: "natal", label: "四柱本命", needs_birth: true, description: "看四柱结构与五行节奏" },
      { id: "month", label: "流月运势", needs_birth: true },
    ],
  });
  assert.equal(richLens.builtin, true);
  assert.equal(richLens.methods_meta?.length, 2);

  // Legacy & extended MorningRes with due_revisits
  const baseMorning = {
    seq: 4,
    date: "2030-03-18",
    brief: null,
    readings: [],
    outlooks: [],
    night: [],
    fyi: 0,
    tidy_pending: 0,
    suggestions_new: 0,
    timers: [],
  };
  assert.equal(ledgers.MorningRes.parse(baseMorning).due_revisits, undefined);
  const richMorning = ledgers.MorningRes.parse({
    ...baseMorning,
    due_revisits: [
      {
        reading_id: "12",
        lens: "liuyao",
        method: "cast",
        question: "这周节奏怎么安排",
        claim_idx: 0,
        claim: "周中会有一次排期反复",
        revisit_at: "2030-03-18",
        look_for: "需求评审是否改期",
        frozen_hash: "fakehash1234",
        created_ts: "2030-03-15T10:00:00Z",
      },
    ],
  });
  assert.equal(richMorning.due_revisits?.length, 1);
  assert.equal(richMorning.due_revisits?.[0]?.reading_id, "12");
});

test("LensPreview, Cities, Mirror, MirrorFeedback, and CrosscheckCreate schemas validate cleanly", () => {
  const previewReq = ledgers.LensPreviewReq.parse({
    lens: "bazi",
    method: "natal",
    target_date: "2030-03-15",
    birth: { date: "2030-03-15", time: "09:12", gender: "female", longitude: 120.15 },
  });
  assert.equal(previewReq.lens, "bazi");
  const previewRes = ledgers.LensPreviewRes.parse({
    lens: "bazi",
    method: "natal",
    chart_data: FICTIONAL_BAZI,
    chart_text: "年柱 庚戌 · 月柱 己卯 · 日柱 甲子 · 时柱 己巳",
    summary: "日主甲木中和，重在节奏稳定。",
  });
  assert.equal(previewRes.chart_data.kind, "bazi");

  const cities = ledgers.CitiesRes.parse({
    cities: [{ name: "测试城", province: "示例省", lon: 120.15, tz: 8 }],
    shichen: [{ id: "si", label: "巳时", range: "09:00-11:00", midpoint: "10:00" }],
  });
  assert.equal(cities.cities[0]?.lon, 120.15);
  assert.equal(cities.shichen[0]?.midpoint, "10:00");

  const mirror = ledgers.MirrorRes.parse({
    birth_ready: true,
    bazi: FICTIONAL_BAZI,
    ziwei: FICTIONAL_ZIWEI,
    hypotheses: [
      {
        id: "h1",
        index: 0,
        title: "先定边界再推进",
        body: "面对模糊任务时，更倾向先理顺结构再动手。",
        source_cue: "八字日主甲木 + 紫微命宫紫微",
      },
    ],
    intro: "以下是基于出生排盘生成的三条观察假设，仅作照镜参考。",
    reading_id: "15",
    voice_ready: false,
  });
  assert.equal(mirror.hypotheses.length, 1);
  assert.equal(mirror.bazi?.kind, "bazi");
  assert.equal(mirror.ziwei?.kind, "ziwei");

  assert.equal(
    ledgers.MirrorFeedbackReq.safeParse({
      hypothesis_id: "h1",
      hypothesis_text: "面对模糊任务时，更倾向先理顺结构再动手。",
      feeling: "resonant",
      note: "确实如此",
      reading_id: "15",
      seed_self: true,
    }).success,
    true,
  );
  assert.equal(
    ledgers.MirrorFeedbackReq.safeParse({
      hypothesis_id: "h1",
      hypothesis_text: "test",
      feeling: "neutral",
    }).success,
    false,
  );
  const fbRes = ledgers.MirrorFeedbackRes.parse({ ok: true, self_item_id: "9", revisit_id: "3" });
  assert.equal(fbRes.ok, true);

  const ccReq = ledgers.CrosscheckCreateReq.parse({
    kind: "matter",
    question: "要不要提前切换架构",
    matter_id: "7",
    reading_id: "12",
    facts_summary: "核心回归测试已全绿，但迁移窗口只有两天。",
    lens_summary: "既济变革：格局将成但收尾防急。",
    agreements: "都提示先稳住收尾再切换。",
    divergences: "事实侧看工期充裕，镜头提示留缓冲。",
    blind_spots: "未核对回滚演练耗时。",
    suggestion: "先做一次灰度回滚再定日期。",
  });
  assert.equal(ccReq.facts_summary.length > 0, true);
  assert.equal(ledgers.CrosscheckCreateReq.safeParse({ question: "缺事实摘要" }).success, false);
});

test("Issue #281 additive MirrorRes suggestions, MatterCreateReq launch fields, and MatterReview contracts", () => {
  // New schemas registered in SCHEMAS and JSON-schema convertible
  for (const name of ["MirrorVoiceSuggestion", "MirrorPracticeSuggestion", "MatterReviewReq", "MatterReviewRes"] as const) {
    const schema = ledgers[name];
    assert.ok(schema instanceof z.ZodType, `${name} is exported`);
    assert.equal(SCHEMAS[`api.ledgers.${name}`], schema, `api.ledgers.${name} registered`);
    const js = z.toJSONSchema(schema, { unrepresentable: "any", io: "input" });
    assert.equal(typeof js, "object", `${name} converts to JSON schema`);
  }

  // POST /api/v1/matters/:id/review registered in ROUTES and WRITES
  assert.ok(ROUTES.includes("POST /api/v1/matters/:id/review"));
  assert.equal(WRITES["POST /api/v1/matters/:id/review"]?.kind, "confirmed");
  assert.equal(WRITES["POST /api/v1/matters/:id/review"]?.locked, undefined);

  // MirrorRes remains backward compatible and accepts additive voice_suggestion / practice_suggestion
  const legacyMirror = ledgers.MirrorRes.parse({
    birth_ready: false,
    hypotheses: [],
  });
  assert.equal(legacyMirror.voice_suggestion, undefined);
  assert.equal(legacyMirror.practice_suggestion, undefined);

  const richMirror = ledgers.MirrorRes.parse({
    birth_ready: true,
    bazi: FICTIONAL_BAZI,
    hypotheses: [],
    voice_suggestion: {
      recommended_prefs: ["direct", "structured"],
      rationale: "先给结论与边界，再展开细节更契合当下节奏。",
      draft_rules: ["先给三点判断，再附依据"],
    },
    practice_suggestion: {
      title: "每周一次边界检查",
      body: "每逢周中停五分钟，确认当前主线没有临时扩范围。",
      markdown_snippet: "## 周中边界检查\n- 核对本周主线收口条件\n",
    },
  });
  assert.deepEqual(richMirror.voice_suggestion?.recommended_prefs, ["direct", "structured"]);
  assert.equal(richMirror.voice_suggestion?.draft_rules?.length, 1);
  assert.equal(richMirror.practice_suggestion?.title, "每周一次边界检查");

  // draft_rules is optional on voice_suggestion
  const voiceNoRules = ledgers.MirrorVoiceSuggestion.parse({
    recommended_prefs: ["concise"],
    rationale: "精炼直接。",
  });
  assert.equal(voiceNoRules.draft_rules, undefined);
  assert.equal(ledgers.MirrorVoiceSuggestion.safeParse({ recommended_prefs: ["concise"] }).success, false);
  assert.equal(ledgers.MirrorPracticeSuggestion.safeParse({ title: "标题", body: "正文" }).success, false);

  // MatterCreateReq remains backward compatible and accepts additive close_condition / intention / direction
  const legacyMatterCreate = ledgers.MatterCreateReq.parse({ title: "季度复盘" });
  assert.equal(legacyMatterCreate.close_condition, undefined);
  assert.equal(legacyMatterCreate.intention, undefined);
  assert.equal(legacyMatterCreate.direction, undefined);

  const launchMatterCreate = ledgers.MatterCreateReq.parse({
    title: "新产品起局",
    domain: "work",
    why: "起局向导创建",
    close_condition: "完成首批测试验证并定版",
    intention: "把核心流程打磨到顺手可用",
    direction: "先保主干体验，再补边缘配置",
  });
  assert.equal(launchMatterCreate.close_condition, "完成首批测试验证并定版");
  assert.equal(launchMatterCreate.intention, "把核心流程打磨到顺手可用");
  assert.equal(launchMatterCreate.direction, "先保主干体验，再补边缘配置");

  // MatterReviewReq & MatterReviewRes validation
  assert.deepEqual(ledgers.MatterReviewReq.parse({}), {});
  for (const status of ["done", "dropped", "parked"] as const) {
    assert.equal(ledgers.MatterReviewReq.parse({ status }).status, status);
  }
  assert.equal(ledgers.MatterReviewReq.safeParse({ status: "active" }).success, false);

  const reviewReq = ledgers.MatterReviewReq.parse({
    status: "done",
    owner_words: "这次节奏比上回稳很多。",
    feeling: "calm",
    facts: "按原定日期交付，无返工。",
    queue_chat: true,
  });
  assert.equal(reviewReq.queue_chat, true);
  assert.equal(reviewReq.status, "done");

  const minReviewRes = ledgers.MatterReviewRes.parse({ ok: true, matter_id: "42" });
  assert.equal(minReviewRes.review_id, undefined);
  assert.equal(minReviewRes.queued_chat, undefined);

  const fullReviewRes = ledgers.MatterReviewRes.parse({
    ok: true,
    matter_id: "42",
    review_id: 7,
    queued_chat: true,
  });
  assert.equal(fullReviewRes.review_id, 7);
  assert.equal(fullReviewRes.queued_chat, true);
  assert.equal(ledgers.MatterReviewRes.safeParse({ ok: true }).success, false);
});
