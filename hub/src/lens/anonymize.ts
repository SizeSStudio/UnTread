// Strict de-identification for explicit opt-in cloud deep lens synthesis (DESIGN §参3 / §读5.1).
// Strips ALL birth dates/times, solarDate, trueSolarTime, lunarLabel, place/city, gender, dayunStartAge,
// dayun[].startYear/ages, liunian.year, liuyue.month, ziwei daxian & focus year/month, castTime,
// liuyao ganzhi.year/hour, owner names, self/* pages, and lens-notes.md.
// Outputs ONLY abstract structural chart primitives + redacted question.
import type {
  BaziChartData,
  BaziPillar,
  ChartData,
  FiveElement,
  LiuyaoChartData,
  LiuyaoLine,
  ZiweiAuxStar,
  ZiweiChartData,
  ZiweiMajorStar,
} from "./engines/types.ts";

export interface AnonymizedBaziChart {
  kind: "bazi";
  dayMaster: BaziChartData["dayMaster"];
  pillars: BaziPillar[];
  elements: Array<{ element: FiveElement; count: number; percent: number }>;
  voidBranches: [string, string];
  dayun: Array<{
    step: number;
    stem: string;
    branch: string;
    tenGod: string;
    active: boolean;
  }>;
  liunian?: { stem: string; branch: string; tenGod: string };
  liuyue?: { term: string; stem: string; branch: string; tenGod: string };
}

export interface AnonymizedZiweiPalace {
  branch: string;
  stem: string;
  name: string;
  isMing?: boolean;
  isShen?: boolean;
  majorStars: ZiweiMajorStar[];
  auxStars: ZiweiAuxStar[];
  sanfang: string[];
}

export interface AnonymizedZiweiChart {
  kind: "ziwei";
  mode: ZiweiChartData["mode"];
  bureau: string;
  mingBranch: string;
  shenBranch: string;
  mingMaster: string;
  shenMaster: string;
  yearStem: string;
  sihua: ZiweiChartData["sihua"];
  palaces: AnonymizedZiweiPalace[];
  focus?: {
    liunianBranch?: string;
    liuyueBranch?: string;
  };
}

export interface AnonymizedLiuyaoChart {
  kind: "liuyao";
  castMethod: string;
  ganzhi: { month: string; day: string };
  voidBranches: [string, string];
  binary: string;
  transformedBinary?: string;
  primary: LiuyaoChartData["primary"];
  transformed?: LiuyaoChartData["transformed"];
  nuclear?: LiuyaoChartData["nuclear"];
  lines: LiuyaoLine[];
  movingPositions: number[];
  ruleHint: string;
}

export type AnonymizedChartData =
  | AnonymizedBaziChart
  | AnonymizedZiweiChart
  | AnonymizedLiuyaoChart;

export interface AnonymizedLensPayload {
  lens: ChartData["kind"];
  chart: AnonymizedChartData;
  question: string;
}

const escapeRe = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function stripTokens(text: string, terms: readonly string[], replacement: string): string {
  let out = text;
  const uniq = [...new Set(terms.map((t) => t.trim()).filter((t) => t.length >= 2))]
    .sort((a, b) => b.length - a.length);
  for (const term of uniq) {
    out = out.replace(new RegExp(escapeRe(term), "gi"), replacement);
  }
  return out;
}

function expandPlaceVariants(place?: string): string[] {
  if (!place || !place.trim()) return [];
  const p = place.trim();
  const out = [p];
  const base = p.replace(/(?:特别行政区|自治区|自治州|省|市|区|县)$/u, "");
  if (base && base !== p && base.length >= 2) out.push(base);
  return out;
}

/**
 * Scrub owner names, birth/cast dates & times, cities, emails, phones, and channel IDs from a lens question
 * before optional opt-in cloud synthesis.
 */
export function redactQuestionForCloud(
  question: string,
  ownerNames?: readonly string[],
  extraTerms?: { places?: readonly string[]; dates?: readonly string[] },
): string {
  let out = String(question ?? "").trim();
  if (!out) return "";

  if (ownerNames?.length) {
    out = stripTokens(out, ownerNames, "[提问者]");
  }
  if (extraTerms?.places?.length) {
    out = stripTokens(out, extraTerms.places, "[地点已脱敏]");
  }
  if (extraTerms?.dates?.length) {
    out = stripTokens(out, extraTerms.dates, "[时间已脱敏]");
  }

  // Strip explicit birth/origin place clauses even when chartData has no `place` field (e.g. Liuyao)
  out = out.replace(/(?:出?生于|出生在|籍贯[：:\s]?)\s*[\u4e00-\u9fa5]{2,12}/g, "[出生地已脱敏]");
  // Strip explicit dates (YYYY-MM-DD / YYYY/MM/DD / YYYY.MM.DD / YYYY年M月D日 / YYYY年)
  out = out.replace(/\b(?:19|20)\d{2}[-/.]\d{1,2}(?:[-/.]\d{1,2})?\b/g, "[日期已脱敏]");
  out = out.replace(/(?:19|20)\d{2}\s*年(?:\s*\d{1,2}\s*月(?:\s*\d{1,2}\s*[日号]?)?)?/g, "[日期已脱敏]");
  // Strip explicit clock times (HH:MM or HH:MM:SS)
  out = out.replace(/\b(?:[01]?\d|2[0-3]):[0-5]\d(?::[0-5]\d)?\b/g, "[时间已脱敏]");
  // Strip emails, mainland phones, 15/18-digit IDs, and Feishu IDs
  out = out.replace(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g, "[已脱敏]");
  out = out.replace(/(?<!\d)1[3-9]\d{9}(?!\d)/g, "[已脱敏]");
  out = out.replace(/(?<!\d)\d{15,18}[Xx]?(?!\d)/g, "[已脱敏]");
  out = out.replace(/\b(?:ou|oc|on)_[A-Za-z0-9]{6,}\b/g, "[已脱敏]");

  return out.replace(/\s+/g, " ").trim().slice(0, 500);
}

/**
 * Pure de-identification of structured ChartData + question for explicit opt-in cloud synthesis.
 * NEVER includes birth date/time, solarDate, trueSolarTime, lunarLabel, place, gender,
 * dayunStartAge, startYear, liunian.year, castTime, ganzhi.year, owner names, self/* pages, or lens-notes.md.
 */
export function anonymizeChartForCloud(
  chartData: ChartData,
  question: string,
  ownerNames: readonly string[] = [],
  extraOpts?: { places?: readonly string[]; dates?: readonly string[] },
): AnonymizedLensPayload {
  const places: string[] = [];
  const dates: string[] = [];
  for (const p of extraOpts?.places ?? []) places.push(...expandPlaceVariants(p));
  for (const d of extraOpts?.dates ?? []) if (d && d.trim()) dates.push(d.trim());

  if (chartData.kind === "bazi") {
    places.push(...expandPlaceVariants(chartData.place));
    dates.push(chartData.solarDate, chartData.trueSolarTime, chartData.lunarLabel);
    for (const dy of chartData.dayun) dates.push(String(dy.startYear));
    if (chartData.liunian) dates.push(String(chartData.liunian.year));

    const chart: AnonymizedBaziChart = {
      kind: "bazi",
      dayMaster: {
        stem: chartData.dayMaster.stem,
        element: chartData.dayMaster.element,
        polarity: chartData.dayMaster.polarity,
        strength: chartData.dayMaster.strength,
        favorable: [...chartData.dayMaster.favorable],
      },
      pillars: chartData.pillars.map((p) => ({
        key: p.key,
        label: p.label,
        stem: p.stem,
        branch: p.branch,
        stemElement: p.stemElement,
        branchElement: p.branchElement,
        tenGod: p.tenGod,
        hiddenStems: p.hiddenStems.map((h) => ({ stem: h.stem, element: h.element, tenGod: h.tenGod })),
        nayin: p.nayin,
        lifeStage: p.lifeStage,
      })),
      elements: chartData.elements.map((e) => ({ element: e.element, count: e.count, percent: e.percent })),
      voidBranches: [chartData.voidBranches[0], chartData.voidBranches[1]],
      dayun: chartData.dayun.map((d, idx) => ({
        step: idx + 1,
        stem: d.stem,
        branch: d.branch,
        tenGod: d.tenGod,
        active: Boolean(d.active),
      })),
      ...(chartData.liunian
        ? { liunian: { stem: chartData.liunian.stem, branch: chartData.liunian.branch, tenGod: chartData.liunian.tenGod } }
        : {}),
      ...(chartData.liuyue
        ? { liuyue: { term: chartData.liuyue.term, stem: chartData.liuyue.stem, branch: chartData.liuyue.branch, tenGod: chartData.liuyue.tenGod } }
        : {}),
    };
    return {
      lens: "bazi",
      chart,
      question: redactQuestionForCloud(question, ownerNames, { places, dates }),
    };
  }

  if (chartData.kind === "ziwei") {
    places.push(...expandPlaceVariants(chartData.place));
    dates.push(chartData.solarDate, chartData.lunarLabel);
    if (chartData.trueSolarTime) dates.push(chartData.trueSolarTime);
    if (chartData.focus?.year != null) dates.push(String(chartData.focus.year));

    const focus: AnonymizedZiweiChart["focus"] =
      chartData.focus && (chartData.focus.liunianBranch || chartData.focus.liuyueBranch)
        ? {
            ...(chartData.focus.liunianBranch ? { liunianBranch: chartData.focus.liunianBranch } : {}),
            ...(chartData.focus.liuyueBranch ? { liuyueBranch: chartData.focus.liuyueBranch } : {}),
          }
        : undefined;

    const chart: AnonymizedZiweiChart = {
      kind: "ziwei",
      mode: chartData.mode,
      bureau: chartData.bureau,
      mingBranch: chartData.mingBranch,
      shenBranch: chartData.shenBranch,
      mingMaster: chartData.mingMaster,
      shenMaster: chartData.shenMaster,
      yearStem: chartData.yearStem,
      sihua: { ...chartData.sihua },
      palaces: chartData.palaces.map((p) => ({
        branch: p.branch,
        stem: p.stem,
        name: p.name,
        ...(p.isMing ? { isMing: true } : {}),
        ...(p.isShen ? { isShen: true } : {}),
        majorStars: p.majorStars.map((s) => ({
          name: s.name,
          ...(s.brightness ? { brightness: s.brightness } : {}),
          ...(s.sihua ? { sihua: s.sihua } : {}),
        })),
        auxStars: p.auxStars.map((s) => ({
          name: s.name,
          kind: s.kind,
          ...(s.sihua ? { sihua: s.sihua } : {}),
        })),
        sanfang: [...p.sanfang],
      })),
      ...(focus ? { focus } : {}),
    };
    return {
      lens: "ziwei",
      chart,
      question: redactQuestionForCloud(question, ownerNames, { places, dates }),
    };
  }

  // Liuyao
  dates.push(chartData.castTime);
  if (chartData.ganzhi.year) dates.push(chartData.ganzhi.year);

  const sortedLines = [...chartData.lines].sort((a, b) => a.position - b.position);
  const binary = sortedLines.map((l) => (l.yinYang === "yang" ? "1" : "0")).join("");
  const hasMoving = sortedLines.some((l) => l.moving);
  const transformedBinary = hasMoving
    ? sortedLines.map((l) => ((l.moving && l.changedTo ? l.changedTo : l.yinYang) === "yang" ? "1" : "0")).join("")
    : undefined;

  const chart: AnonymizedLiuyaoChart = {
    kind: "liuyao",
    castMethod: chartData.castMethod,
    ganzhi: { month: chartData.ganzhi.month, day: chartData.ganzhi.day },
    voidBranches: [chartData.voidBranches[0], chartData.voidBranches[1]],
    binary,
    ...(transformedBinary ? { transformedBinary } : {}),
    primary: { ...chartData.primary },
    ...(chartData.transformed ? { transformed: { ...chartData.transformed } } : {}),
    ...(chartData.nuclear ? { nuclear: { ...chartData.nuclear } } : {}),
    lines: sortedLines.map((l) => ({
      position: l.position,
      label: l.label,
      value: l.value,
      yinYang: l.yinYang,
      moving: l.moving,
      ...(l.changedTo ? { changedTo: l.changedTo } : {}),
      branch: l.branch,
      element: l.element,
      relative: l.relative,
      spirit: l.spirit,
      ...(l.isShi ? { isShi: true } : {}),
      ...(l.isYing ? { isYing: true } : {}),
      ...(l.isVoid ? { isVoid: true } : {}),
      yaoCi: l.yaoCi,
    })),
    movingPositions: [...chartData.movingPositions],
    ruleHint: chartData.ruleHint,
  };
  return {
    lens: "liuyao",
    chart,
    question: redactQuestionForCloud(question, ownerNames, { dates }),
  };
}
