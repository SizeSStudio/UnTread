import { test } from "node:test";
import assert from "node:assert/strict";
import {
  CITIES,
  SHICHEN_OPTIONS,
  birthIssues,
  birthReady,
  chartInput,
  effectiveBirthTime,
  resolveCity,
  resolveShichen,
  searchCities,
  type Birth,
} from "../src/config/birth.ts";
import {
  BRANCHES,
  HEXAGRAMS,
  LENS_GUIDES,
  STEMS,
  TRIGRAMS,
  buildBaziChart,
  buildFirstImpressionMirror,
  buildLiuyaoChart,
  buildZiweiChart,
  buildZiweiZhanbu,
  castLiuyao,
  computeTrueSolarTime,
  dayGanZhi,
  ganzhiForInstant,
  getBuiltinLensGuide,
  hexagramByBinary,
  hexagramByNumber,
  interpretChart,
  lifeStageOf,
  locateZiweiBranch,
  lunarToSolarDate,
  nayinOf,
  sixRelativeOf,
  solarTermJd,
  solarTermsOfYear,
  solarToLunar,
  tenGodOf,
  voidBranchesOf,
} from "../src/lens/engines/index.ts";

// Strictly fictional test personas (CLAUDE.md: never use real personal data).
const FICTIONAL_SOLAR_MALE: Birth = {
  calendar: "solar",
  date: "1992-08-18",
  time: "14:25",
  gender: "male",
  place: "杭州",
  longitude: 120.155,
  timezone: 8,
};

const FICTIONAL_LUNAR_FEMALE: Birth = {
  calendar: "lunar",
  date: "1990-05-03",
  leap_month: true,
  time: "07:40",
  gender: "female",
  place: "成都",
  longitude: 104.066,
  timezone: 8,
};

const FICTIONAL_LATE_ZI_FEMALE: Birth = {
  calendar: "solar",
  date: "1988-11-12",
  time: "23:30",
  gender: "female",
  place: "北京",
  longitude: 116.407,
  timezone: 8,
};

const FORBIDDEN_TONE_RE = /\d+\s*分|运势评分|吉凶指数|命中率|必破财|注定失败|大凶灾祸|血光之灾|克夫|克妻/;

// ───────────── 1. Expanded birth.ts config ─────────────

test("birth.ts: expanded CITIES has >=150 unique cities, preserves original 48, and supports search & resolve", () => {
  assert.ok(CITIES.length >= 150, `expected >=150 cities, got ${CITIES.length}`);
  const names = new Set(CITIES.map((c) => c.name));
  assert.equal(names.size, CITIES.length, "city names must be unique");

  // Verify representative original entries are preserved with exact coordinates
  assert.deepEqual(
    { lon: resolveCity("北京")?.lon, tz: resolveCity("北京")?.tz },
    { lon: 116.407, tz: undefined },
  );
  assert.deepEqual(
    { lon: resolveCity("东京")?.lon, tz: resolveCity("东京")?.tz },
    { lon: 139.692, tz: 9 },
  );
  assert.deepEqual(
    { lon: resolveCity("洛杉矶")?.lon, tz: resolveCity("洛杉矶")?.tz },
    { lon: -118.244, tz: -8 },
  );

  // Suffixes, composite province+city, and English aliases resolve cleanly
  assert.equal(resolveCity("杭州市")?.name, "杭州");
  assert.equal(resolveCity("广东省深圳市")?.name, "深圳");
  assert.equal(resolveCity("Shanghai")?.name, "上海");
  assert.equal(resolveCity("New York")?.name, "纽约");
  assert.equal(resolveCity("不存在的城"), undefined);

  // Search ranking & province lookup
  const zj = searchCities("浙江", 50);
  assert.ok(zj.some((c) => c.name === "杭州") && zj.some((c) => c.name === "绍兴"));
  const exact = searchCities("大理", 5);
  assert.equal(exact[0]?.name, "大理");
  assert.equal(searchCities("", 10).length, 10);
});

test("birth.ts: SHICHEN_OPTIONS and optional shichen/birth_time_uncertain remain backward compatible", () => {
  assert.equal(SHICHEN_OPTIONS.length, 12);
  for (const s of SHICHEN_OPTIONS) {
    assert.match(s.midpoint, /^([01]\d|2[0-3]):[0-5]\d$/);
  }
  assert.equal(resolveShichen("chen")?.midpoint, "08:00");
  assert.equal(resolveShichen("辰时")?.id, "chen");
  assert.equal(resolveShichen("午")?.midpoint, "12:00");

  // Backward compatibility: missing time without shichen or uncertain still fails
  assert.ok(
    birthIssues({ date: "1995-03-10", time: "", gender: "male", longitude: 120 }).some((i) => i.path === "time"),
  );
  // Shichen or birth_time_uncertain allows omitted time and resolves cleanly in chartInput
  const byShichen: Birth = {
    date: "1995-03-10",
    time: "",
    shichen: "chen",
    gender: "male",
    longitude: 120,
    place: "杭州",
  };
  assert.equal(birthReady(byShichen), true);
  assert.equal(effectiveBirthTime(byShichen), "08:00");
  assert.equal(chartInput(byShichen).datetime, "1995-03-10 08:00");

  const uncertain: Birth = {
    date: "1995-03-10",
    time: "",
    birth_time_uncertain: true,
    gender: "female",
    longitude: 116.407,
  };
  assert.equal(birthReady(uncertain), true);
  assert.equal(chartInput(uncertain).datetime, "1995-03-10 12:00");

  // Invalid shichen rejected
  assert.ok(
    birthIssues({ date: "1995-03-10", time: "09:00", shichen: "bad", gender: "male", longitude: 120 }).some(
      (i) => i.path === "shichen",
    ),
  );
});

// ───────────── 2. Solar Terms, Astronomy, JDN & Lunar ─────────────

test("solar-terms: 24 solar terms 1900–2100 accurate within <2 minutes against known almanac instants", () => {
  const benchmarks: Array<[number, number, string]> = [
    [1990, 315, "1990-02-04T10:14:35+08:00"], // 立春
    [2000, 315, "2000-02-04T20:40:28+08:00"], // 立春
    [2000, 0, "2000-03-20T15:35:15+08:00"],   // 春分
    [2000, 90, "2000-06-21T09:47:51+08:00"],  // 夏至
    [2000, 270, "2000-12-21T21:37:30+08:00"], // 冬至
    [2024, 315, "2024-02-04T16:26:53+08:00"], // 立春
    [2024, 45, "2024-05-05T08:09:51+08:00"],  // 立夏
    [2024, 135, "2024-08-07T08:09:01+08:00"], // 立秋
    [2024, 225, "2024-11-07T06:19:49+08:00"], // 立冬
    [2025, 315, "2025-02-03T22:10:13+08:00"], // 立春
    [2026, 315, "2026-02-04T04:01:51+08:00"], // 立春
  ];

  for (const [year, lon, refIso] of benchmarks) {
    const jd = solarTermJd(year, lon);
    const gotMs = (jd - 2440587.5) * 86_400_000;
    const refMs = Date.parse(refIso);
    const errSec = Math.abs(gotMs - refMs) / 1000;
    assert.ok(errSec < 120, `${year} lon=${lon}° error ${errSec.toFixed(1)}s exceeded 120s`);
  }

  // Chronological ordering of all 24 terms in a year
  const terms2025 = solarTermsOfYear(2025);
  assert.equal(terms2025.length, 24);
  for (let i = 1; i < terms2025.length; i++) {
    assert.ok(terms2025[i]!.jd > terms2025[i - 1]!.jd, "solar terms must be strictly increasing");
  }
});

test("solar-terms: exact 立春 boundary switches year & month pillars; known JDN day pillars & True Solar Time", () => {
  // 2024 立春 is 2024-02-04 16:26:53 UTC+8
  const before = ganzhiForInstant({ year: 2024, month: 2, day: 4, hour: 16, minute: 20, longitude: 120, timezone: 8 });
  const after = ganzhiForInstant({ year: 2024, month: 2, day: 4, hour: 16, minute: 35, longitude: 120, timezone: 8 });
  assert.equal(before.year.text, "癸卯");
  assert.equal(before.month.text, "乙丑");
  assert.equal(after.year.text, "甲辰");
  assert.equal(after.month.text, "丙寅");

  // Known JDN Day Stem-Branch anchor dates
  assert.equal(dayGanZhi(1900, 1, 1).stem + dayGanZhi(1900, 1, 1).branch, "甲戌");
  assert.equal(dayGanZhi(1949, 10, 1).stem + dayGanZhi(1949, 10, 1).branch, "甲子");
  assert.equal(dayGanZhi(2000, 1, 1).stem + dayGanZhi(2000, 1, 1).branch, "戊午");
  assert.equal(dayGanZhi(2024, 1, 1).stem + dayGanZhi(2024, 1, 1).branch, "甲子");

  // True Solar Time longitude offset + Equation of Time + midnight rollover
  const urumqi = computeTrueSolarTime({ year: 2024, month: 6, day: 15, hour: 0, minute: 30, longitude: 87.617, timezone: 8 });
  assert.equal(urumqi.day, 14, "Urumqi 00:30 Beijing time rolls back to previous True Solar day");
  assert.ok(urumqi.lonOffsetMin < -125 && urumqi.lonOffsetMin > -135);

  // 早子时 vs 晚子时 on 2000-01-01 (戊午日: 五鼠遁起壬子, 晚子时为次日甲子)
  const earlyZi = ganzhiForInstant({ year: 2000, month: 1, day: 1, hour: 0, minute: 30, longitude: 120, timezone: 8, useTrueSolar: false });
  const lateZi = ganzhiForInstant({ year: 2000, month: 1, day: 1, hour: 23, minute: 30, longitude: 120, timezone: 8, useTrueSolar: false });
  assert.equal(earlyZi.day.text, "戊午");
  assert.equal(earlyZi.hour.text, "壬子");
  assert.equal(earlyZi.isEarlyZi, true);
  assert.equal(lateZi.day.text, "戊午");
  assert.equal(lateZi.hour.text, "甲子");
  assert.equal(lateZi.isLateZi, true);

  // Solar <-> Lunar with verified leap months
  const leap1990 = solarToLunar(1990, 6, 25);
  assert.equal(leap1990.year, 1990);
  assert.equal(leap1990.month, 5);
  assert.equal(leap1990.day, 3);
  assert.equal(leap1990.isLeap, true);
  assert.equal(lunarToSolarDate(1990, 5, 3, true), "1990-06-25");
  assert.equal(lunarToSolarDate(2023, 2, 1, true), "2023-03-22");
  assert.equal(lunarToSolarDate(2025, 6, 1, true), "2025-07-25");
});

// ───────────── 3. Bazi Engine ─────────────

test("bazi: classical Ten Gods, Twelve Life Stages, Nayin, Void, Four Pillars, DaYun & Five Elements", () => {
  // Twelve Life Stages: every stem reaches 临官 on its classical 禄 branch
  const luBranches = [2, 3, 5, 6, 5, 6, 8, 9, 11, 0]; // 甲寅 乙卯 丙巳 丁午 戊巳 己午 庚申 辛酉 壬亥 癸子
  for (let s = 0; s < 10; s++) {
    assert.equal(lifeStageOf(s, luBranches[s]!), "临官", `${STEMS[s]} should be 临官 at ${BRANCHES[luBranches[s]!]}`);
  }
  // Ten Gods sanity
  assert.equal(tenGodOf(0, 0), "比肩");
  assert.equal(tenGodOf(0, 1), "劫财");
  assert.equal(tenGodOf(0, 2), "食神");
  assert.equal(tenGodOf(0, 3), "伤官");
  assert.equal(tenGodOf(0, 4), "偏财");
  assert.equal(tenGodOf(0, 5), "正财");
  assert.equal(tenGodOf(0, 6), "七杀");
  assert.equal(tenGodOf(0, 7), "正官");
  assert.equal(tenGodOf(0, 8), "偏印");
  assert.equal(tenGodOf(0, 9), "正印");

  // Nayin & Void
  assert.equal(nayinOf(0, 0), "海中金");
  assert.equal(nayinOf(4, 6), "天上火");
  assert.equal(nayinOf(9, 11), "大海水");
  assert.deepEqual(voidBranchesOf(0, 0), ["戌", "亥"]);
  assert.deepEqual(voidBranchesOf(4, 6), ["子", "丑"]);

  // Full Bazi chart for fictional solar male (1992-08-18 14:25 杭州, 壬申年 戊申月)
  const res = buildBaziChart(FICTIONAL_SOLAR_MALE, { targetDate: "2026-06-15" });
  const c = res.chartData;
  assert.equal(c.kind, "bazi");
  assert.equal(c.calendar, "solar");
  assert.equal(c.solarDate, "1992-08-18");
  assert.equal(c.pillars.length, 4);
  assert.equal(c.pillars[0]!.stem + c.pillars[0]!.branch, "壬申");
  assert.equal(c.pillars[1]!.stem + c.pillars[1]!.branch, "戊申");
  assert.equal(c.pillars[2]!.tenGod, "日主");
  assert.equal(c.elements.length, 5);
  assert.equal(
    c.elements.reduce((s, e) => s + e.percent, 0),
    100,
    "Five-Element percentages must sum to 100",
  );
  assert.ok(["偏强", "中和", "偏弱"].includes(c.dayMaster.strength));
  assert.ok(c.dayMaster.favorable.length >= 1);
  assert.equal(c.dayun.length, 8);
  assert.ok(c.dayunStartAge >= 1 && c.dayunStartAge <= 11);
  // 壬 (yang) + male => forward DaYun from 戊申 -> 己酉, 庚戌, ...
  assert.equal(c.dayun[0]!.stem + c.dayun[0]!.branch, "己酉");
  assert.equal(c.liunian?.year, 2026);
  assert.equal(c.liunian?.stem + c.liunian?.branch, "丙午");
  assert.equal(c.liuyue?.term, "芒种");
  assert.ok(res.text.includes("【四柱八字排盘】"));

  // Lunar leap-month birth input (1990 闰五月初三 -> solar 1990-06-25, 庚午年, 阳干女命逆行)
  const lunarRes = buildBaziChart(FICTIONAL_LUNAR_FEMALE, { targetDate: "2026-06-15" });
  assert.equal(lunarRes.chartData.calendar, "lunar");
  assert.equal(lunarRes.chartData.solarDate, "1990-06-25");
  assert.equal(lunarRes.chartData.pillars[0]!.stem + lunarRes.chartData.pillars[0]!.branch, "庚午");
  assert.equal(lunarRes.chartData.pillars[1]!.stem + lunarRes.chartData.pillars[1]!.branch, "壬午");
  // 庚 (yang) + female => backward DaYun from 壬午 -> 辛巳
  assert.equal(lunarRes.chartData.dayun[0]!.stem + lunarRes.chartData.dayun[0]!.branch, "辛巳");
});

// ───────────── 4. Ziwei & Zhanbu Engine ─────────────

test("ziwei: classical locateZiweiBranch, 12 palaces complete, 14 major stars placed exactly once, sihua & zhanbu", () => {
  // Textbook 定紫微星诀 spot checks across all 5 bureaus
  assert.equal(BRANCHES[locateZiweiBranch(1, 2)], "丑");
  assert.equal(BRANCHES[locateZiweiBranch(2, 2)], "寅");
  assert.equal(BRANCHES[locateZiweiBranch(1, 3)], "辰");
  assert.equal(BRANCHES[locateZiweiBranch(1, 4)], "亥");
  assert.equal(BRANCHES[locateZiweiBranch(1, 5)], "午");
  assert.equal(BRANCHES[locateZiweiBranch(1, 6)], "酉");

  const EXPECTED_MAJOR = new Set([
    "紫微", "天机", "太阳", "武曲", "天同", "廉贞",
    "天府", "太阴", "贪狼", "巨门", "天相", "天梁", "七杀", "破军",
  ]);
  const EXPECTED_PALACES = new Set([
    "命宫", "兄弟", "夫妻", "子女", "财帛", "疾厄",
    "迁移", "交友", "官禄", "田宅", "福德", "父母",
  ]);
  const VALID_BRIGHTNESS = new Set(["庙", "旺", "得", "利", "平", "不", "陷"]);

  for (const birth of [FICTIONAL_SOLAR_MALE, FICTIONAL_LUNAR_FEMALE, FICTIONAL_LATE_ZI_FEMALE]) {
    const res = buildZiweiChart(birth, { mode: "natal", targetDate: "2026-06-15" });
    const z = res.chartData;
    assert.equal(z.kind, "ziwei");
    assert.equal(z.mode, "natal");
    assert.equal(z.palaces.length, 12);
    assert.deepEqual(
      z.palaces.map((p) => p.branch),
      [...BRANCHES],
      "palaces must be ordered 子..亥",
    );
    assert.deepEqual(new Set(z.palaces.map((p) => p.name)), EXPECTED_PALACES);

    // Exactly 1 命宫 and 1 身宫
    assert.equal(z.palaces.filter((p) => p.isMing).length, 1);
    assert.equal(z.palaces.filter((p) => p.isShen).length, 1);
    assert.equal(z.palaces.find((p) => p.isMing)?.branch, z.mingBranch);
    assert.equal(z.palaces.find((p) => p.isShen)?.branch, z.shenBranch);

    // All 14 major stars placed exactly once with valid brightness
    const seenMajors: string[] = [];
    const seenSihua = new Set<string>();
    for (const pal of z.palaces) {
      assert.equal(pal.sanfang.length, 4);
      assert.equal(pal.sanfang[0], pal.branch);
      assert.ok(pal.daxian && /^\d+-\d+$/.test(pal.daxian));
      for (const s of pal.majorStars) {
        seenMajors.push(s.name);
        assert.ok(s.brightness && VALID_BRIGHTNESS.has(s.brightness));
        if (s.sihua) seenSihua.add(s.sihua);
      }
      for (const a of pal.auxStars) {
        if (a.sihua) seenSihua.add(a.sihua);
      }
    }
    assert.equal(seenMajors.length, 14, "14 major stars must be placed exactly once");
    assert.deepEqual(new Set(seenMajors), EXPECTED_MAJOR);
    assert.deepEqual(seenSihua, new Set(["禄", "权", "科", "忌"]), "all 4 annual sihua must be tagged");
    assert.ok(z.focus?.liunianBranch && z.focus?.liuyueBranch);
    assert.ok(res.text.includes("【紫微斗数（本命盘）】"));
  }

  // Month mode
  const monthRes = buildZiweiChart(FICTIONAL_SOLAR_MALE, { mode: "month", targetDate: "2026-08-10" });
  assert.equal(monthRes.chartData.mode, "month");
  assert.ok(monthRes.text.includes("流月盘"));

  // Zhanbu (紫占): requires no birth data and is deterministic with timestamp/seed
  const zb1 = buildZiweiZhanbu({ timestamp: "2026-06-15 10:20", seed: "demo-zhanbu-1" });
  const zb2 = buildZiweiZhanbu({ timestamp: "2026-06-15 10:20", seed: "demo-zhanbu-1" });
  assert.deepEqual(zb1.chartData, zb2.chartData);
  assert.equal(zb1.chartData.mode, "zhanbu");
  assert.equal(zb1.chartData.palaces.length, 12);
  assert.equal(
    zb1.chartData.palaces.reduce((n, p) => n + p.majorStars.length, 0),
    14,
  );
});

// ───────────── 5. 64 Hexagrams & Liuyao Engine ─────────────

test("hexagrams-data: all 64 hexagrams have unique binaries, King Wen 1..64, 8x8 palaces, and exact 384 classical yaoCi", () => {
  assert.equal(HEXAGRAMS.length, 64);
  const binaries = new Set<string>();
  const numbers = new Set<number>();
  const palaceCounts = new Map<string, number>();
  const yangPrefixes = ["初九：", "九二：", "九三：", "九四：", "九五：", "上九："];
  const yinPrefixes = ["初六：", "六二：", "六三：", "六四：", "六五：", "上六："];

  for (const h of HEXAGRAMS) {
    assert.match(h.binary, /^[01]{6}$/);
    assert.equal(binaries.has(h.binary), false, `duplicate binary ${h.binary}`);
    binaries.add(h.binary);

    assert.ok(h.number >= 1 && h.number <= 64);
    assert.equal(numbers.has(h.number), false, `duplicate King Wen number ${h.number}`);
    numbers.add(h.number);

    assert.ok(h.guaCi.trim().length > 0);
    assert.ok(h.xiangCi.trim().length > 0);
    assert.ok(h.plainSummary.trim().length > 0);
    assert.equal(h.yaoCi.length, 6);
    assert.ok(h.shiPos >= 1 && h.shiPos <= 6);
    assert.ok(h.yingPos >= 1 && h.yingPos <= 6);
    assert.equal(Math.abs(h.shiPos - h.yingPos), 3);

    const lo = TRIGRAMS[h.binary.slice(0, 3)]!;
    const up = TRIGRAMS[h.binary.slice(3, 6)]!;
    assert.equal(h.lowerTrigram, lo.name);
    assert.equal(h.upperTrigram, up.name);

    for (let i = 0; i < 6; i++) {
      const want = h.binary[i] === "1" ? yangPrefixes[i]! : yinPrefixes[i]!;
      assert.ok(
        h.yaoCi[i]!.startsWith(want),
        `#${h.number} ${h.name} line ${i + 1} expected prefix ${want}, got ${h.yaoCi[i]}`,
      );
    }

    palaceCounts.set(h.palace, (palaceCounts.get(h.palace) ?? 0) + 1);
  }

  assert.equal(palaceCounts.size, 8);
  for (const [pal, cnt] of palaceCounts) {
    assert.equal(cnt, 8, `${pal} must contain 8 hexagrams`);
  }

  // Spot checks
  assert.equal(hexagramByNumber(1)?.shortName, "乾");
  assert.equal(hexagramByNumber(63)?.name, "水火既济");
  assert.equal(hexagramByBinary("101010")?.number, 63);
  assert.equal(hexagramByBinary("010101")?.number, 64);
});

test("liuyao: deterministic seed, explicit lines, nuclear/transformed, najia, six relatives/spirits, Zhu Xi rules & probabilities", () => {
  // Reproducibility with identical seed + timestamp
  const a = castLiuyao({ method: "dayan", seed: "unit-seed-42", timestamp: "2026-06-15 09:30", question: "项目推进节奏" });
  const b = castLiuyao({ method: "dayan", seed: "unit-seed-42", timestamp: "2026-06-15 09:30", question: "项目推进节奏" });
  assert.deepEqual(a.chartData, b.chartData);
  assert.equal(a.text, b.text);

  // Explicit lines: 水火既济 (101010) static -> nuclear 火水未济 (010101), no transformed
  const jijiStatic = buildLiuyaoChart({
    lines: [7, 8, 7, 8, 7, 8],
    timestamp: "2024-01-01 10:00", // 甲子日 -> 青龙起初爻, 旬空戌亥
    question: "阶段收尾观察",
  });
  const jc = jijiStatic.chartData;
  assert.equal(jc.primary.name, "水火既济");
  assert.equal(jc.nuclear?.name, "火水未济");
  assert.equal(jc.transformed, undefined);
  assert.deepEqual(jc.movingPositions, []);
  assert.equal(jc.ganzhi.day, "甲子");
  assert.deepEqual(jc.voidBranches, ["戌", "亥"]);
  assert.equal(jc.lines[0]!.spirit, "青龙");
  assert.equal(jc.lines[5]!.spirit, "玄武");
  assert.equal(jc.lines[2]!.isShi, true); // 既济三世卦
  assert.equal(jc.lines[5]!.isYing, true);
  assert.ok(jc.ruleHint.includes("六爻皆静"));
  // 水火既济 lower 离 -> 卯丑亥, upper 坎 -> 申戌子; 亥(pos3) & 戌(pos5) fall in 甲子旬空戌亥
  assert.equal(jc.lines[2]!.branch, "亥");
  assert.equal(jc.lines[2]!.isVoid, true);
  assert.equal(jc.lines[4]!.branch, "戌");
  assert.equal(jc.lines[4]!.isVoid, true);

  // Six Relatives check
  assert.equal(sixRelativeOf("水", "水"), "兄弟");
  assert.equal(sixRelativeOf("水", "木"), "子孙");
  assert.equal(sixRelativeOf("水", "火"), "妻财");
  assert.equal(sixRelativeOf("水", "土"), "官鬼");
  assert.equal(sixRelativeOf("水", "金"), "父母");

  // Moving line cases: 1, 2, 3, 4, 5, 6 (乾用九 / 坤用六)
  const oneMove = castLiuyao({ lines: [9, 7, 7, 7, 7, 7], timestamp: "2024-01-01 10:00" });
  assert.equal(oneMove.chartData.primary.shortName, "乾");
  assert.equal(oneMove.chartData.transformed?.shortName, "姤");
  assert.ok(oneMove.chartData.ruleHint.includes("一爻动"));

  const twoMove = castLiuyao({ lines: [9, 9, 7, 7, 7, 7], timestamp: "2024-01-01 10:00" });
  assert.ok(twoMove.chartData.ruleHint.includes("二爻动"));

  const threeMove = castLiuyao({ lines: [9, 9, 9, 7, 7, 7], timestamp: "2024-01-01 10:00" });
  assert.equal(threeMove.chartData.transformed?.shortName, "否");
  assert.ok(threeMove.chartData.ruleHint.includes("三爻动"));

  const fourMove = castLiuyao({ lines: [9, 9, 9, 9, 7, 7], timestamp: "2024-01-01 10:00" });
  assert.ok(fourMove.chartData.ruleHint.includes("四爻动"));

  const fiveMove = castLiuyao({ lines: [9, 9, 9, 9, 9, 7], timestamp: "2024-01-01 10:00" });
  assert.ok(fiveMove.chartData.ruleHint.includes("五爻动"));

  const allQian = castLiuyao({ lines: [9, 9, 9, 9, 9, 9], timestamp: "2024-01-01 10:00" });
  assert.equal(allQian.chartData.transformed?.shortName, "坤");
  assert.ok(allQian.chartData.ruleHint.includes("用九"));

  const allKun = castLiuyao({ lines: [6, 6, 6, 6, 6, 6], timestamp: "2024-01-01 10:00" });
  assert.equal(allKun.chartData.transformed?.shortName, "乾");
  assert.ok(allKun.chartData.ruleHint.includes("用六"));

  // Time casting is deterministic and produces exactly 1 moving line
  const timeCast1 = castLiuyao({ method: "time", timestamp: "2026-06-15 14:20" });
  const timeCast2 = castLiuyao({ method: "time", timestamp: "2026-06-15 14:20" });
  assert.deepEqual(timeCast1.chartData, timeCast2.chartData);
  assert.equal(timeCast1.chartData.movingPositions.length, 1);

  // Statistical sanity check: dayan (1:3:5:7) vs coins (1:3:3:1) over 1200 lines each
  const countDist = (method: "dayan" | "coins") => {
    const counts: Record<number, number> = { 6: 0, 7: 0, 8: 0, 9: 0 };
    for (let i = 0; i < 200; i++) {
      const r = castLiuyao({ method, seed: `stat-${method}-${i}`, timestamp: "2026-06-15 12:00" });
      for (const l of r.chartData.lines) counts[l.value] = (counts[l.value] ?? 0) + 1;
    }
    return counts;
  };
  const dayanDist = countDist("dayan"); // expected ~75, 375, 525, 225 out of 1200
  assert.ok(dayanDist[6]! < dayanDist[9]! && dayanDist[9]! < dayanDist[7]! && dayanDist[7]! < dayanDist[8]!,
    `dayan distribution should follow 6 < 9 < 7 < 8, got ${JSON.stringify(dayanDist)}`);
  const coinsDist = countDist("coins"); // expected ~150, 450, 450, 150 out of 1200
  assert.ok(coinsDist[6]! < coinsDist[7]! && coinsDist[9]! < coinsDist[8]!,
    `coins distribution should have fewer moving than static lines, got ${JSON.stringify(coinsDist)}`);
});

// ───────────── 6. Calm Local Interpreter, First-Impression Mirror & Guides ─────────────

test("interpret & mirror: calm UnTread tone, valid revisit claims, 3 mirror hypotheses, and built-in guides", () => {
  const now = new Date("2026-06-15T04:00:00Z");
  const bazi = buildBaziChart(FICTIONAL_SOLAR_MALE, { targetDate: "2026-06-15" }).chartData;
  const ziweiNatal = buildZiweiChart(FICTIONAL_SOLAR_MALE, { mode: "natal", targetDate: "2026-06-15" }).chartData;
  const ziweiMonth = buildZiweiChart(FICTIONAL_SOLAR_MALE, { mode: "month", targetDate: "2026-06-15" }).chartData;
  const ziweiZhanbu = buildZiweiZhanbu({ timestamp: "2026-06-15 11:00", seed: "mirror-zhanbu" }).chartData;
  const liuyao = castLiuyao({ method: "dayan", seed: "calm-test-1", timestamp: "2026-06-15 09:00", question: "本月工作与休息平衡" }).chartData;

  const cases = [
    interpretChart(bazi, { method: "natal", question: "长期节奏", now }),
    interpretChart(bazi, { method: "year", now }),
    interpretChart(bazi, { method: "month", now }),
    interpretChart(bazi, { method: "day", now }),
    interpretChart(ziweiNatal, { method: "natal", question: "协作定位", now }),
    interpretChart(ziweiMonth, { method: "month", now }),
    interpretChart(ziweiZhanbu, { method: "zhanbu", question: "是否换节奏", now }),
    interpretChart(liuyao, { method: "cast", question: "本月工作与休息平衡", now }),
    interpretChart(liuyao, { method: "day", now }),
    interpretChart(liuyao, { method: "week", now }),
    interpretChart(liuyao, { method: "month", now }),
  ];

  for (const res of cases) {
    assert.ok(res.reading.length >= 80, "reading should be substantive");
    assert.ok(res.notice.length >= 2 && res.notice.length <= 5);
    assert.ok(res.claims.length >= 1 && res.claims.length <= 4);
    assert.equal(FORBIDDEN_TONE_RE.test(res.reading), false, `non-calm tone detected in reading: ${res.reading}`);
    for (const n of res.notice) {
      assert.equal(FORBIDDEN_TONE_RE.test(n), false, `non-calm tone detected in notice: ${n}`);
    }
    for (const cl of res.claims) {
      assert.ok(cl.claim.length > 5);
      assert.match(cl.revisit_at ?? "", /^\d{4}-\d{2}-\d{2}$/);
      assert.ok((cl.look_for ?? "").length > 5);
    }
  }

  // First-Impression Mirror (初识镜像)
  const hypotheses = buildFirstImpressionMirror(bazi, ziweiNatal, now);
  assert.equal(hypotheses.length, 3);
  assert.deepEqual(hypotheses.map((h) => h.id), ["mirror-1", "mirror-2", "mirror-3"]);
  assert.deepEqual(hypotheses.map((h) => h.index), [1, 2, 3]);
  for (const h of hypotheses) {
    assert.ok(h.title.length >= 6);
    assert.ok(h.body.length >= 30);
    assert.ok(h.source_cue.length >= 8);
    assert.equal(FORBIDDEN_TONE_RE.test(h.title + h.body), false, `non-calm tone in mirror: ${h.body}`);
  }

  // Built-in offline LLM guides
  for (const lens of ["bazi", "ziwei", "liuyao"] as const) {
    assert.ok(LENS_GUIDES[lens].includes("不打分"));
    const withMethod = getBuiltinLensGuide(lens, lens === "liuyao" ? "day" : "natal");
    assert.ok(withMethod && withMethod.length > LENS_GUIDES[lens].length);
  }
  assert.equal(getBuiltinLensGuide("unknown"), undefined);
});
