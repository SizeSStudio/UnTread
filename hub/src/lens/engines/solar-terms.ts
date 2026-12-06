// Astronomical solar ecliptic longitude, 24 solar terms (1900-2100), True Solar Time,
// Julian Day Number, GanZhi pillars, Nayin, Void branches, and Solar <-> Lunar helpers.
// Pure Node 24 erasable TypeScript, zero external dependencies.

import type { FiveElement, Polarity } from "./types.ts";

export const STEMS = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"] as const;
export const BRANCHES = ["子", "丑", "寅", "卯", "辰", "巳", "午", "未", "申", "酉", "戌", "亥"] as const;
export const FIVE_ELEMENTS: readonly FiveElement[] = ["木", "火", "土", "金", "水"];

export const STEM_ELEMENT: readonly FiveElement[] = ["木", "木", "火", "火", "土", "土", "金", "金", "水", "水"];
export const STEM_POLARITY: readonly Polarity[] = ["阳", "阴", "阳", "阴", "阳", "阴", "阳", "阴", "阳", "阴"];
export const BRANCH_ELEMENT: readonly FiveElement[] = ["水", "土", "木", "木", "土", "火", "火", "土", "金", "金", "土", "水"];

export const MONTH_BRANCHES = ["寅", "卯", "辰", "巳", "午", "未", "申", "酉", "戌", "亥", "子", "丑"] as const;

/** 30 Nayin pairs covering the 60 Jiazi cycle (index = floor(sexagenaryIndex / 2)). */
export const NAYIN_PAIRS: readonly string[] = [
  "海中金", "炉中火", "大林木", "路旁土", "剑锋金",
  "山头火", "涧下水", "城头土", "白蜡金", "杨柳木",
  "泉中水", "屋上土", "霹雳火", "松柏木", "长流水",
  "沙中金", "山下火", "平地木", "壁上土", "金箔金",
  "覆灯火", "天河水", "大驿土", "钗钏金", "桑柘木",
  "大溪水", "沙中土", "天上火", "石榴木", "大海水",
];

export interface SolarTermDef {
  name: string;
  longitude: number;
  isJie: boolean;
  /** 1..12 Bazi month index (1=寅..12=丑) for Jie terms, undefined for Zhongqi terms. */
  baziMonth?: number;
}

/** 24 Solar Terms ordered from 小寒 (Jan) through 冬至 (Dec). */
export const SOLAR_TERMS_24: readonly SolarTermDef[] = [
  { name: "小寒", longitude: 285, isJie: true, baziMonth: 12 },
  { name: "大寒", longitude: 300, isJie: false },
  { name: "立春", longitude: 315, isJie: true, baziMonth: 1 },
  { name: "雨水", longitude: 330, isJie: false },
  { name: "惊蛰", longitude: 345, isJie: true, baziMonth: 2 },
  { name: "春分", longitude: 0, isJie: false },
  { name: "清明", longitude: 15, isJie: true, baziMonth: 3 },
  { name: "谷雨", longitude: 30, isJie: false },
  { name: "立夏", longitude: 45, isJie: true, baziMonth: 4 },
  { name: "小满", longitude: 60, isJie: false },
  { name: "芒种", longitude: 75, isJie: true, baziMonth: 5 },
  { name: "夏至", longitude: 90, isJie: false },
  { name: "小暑", longitude: 105, isJie: true, baziMonth: 6 },
  { name: "大暑", longitude: 120, isJie: false },
  { name: "立秋", longitude: 135, isJie: true, baziMonth: 7 },
  { name: "处暑", longitude: 150, isJie: false },
  { name: "白露", longitude: 165, isJie: true, baziMonth: 8 },
  { name: "秋分", longitude: 180, isJie: false },
  { name: "寒露", longitude: 195, isJie: true, baziMonth: 9 },
  { name: "霜降", longitude: 210, isJie: false },
  { name: "立冬", longitude: 225, isJie: true, baziMonth: 10 },
  { name: "小雪", longitude: 240, isJie: false },
  { name: "大雪", longitude: 255, isJie: true, baziMonth: 11 },
  { name: "冬至", longitude: 270, isJie: false },
];

export const JIE_TERMS_BY_BAZI_MONTH: readonly SolarTermDef[] = [
  SOLAR_TERMS_24[2]!,  // 1 寅 立春 315°
  SOLAR_TERMS_24[4]!,  // 2 卯 惊蛰 345°
  SOLAR_TERMS_24[6]!,  // 3 辰 清明 15°
  SOLAR_TERMS_24[8]!,  // 4 巳 立夏 45°
  SOLAR_TERMS_24[10]!, // 5 午 芒种 75°
  SOLAR_TERMS_24[12]!, // 6 未 小暑 105°
  SOLAR_TERMS_24[14]!, // 7 申 立秋 135°
  SOLAR_TERMS_24[16]!, // 8 酉 白露 165°
  SOLAR_TERMS_24[18]!, // 9 戌 寒露 195°
  SOLAR_TERMS_24[20]!, // 10 亥 立冬 225°
  SOLAR_TERMS_24[22]!, // 11 子 大雪 255°
  SOLAR_TERMS_24[0]!,  // 12 丑 小寒 285°
];

const DEG2RAD = Math.PI / 180;
const RAD2DEG = 180 / Math.PI;

export function mod(n: number, m: number): number {
  return ((n % m) + m) % m;
}

function norm360(deg: number): number {
  return ((deg % 360) + 360) % 360;
}

function wrap180(deg: number): number {
  let d = ((deg + 180) % 360 + 360) % 360 - 180;
  if (d < -180) d += 360;
  return d;
}

/** Integer Julian Day Number (at UTC noon) for a Gregorian calendar date. */
export function gregorianToJdn(year: number, month: number, day: number): number {
  const a = Math.floor((14 - month) / 12);
  const y = year + 4800 - a;
  const m = month + 12 * a - 3;
  return day + Math.floor((153 * m + 2) / 5) + 365 * y + Math.floor(y / 4) - Math.floor(y / 100) + Math.floor(y / 400) - 32045;
}

/** Continuous Julian Date (UT) for a local wall-clock instant with timezone offset in hours. */
export function dateToJd(
  year: number,
  month: number,
  day: number,
  hour = 0,
  minute = 0,
  second = 0,
  tzHours = 0,
): number {
  const utcMs = Date.UTC(year, month - 1, day, hour, minute, second) - tzHours * 3600_000;
  return utcMs / 86_400_000 + 2440587.5;
}

/** Convert continuous Julian Date (UT) to UTC calendar date-time components. */
export function jdToUtcDate(jd: number): {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
} {
  const ms = Math.round((jd - 2440587.5) * 86_400_000);
  const d = new Date(ms);
  return {
    year: d.getUTCFullYear(),
    month: d.getUTCMonth() + 1,
    day: d.getUTCDate(),
    hour: d.getUTCHours(),
    minute: d.getUTCMinutes(),
    second: d.getUTCSeconds(),
  };
}

/** Format continuous JD (UT) at a fixed timezone offset (default UTC+8) as "YYYY-MM-DD HH:MM". */
export function formatJd(jd: number, tzHours = 8): string {
  const ms = Math.round((jd - 2440587.5) * 86_400_000 + tzHours * 3600_000);
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getUTCFullYear()}-${p(d.getUTCMonth() + 1)}-${p(d.getUTCDate())} ${p(d.getUTCHours())}:${p(d.getUTCMinutes())}`;
}

/** Espenak & Meeus polynomial approximation for Delta-T = TT - UT (seconds), covering 1900–2100. */
export function deltaTSeconds(year: number): number {
  if (year < 1900) {
    const t = (year - 1820) / 100;
    return -20 + 32 * t * t;
  }
  if (year < 1920) {
    const t = year - 1900;
    return -2.79 + 1.494119 * t - 0.0598939 * t * t + 0.0061966 * t ** 3 - 0.000197 * t ** 4;
  }
  if (year < 1941) {
    const t = year - 1920;
    return 21.20 + 0.84493 * t - 0.076100 * t * t + 0.0020936 * t ** 3;
  }
  if (year < 1961) {
    const t = year - 1950;
    return 29.07 + 0.407 * t - (t * t) / 233 + (t ** 3) / 2547;
  }
  if (year < 1986) {
    const t = year - 1975;
    return 45.45 + 1.067 * t - (t * t) / 260 - (t ** 3) / 718;
  }
  if (year < 2005) {
    const t = year - 2000;
    return 63.86 + 0.3345 * t - 0.060374 * t * t + 0.0017275 * t ** 3 + 0.000651814 * t ** 4 + 0.00002373599 * t ** 5;
  }
  if (year < 2050) {
    const t = year - 2000;
    return 62.92 + 0.32217 * t + 0.005589 * t * t;
  }
  const t = (year - 1820) / 100;
  return -20 + 32 * t * t - 0.5628 * (2150 - year);
}

// 24 periodic planetary, lunar, and nutation terms from Meeus Astronomical Algorithms Table 27.C
// (units of 10^-5 mean solar days in JDE, equivalent to -0.000009856474° per unit in apparent solar longitude).
const MEEUS_27C_TERMS: readonly (readonly [number, number, number])[] = [
  [485, 324.96, 1934.136],
  [203, 337.23, 32964.467],
  [199, 342.08, 20.186],
  [182, 27.85, 445267.112],
  [156, 73.14, 45036.886],
  [136, 171.52, 22518.443],
  [77, 222.54, 65928.934],
  [74, 296.72, 3034.906],
  [70, 243.58, 9037.513],
  [58, 119.81, 33718.147],
  [52, 297.17, 150.678],
  [50, 21.02, 2281.226],
  [45, 247.54, 29929.562],
  [44, 325.15, 31555.956],
  [29, 60.93, 4443.417],
  [18, 155.12, 67555.328],
  [17, 288.79, 4562.452],
  [16, 198.04, 62894.029],
  [14, 199.76, 31436.921],
  [12, 95.39, 14577.848],
  [12, 287.11, 31931.756],
  [12, 320.81, 34777.259],
  [9, 227.73, 1222.114],
  [8, 15.45, 16859.074],
];

/**
 * Apparent geocentric solar ecliptic longitude in degrees [0, 360) for a given Julian Date (UT).
 * Solves Kepler's equation with Meeus Table 27.C 24-term planetary/lunar/nutation series + 2L solar nutation
 * (<1 min accuracy across 1900–2100).
 */
export function solarApparentLongitude(jdUt: number): number {
  const approxYear = 2000 + (jdUt - 2451545.0) / 365.25;
  const jdTt = jdUt + deltaTSeconds(approxYear) / 86400;
  const T = (jdTt - 2451545.0) / 36525.0;
  const T2 = T * T;

  const L0 = norm360(280.4664567 + 36000.76982779 * T + 0.0003032028 * T2);
  const M = norm360(357.5291092 + 35999.0502909 * T - 0.0001536 * T2);
  const Mrad = M * DEG2RAD;
  const e = 0.016708634 - 0.000042037 * T - 0.0000001267 * T2;

  let E = Mrad;
  for (let i = 0; i < 6; i++) E = Mrad + e * Math.sin(E);
  const nu = 2 * Math.atan2(Math.sqrt(1 + e) * Math.sin(E / 2), Math.sqrt(1 - e) * Math.cos(E / 2));
  const C = (nu - Mrad) * RAD2DEG;
  const R = (1 - e * e) / (1 + e * Math.cos(nu));
  const aber = -0.0056916 / R;

  let S = 0;
  for (const [A, B, Cf] of MEEUS_27C_TERMS) {
    S += A * Math.cos((B + Cf * T) * DEG2RAD);
  }
  const nut2L = -0.000366 * Math.sin(2 * L0 * DEG2RAD);
  return norm360(L0 + C + aber - 0.000009856474 * S + nut2L);
}

/** Equation of Time (Apparent Solar Time - Mean Solar Time) in minutes via Meeus Ch. 28. */
export function equationOfTimeMinutes(jdUt: number): number {
  const approxYear = 2000 + (jdUt - 2451545.0) / 365.25;
  const jdTt = jdUt + deltaTSeconds(approxYear) / 86400;
  const T = (jdTt - 2451545.0) / 36525.0;
  const T2 = T * T;

  const L0 = norm360(280.46646 + 36000.76983 * T + 0.0003032 * T2) * DEG2RAD;
  const M = norm360(357.52911 + 35999.05029 * T - 0.0001537 * T2) * DEG2RAD;
  const e = 0.016708634 - 0.000042037 * T - 0.0000001267 * T2;
  const eps = (23.439291 - 0.0130042 * T) * DEG2RAD;
  const y = Math.tan(eps / 2) ** 2;

  const eqRad =
    y * Math.sin(2 * L0) -
    2 * e * Math.sin(M) +
    4 * e * y * Math.sin(M) * Math.cos(2 * L0) -
    0.5 * y * y * Math.sin(4 * L0) -
    1.25 * e * e * Math.sin(2 * M);

  return eqRad * RAD2DEG * 4;
}

/** Exact Julian Date (UT) when apparent solar longitude reaches targetLongitude in Gregorian year `year`. */
export function solarTermJd(year: number, targetLongitude: number): number {
  const target = norm360(targetLongitude);
  // Terms 285° (小寒) through 345° (惊蛰) fall in Jan–Mar before 春分 (0°) of the same Gregorian year.
  const signedDeg = target >= 280 ? target - 360 : target;
  let jd = dateToJd(year, 3, 20, 12) + (signedDeg / 360) * 365.2422;

  for (let i = 0; i < 10; i++) {
    const lon = solarApparentLongitude(jd);
    const diff = wrap180(target - lon);
    if (Math.abs(diff) < 1e-7) break;
    const rate = wrap180(solarApparentLongitude(jd + 0.01) - solarApparentLongitude(jd - 0.01)) / 0.02;
    jd += diff / (rate || 0.9856474);
  }
  return jd;
}

export interface SolarTermInstant {
  name: string;
  longitude: number;
  isJie: boolean;
  baziMonth?: number;
  jd: number;
  isoUtc: string;
}

/** All 24 solar terms falling within Gregorian year `year`, ordered chronologically. */
export function solarTermsOfYear(year: number): SolarTermInstant[] {
  return SOLAR_TERMS_24.map((def) => {
    const jd = solarTermJd(year, def.longitude);
    const u = jdToUtcDate(jd);
    const p = (n: number) => String(n).padStart(2, "0");
    return {
      ...def,
      jd,
      isoUtc: `${u.year}-${p(u.month)}-${p(u.day)}T${p(u.hour)}:${p(u.minute)}:${p(u.second)}Z`,
    };
  });
}

/** Find the surrounding Jie (节) boundaries immediately before/at and strictly after `jdUt`. */
export function surroundingJieTerms(jdUt: number): { prev: SolarTermInstant; next: SolarTermInstant } {
  const u = jdToUtcDate(jdUt);
  const candidates: SolarTermInstant[] = [];
  for (const y of [u.year - 1, u.year, u.year + 1]) {
    for (const def of SOLAR_TERMS_24) {
      if (!def.isJie) continue;
      const jd = solarTermJd(y, def.longitude);
      const dt = jdToUtcDate(jd);
      const p = (n: number) => String(n).padStart(2, "0");
      candidates.push({
        ...def,
        jd,
        isoUtc: `${dt.year}-${p(dt.month)}-${p(dt.day)}T${p(dt.hour)}:${p(dt.minute)}:${p(dt.second)}Z`,
      });
    }
  }
  candidates.sort((a, b) => a.jd - b.jd);
  let prev = candidates[0]!;
  let next = candidates[candidates.length - 1]!;
  for (let i = 0; i < candidates.length; i++) {
    const c = candidates[i]!;
    if (c.jd <= jdUt) prev = c;
    else {
      next = c;
      break;
    }
  }
  return { prev, next };
}

export interface TrueSolarTimeInput {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  longitude?: number;
  timezone?: number;
}

export interface TrueSolarTimeResult {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
  formatted: string;
  lonOffsetMin: number;
  eotMin: number;
  totalOffsetMin: number;
  jdUt: number;
}

/** Compute True Solar Time from local standard wall-clock time, longitude, and timezone offset (default UTC+8, 120°E). */
export function computeTrueSolarTime(input: TrueSolarTimeInput): TrueSolarTimeResult {
  const tz = input.timezone ?? 8;
  const lon = input.longitude ?? tz * 15;
  const jdUt = dateToJd(input.year, input.month, input.day, input.hour, input.minute, 0, tz);
  const stdMeridian = tz * 15;
  const lonOffsetMin = (lon - stdMeridian) * 4;
  const eotMin = equationOfTimeMinutes(jdUt);
  const totalOffsetMin = lonOffsetMin + eotMin;

  const baseLocalMs = Date.UTC(input.year, input.month - 1, input.day, input.hour, input.minute, 0);
  const trueMs = baseLocalMs + Math.round(totalOffsetMin * 60_000);
  const d = new Date(trueMs);
  const p = (n: number) => String(n).padStart(2, "0");
  const year = d.getUTCFullYear();
  const month = d.getUTCMonth() + 1;
  const day = d.getUTCDate();
  const hour = d.getUTCHours();
  const minute = d.getUTCMinutes();
  const second = d.getUTCSeconds();

  return {
    year,
    month,
    day,
    hour,
    minute,
    second,
    formatted: `${year}-${p(month)}-${p(day)} ${p(hour)}:${p(minute)}`,
    lonOffsetMin: Math.round(lonOffsetMin * 100) / 100,
    eotMin: Math.round(eotMin * 100) / 100,
    totalOffsetMin: Math.round(totalOffsetMin * 100) / 100,
    jdUt,
  };
}

// ───────────── Solar <-> Lunar Conversion ─────────────

const CHINESE_CAL = new Intl.DateTimeFormat("en-u-ca-chinese", {
  timeZone: "UTC",
  year: "numeric",
  month: "numeric",
  day: "numeric",
});

const LUNAR_MONTH_NAMES = ["", "正月", "二月", "三月", "四月", "五月", "六月", "七月", "八月", "九月", "十月", "冬月", "腊月"];
const LUNAR_DAY_NAMES = [
  "", "初一", "初二", "初三", "初四", "初五", "初六", "初七", "初八", "初九", "初十",
  "十一", "十二", "十三", "十四", "十五", "十六", "十七", "十八", "十九", "二十",
  "廿一", "廿二", "廿三", "廿四", "廿五", "廿六", "廿七", "廿八", "廿九", "三十",
];

export interface LunarDate {
  year: number;
  month: number;
  day: number;
  isLeap: boolean;
  yearStemIdx: number;
  yearBranchIdx: number;
  yearStem: string;
  yearBranch: string;
  monthName: string;
  dayName: string;
  label: string;
}

/** Convert a Gregorian solar date (YYYY, M, D) to Chinese lunar date with leap-month support via Intl. */
export function solarToLunar(year: number, month: number, day: number): LunarDate {
  const dt = new Date(Date.UTC(year, month - 1, day, 12, 0, 0));
  const parts: Record<string, string> = {};
  for (const part of CHINESE_CAL.formatToParts(dt)) parts[part.type] = part.value;

  const lunarYear = Number(parts.relatedYear);
  const rawMonth = parts.month ?? "1";
  const isLeap = rawMonth.endsWith("bis");
  const lunarMonth = Number(isLeap ? rawMonth.slice(0, -3) : rawMonth);
  const lunarDay = Number(parts.day);

  const yearStemIdx = mod(lunarYear - 4, 10);
  const yearBranchIdx = mod(lunarYear - 4, 12);
  const yearStem = STEMS[yearStemIdx]!;
  const yearBranch = BRANCHES[yearBranchIdx]!;
  const monthName = `${isLeap ? "闰" : ""}${LUNAR_MONTH_NAMES[lunarMonth] ?? `${lunarMonth}月`}`;
  const dayName = LUNAR_DAY_NAMES[lunarDay] ?? `${lunarDay}日`;
  const label = `${yearStem}${yearBranch}年${monthName}${dayName}`;

  return {
    year: lunarYear,
    month: lunarMonth,
    day: lunarDay,
    isLeap,
    yearStemIdx,
    yearBranchIdx,
    yearStem,
    yearBranch,
    monthName,
    dayName,
    label,
  };
}

/** Convert a Chinese lunar date to Gregorian "YYYY-MM-DD", or undefined if invalid. */
export function lunarToSolarDate(year: number, month: number, day: number, isLeap = false): string | undefined {
  const wantMonth = `${month}${isLeap ? "bis" : ""}`;
  const startMs = Date.UTC(year, 0, 15, 12, 0, 0);
  for (let i = 0; i < 420; i++) {
    const dt = new Date(startMs + i * 86_400_000);
    const parts: Record<string, string> = {};
    for (const part of CHINESE_CAL.formatToParts(dt)) parts[part.type] = part.value;
    const ry = Number(parts.relatedYear);
    if (ry === year && parts.month === wantMonth && Number(parts.day) === day) {
      return dt.toISOString().slice(0, 10);
    }
    if (ry > year) return undefined;
  }
  return undefined;
}

// ───────────── GanZhi, Nayin & Void Helpers ─────────────

/** Sexagenary index (0..59) for a valid (stemIdx, branchIdx) pair with same parity. */
export function sexagenaryIndex(stemIdx: number, branchIdx: number): number {
  const s = mod(stemIdx, 10);
  const b = mod(branchIdx, 12);
  // Solve x ≡ s (mod 10) and x ≡ b (mod 12): x = (6*s - 5*b) mod 60
  return mod(6 * s - 5 * b, 60);
}

/** Classical Nayin (纳音) name for any valid GanZhi pair. */
export function nayinOf(stemIdx: number, branchIdx: number): string {
  const idx = sexagenaryIndex(stemIdx, branchIdx);
  return NAYIN_PAIRS[Math.floor(idx / 2)]!;
}

/** Void branches (旬空 / 空亡) for a GanZhi pair. */
export function voidBranchesOf(stemIdx: number, branchIdx: number): [string, string] {
  const xunStart = mod(branchIdx - stemIdx, 12);
  return [BRANCHES[mod(xunStart + 10, 12)]!, BRANCHES[mod(xunStart + 11, 12)]!];
}

/** 五虎遁: Yin-month (正月/寅月) stem index from year stem index. */
export function wuHuDunYinStem(yearStemIdx: number): number {
  return ((mod(yearStemIdx, 5)) * 2 + 2) % 10;
}

/** 五鼠遁: Zi-hour (子时) stem index from day stem index. */
export function wuShuDunZiStem(dayStemIdx: number): number {
  return (mod(dayStemIdx, 5)) * 2;
}

/** Exact Day GanZhi indices from a civil Gregorian date via JDN (2000-01-01 = 戊午日, 2024-01-01 = 甲子日). */
export function dayGanZhi(year: number, month: number, day: number): {
  stemIdx: number;
  branchIdx: number;
  stem: string;
  branch: string;
  jdn: number;
} {
  const jdn = gregorianToJdn(year, month, day);
  const idx60 = mod(jdn + 49, 60);
  const stemIdx = idx60 % 10;
  const branchIdx = idx60 % 12;
  return { stemIdx, branchIdx, stem: STEMS[stemIdx]!, branch: BRANCHES[branchIdx]!, jdn };
}

export interface PillarPair {
  stemIdx: number;
  branchIdx: number;
  stem: string;
  branch: string;
  text: string;
}

export interface GanZhiResult {
  baziYear: number;
  /** 1..12 where 1=寅月 (立春..惊蛰) .. 12=丑月 (小寒..立春). */
  baziMonth: number;
  jieTerm: string;
  year: PillarPair;
  month: PillarPair;
  day: PillarPair;
  hour: PillarPair;
  isEarlyZi: boolean;
  isLateZi: boolean;
  trueSolar: TrueSolarTimeResult;
  voidBranches: [string, string];
}

function makePair(stemIdx: number, branchIdx: number): PillarPair {
  const s = mod(stemIdx, 10);
  const b = mod(branchIdx, 12);
  const stem = STEMS[s]!;
  const branch = BRANCHES[b]!;
  return { stemIdx: s, branchIdx: b, stem, branch, text: `${stem}${branch}` };
}

/**
 * Compute authentic Four Pillars (年/月/日/时 干支) for a given local wall-clock instant.
 * - Year switches at exact 立春 (315° apparent solar longitude).
 * - Month switches at exact 12 节气 boundaries using 五虎遁.
 * - Day uses exact JDN on the True Solar date (or next day at 23:00 if `lateZiAdvancesDay` is true).
 * - Hour uses 五鼠遁 with 早子时 (00:00-00:59) and 晚子时 (23:00-23:59, next-day 子 stem).
 */
export function ganzhiForInstant(input: {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  longitude?: number;
  timezone?: number;
  useTrueSolar?: boolean;
  lateZiAdvancesDay?: boolean;
}): GanZhiResult {
  const tz = input.timezone ?? 8;
  const useTrueSolar = input.useTrueSolar ?? true;
  const trueSolar = useTrueSolar
    ? computeTrueSolarTime(input)
    : {
        year: input.year,
        month: input.month,
        day: input.day,
        hour: input.hour,
        minute: input.minute,
        second: 0,
        formatted: `${input.year}-${String(input.month).padStart(2, "0")}-${String(input.day).padStart(2, "0")} ${String(input.hour).padStart(2, "0")}:${String(input.minute).padStart(2, "0")}`,
        lonOffsetMin: 0,
        eotMin: 0,
        totalOffsetMin: 0,
        jdUt: dateToJd(input.year, input.month, input.day, input.hour, input.minute, 0, tz),
      };

  const jdUt = trueSolar.jdUt;
  const utcYear = jdToUtcDate(jdUt).year;
  const lichunJd = solarTermJd(utcYear, 315);
  const baziYear = jdUt < lichunJd ? utcYear - 1 : utcYear;

  const { prev: prevJie } = surroundingJieTerms(jdUt);
  const baziMonth = prevJie.baziMonth ?? 1;

  const yearStemIdx = mod(baziYear - 4, 10);
  const yearBranchIdx = mod(baziYear - 4, 12);
  const yearPillar = makePair(yearStemIdx, yearBranchIdx);

  const monthStemIdx = mod(wuHuDunYinStem(yearStemIdx) + (baziMonth - 1), 10);
  const monthBranchIdx = mod(baziMonth + 1, 12); // baziMonth 1 -> 寅 (2)
  const monthPillar = makePair(monthStemIdx, monthBranchIdx);

  const isEarlyZi = trueSolar.hour === 0;
  const isLateZi = trueSolar.hour === 23;

  let dayYear = trueSolar.year;
  let dayMonth = trueSolar.month;
  let dayDay = trueSolar.day;
  if (isLateZi && input.lateZiAdvancesDay) {
    const nextDay = new Date(Date.UTC(dayYear, dayMonth - 1, dayDay + 1));
    dayYear = nextDay.getUTCFullYear();
    dayMonth = nextDay.getUTCMonth() + 1;
    dayDay = nextDay.getUTCDate();
  }
  const dayGz = dayGanZhi(dayYear, dayMonth, dayDay);
  const dayPillar = makePair(dayGz.stemIdx, dayGz.branchIdx);

  let hourBranchIdx: number;
  let hourStemIdx: number;
  if (isLateZi) {
    hourBranchIdx = 0; // 子
    // Both traditions (advancing day or keeping current day for 晚子时) yield the same 晚子 hour stem!
    const stemBaseDay = input.lateZiAdvancesDay ? dayGz.stemIdx : mod(dayGz.stemIdx + 1, 10);
    hourStemIdx = wuShuDunZiStem(stemBaseDay);
  } else if (isEarlyZi) {
    hourBranchIdx = 0; // 子
    hourStemIdx = wuShuDunZiStem(dayGz.stemIdx);
  } else {
    hourBranchIdx = Math.floor((trueSolar.hour + 1) / 2);
    hourStemIdx = mod(wuShuDunZiStem(dayGz.stemIdx) + hourBranchIdx, 10);
  }
  const hourPillar = makePair(hourStemIdx, hourBranchIdx);
  const voidBranches = voidBranchesOf(dayPillar.stemIdx, dayPillar.branchIdx);

  return {
    baziYear,
    baziMonth,
    jieTerm: prevJie.name,
    year: yearPillar,
    month: monthPillar,
    day: dayPillar,
    hour: hourPillar,
    isEarlyZi,
    isLateZi,
    trueSolar,
    voidBranches,
  };
}
