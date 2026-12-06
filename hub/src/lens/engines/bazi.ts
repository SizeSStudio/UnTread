// Deterministic Four Pillars (四柱八字) charting engine.
// Pure Node 24 erasable TypeScript, zero external dependencies.

import { effectiveBirthTime, lunarToSolar, type Birth } from "../../config/birth.ts";
import {
  BRANCHES,
  BRANCH_ELEMENT,
  FIVE_ELEMENTS,
  JIE_TERMS_BY_BAZI_MONTH,
  STEMS,
  STEM_ELEMENT,
  STEM_POLARITY,
  ganzhiForInstant,
  mod,
  nayinOf,
  solarToLunar,
  surroundingJieTerms,
  wuHuDunYinStem,
} from "./solar-terms.ts";
import type {
  BaziChartData,
  BaziDayun,
  BaziPillar,
  DayMasterStrength,
  EngineOutput,
  FiveElement,
} from "./types.ts";

/** Classical hidden stems per Earthly Branch (本气, 中气, 余气). */
export const HIDDEN_STEMS: Record<string, readonly string[]> = {
  子: ["癸"],
  丑: ["己", "癸", "辛"],
  寅: ["甲", "丙", "戊"],
  卯: ["乙"],
  辰: ["戊", "乙", "癸"],
  巳: ["丙", "庚", "戊"],
  午: ["丁", "己"],
  未: ["己", "丁", "乙"],
  申: ["庚", "壬", "戊"],
  酉: ["辛"],
  戌: ["戊", "辛", "丁"],
  亥: ["壬", "甲"],
};

const LIFE_STAGES = ["长生", "沐浴", "冠带", "临官", "帝旺", "衰", "病", "死", "墓", "绝", "胎", "养"] as const;

/** Starting branch index (长生位) for each stem (0=甲..9=癸); Yang forward, Yin backward. */
const LIFE_STAGE_START: readonly number[] = [
  11, // 甲 -> 亥
  6,  // 乙 -> 午
  2,  // 丙 -> 寅
  9,  // 丁 -> 酉
  2,  // 戊 -> 寅
  9,  // 己 -> 酉
  5,  // 庚 -> 巳
  0,  // 辛 -> 子
  8,  // 壬 -> 申
  3,  // 癸 -> 卯
];

const ELEMENT_INDEX: Record<FiveElement, number> = { 木: 0, 火: 1, 土: 2, 金: 3, 水: 4 };

/** Classical Ten God (十神) relationship of `targetStem` relative to `dayMasterStem`. */
export function tenGodOf(dayMasterStemIdx: number, targetStemIdx: number): string {
  const dmEl = ELEMENT_INDEX[STEM_ELEMENT[mod(dayMasterStemIdx, 10)]!];
  const tgEl = ELEMENT_INDEX[STEM_ELEMENT[mod(targetStemIdx, 10)]!];
  const samePol = mod(dayMasterStemIdx, 2) === mod(targetStemIdx, 2);
  const rel = mod(tgEl - dmEl, 5);
  if (rel === 0) return samePol ? "比肩" : "劫财";
  if (rel === 1) return samePol ? "食神" : "伤官";
  if (rel === 2) return samePol ? "偏财" : "正财";
  if (rel === 3) return samePol ? "七杀" : "正官";
  return samePol ? "偏印" : "正印";
}

/** Twelve Life Stage (十二长生) of `stemIdx` at `branchIdx`. */
export function lifeStageOf(stemIdx: number, branchIdx: number): string {
  const s = mod(stemIdx, 10);
  const b = mod(branchIdx, 12);
  const start = LIFE_STAGE_START[s]!;
  const isYang = s % 2 === 0;
  const offset = isYang ? mod(b - start, 12) : mod(start - b, 12);
  return LIFE_STAGES[offset]!;
}

export interface BaziOptions {
  /** Target date for 流年/流月 & active 大运 highlight ("YYYY-MM-DD" or Date). Defaults to current time. */
  targetDate?: string | Date;
  /** Whether 23:00–23:59 (晚子时) advances Day Pillar to next day. Defaults to false (standard 早/晚子时 split). */
  lateZiAdvancesDay?: boolean;
}

function parseSolarDateParts(s: string): { year: number; month: number; day: number } {
  const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(s.trim());
  if (!m) throw new Error(`无效公历日期: ${s}`);
  return { year: Number(m[1]), month: Number(m[2]), day: Number(m[3]) };
}

function parseTimeParts(t: string): { hour: number; minute: number } {
  const m = /^(\d{1,2}):(\d{2})/.exec(t.trim());
  if (!m) return { hour: 12, minute: 0 };
  return { hour: Number(m[1]), minute: Number(m[2]) };
}

function resolveBirthSolar(b: Birth): { solarDate: string; year: number; month: number; day: number; calendar: "solar" | "lunar" } {
  const calendar: "solar" | "lunar" = b.calendar === "lunar" ? "lunar" : "solar";
  const parts = parseSolarDateParts(b.date);
  if (calendar === "lunar") {
    const converted = lunarToSolar(parts.year, parts.month, parts.day, b.leap_month === true);
    if (!converted) throw new Error(`无效农历日期: ${b.date}${b.leap_month ? " (闰月)" : ""}`);
    const sp = parseSolarDateParts(converted);
    return { solarDate: converted, ...sp, calendar };
  }
  return { solarDate: b.date, ...parts, calendar };
}

function resolveTargetDate(target?: string | Date): { year: number; month: number; day: number } {
  if (!target) {
    const d = new Date();
    return { year: d.getUTCFullYear(), month: d.getUTCMonth() + 1, day: d.getUTCDate() };
  }
  if (target instanceof Date) {
    return { year: target.getUTCFullYear(), month: target.getUTCMonth() + 1, day: target.getUTCDate() };
  }
  return parseSolarDateParts(target);
}

/** Round percentages cleanly so the 5 Five-Element percentages always sum to 100. */
function allocatePercentages(weights: Record<FiveElement, number>): Record<FiveElement, number> {
  const total = FIVE_ELEMENTS.reduce((s, el) => s + weights[el], 0);
  if (total <= 0) return { 木: 20, 火: 20, 土: 20, 金: 20, 水: 20 };

  const exact = FIVE_ELEMENTS.map((el) => {
    const raw = (weights[el] / total) * 100;
    return { el, floor: Math.floor(raw), frac: raw - Math.floor(raw) };
  });
  let remain = 100 - exact.reduce((s, x) => s + x.floor, 0);
  const byFrac = [...exact].sort((a, b) => b.frac - a.frac);
  for (let i = 0; i < remain; i++) byFrac[i]!.floor += 1;

  const out = {} as Record<FiveElement, number>;
  for (const item of exact) out[item.el] = item.floor;
  return out;
}

/** Build deterministic Four Pillars (四柱八字) chart + human/LLM-readable plain text. */
export function buildBaziChart(birth: Birth, opts: BaziOptions = {}): EngineOutput<BaziChartData> {
  const { solarDate, year, month, day, calendar } = resolveBirthSolar(birth);
  const { hour, minute } = parseTimeParts(effectiveBirthTime(birth));
  const tz = birth.timezone ?? 8;
  const lon = birth.longitude;

  const gz = ganzhiForInstant({
    year,
    month,
    day,
    hour,
    minute,
    longitude: lon,
    timezone: tz,
    useTrueSolar: true,
    lateZiAdvancesDay: opts.lateZiAdvancesDay ?? false,
  });

  const lunar = solarToLunar(gz.trueSolar.year, gz.trueSolar.month, gz.trueSolar.day);
  const dmStemIdx = gz.day.stemIdx;
  const dmElement = STEM_ELEMENT[dmStemIdx]!;
  const dmPolarity = STEM_POLARITY[dmStemIdx]!;

  const pillarSpecs: Array<{
    key: "year" | "month" | "day" | "hour";
    label: string;
    pair: { stemIdx: number; branchIdx: number; stem: string; branch: string };
    stemWeight: number;
    branchWeight: number;
  }> = [
    { key: "year", label: "年柱", pair: gz.year, stemWeight: 1.0, branchWeight: 1.2 },
    { key: "month", label: "月柱", pair: gz.month, stemWeight: 1.2, branchWeight: 3.0 },
    { key: "day", label: "日柱", pair: gz.day, stemWeight: 1.0, branchWeight: 1.5 },
    { key: "hour", label: "时柱", pair: gz.hour, stemWeight: 1.0, branchWeight: 1.2 },
  ];

  const weights: Record<FiveElement, number> = { 木: 0, 火: 0, 土: 0, 金: 0, 水: 0 };
  const pillars: BaziPillar[] = pillarSpecs.map((spec) => {
    const stemEl = STEM_ELEMENT[spec.pair.stemIdx]!;
    const branchEl = BRANCH_ELEMENT[spec.pair.branchIdx]!;
    const hiddenNames = HIDDEN_STEMS[spec.pair.branch] ?? [];
    const hiddenSplit =
      hiddenNames.length === 1 ? [1.0] : hiddenNames.length === 2 ? [0.7, 0.3] : [0.6, 0.25, 0.15];

    weights[stemEl] += spec.stemWeight;
    const hiddenStems = hiddenNames.map((hStem, i) => {
      const hIdx = STEMS.indexOf(hStem as (typeof STEMS)[number]);
      const hEl = STEM_ELEMENT[hIdx]!;
      weights[hEl] += spec.branchWeight * (hiddenSplit[i] ?? 0);
      return { stem: hStem, element: hEl, tenGod: tenGodOf(dmStemIdx, hIdx) };
    });

    return {
      key: spec.key,
      label: spec.label,
      stem: spec.pair.stem,
      branch: spec.pair.branch,
      stemElement: stemEl,
      branchElement: branchEl,
      tenGod: spec.key === "day" ? "日主" : tenGodOf(dmStemIdx, spec.pair.stemIdx),
      hiddenStems,
      nayin: nayinOf(spec.pair.stemIdx, spec.pair.branchIdx),
      lifeStage: lifeStageOf(dmStemIdx, spec.pair.branchIdx),
    };
  });

  const percents = allocatePercentages(weights);
  const elements = FIVE_ELEMENTS.map((el) => ({
    element: el,
    count: Math.round(weights[el] * 100) / 100,
    percent: percents[el],
  }));

  // Evaluate Day Master strength from same-element (比劫) + resource-element (印枭) share
  const dmElIdx = ELEMENT_INDEX[dmElement];
  const resourceEl = FIVE_ELEMENTS[mod(dmElIdx - 1, 5)]!;
  const outputEl = FIVE_ELEMENTS[mod(dmElIdx + 1, 5)]!;
  const wealthEl = FIVE_ELEMENTS[mod(dmElIdx + 2, 5)]!;
  const officerEl = FIVE_ELEMENTS[mod(dmElIdx + 3, 5)]!;

  const totalWeight = FIVE_ELEMENTS.reduce((s, el) => s + weights[el], 0);
  // Exclude Day Master stem's own 1.0 weight when measuring ambient chart support
  const ambientTotal = Math.max(0.01, totalWeight - 1.0);
  const supportWeight = Math.max(0, weights[dmElement] - 1.0) + weights[resourceEl];
  const supportRatio = supportWeight / ambientTotal;

  let strength: DayMasterStrength;
  if (supportRatio >= 0.52) strength = "偏强";
  else if (supportRatio <= 0.36) strength = "偏弱";
  else strength = "中和";

  let favorable: string[];
  if (strength === "偏强") {
    const drains: FiveElement[] = [outputEl, wealthEl, officerEl];
    drains.sort((a, b) => weights[a] - weights[b]);
    favorable = [drains[0]!, drains[1]!];
  } else if (strength === "偏弱") {
    favorable = weights[resourceEl] <= weights[dmElement] ? [resourceEl, dmElement] : [dmElement, resourceEl];
  } else {
    const sorted = [...FIVE_ELEMENTS].sort((a, b) => weights[a] - weights[b]);
    favorable = [sorted[0]!, sorted[1]!];
  }

  // DaYun (大运): 阳男阴女顺行，阴男阳女逆行
  const isYangYear = gz.year.stemIdx % 2 === 0;
  const forward = (isYangYear && birth.gender === "male") || (!isYangYear && birth.gender === "female");
  const { prev: prevJie, next: nextJie } = surroundingJieTerms(gz.trueSolar.jdUt);
  const daysToBoundary = forward ? nextJie.jd - gz.trueSolar.jdUt : gz.trueSolar.jdUt - prevJie.jd;
  const dayunStartAge = Math.max(1, Math.round(daysToBoundary / 3));

  const target = resolveTargetDate(opts.targetDate);
  const targetGz = ganzhiForInstant({
    year: target.year,
    month: target.month,
    day: target.day,
    hour: 12,
    minute: 0,
    longitude: 120,
    timezone: 8,
    useTrueSolar: false,
  });
  const approxAge = Math.max(0, target.year - year);

  const dayun: BaziDayun[] = [];
  for (let i = 1; i <= 8; i++) {
    const step = forward ? i : -i;
    const sIdx = mod(gz.month.stemIdx + step, 10);
    const bIdx = mod(gz.month.branchIdx + step, 12);
    const startAge = dayunStartAge + (i - 1) * 10;
    const endAge = startAge + 9;
    const startYear = year + startAge;
    const active = approxAge >= startAge && approxAge <= endAge;
    dayun.push({
      stem: STEMS[sIdx]!,
      branch: BRANCHES[bIdx]!,
      startAge,
      endAge,
      startYear,
      tenGod: tenGodOf(dmStemIdx, sIdx),
      ...(active ? { active: true } : {}),
    });
  }

  const liunian = {
    year: targetGz.baziYear,
    stem: targetGz.year.stem,
    branch: targetGz.year.branch,
    tenGod: tenGodOf(dmStemIdx, targetGz.year.stemIdx),
  };

  const liuyueStemIdx = mod(wuHuDunYinStem(targetGz.year.stemIdx) + (targetGz.baziMonth - 1), 10);
  const liuyueBranchIdx = mod(targetGz.baziMonth + 1, 12);
  const liuyueTerm = JIE_TERMS_BY_BAZI_MONTH[targetGz.baziMonth - 1]?.name ?? targetGz.jieTerm;
  const liuyue = {
    month: targetGz.baziMonth,
    term: liuyueTerm,
    stem: STEMS[liuyueStemIdx]!,
    branch: BRANCHES[liuyueBranchIdx]!,
    tenGod: tenGodOf(dmStemIdx, liuyueStemIdx),
  };

  const chartData: BaziChartData = {
    kind: "bazi",
    calendar,
    solarDate,
    trueSolarTime: gz.trueSolar.formatted,
    lunarLabel: lunar.label,
    gender: birth.gender,
    ...(birth.place ? { place: birth.place } : {}),
    dayMaster: {
      stem: gz.day.stem,
      element: dmElement,
      polarity: dmPolarity,
      strength,
      favorable,
    },
    pillars,
    elements,
    voidBranches: gz.voidBranches,
    dayunStartAge,
    dayun,
    liunian,
    liuyue,
  };

  return { text: formatBaziText(chartData, gz.isEarlyZi, gz.isLateZi, forward), chartData };
}

function formatBaziText(d: BaziChartData, isEarlyZi: boolean, isLateZi: boolean, forward: boolean): string {
  const ziNote = isEarlyZi ? "（早子时）" : isLateZi ? "（晚子时）" : "";
  const lines: string[] = [
    `【四柱八字排盘】`,
    `公历：${d.solarDate}  真太阳时：${d.trueSolarTime}${ziNote}`,
    `农历：${d.lunarLabel}  性别：${d.gender === "male" ? "男（乾造）" : "女（坤造）"}${d.place ? `  出生地：${d.place}` : ""}`,
    `日主：${d.dayMaster.stem}（${d.dayMaster.polarity}${d.dayMaster.element}）  身势参考：${d.dayMaster.strength}  参考喜用：${d.dayMaster.favorable.join("、")}`,
    `日柱空亡：${d.voidBranches[0]}${d.voidBranches[1]}`,
    ``,
    `四柱：`,
    ...d.pillars.map((p) => {
      const hidden = p.hiddenStems.map((h) => `${h.stem}(${h.tenGod})`).join(" ");
      return `  ${p.label}：${p.stem}${p.branch}  [${p.tenGod}]  五行：${p.stemElement}/${p.branchElement}  藏干：${hidden}  长生：${p.lifeStage}  纳音：${p.nayin}`;
    }),
    ``,
    `五行比重：${d.elements.map((e) => `${e.element} ${e.percent}%`).join("  ")}`,
    `大运（${forward ? "顺行" : "逆行"}，约 ${d.dayunStartAge} 岁起运）：`,
    `  ${d.dayun.map((u) => `${u.active ? "*" : ""}${u.stem}${u.branch}(${u.startAge}-${u.endAge}岁/${u.startYear}/${u.tenGod})`).join("  ")}`,
  ];
  if (d.liunian && d.liuyue) {
    lines.push(
      `目标流年：${d.liunian.year} ${d.liunian.stem}${d.liunian.branch}（${d.liunian.tenGod}）  流月：${d.liuyue.term}月 ${d.liuyue.stem}${d.liuyue.branch}（${d.liuyue.tenGod}）`,
    );
  }
  return lines.join("\n");
}
