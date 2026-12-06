// Shared structured ChartData & interpreter contracts for built-in deterministic lens engines.
// Keep verbatim alignment with protocol/api/entities.ts (Issue #268).

export type FiveElement = "木" | "火" | "土" | "金" | "水";
export type Polarity = "阳" | "阴";
export type DayMasterStrength = "偏强" | "中和" | "偏弱";
export type SihuaKind = "禄" | "权" | "科" | "忌";

export interface BaziHiddenStem {
  stem: string;
  element: string;
  tenGod: string;
}

export interface BaziPillar {
  key: "year" | "month" | "day" | "hour";
  label: string;
  stem: string;
  branch: string;
  stemElement: string;
  branchElement: string;
  tenGod: string;
  hiddenStems: BaziHiddenStem[];
  nayin: string;
  lifeStage: string;
}

export interface BaziDayun {
  stem: string;
  branch: string;
  startAge: number;
  endAge: number;
  startYear: number;
  tenGod: string;
  active?: boolean;
}

export interface BaziChartData {
  kind: "bazi";
  calendar: "solar" | "lunar";
  solarDate: string;
  trueSolarTime: string;
  lunarLabel: string;
  gender: "male" | "female";
  place?: string;
  dayMaster: {
    stem: string;
    element: FiveElement;
    polarity: Polarity;
    strength: DayMasterStrength;
    favorable: string[];
  };
  pillars: BaziPillar[];
  elements: Array<{ element: FiveElement; count: number; percent: number }>;
  voidBranches: [string, string];
  dayunStartAge: number;
  dayun: BaziDayun[];
  liunian?: { year: number; stem: string; branch: string; tenGod: string };
  liuyue?: { month: number; term: string; stem: string; branch: string; tenGod: string };
}

export interface ZiweiMajorStar {
  name: string;
  brightness?: string;
  sihua?: SihuaKind;
}

export interface ZiweiAuxStar {
  name: string;
  kind: "auspicious" | "malefic" | "other";
  sihua?: SihuaKind;
}

export interface ZiweiPalace {
  branch: string;
  stem: string;
  name: string;
  isMing?: boolean;
  isShen?: boolean;
  daxian?: string;
  majorStars: ZiweiMajorStar[];
  auxStars: ZiweiAuxStar[];
  sanfang: string[];
}

export interface ZiweiChartData {
  kind: "ziwei";
  mode: "natal" | "month" | "zhanbu";
  solarDate: string;
  trueSolarTime?: string;
  lunarLabel: string;
  gender?: "male" | "female";
  place?: string;
  bureau: string;
  mingBranch: string;
  shenBranch: string;
  mingMaster: string;
  shenMaster: string;
  yearStem: string;
  sihua: { lu: string; quan: string; ke: string; ji: string };
  palaces: ZiweiPalace[];
  focus?: {
    year?: number;
    month?: number;
    liunianBranch?: string;
    liuyueBranch?: string;
  };
}

export interface LiuyaoLine {
  position: number;
  label: string;
  value: number;
  yinYang: "yang" | "yin";
  moving: boolean;
  changedTo?: "yang" | "yin";
  branch: string;
  element: string;
  relative: string;
  spirit: string;
  isShi?: boolean;
  isYing?: boolean;
  isVoid?: boolean;
  yaoCi: string;
}

export interface LiuyaoChartData {
  kind: "liuyao";
  castMethod: string;
  castTime: string;
  ganzhi: { year: string; month: string; day: string; hour: string };
  voidBranches: [string, string];
  question?: string;
  primary: {
    name: string;
    shortName: string;
    number: number;
    palace: string;
    palaceElement: string;
    upperTrigram: string;
    lowerTrigram: string;
    guaCi: string;
    xiangCi: string;
    plainSummary: string;
  };
  transformed?: {
    name: string;
    shortName: string;
    number: number;
    upperTrigram: string;
    lowerTrigram: string;
    guaCi: string;
    plainSummary: string;
  };
  nuclear?: {
    name: string;
    shortName: string;
    number: number;
  };
  lines: LiuyaoLine[];
  movingPositions: number[];
  ruleHint: string;
}

export type ChartData = BaziChartData | ZiweiChartData | LiuyaoChartData;

export interface EngineOutput<T extends ChartData = ChartData> {
  text: string;
  chartData: T;
}

export interface LocalClaim {
  claim: string;
  revisit_at?: string;
  look_for?: string;
}

export interface LocalInterpretation {
  reading: string;
  notice: string[];
  claims: LocalClaim[];
}

export interface MirrorHypothesis {
  id: string;
  index: number;
  title: string;
  body: string;
  source_cue: string;
  feedback?: string;
  owner_note?: string;
}
