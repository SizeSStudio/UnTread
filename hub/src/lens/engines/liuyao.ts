// Authentic Liuyao / Zhouyi casting & hexagram arrangement engine (京房纳甲 + 朱熹断卦取辞).
// Supports dayan (大衍 1:3:5:7), coins (三钱 1:3:3:1), time (时间起卦), random,
// plus optional deterministic seed or explicit 6 lines for reproducibility & testing.
// Pure Node 24 erasable TypeScript, zero external dependencies.

import { randomInt } from "node:crypto";
import {
  BRANCHES,
  BRANCH_ELEMENT,
  STEMS,
  ganzhiForInstant,
  mod,
  solarToLunar,
} from "./solar-terms.ts";
import {
  TRIGRAMS,
  TRIGRAM_BY_XIANTIAN,
  hexagramByBinary,
  type HexagramEntry,
} from "./hexagrams-data.ts";
import type { EngineOutput, FiveElement, LiuyaoChartData, LiuyaoLine } from "./types.ts";

export type LiuyaoCastMethod = "dayan" | "coins" | "time" | "random";

export interface LiuyaoOptions {
  method?: LiuyaoCastMethod;
  question?: string;
  /** Cast timestamp (Date or ISO/"YYYY-MM-DD HH:MM"). Defaults to current time. */
  timestamp?: Date | string;
  timezone?: number;
  longitude?: number;
  /** Optional deterministic seed for reproducible casting in tests/previews. */
  seed?: string | number;
  /** Optional explicit 6 line values (bottom→top, each in {6, 7, 8, 9}). Overrides RNG casting. */
  lines?: readonly number[];
}

const ELEMENT_INDEX: Record<FiveElement, number> = { 木: 0, 火: 1, 土: 2, 金: 3, 水: 4 };
const SPIRITS = ["青龙", "朱雀", "勾陈", "腾蛇", "白虎", "玄武"] as const;
const YANG_LABELS = ["初九", "九二", "九三", "九四", "九五", "上九"] as const;
const YIN_LABELS = ["初六", "六二", "六三", "六四", "六五", "上六"] as const;

const CAST_METHOD_ZH: Record<string, string> = {
  dayan: "大衍筮法",
  coins: "三钱法",
  time: "时间起卦",
  random: "程序随机",
};

/** Six Relatives (六亲) of line element relative to the hexagram's palace element. */
export function sixRelativeOf(palaceElement: FiveElement, lineElement: FiveElement): string {
  const rel = mod(ELEMENT_INDEX[lineElement] - ELEMENT_INDEX[palaceElement], 5);
  if (rel === 0) return "兄弟";
  if (rel === 1) return "子孙";
  if (rel === 2) return "妻财";
  if (rel === 3) return "官鬼";
  return "父母";
}

/** Starting index in SPIRITS (六神) from Day Stem index (0=甲..9=癸). */
export function spiritStartForDayStem(dayStemIdx: number): number {
  const s = mod(dayStemIdx, 10);
  if (s <= 1) return 0; // 甲乙起青龙
  if (s <= 3) return 1; // 丙丁起朱雀
  if (s === 4) return 2; // 戊日起勾陈
  if (s === 5) return 3; // 己日起腾蛇
  if (s <= 7) return 4; // 庚辛起白虎
  return 5;              // 壬癸起玄武
}

// Seeded Mulberry32 PRNG for deterministic casts when `seed` is provided.
function makeRng(seed?: string | number): (maxExclusive: number) => number {
  if (seed === undefined) {
    return (maxExclusive: number) => randomInt(0, maxExclusive);
  }
  const s = String(seed);
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  let state = h >>> 0;
  return (maxExclusive: number) => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    const u = ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    return Math.floor(u * maxExclusive);
  };
}

/** Draw one line using authentic 大衍筮法 1:3:5:7 distribution (6:1/16, 9:3/16, 7:5/16, 8:7/16). */
function drawDayanLine(nextInt: (n: number) => number): number {
  const r = nextInt(16);
  if (r < 1) return 6;  // 1/16 老阴
  if (r < 4) return 9;  // 3/16 老阳
  if (r < 9) return 7;  // 5/16 少阳
  return 8;             // 7/16 少阴
}

/** Draw one line using authentic 三钱法 1:3:3:1 distribution (sum of 3 coins with values 2 or 3). */
function drawCoinsLine(nextInt: (n: number) => number): number {
  const c1 = nextInt(2) === 0 ? 2 : 3;
  const c2 = nextInt(2) === 0 ? 2 : 3;
  const c3 = nextInt(2) === 0 ? 2 : 3;
  return c1 + c2 + c3;
}

/** Cast 6 lines (bottom→top) via traditional 时间起卦 (Meihua time-based method). */
function castByTime(yearBranchIdx: number, lunarMonth: number, lunarDay: number, hourBranchIdx: number): number[] {
  const yNum = yearBranchIdx + 1;
  const hNum = hourBranchIdx + 1;
  const sumUpper = yNum + lunarMonth + lunarDay;
  const sumLower = sumUpper + hNum;
  const upperIdx = mod(sumUpper - 1, 8);
  const lowerIdx = mod(sumLower - 1, 8);
  const movingPos = mod(sumLower - 1, 6) + 1; // 1..6

  const lowerBin = TRIGRAM_BY_XIANTIAN[lowerIdx]!.binary;
  const upperBin = TRIGRAM_BY_XIANTIAN[upperIdx]!.binary;
  const fullBin = `${lowerBin}${upperBin}`;

  return fullBin.split("").map((bit, i) => {
    const isMoving = i + 1 === movingPos;
    if (bit === "1") return isMoving ? 9 : 7;
    return isMoving ? 6 : 8;
  });
}

/** Zhu Xi's classic《易学启蒙》reading rule for selecting primary text by moving-line count. */
export function zhuXiRuleHint(primary: HexagramEntry, lines: readonly LiuyaoLine[], transformed?: HexagramEntry): string {
  const moving = lines.filter((l) => l.moving);
  const statics = lines.filter((l) => !l.moving);
  const count = moving.length;

  if (count === 0) {
    return "六爻皆静：以本卦卦辞为主，参看大象辞与世应位置。";
  }
  if (count === 1) {
    const m = moving[0]!;
    return `一爻动：以本卦动爻（${m.label}）爻辞为主，参看变卦（${transformed?.shortName ?? ""}）整体趋向。`;
  }
  if (count === 2) {
    const top = moving[moving.length - 1]!;
    const low = moving[0]!;
    return `二爻动：以本卦两动爻（${low.label}、${top.label}）合看，以上位动爻（${top.label}）为主。`;
  }
  if (count === 3) {
    return `三爻动：以本卦卦辞（贞，看现况）与变卦（${transformed?.shortName ?? ""}）卦辞（悔，看趋向）合看。`;
  }
  if (count === 4) {
    const lowStatic = statics[0]!;
    const highStatic = statics[statics.length - 1]!;
    return `四爻动：以变卦两静爻（第 ${lowStatic.position}、${highStatic.position} 爻）爻辞合看，以下位静爻为主。`;
  }
  if (count === 5) {
    const st = statics[0]!;
    return `五爻动：以变卦唯一静爻（第 ${st.position} 爻）爻辞为主。`;
  }
  if (primary.binary === "111111") {
    return "乾卦六爻皆动：看用九「见群龙无首，吉」，并参看坤卦卦辞。";
  }
  if (primary.binary === "000000") {
    return "坤卦六爻皆动：看用六「利永贞」，并参看乾卦卦辞。";
  }
  return `六爻皆动：以变卦（${transformed?.shortName ?? ""}）卦辞为主，参看本卦整体转向。`;
}

function resolveCastInstant(ts?: Date | string, tz = 8): {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  formatted: string;
} {
  let dt: Date;
  if (ts instanceof Date) dt = ts;
  else if (typeof ts === "string" && ts.trim()) {
    const s = ts.trim();
    const tzSign = tz >= 0 ? "+" : "-";
    const tzStr = `${tzSign}${String(Math.abs(tz)).padStart(2, "0")}:00`;
    const parsed = Date.parse(s.includes("T") ? s : s.replace(" ", "T") + tzStr);
    dt = Number.isNaN(parsed) ? new Date() : new Date(parsed);
  } else {
    dt = new Date();
  }
  const shifted = new Date(dt.getTime() + tz * 3600_000);
  const year = shifted.getUTCFullYear();
  const month = shifted.getUTCMonth() + 1;
  const day = shifted.getUTCDate();
  const hour = shifted.getUTCHours();
  const minute = shifted.getUTCMinutes();
  const p = (n: number) => String(n).padStart(2, "0");
  return {
    year,
    month,
    day,
    hour,
    minute,
    formatted: `${year}-${p(month)}-${p(day)} ${p(hour)}:${p(minute)}`,
  };
}

/** Cast and arrange a complete Liuyao / Zhouyi hexagram reading chart. */
export function castLiuyao(opts: LiuyaoOptions = {}): EngineOutput<LiuyaoChartData> {
  const method: LiuyaoCastMethod = opts.method ?? "dayan";
  const tz = opts.timezone ?? 8;
  const inst = resolveCastInstant(opts.timestamp, tz);

  const gz = ganzhiForInstant({
    year: inst.year,
    month: inst.month,
    day: inst.day,
    hour: inst.hour,
    minute: inst.minute,
    longitude: opts.longitude ?? tz * 15,
    timezone: tz,
    useTrueSolar: opts.longitude !== undefined,
  });

  const lunar = solarToLunar(inst.year, inst.month, inst.day);

  let rawValues: number[];
  if (opts.lines !== undefined) {
    if (opts.lines.length !== 6 || opts.lines.some((v) => v !== 6 && v !== 7 && v !== 8 && v !== 9)) {
      throw new Error("显式六爻数组必须为 6 个 6/7/8/9 整数（由初爻至上爻）");
    }
    rawValues = [...opts.lines];
  } else if (method === "time") {
    rawValues = castByTime(lunar.yearBranchIdx, lunar.month, lunar.day, gz.hour.branchIdx);
  } else {
    const nextInt = makeRng(opts.seed);
    rawValues = Array.from({ length: 6 }, () =>
      method === "dayan" ? drawDayanLine(nextInt) : drawCoinsLine(nextInt),
    );
  }

  const primaryBin = rawValues.map((v) => (v === 7 || v === 9 ? "1" : "0")).join("");
  const primary = hexagramByBinary(primaryBin)!;

  // Moving lines & transformed hexagram (变卦)
  const movingPositions: number[] = [];
  const transformedBin = rawValues
    .map((v, i) => {
      if (v === 9) {
        movingPositions.push(i + 1);
        return "0";
      }
      if (v === 6) {
        movingPositions.push(i + 1);
        return "1";
      }
      return v === 7 ? "1" : "0";
    })
    .join("");
  const transformed = movingPositions.length > 0 ? hexagramByBinary(transformedBin) : undefined;

  // Nuclear hexagram (互卦): lines 2,3,4 as lower trigram + lines 3,4,5 as upper trigram
  const nuclearBin = `${primaryBin[1]}${primaryBin[2]}${primaryBin[3]}${primaryBin[2]}${primaryBin[3]}${primaryBin[4]}`;
  const nuclear = hexagramByBinary(nuclearBin);

  // Najia Earthly Branches (纳甲地支) from lower & upper trigrams
  const lowerTri = TRIGRAMS[primaryBin.slice(0, 3)]!;
  const upperTri = TRIGRAMS[primaryBin.slice(3, 6)]!;
  const najiaBranches: string[] = [...lowerTri.innerBranches, ...upperTri.outerBranches];

  const dayStemIdx = STEMS.indexOf(gz.day.stem as (typeof STEMS)[number]);
  const spiritStart = spiritStartForDayStem(dayStemIdx);
  const voidSet = new Set<string>(gz.voidBranches);

  const lines: LiuyaoLine[] = rawValues.map((val, idx) => {
    const pos = idx + 1;
    const yinYang: "yang" | "yin" = val === 7 || val === 9 ? "yang" : "yin";
    const moving = val === 6 || val === 9;
    const changedTo: "yang" | "yin" | undefined = moving ? (yinYang === "yang" ? "yin" : "yang") : undefined;
    const branch = najiaBranches[idx]!;
    const branchIdx = BRANCHES.indexOf(branch as (typeof BRANCHES)[number]);
    const element = BRANCH_ELEMENT[branchIdx]!;
    const relative = sixRelativeOf(primary.palaceElement, element);
    const spirit = SPIRITS[mod(spiritStart + idx, 6)]!;
    const label = yinYang === "yang" ? YANG_LABELS[idx]! : YIN_LABELS[idx]!;
    const isShi = pos === primary.shiPos;
    const isYing = pos === primary.yingPos;
    const isVoid = voidSet.has(branch);

    return {
      position: pos,
      label,
      value: val,
      yinYang,
      moving,
      ...(changedTo ? { changedTo } : {}),
      branch,
      element,
      relative,
      spirit,
      ...(isShi ? { isShi: true } : {}),
      ...(isYing ? { isYing: true } : {}),
      ...(isVoid ? { isVoid: true } : {}),
      yaoCi: primary.yaoCi[idx]!,
    };
  });

  const ruleHint = zhuXiRuleHint(primary, lines, transformed);

  const chartData: LiuyaoChartData = {
    kind: "liuyao",
    castMethod: method,
    castTime: inst.formatted,
    ganzhi: {
      year: gz.year.text,
      month: gz.month.text,
      day: gz.day.text,
      hour: gz.hour.text,
    },
    voidBranches: gz.voidBranches,
    ...(opts.question ? { question: opts.question } : {}),
    primary: {
      name: primary.name,
      shortName: primary.shortName,
      number: primary.number,
      palace: primary.palace,
      palaceElement: primary.palaceElement,
      upperTrigram: primary.upperTrigram,
      lowerTrigram: primary.lowerTrigram,
      guaCi: primary.guaCi,
      xiangCi: primary.xiangCi,
      plainSummary: primary.plainSummary,
    },
    ...(transformed
      ? {
          transformed: {
            name: transformed.name,
            shortName: transformed.shortName,
            number: transformed.number,
            upperTrigram: transformed.upperTrigram,
            lowerTrigram: transformed.lowerTrigram,
            guaCi: transformed.guaCi,
            plainSummary: transformed.plainSummary,
          },
        }
      : {}),
    ...(nuclear
      ? {
          nuclear: {
            name: nuclear.name,
            shortName: nuclear.shortName,
            number: nuclear.number,
          },
        }
      : {}),
    lines,
    movingPositions,
    ruleHint,
  };

  return { text: formatLiuyaoText(chartData), chartData };
}

/** Alias for `castLiuyao` matching `build*Chart` naming convention. */
export const buildLiuyaoChart = castLiuyao;

function formatLiuyaoText(d: LiuyaoChartData): string {
  const methodZh = CAST_METHOD_ZH[d.castMethod] ?? d.castMethod;
  const out: string[] = [
    `【六爻排卦 · ${methodZh}】`,
    `起卦时间：${d.castTime}  干支：${d.ganzhi.year}年 ${d.ganzhi.month}月 ${d.ganzhi.day}日 ${d.ganzhi.hour}时  旬空：${d.voidBranches[0]}${d.voidBranches[1]}`,
    ...(d.question ? [`所问之事：${d.question}`] : []),
    `本卦：第 ${d.primary.number} 卦 ${d.primary.name}（${d.primary.palace}·${d.primary.palaceElement}，上${d.primary.upperTrigram}下${d.primary.lowerTrigram}）`,
    ...(d.nuclear ? [`互卦：第 ${d.nuclear.number} 卦 ${d.nuclear.name}`] : []),
    ...(d.transformed ? [`变卦：第 ${d.transformed.number} 卦 ${d.transformed.name}（上${d.transformed.upperTrigram}下${d.transformed.lowerTrigram}）`] : ["变卦：无（静卦）"]),
    `动爻：${d.movingPositions.length ? d.movingPositions.map((p) => d.lines[p - 1]!.label).join("、") : "无"}`,
    `取辞原则：${d.ruleHint}`,
    ``,
    `六爻排盘（自上而下）：`,
  ];

  for (let i = d.lines.length - 1; i >= 0; i--) {
    const l = d.lines[i]!;
    const bar = l.yinYang === "yang" ? "━━━━━" : "━━ ━━";
    const mark = l.moving ? (l.yinYang === "yang" ? " O→阴" : " X→阳") : "     ";
    const sy = l.isShi ? "世" : l.isYing ? "应" : "  ";
    const vd = l.isVoid ? " [空]" : "";
    out.push(`  ${l.spirit}  ${l.relative}${l.branch}${l.element}  ${bar}${mark}  ${sy}  ${l.label}${vd}`);
  }

  out.push(
    ``,
    `本卦卦辞：${d.primary.guaCi}`,
    `大象辞：${d.primary.xiangCi}`,
  );
  if (d.movingPositions.length) {
    out.push(`动爻爻辞：`);
    for (const p of d.movingPositions) {
      out.push(`  ${d.lines[p - 1]!.yaoCi}`);
    }
  }
  if (d.transformed) {
    out.push(`变卦卦辞：${d.transformed.guaCi}`);
  }
  return out.join("\n");
}
