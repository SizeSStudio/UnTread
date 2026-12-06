// Deterministic 12-Palace Ziwei Doushu (紫微斗数) + Ziwei Zhanbu (紫占) engine.
// Pure Node 24 erasable TypeScript, zero external dependencies.

import { effectiveBirthTime, lunarToSolar, type Birth } from "../../config/birth.ts";
import {
  BRANCHES,
  STEMS,
  computeTrueSolarTime,
  mod,
  nayinOf,
  solarToLunar,
  wuHuDunYinStem,
} from "./solar-terms.ts";
import type {
  EngineOutput,
  SihuaKind,
  ZiweiAuxStar,
  ZiweiChartData,
  ZiweiMajorStar,
  ZiweiPalace,
} from "./types.ts";

const PALACE_NAMES = [
  "命宫", "兄弟", "夫妻", "子女", "财帛", "疾厄",
  "迁移", "交友", "官禄", "田宅", "福德", "父母",
] as const;

/** Classical brightness table (子..亥) for the 14 Major Stars (《紫微斗数全书》). */
const BRIGHTNESS: Record<string, readonly string[]> = {
  紫微: ["平", "庙", "旺", "旺", "得", "旺", "庙", "庙", "旺", "旺", "得", "旺"],
  天机: ["庙", "陷", "得", "旺", "利", "平", "庙", "陷", "得", "旺", "利", "平"],
  太阳: ["陷", "不", "旺", "庙", "旺", "旺", "庙", "得", "得", "陷", "不", "陷"],
  武曲: ["旺", "庙", "得", "利", "庙", "平", "旺", "庙", "得", "利", "庙", "平"],
  天同: ["旺", "不", "利", "平", "平", "庙", "陷", "不", "旺", "平", "平", "庙"],
  廉贞: ["平", "利", "庙", "平", "利", "陷", "平", "利", "庙", "平", "利", "陷"],
  天府: ["庙", "庙", "庙", "得", "庙", "得", "旺", "庙", "得", "旺", "庙", "得"],
  太阴: ["庙", "庙", "旺", "陷", "陷", "陷", "不", "不", "利", "不", "旺", "庙"],
  贪狼: ["旺", "庙", "平", "利", "庙", "陷", "旺", "庙", "平", "利", "庙", "陷"],
  巨门: ["旺", "不", "庙", "庙", "陷", "旺", "旺", "不", "庙", "庙", "陷", "旺"],
  天相: ["庙", "庙", "庙", "陷", "得", "得", "得", "得", "庙", "陷", "得", "得"],
  天梁: ["庙", "旺", "庙", "庙", "旺", "陷", "庙", "旺", "陷", "得", "旺", "陷"],
  七杀: ["旺", "庙", "庙", "旺", "庙", "平", "旺", "庙", "庙", "旺", "庙", "平"],
  破军: ["庙", "旺", "得", "陷", "旺", "平", "庙", "旺", "得", "陷", "旺", "平"],
};

/** Annual Four Transformations (年干四化：禄/权/科/忌) by Year Stem index (0=甲..9=癸). */
export const SIHUA_TABLE: readonly { lu: string; quan: string; ke: string; ji: string }[] = [
  { lu: "廉贞", quan: "破军", ke: "武曲", ji: "太阳" }, // 甲
  { lu: "天机", quan: "天梁", ke: "紫微", ji: "太阴" }, // 乙
  { lu: "天同", quan: "天机", ke: "文昌", ji: "廉贞" }, // 丙
  { lu: "太阴", quan: "天同", ke: "天机", ji: "巨门" }, // 丁
  { lu: "贪狼", quan: "太阴", ke: "右弼", ji: "天机" }, // 戊
  { lu: "武曲", quan: "贪狼", ke: "天梁", ji: "文曲" }, // 己
  { lu: "太阳", quan: "武曲", ke: "太阴", ji: "天同" }, // 庚
  { lu: "巨门", quan: "太阳", ke: "文曲", ji: "文昌" }, // 辛
  { lu: "天梁", quan: "紫微", ke: "左辅", ji: "武曲" }, // 壬
  { lu: "破军", quan: "巨门", ke: "太阴", ji: "贪狼" }, // 癸
];

/** 命主 by 命宫 Earthly Branch (子..亥). */
const MING_MASTER = ["贪狼", "巨门", "禄存", "文曲", "廉贞", "武曲", "破军", "武曲", "廉贞", "文曲", "禄存", "巨门"] as const;

/** 身主 by Birth Year Earthly Branch (子..亥). */
const SHEN_MASTER = ["火星", "天相", "天梁", "天同", "文昌", "天机", "火星", "天相", "天梁", "天同", "文昌", "天机"] as const;

/** 禄存 branch index by Year Stem (甲..癸). */
const LUCUN_BRANCH = [2, 3, 5, 6, 5, 6, 8, 9, 11, 0] as const;

/** 天魁 & 天钺 branch indices by Year Stem (甲..癸). */
const TIANKUI_BRANCH = [1, 0, 11, 11, 1, 0, 1, 6, 3, 3] as const;
const TIANYUE_BRANCH = [7, 8, 9, 9, 7, 8, 7, 2, 5, 5] as const;

const BUREAU_BY_ELEMENT: Record<string, { label: string; num: number }> = {
  水: { label: "水二局", num: 2 },
  木: { label: "木三局", num: 3 },
  金: { label: "金四局", num: 4 },
  土: { label: "土五局", num: 5 },
  火: { label: "火六局", num: 6 },
};

/** Locate 紫微星 branch index (0=子..11=亥) from lunar day (1..30) and bureau number (2..6). */
export function locateZiweiBranch(lunarDay: number, bureauNum: number): number {
  const rem = lunarDay % bureauNum;
  const x = rem === 0 ? 0 : bureauNum - rem;
  const q = (lunarDay + x) / bureauNum;
  if (x === 0) return mod(2 + q - 1, 12);
  if (x % 2 === 1) return mod(2 + q - 1 - x, 12);
  return mod(2 + q - 1 + x, 12);
}

/** Branch index (0=子..11=亥) for a 24-hour clock hour (23:00-00:59 -> 子). */
function hourToBranchIdx(hour: number): number {
  if (hour === 23 || hour === 0) return 0;
  return Math.floor((hour + 1) / 2);
}

function tianmaBranch(yearBranchIdx: number): number {
  const g = mod(yearBranchIdx, 4);
  // 子(0)辰(4)申(8) -> 寅(2); 丑(1)巳(5)酉(9) -> 亥(11); 寅(2)午(6)戌(10) -> 申(8); 卯(3)未(7)亥(11) -> 巳(5)
  return ([2, 11, 8, 5] as const)[g]!;
}

function huoLingStart(yearBranchIdx: number): { huo: number; ling: number } {
  const g = mod(yearBranchIdx, 4);
  if (g === 2) return { huo: 1, ling: 3 };  // 寅午戌: 火丑 铃卯
  if (g === 0) return { huo: 2, ling: 10 }; // 申子辰: 火寅 铃戌
  if (g === 1) return { huo: 3, ling: 10 }; // 巳酉丑: 火卯 铃戌
  return { huo: 9, ling: 10 };              // 亥卯未: 火酉 铃戌
}

function parseSolarDate(s: string): { year: number; month: number; day: number } {
  const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(s.trim());
  if (!m) throw new Error(`无效日期: ${s}`);
  return { year: Number(m[1]), month: Number(m[2]), day: Number(m[3]) };
}

function parseTime(t: string): { hour: number; minute: number } {
  const m = /^(\d{1,2}):(\d{2})/.exec(t.trim());
  if (!m) return { hour: 12, minute: 0 };
  return { hour: Number(m[1]), minute: Number(m[2]) };
}

function addSolarDay(year: number, month: number, day: number, delta: number): { year: number; month: number; day: number } {
  const d = new Date(Date.UTC(year, month - 1, day + delta));
  return { year: d.getUTCFullYear(), month: d.getUTCMonth() + 1, day: d.getUTCDate() };
}

function hashSeed(seed: string | number): number {
  const s = String(seed);
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

interface CoreChartParams {
  mode: "natal" | "month" | "zhanbu";
  solarDate: string;
  trueSolarTime?: string;
  lunarYear: number;
  lunarMonth: number;
  lunarDay: number;
  lunarLabel: string;
  hourBranchIdx: number;
  gender?: "male" | "female";
  place?: string;
  focusYear?: number;
  focusMonth?: number;
}

function buildCoreZiwei(params: CoreChartParams): EngineOutput<ZiweiChartData> {
  const yearStemIdx = mod(params.lunarYear - 4, 10);
  const yearBranchIdx = mod(params.lunarYear - 4, 12);
  const yearStem = STEMS[yearStemIdx]!;

  // Palace stems via 五虎遁: 寅(2)..亥(11) run sequentially; 子(0) & 丑(1) share 寅 & 卯 stems
  const yinStemIdx = wuHuDunYinStem(yearStemIdx);
  const palaceStemIdx = (branchIdx: number): number =>
    branchIdx < 2 ? mod(yinStemIdx + branchIdx, 10) : mod(yinStemIdx + branchIdx - 2, 10);

  // 命宫 & 身宫
  const monthPos = mod(2 + (params.lunarMonth - 1), 12);
  const mingIdx = mod(monthPos - params.hourBranchIdx, 12);
  const shenIdx = mod(monthPos + params.hourBranchIdx, 12);

  // Five-Element Bureau from 命宫 stem + branch Nayin
  const mingNayin = nayinOf(palaceStemIdx(mingIdx), mingIdx);
  const nayinElement = mingNayin.slice(-1);
  const bureauInfo = BUREAU_BY_ELEMENT[nayinElement] ?? { label: "土五局", num: 5 };

  // Four Transformations (年干四化)
  const sihua = SIHUA_TABLE[yearStemIdx]!;
  const sihuaByStar = new Map<string, SihuaKind>([
    [sihua.lu, "禄"],
    [sihua.quan, "权"],
    [sihua.ke, "科"],
    [sihua.ji, "忌"],
  ]);

  // 14 Major Stars: 紫微星系 (6) + 天府星系 (8)
  const ziweiIdx = locateZiweiBranch(params.lunarDay, bureauInfo.num);
  const tianfuIdx = mod(4 - ziweiIdx, 12);

  const majorByBranch: ZiweiMajorStar[][] = Array.from({ length: 12 }, () => []);
  const placeMajor = (name: string, branchIdx: number) => {
    const b = mod(branchIdx, 12);
    const brightness = BRIGHTNESS[name]?.[b];
    const sh = sihuaByStar.get(name);
    majorByBranch[b]!.push({
      name,
      ...(brightness ? { brightness } : {}),
      ...(sh ? { sihua: sh } : {}),
    });
  };

  placeMajor("紫微", ziweiIdx);
  placeMajor("天机", ziweiIdx - 1);
  placeMajor("太阳", ziweiIdx - 3);
  placeMajor("武曲", ziweiIdx - 4);
  placeMajor("天同", ziweiIdx - 5);
  placeMajor("廉贞", ziweiIdx - 8);

  placeMajor("天府", tianfuIdx);
  placeMajor("太阴", tianfuIdx + 1);
  placeMajor("贪狼", tianfuIdx + 2);
  placeMajor("巨门", tianfuIdx + 3);
  placeMajor("天相", tianfuIdx + 4);
  placeMajor("天梁", tianfuIdx + 5);
  placeMajor("七杀", tianfuIdx + 6);
  placeMajor("破军", tianfuIdx + 10);

  // Auxiliary & Malefic Stars (14 core stars)
  const auxByBranch: ZiweiAuxStar[][] = Array.from({ length: 12 }, () => []);
  const placeAux = (name: string, branchIdx: number, kind: "auspicious" | "malefic" | "other") => {
    const b = mod(branchIdx, 12);
    const sh = sihuaByStar.get(name);
    auxByBranch[b]!.push({ name, kind, ...(sh ? { sihua: sh } : {}) });
  };

  const lucunIdx = LUCUN_BRANCH[yearStemIdx]!;
  const hl = huoLingStart(yearBranchIdx);

  placeAux("左辅", 4 + (params.lunarMonth - 1), "auspicious");
  placeAux("右弼", 10 - (params.lunarMonth - 1), "auspicious");
  placeAux("文昌", 10 - params.hourBranchIdx, "auspicious");
  placeAux("文曲", 4 + params.hourBranchIdx, "auspicious");
  placeAux("禄存", lucunIdx, "auspicious");
  placeAux("天马", tianmaBranch(yearBranchIdx), "auspicious");
  placeAux("天魁", TIANKUI_BRANCH[yearStemIdx]!, "auspicious");
  placeAux("天钺", TIANYUE_BRANCH[yearStemIdx]!, "auspicious");

  placeAux("擎羊", lucunIdx + 1, "malefic");
  placeAux("陀罗", lucunIdx - 1, "malefic");
  placeAux("火星", hl.huo + params.hourBranchIdx, "malefic");
  placeAux("铃星", hl.ling + params.hourBranchIdx, "malefic");
  placeAux("地空", 11 - params.hourBranchIdx, "malefic");
  placeAux("地劫", 11 + params.hourBranchIdx, "malefic");

  // 10-Year Daxian: 阳男阴女顺行 (+1), 阴男阳女逆行 (-1)
  const daxianDir =
    ((yearStemIdx % 2 === 0 && (params.gender ?? "male") === "male") ||
      (yearStemIdx % 2 === 1 && (params.gender ?? "male") === "female"))
      ? 1
      : -1;
  const daxianByBranch = new Map<number, string>();
  if (params.mode !== "zhanbu") {
    for (let k = 0; k < 12; k++) {
      const b = mod(mingIdx + k * daxianDir, 12);
      const start = bureauInfo.num + k * 10;
      daxianByBranch.set(b, `${start}-${start + 9}`);
    }
  }

  // Build 12 palaces ordered 子(0)..亥(11)
  const palaces: ZiweiPalace[] = [];
  for (let b = 0; b < 12; b++) {
    const roleIdx = mod(mingIdx - b, 12);
    const sanfang = [
      BRANCHES[b]!,
      BRANCHES[mod(b + 4, 12)]!,
      BRANCHES[mod(b + 8, 12)]!,
      BRANCHES[mod(b + 6, 12)]!,
    ];
    const dx = daxianByBranch.get(b);
    palaces.push({
      branch: BRANCHES[b]!,
      stem: STEMS[palaceStemIdx(b)]!,
      name: PALACE_NAMES[roleIdx]!,
      ...(b === mingIdx ? { isMing: true } : {}),
      ...(b === shenIdx ? { isShen: true } : {}),
      ...(dx ? { daxian: dx } : {}),
      majorStars: majorByBranch[b]!,
      auxStars: auxByBranch[b]!,
      sanfang,
    });
  }

  // Focus (流年 & 流月 via 斗君法)
  let focus: ZiweiChartData["focus"];
  if (params.focusYear != null) {
    const lnBranchIdx = mod(params.focusYear - 4, 12);
    const focusMonth = params.focusMonth ?? 1;
    // 流年斗君: 从流年支逆数生月，顺数生时
    const doujunIdx = mod(lnBranchIdx - (params.lunarMonth - 1) + params.hourBranchIdx, 12);
    const lyBranchIdx = mod(doujunIdx + (focusMonth - 1), 12);
    focus = {
      year: params.focusYear,
      month: focusMonth,
      liunianBranch: BRANCHES[lnBranchIdx]!,
      liuyueBranch: BRANCHES[lyBranchIdx]!,
    };
  }

  const chartData: ZiweiChartData = {
    kind: "ziwei",
    mode: params.mode,
    solarDate: params.solarDate,
    ...(params.trueSolarTime ? { trueSolarTime: params.trueSolarTime } : {}),
    lunarLabel: params.lunarLabel,
    ...(params.gender ? { gender: params.gender } : {}),
    ...(params.place ? { place: params.place } : {}),
    bureau: bureauInfo.label,
    mingBranch: BRANCHES[mingIdx]!,
    shenBranch: BRANCHES[shenIdx]!,
    mingMaster: MING_MASTER[mingIdx]!,
    shenMaster: SHEN_MASTER[yearBranchIdx]!,
    yearStem,
    sihua: { ...sihua },
    palaces,
    ...(focus ? { focus } : {}),
  };

  return { text: formatZiweiText(chartData), chartData };
}

export interface ZiweiOptions {
  mode?: "natal" | "month";
  targetDate?: string | Date;
}

/** Build deterministic 12-Palace Ziwei Doushu chart from Birth config. */
export function buildZiweiChart(birth: Birth, opts: ZiweiOptions = {}): EngineOutput<ZiweiChartData> {
  const mode = opts.mode ?? "natal";
  const rawParts = parseSolarDate(birth.date);
  let solarDate = birth.date;
  let sy = rawParts.year;
  let sm = rawParts.month;
  let sd = rawParts.day;

  if (birth.calendar === "lunar") {
    const conv = lunarToSolar(sy, sm, sd, birth.leap_month === true);
    if (!conv) throw new Error(`无效农历日期: ${birth.date}`);
    solarDate = conv;
    const sp = parseSolarDate(conv);
    sy = sp.year;
    sm = sp.month;
    sd = sp.day;
  }

  const { hour, minute } = parseTime(effectiveBirthTime(birth));
  const tst = computeTrueSolarTime({
    year: sy,
    month: sm,
    day: sd,
    hour,
    minute,
    longitude: birth.longitude,
    timezone: birth.timezone ?? 8,
  });

  // In classical Ziwei Doushu, late Zi (23:00–23:59) rolls into the next lunar day with 子 hour.
  const effSolar = tst.hour === 23
    ? addSolarDay(tst.year, tst.month, tst.day, 1)
    : { year: tst.year, month: tst.month, day: tst.day };
  const lunar = solarToLunar(effSolar.year, effSolar.month, effSolar.day);
  // Classical leap-month rule: days 1–15 follow current month, days 16–30 follow next month.
  const chartLunarMonth = lunar.isLeap && lunar.day > 15 ? (lunar.month % 12) + 1 : lunar.month;
  const hourBranchIdx = hourToBranchIdx(tst.hour);

  // Target focus date (default now)
  const targetDt = opts.targetDate
    ? typeof opts.targetDate === "string"
      ? parseSolarDate(opts.targetDate)
      : { year: opts.targetDate.getUTCFullYear(), month: opts.targetDate.getUTCMonth() + 1, day: opts.targetDate.getUTCDate() }
    : (() => {
        const d = new Date();
        return { year: d.getUTCFullYear(), month: d.getUTCMonth() + 1, day: d.getUTCDate() };
      })();
  const targetLunar = solarToLunar(targetDt.year, targetDt.month, targetDt.day);

  return buildCoreZiwei({
    mode,
    solarDate,
    trueSolarTime: tst.formatted,
    lunarYear: lunar.year,
    lunarMonth: chartLunarMonth,
    lunarDay: lunar.day,
    lunarLabel: lunar.label,
    hourBranchIdx,
    gender: birth.gender,
    place: birth.place,
    focusYear: targetLunar.year,
    focusMonth: targetLunar.month,
  });
}

export interface ZiweiZhanbuOptions {
  /** Event cast timestamp (Date or ISO/YYYY-MM-DD HH:MM). Defaults to current UTC+8 time. */
  timestamp?: Date | string;
  /** Optional deterministic seed; if provided without timestamp, deterministically maps to a cast moment. */
  seed?: string | number;
  timezone?: number;
  longitude?: number;
  place?: string;
}

/** Build a Ziwei Zhanbu (紫占) event chart from timestamp or deterministic seed (no birth data needed). */
export function buildZiweiZhanbu(opts: ZiweiZhanbuOptions = {}): EngineOutput<ZiweiChartData> {
  const tz = opts.timezone ?? 8;
  let dt: Date;
  if (opts.timestamp instanceof Date) {
    dt = opts.timestamp;
  } else if (typeof opts.timestamp === "string" && opts.timestamp.trim()) {
    const s = opts.timestamp.trim();
    const parsed = Date.parse(s.includes("T") ? s : s.replace(" ", "T") + (tz >= 0 ? `+${String(tz).padStart(2, "0")}:00` : `-${String(Math.abs(tz)).padStart(2, "0")}:00`));
    dt = Number.isNaN(parsed) ? new Date() : new Date(parsed);
  } else {
    dt = new Date();
  }

  // Convert instant to wall-clock in `tz`
  const shifted = new Date(dt.getTime() + tz * 3600_000);
  const year = shifted.getUTCFullYear();
  const month = shifted.getUTCMonth() + 1;
  const day = shifted.getUTCDate();
  const hour = shifted.getUTCHours();
  const minute = shifted.getUTCMinutes();
  const p = (n: number) => String(n).padStart(2, "0");
  const solarDate = `${year}-${p(month)}-${p(day)}`;

  const effSolar = hour === 23 ? addSolarDay(year, month, day, 1) : { year, month, day };
  const lunar = solarToLunar(effSolar.year, effSolar.month, effSolar.day);
  let hourBranchIdx = hourToBranchIdx(hour);
  let lunarMonth = lunar.isLeap && lunar.day > 15 ? (lunar.month % 12) + 1 : lunar.month;
  let lunarDay = lunar.day;

  // If explicit seed is supplied, perturb cast hour/day deterministically for reproducible testing
  if (opts.seed !== undefined) {
    const h = hashSeed(opts.seed);
    hourBranchIdx = h % 12;
    lunarDay = ((h >>> 4) % 30) + 1;
    lunarMonth = ((h >>> 10) % 12) + 1;
  }

  const trueSolarTime = opts.longitude !== undefined
    ? computeTrueSolarTime({ year, month, day, hour, minute, longitude: opts.longitude, timezone: tz }).formatted
    : `${solarDate} ${p(hour)}:${p(minute)}`;

  return buildCoreZiwei({
    mode: "zhanbu",
    solarDate,
    trueSolarTime,
    lunarYear: lunar.year,
    lunarMonth,
    lunarDay,
    lunarLabel: lunar.label,
    hourBranchIdx,
    place: opts.place,
    focusYear: lunar.year,
    focusMonth: lunarMonth,
  });
}

function formatZiweiText(d: ZiweiChartData): string {
  const modeLabel = d.mode === "zhanbu" ? "紫微占卜（紫占事件盘）" : d.mode === "month" ? "紫微斗数（流月盘）" : "紫微斗数（本命盘）";
  const lines: string[] = [
    `【${modeLabel}】`,
    `公历：${d.solarDate}${d.trueSolarTime ? `  起盘时：${d.trueSolarTime}` : ""}`,
    `农历：${d.lunarLabel}${d.gender ? `  性别：${d.gender === "male" ? "男" : "女"}` : ""}${d.place ? `  地点：${d.place}` : ""}`,
    `五行局：${d.bureau}  命宫：${d.mingBranch}  身宫：${d.shenBranch}  命主：${d.mingMaster}  身主：${d.shenMaster}`,
    `年干四化（${d.yearStem}干）：${d.sihua.lu}化禄、${d.sihua.quan}化权、${d.sihua.ke}化科、${d.sihua.ji}化忌`,
  ];
  if (d.focus) {
    lines.push(
      `流运焦点：${d.focus.year ?? ""}年（流年${d.focus.liunianBranch ?? ""}宫） ${d.focus.month ?? ""}月（流月${d.focus.liuyueBranch ?? ""}宫）`,
    );
  }
  lines.push("", "十二宫（按子至亥）：");
  for (const pal of d.palaces) {
    const tags = [pal.isMing ? "★命" : "", pal.isShen ? "☆身" : "", pal.daxian ? `大限${pal.daxian}` : ""].filter(Boolean).join(" ");
    const majors = pal.majorStars.length
      ? pal.majorStars.map((s) => `${s.name}${s.brightness ? `(${s.brightness})` : ""}${s.sihua ? `[化${s.sihua}]` : ""}`).join("、")
      : "空宫（借对宫）";
    const aux = pal.auxStars.length
      ? pal.auxStars.map((s) => `${s.name}${s.sihua ? `[化${s.sihua}]` : ""}`).join("、")
      : "无";
    lines.push(`  ${pal.stem}${pal.branch}【${pal.name}】${tags ? ` (${tags})` : ""}  主星：${majors}  辅煞：${aux}`);
  }
  return lines.join("\n");
}
