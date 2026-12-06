// Barrel exports for built-in deterministic lens engines (Bazi, Ziwei/Zhanbu, Liuyao),
// solar/lunar astronomy helpers, local calm interpreter, and built-in offline LLM guides.

export type {
  BaziChartData,
  BaziDayun,
  BaziHiddenStem,
  BaziPillar,
  ChartData,
  DayMasterStrength,
  EngineOutput,
  FiveElement,
  LiuyaoChartData,
  LiuyaoLine,
  LocalClaim,
  LocalInterpretation,
  MirrorHypothesis,
  Polarity,
  SihuaKind,
  ZiweiAuxStar,
  ZiweiChartData,
  ZiweiMajorStar,
  ZiweiPalace,
} from "./types.ts";

export {
  BRANCHES,
  BRANCH_ELEMENT,
  FIVE_ELEMENTS,
  JIE_TERMS_BY_BAZI_MONTH,
  MONTH_BRANCHES,
  NAYIN_PAIRS,
  SOLAR_TERMS_24,
  STEMS,
  STEM_ELEMENT,
  STEM_POLARITY,
  computeTrueSolarTime,
  dateToJd,
  dayGanZhi,
  deltaTSeconds,
  equationOfTimeMinutes,
  formatJd,
  ganzhiForInstant,
  gregorianToJdn,
  jdToUtcDate,
  lunarToSolarDate,
  mod,
  nayinOf,
  sexagenaryIndex,
  solarApparentLongitude,
  solarTermJd,
  solarTermsOfYear,
  solarToLunar,
  surroundingJieTerms,
  voidBranchesOf,
  wuHuDunYinStem,
  wuShuDunZiStem,
  type GanZhiResult,
  type LunarDate,
  type PillarPair,
  type SolarTermDef,
  type SolarTermInstant,
  type TrueSolarTimeInput,
  type TrueSolarTimeResult,
} from "./solar-terms.ts";

export {
  HIDDEN_STEMS,
  buildBaziChart,
  lifeStageOf,
  tenGodOf,
  type BaziOptions,
} from "./bazi.ts";

export {
  SIHUA_TABLE,
  buildZiweiChart,
  buildZiweiZhanbu,
  locateZiweiBranch,
  type ZiweiOptions,
  type ZiweiZhanbuOptions,
} from "./ziwei.ts";

export {
  HEXAGRAMS,
  TRIGRAMS,
  TRIGRAM_BY_XIANTIAN,
  hexagramByBinary,
  hexagramByNumber,
  type HexagramEntry,
  type TrigramInfo,
} from "./hexagrams-data.ts";

export {
  buildLiuyaoChart,
  castLiuyao,
  sixRelativeOf,
  spiritStartForDayStem,
  zhuXiRuleHint,
  type LiuyaoCastMethod,
  type LiuyaoOptions,
} from "./liuyao.ts";

export {
  buildFirstImpressionMirror,
  buildMirrorGuidance,
  interpretChart,
  type InterpretOptions,
  type MirrorFeedbackInput,
  type MirrorGuidance,
  type MirrorPracticeSuggestionData,
  type MirrorVoicePrefId,
  type MirrorVoiceSuggestionData,
} from "./interpret.ts";

export {
  LENS_GUIDES,
  getBuiltinLensGuide,
} from "./guides.ts";
