// 100% local, zero-network, calm UnTread-tone baseline interpreter & First-Impression Mirror generator.
// Stance: "镜头是一种看法，不是判词；不打分、不神棍、凶象不说死。"
// Pure Node 24 erasable TypeScript, zero external dependencies.

import type {
  BaziChartData,
  ChartData,
  FiveElement,
  LiuyaoChartData,
  LocalClaim,
  LocalInterpretation,
  MirrorHypothesis,
  ZiweiChartData,
  ZiweiPalace,
} from "./types.ts";

export interface InterpretOptions {
  method?: string;
  question?: string;
  period?: string;
  revisitAt?: string;
  now?: Date;
}

const DATE_ONLY_RE = /^\d{4}-\d{2}-\d{2}$/;

function firstClause(text: string): string {
  const trimmed = text.trim();
  const idx = trimmed.search(/[，。；！？]/);
  return idx > 0 ? trimmed.slice(0, idx) : trimmed;
}

function resolveRevisitDate(explicit: string | undefined, fallback: string): string {
  return explicit && DATE_ONLY_RE.test(explicit.trim()) ? explicit.trim() : fallback;
}

const STEM_PROFILE: Record<string, { short: string; style: string; watch: string }> = {
  甲: { short: "直行定调型", style: "习惯先立住大方向再一步步往高处长，看重原则和成长空间", watch: "认准一件事时容易绷得太直，留出转弯和喘息的余地会更从容" },
  乙: { short: "柔韧转圜型", style: "善于借势、协调和在细处寻找通路，表面温和但内在很有韧劲", watch: "顾及周围人的感受时容易委屈自己，重要边界最好早一点说清" },
  丙: { short: "明朗外放型", style: "做事自带热度与推进感，习惯把事情摊在明处快速打开局面", watch: "精力起得快、耗得也快，节奏偏满时别忘了给自己留安静充电的空档" },
  丁: { short: "专注细致型", style: "像烛火一样聚焦，对细节、氛围和人情温度很敏锐，适合深耕", watch: "思虑容易在夜深或压力大时反复打转，把担心写成待办比心里憋着轻松" },
  戊: { short: "稳重承载型", style: "讲信用、能扛事、重视秩序与安全感，是周围人容易依靠的底座", watch: "揽下的担子一多就容易显沉，先分清哪些真该自己扛，再决定要不要接" },
  己: { short: "务实周全型", style: "心思细腻、擅长整合零散资源并把事情落到实处，照顾面很广", watch: "想把每一面都照顾周全时容易内耗，允许局部先做到八十分再迭代" },
  庚: { short: "干脆决断型", style: "看问题直接、重效率与是非边界，遇到卡点倾向于快刀斩乱麻", watch: "着急推进时语气容易显得硬，先给对方留两句缓冲，往往事半功倍" },
  辛: { short: "精微挑剔型", style: "审美与质感要求高，擅长打磨细节、挑出流程里隐蔽的粗糙之处", watch: "对自己和外部标准都高时容易疲惫，抓大放小能省出很多心力" },
  壬: { short: "通达流动型", style: "视野开阔、脑子转得快，喜欢保持选项和流动性，不爱被框死", watch: "点子和并行线一多容易分散火力，阶段性收口一两件主线会更有踏实感" },
  癸: { short: "敏锐沉淀型", style: "直觉细腻、擅长私下观察和慢慢消化信息，润物细无声", watch: "想法藏在心里太久容易显得犹豫，挑一两个信任的人聊透能帮你更快落地" },
};

const ELEMENT_BODY_CUE: Record<FiveElement, { heavy: string; light: string }> = {
  木: { heavy: "节奏易绷紧、肩颈或思绪容易上火发急，适合多拉伸散步把紧绷松下来", light: "启动新计划时容易多想少动，先拆成一个 15 分钟的小动作最管用" },
  火: { heavy: "心气足但容易晚睡或透支兴奋感，留意作息收口与补水静心", light: "容易偏冷静克制，适当晒太阳、和熟人聊聊天有助于把状态暖起来" },
  土: { heavy: "顾虑和责任感偏重，留意胃口消化与思维反刍，别把所有事都压在心口", light: "变化多时容易缺一点落脚感，固定一两个日常小习惯能稳住底座" },
  金: { heavy: "原则感与自省偏强，留意呼吸道干燥或因追求完美带来的自我苛责", light: "收尾与断舍离时容易手软，明确截止线和取舍清单会轻松不少" },
  水: { heavy: "想法流动快但容易想深想多，留意睡眠节律与下肢保暖，避免深夜刷信息", light: "忙起来容易一路硬推少停顿，记得留白复盘、别把自己榨干" },
};

const TENGOD_STYLE: Record<string, { label: string; cue: string }> = {
  比肩: { label: "独立自主", cue: "倾向自己把控节奏、不喜被强行安排，协作时说清各自领地最顺畅" },
  劫财: { label: "行动与竞争感", cue: "遇事敢冲、重义气，但容易因临时起意或人情面子多花精力与预算" },
  食神: { label: "表达与体感舒适", cue: "重视自在感、审美和慢慢打磨作品，不适合长期在高压催逼下硬撑" },
  伤官: { label: "创意与突破欲", cue: "对旧套路很敏感、点子多，表达观点时稍微收一收锋芒更容易被听见" },
  偏财: { label: "机会与资源调度", cue: "擅长抓外部机会、看重效率与结果，同时留意战线别拉得太散" },
  正财: { label: "稳健积累", cue: "做事讲究投入产出和可预期，习惯一步一个脚印把底盘做厚" },
  七杀: { label: "抗压与攻坚", cue: "面对难题有魄力、推进力强，但长期紧绷易疲惫，要主动给自己松绑" },
  正官: { label: "秩序与担当", cue: "看重规则、承诺和外部口碑，偶尔可以少背一点「必须让所有人都满意」的包袱" },
  偏印: { label: "独到洞察", cue: "喜欢琢磨冷门或底层逻辑、耐得住独处，记得多和现实反馈对表" },
  正印: { label: "学习与沉淀", cue: "重视安全感、知识积累与精神自洽，想法成熟后别一直停在准备阶段" },
};

const ZIWEI_STAR_PROFILE: Record<string, { trait: string; friction: string }> = {
  紫微: { trait: "习惯站高一层看全局，重视体面、主导感与做事的格局", friction: "遇到细节失控或不被尊重时容易暗自较劲，适当放权反而更轻省" },
  天机: { trait: "脑子转得快、善拆解方案与应变，很多事在心里先推演几遍", friction: "想太多反而容易在几个可行选项间来回摇摆，定好时间点就先试跑" },
  太阳: { trait: "重公开透明、乐于照拂周围人，做事偏主动外放", friction: "操心面广、容易把别人的事也揽成自己的责任，留意精力透支" },
  武曲: { trait: "务实、耐力强、重执行与财务/结果边界，不太爱空谈", friction: "做事和说话偏直偏硬，人际场合多添一句温和过渡会更顺滑" },
  天同: { trait: "重内心松弛与生活质感，善于缓和气氛、不太爱无谓对抗", friction: "需要启动难啃的硬骨头时容易一拖再拖，借助外部节点推动很有效" },
  廉贞: { trait: "目标感与感受力都很鲜明，重原则、有自己的一套审美与底线", friction: "情绪上头或觉得被冒犯时容易把事情想极端，先冷处理半天再回应" },
  天府: { trait: "稳健、善守成与统筹资源，自带一种不慌不忙的托底感", friction: "习惯维持熟悉的安全区，面对必须换挡的变化时启动会慢半拍" },
  太阴: { trait: "细腻、重内在秩序与长远规划，很多体悟是在安静里慢慢长出来的", friction: "容易把委屈或顾虑收在心里反复咀嚼，挑明说出口其实没那么重" },
  贪狼: { trait: "好奇心旺、人际感知灵敏、跨界学习快，喜欢有新鲜感的事", friction: "兴趣点一多容易摊子铺太开，阶段性只抓一两个重点成果会更明显" },
  巨门: { trait: "观察入微、爱追问真相与逻辑漏洞，擅长研究和深度沟通", friction: "直指问题核心时容易让人误以为在挑刺，先肯定共识再提疑问更省力" },
  天相: { trait: "讲分寸、重体面与公平协调，天然擅长在各方之间搭桥补位", friction: "太在意平衡各方期待时容易把自己夹在中间，先问清自己到底想选哪边" },
  天梁: { trait: "有原则、重责任与照顾感，遇事偏冷静克制、习惯给别人兜底", friction: "不知不觉容易进入「说教或操心模式」，允许别人自己试错能轻松很多" },
  七杀: { trait: "干脆果决、抗压与独立开拓能力强，不畏惧从零拆建", friction: "节奏冲得太快时容易忽略身边人的步调，阶段性回头对对齐会更稳" },
  破军: { trait: "擅长破旧立新，对停滞和陈规特别敏锐，敢动大手术", friction: "刚破完旧局还没稳住就想开下一战，把收尾和复盘留足时间最关键" },
};

const SPIRIT_CUE: Record<string, string> = {
  青龙: "青龙偏正气与顺势，适合坦荡推进、把好事做实",
  朱雀: "朱雀主口舌与沟通，留意措辞、文档细节和情绪化的争辩",
  勾陈: "勾陈主滞留与旧事，留意流程拖延或放不下的老包袱",
  腾蛇: "腾蛇主虚惊与多虑，别被脑海里反复放大的假设吓住，先核实事实",
  白虎: "白虎主刚猛与急迫，做事留缓冲，也留意身体疲劳或磕碰",
  玄武: "玄武主隐晦与信息不全，先补齐盲区再下判断，不轻信模糊承诺",
};

function fmtDate(d: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getUTCFullYear()}-${p(d.getUTCMonth() + 1)}-${p(d.getUTCDate())}`;
}

function addDays(base: Date, days: number): string {
  return fmtDate(new Date(base.getTime() + days * 86_400_000));
}

function monthEndDate(base: Date): string {
  const y = base.getUTCFullYear();
  const m = base.getUTCMonth();
  const last = new Date(Date.UTC(y, m + 1, 0));
  return fmtDate(last);
}

function findPalaceByBranch(z: ZiweiChartData, branch: string): ZiweiPalace | undefined {
  return z.palaces.find((p) => p.branch === branch);
}

function findPalaceByName(z: ZiweiChartData, name: string): ZiweiPalace | undefined {
  return z.palaces.find((p) => p.name === name);
}

function effectiveMajorStars(z: ZiweiChartData, pal: ZiweiPalace): { stars: string[]; borrowed: boolean } {
  if (pal.majorStars.length > 0) {
    return { stars: pal.majorStars.map((s) => s.name), borrowed: false };
  }
  const oppBranch = pal.sanfang[3];
  const opp = oppBranch ? findPalaceByBranch(z, oppBranch) : undefined;
  return { stars: (opp?.majorStars ?? []).map((s) => s.name), borrowed: true };
}

function findSihuaPalace(z: ZiweiChartData, kind: "禄" | "权" | "科" | "忌"): { palace: ZiweiPalace; star: string } | undefined {
  for (const p of z.palaces) {
    const m = p.majorStars.find((s) => s.sihua === kind);
    if (m) return { palace: p, star: m.name };
    const a = p.auxStars.find((s) => s.sihua === kind);
    if (a) return { palace: p, star: a.name };
  }
  return undefined;
}

function dominantTenGod(b: BaziChartData): string {
  const counts = new Map<string, number>();
  for (const p of b.pillars) {
    if (p.tenGod !== "日主") counts.set(p.tenGod, (counts.get(p.tenGod) ?? 0) + 2);
    for (const h of p.hiddenStems) {
      counts.set(h.tenGod, (counts.get(h.tenGod) ?? 0) + 1);
    }
  }
  let best = "比肩";
  let bestScore = -1;
  for (const [k, v] of counts) {
    if (v > bestScore) {
      best = k;
      bestScore = v;
    }
  }
  return best;
}

// ───────────── Bazi Local Interpreter ─────────────

function interpretBazi(b: BaziChartData, opts: InterpretOptions): LocalInterpretation {
  const now = opts.now ?? new Date();
  const method = opts.method ?? "natal";
  const dm = b.dayMaster;
  const stemInfo = STEM_PROFILE[dm.stem] ?? STEM_PROFILE["甲"]!;
  const sortedEl = [...b.elements].sort((a, b2) => b2.percent - a.percent);
  const topEl = sortedEl[0]!;
  const lowEl = sortedEl[sortedEl.length - 1]!;
  const domGod = dominantTenGod(b);
  const godInfo = TENGOD_STYLE[domGod] ?? TENGOD_STYLE["比肩"]!;
  const activeDy = b.dayun.find((u) => u.active) ?? b.dayun[0];
  const monthPillar = b.pillars.find((p) => p.key === "month")!;

  const strengthText =
    dm.strength === "偏强"
      ? `日主${dm.stem}${dm.element}得助偏多（参考身势偏强），能量偏足，重点不在「再给自己加码」，而在疏导、输出与落到具体成果（参考喜用：${dm.favorable.join("、")}）。`
      : dm.strength === "偏弱"
        ? `日主${dm.stem}${dm.element}在原局中消耗或牵制偏多（参考身势偏弱），重点不在硬扛多线并行，而在补足底气、借力协同与守住节奏（参考喜用：${dm.favorable.join("、")}）。`
        : `日主${dm.stem}${dm.element}与原局整体相对平衡（参考身势中和），可塑性较好，更看重随大运流年的节奏微调（参考喜用：${dm.favorable.join("、")}）。`;

  const timeParagraph = (() => {
    if (method === "day") {
      return `【今日切面】参考当前流月（${b.liuyue ? `${b.liuyue.stem}${b.liuyue.branch}·${b.liuyue.tenGod}` : "当月"}）与原局底色，今天适合把重心收拢到一两件最关键的事，减少临时加塞。`;
    }
    if (method === "month" && b.liuyue) {
      const lyGod = TENGOD_STYLE[b.liuyue.tenGod];
      return `【流月观察】当前落在 ${b.liuyue.term}月（${b.liuyue.stem}${b.liuyue.branch}，天干透${b.liuyue.tenGod}）。这段时间容易凸显「${lyGod?.label ?? b.liuyue.tenGod}」相关的课题：${lyGod?.cue ?? "留心节奏与分工变化"}。`;
    }
    if (method === "year" && b.liunian) {
      const lnGod = TENGOD_STYLE[b.liunian.tenGod];
      return `【流年观察】${b.liunian.year} 流年干支为 ${b.liunian.stem}${b.liunian.branch}（天干透${b.liunian.tenGod}），与当前大运${activeDy ? ` ${activeDy.stem}${activeDy.branch}（${activeDy.startAge}–${activeDy.endAge}岁）` : ""}叠看，今年主线偏「${lnGod?.label ?? b.liunian.tenGod}」：${lnGod?.cue ?? "适合围绕核心目标稳步推进"}。`;
    }
    return `【阶段背景】${activeDy ? `当前大运参考为 ${activeDy.stem}${activeDy.branch}（${activeDy.startAge}–${activeDy.endAge}岁，十神透${activeDy.tenGod}）` : ""}${b.liunian ? `，配合 ${b.liunian.year} 流年 ${b.liunian.stem}${b.liunian.branch}（${b.liunian.tenGod}）` : ""}${b.liuyue ? `与 ${b.liuyue.term}月 ${b.liuyue.stem}${b.liuyue.branch}` : ""}。把长线步调与眼下节奏区分开来看，不容易被短期波动带偏。`;
  })();

  const paragraphs = [
    `【原局底色】四柱为 ${b.pillars.map((p) => `${p.stem}${p.branch}`).join(" / ")}，日主 ${dm.stem}（${dm.polarity}${dm.element}，${stemInfo.short}），月令落 ${monthPillar.branch}。${stemInfo.style}；同时${stemInfo.watch}。`,
    `【结构与平衡】${strengthText} 五行里 ${topEl.element}（约 ${topEl.percent}%）占比最高、${lowEl.element}（约 ${lowEl.percent}%）相对最轻；原局十神主调偏「${domGod}（${godInfo.label}）」，${godInfo.cue}。`,
    timeParagraph,
    `【身心与日常对照】从五行偏重来看，${topEl.element}偏重时${ELEMENT_BODY_CUE[topEl.element].heavy}；${lowEl.element}偏轻时${ELEMENT_BODY_CUE[lowEl.element].light}。${opts.question ? `回到你这次问的「${opts.question}」，可以把上面这套节奏当成一个参照框，对照眼前的真实事实和身体体感一起看。` : ""}`,
    `（说明：这是本地排盘初解，仅提供一种观察角度，用来对照真实生活去感受，不是结论或判词。）`,
  ];

  const notice = [
    `留意「${domGod}」带来的惯性：${godInfo.cue}。`,
    `五行 ${topEl.element} 较重、${lowEl.element} 较轻：${ELEMENT_BODY_CUE[topEl.element].heavy}。`,
    b.liuyue
      ? `${b.liuyue.term}月（${b.liuyue.stem}${b.liuyue.branch}）留意与「${b.liuyue.tenGod}」相关的推进节奏，别在一时情绪里草率收口。`
      : `日柱空亡落 ${b.voidBranches.join("")}，遇到预期落空或延迟时先留出观察期。`,
  ];

  const revisitDate = resolveRevisitDate(
    opts.revisitAt,
    method === "day" ? addDays(now, 1) : method === "month" ? monthEndDate(now) : addDays(now, 30),
  );

  const claims: LocalClaim[] = [
    {
      claim: `近期在工作或人际推进中，更容易触发「${domGod}」与日主${dm.stem}${dm.element}的惯性反应，需要有意识留一点缓冲。`,
      revisit_at: revisitDate,
      look_for: `回看这段时间最消耗心力的一两件事，是否和「${firstClause(stemInfo.watch)}」有呼应。`,
    },
    {
      claim: b.liuyue
        ? `${b.liuyue.term}月（${b.liuyue.stem}${b.liuyue.branch}）期间，围绕「${b.liuyue.tenGod}」相关的议题（分工、产出或节奏调整）会有更明显的体感。`
        : `接下来一个月里，主动补充 ${dm.favorable.join("、")} 对应的节奏习惯（如明确收口或留白恢复）会比硬撑更见效。`,
      revisit_at: revisitDate,
      look_for: "记录一两次让你觉得「节奏顺了」或「突然卡住」的具体场景，核对是否贴合。",
    },
  ];

  return { reading: paragraphs.join("\n\n"), notice, claims };
}

// ───────────── Ziwei Local Interpreter ─────────────

function interpretZiwei(z: ZiweiChartData, opts: InterpretOptions): LocalInterpretation {
  const now = opts.now ?? new Date();
  const method = opts.method ?? z.mode;
  const ming = findPalaceByBranch(z, z.mingBranch) ?? z.palaces[0]!;
  const shen = findPalaceByBranch(z, z.shenBranch) ?? ming;
  const mingEff = effectiveMajorStars(z, ming);
  const leadStar = mingEff.stars[0] ?? "天机";
  const leadInfo = ZIWEI_STAR_PROFILE[leadStar] ?? ZIWEI_STAR_PROFILE["天机"]!;
  const secondStar = mingEff.stars[1];
  const secondInfo = secondStar ? ZIWEI_STAR_PROFILE[secondStar] : undefined;

  const luPal = findSihuaPalace(z, "禄");
  const jiPal = findSihuaPalace(z, "忌");
  const guanlu = findPalaceByName(z, "官禄");
  const caibo = findPalaceByName(z, "财帛");
  const qianyi = findPalaceByName(z, "迁移");

  const mingStarDesc = mingEff.borrowed
    ? `命宫在${ming.branch}为空宫，借对宫迁移（${qianyi?.branch ?? ""}）主星 ${mingEff.stars.join("、") || "辅星"} 参看，适应环境的能力较强，也更容易受当下场合与同伴影响。`
    : `命宫落${ming.branch}（${ming.stem}${ming.branch}），坐 ${ming.majorStars.map((s) => `${s.name}${s.brightness ? `(${s.brightness})` : ""}${s.sihua ? `[化${s.sihua}]` : ""}`).join("、")}。`;

  const maleficsInMing = ming.auxStars.filter((s) => s.kind === "malefic").map((s) => s.name);
  const auspiciousInMing = ming.auxStars.filter((s) => s.kind === "auspicious").map((s) => s.name);

  let focusPara = "";
  if (method === "month" && z.focus?.liuyueBranch) {
    const lyPal = findPalaceByBranch(z, z.focus.liuyueBranch);
    if (lyPal) {
      const lyEff = effectiveMajorStars(z, lyPal);
      const lyMain = lyEff.stars[0];
      const lyProfile = lyMain ? ZIWEI_STAR_PROFILE[lyMain] : undefined;
      focusPara = `【流月焦点】本月流月落 ${lyPal.branch} 宫（原局「${lyPal.name}」位），${lyEff.borrowed ? "空宫借对宫" : "坐"} ${lyEff.stars.join("、") || "辅星"}，三方四正会照 ${lyPal.sanfang.join("、")}。本月容易把注意力带到「${lyPal.name}」相关事务上${lyProfile ? `，节奏偏「${lyProfile.trait}」` : ""}。`;
    }
  } else if (method === "zhanbu") {
    focusPara = `【紫占切面】起念时刻事件盘定局为${z.bureau}，事件命宫在${ming.branch}、身宫在${shen.branch}（${shen.name}）。${opts.question ? `对应你问的「${opts.question}」，` : ""}可重点观察${luPal ? `化禄落「${luPal.palace.name}」（${luPal.star}，顺手切入口）` : "吉星会照处"}与${jiPal ? `化忌落「${jiPal.palace.name}」（${jiPal.star}，眼下最容易卡壳或反复挂心的环节）` : "压力集中处"}。`;
  } else {
    const sanfangSummary = [
      guanlu ? `官禄(${guanlu.branch})：${guanlu.majorStars.map((s) => s.name).join("、") || "借对宫"}` : "",
      caibo ? `财帛(${caibo.branch})：${caibo.majorStars.map((s) => s.name).join("、") || "借对宫"}` : "",
      qianyi ? `迁移(${qianyi.branch})：${qianyi.majorStars.map((s) => s.name).join("、") || "借对宫"}` : "",
    ].filter(Boolean).join("；");
    focusPara = `【三方四正与身宫】身宫落「${shen.name}（${shen.branch}）」，意味着随阅历增长，你后天最在意、投入精力最多的领域往往围绕「${shen.name}」展开。命宫三方四正联动：${sanfangSummary}。`;
  }

  const sihuaPara = `【四化线索（${z.yearStem}干）】${z.sihua.lu}化禄、${z.sihua.quan}化权、${z.sihua.ke}化科、${z.sihua.ji}化忌。${luPal ? `化禄在「${luPal.palace.name}」，通常是相对容易打开局面或获得正向反馈的入口；` : ""}${jiPal ? `化忌在「${jiPal.palace.name}」，并非定性的坏事，更多表示这里容易反复惦记、标准高或需要花力气慢慢打磨。` : ""}`;

  const paragraphs = [
    `【主轴画像】${z.bureau}，${mingStarDesc}${leadInfo.trait}${secondInfo ? `，同时带有${secondStar}「${secondInfo.trait}」的一面` : ""}。${auspiciousInMing.length ? `命宫见 ${auspiciousInMing.join("、")} 相助，资源或沟通底气更足；` : ""}${maleficsInMing.length ? `同宫或见 ${maleficsInMing.join("、")}，做事冲劲与直率度更强，遇到摩擦时更需要主动降速留白。` : ""}`,
    focusPara,
    sihuaPara,
    `【需要留意的张力】${leadInfo.friction}。${opts.question && method !== "zhanbu" ? `结合你所问的「${opts.question}」，不妨对照上述主轴与四化落点，看哪一处最贴近眼下的真实卡点。` : ""}`,
    `（说明：这是本地紫微排盘初解，仅提供一种观察视角，供对照真实生活体悟，不打分也不下判词。）`,
  ];

  const notice = [
    `核心惯性提醒（${leadStar}）：${leadInfo.friction}。`,
    jiPal
      ? `化忌落「${jiPal.palace.name}（${jiPal.star}）」：在这块事务上少一点自我拉扯，拆成小步骤核实事实。`
      : `留意身宫「${shen.name}」相关的精力分配，避免顾此失彼。`,
    luPal
      ? `化禄落「${luPal.palace.name}（${luPal.star}）」：推进卡住时，可尝试先从这里寻找突破口或借力。`
      : `三方四正联动较紧时，重要决定先隔一晚再敲定。`,
  ];

  const revisitDate = resolveRevisitDate(
    opts.revisitAt,
    method === "month" ? monthEndDate(now) : method === "zhanbu" ? addDays(now, 10) : addDays(now, 30),
  );

  const claims: LocalClaim[] = [
    {
      claim: jiPal
        ? `近期围绕「${jiPal.palace.name}」相关的事务或念头，更容易出现反复斟酌或精力消耗。`
        : `近期在「${shen.name}」领域的选择上，更容易感到拉扯或需要重新定节奏。`,
      revisit_at: revisitDate,
      look_for: `留意这段时间是否有一两件反复挂心的事正落在「${jiPal?.palace.name ?? shen.name}」范畴里。`,
    },
    {
      claim: method === "month" && z.focus?.liuyueBranch
        ? `本月重心会明显偏向流月落宫（${findPalaceByBranch(z, z.focus.liuyueBranch)?.name ?? z.focus.liuyueBranch}）相关议题，先理顺这块最省力。`
        : `从「${luPal?.palace.name ?? "命宫"}」相关的顺手环节切入，会比硬啃阻力位更容易打开状态。`,
      revisit_at: revisitDate,
      look_for: "复盘时看看哪一件顺手落地的小事帮你把整体状态带了起来。",
    },
  ];

  return { reading: paragraphs.join("\n\n"), notice, claims };
}

// ───────────── Liuyao Local Interpreter ─────────────

function interpretLiuyao(l: LiuyaoChartData, opts: InterpretOptions): LocalInterpretation {
  const now = opts.now ?? new Date();
  const method = opts.method ?? "cast";
  const shiLine = l.lines.find((x) => x.isShi) ?? l.lines[0]!;
  const yingLine = l.lines.find((x) => x.isYing) ?? l.lines[3]!;
  const movingLines = l.lines.filter((x) => x.moving);
  const voidLines = l.lines.filter((x) => x.isVoid);

  const keyYaoSection = (() => {
    if (movingLines.length === 0) {
      return `六爻皆静，以本卦卦辞为主：「${l.primary.guaCi}」，大象辞提醒：「${l.primary.xiangCi}」。局面整体偏向稳定延续，重在守住眼下节奏而非急求剧变。`;
    }
    if (movingLines.length <= 2) {
      const primaryMoving = movingLines[movingLines.length - 1]!;
      return `按取辞通则（${l.ruleHint}），重点看「${primaryMoving.yaoCi}」。动爻落第 ${primaryMoving.position} 爻（${primaryMoving.relative}${primaryMoving.branch}${primaryMoving.element}，临${primaryMoving.spirit}），由${primaryMoving.yinYang === "yang" ? "阳" : "阴"}转${primaryMoving.changedTo === "yang" ? "阳" : "阴"}，把局面引向「${l.transformed?.name ?? ""}」。`;
    }
    return `动爻较多（共 ${movingLines.length} 爻动），按取辞通则：${l.ruleHint} 本卦卦辞「${l.primary.guaCi}」映照当下处境${l.transformed ? `，变卦「${l.transformed.name}」卦辞「${l.transformed.guaCi}」提示变化后的新平衡：${l.transformed.plainSummary}` : ""}。`;
  })();

  const spiritHint = SPIRIT_CUE[shiLine.spirit] ?? "";
  const voidHint = voidLines.length
    ? `旬空落在 ${l.voidBranches.join("")}，涉及第 ${voidLines.map((v) => v.position).join("、")} 爻（${voidLines.map((v) => `${v.relative}${v.branch}`).join("、")}），代表这部分条件暂时还未完全落地或信息尚有空白，宜多核实、不必急于下结论。`
    : `本卦六爻皆未落旬空（日旬空 ${l.voidBranches.join("")}），眼下涉及的条件相对实打实，可以直接按现实信息推进。`;

  const paragraphs = [
    `【卦象总览】${l.ganzhi.month}月 ${l.ganzhi.day}日得「${l.primary.name}」（上${l.primary.upperTrigram}下${l.primary.lowerTrigram}，属${l.primary.palace}）${l.nuclear ? `，互卦为「${l.nuclear.name}」` : ""}${l.transformed ? `，之卦（变卦）为「${l.transformed.name}」` : "，六爻皆静"}。${opts.question ? `所问：「${opts.question}」。` : ""}`,
    `【本卦与走向】${l.primary.plainSummary}${l.transformed ? ` 动变之后走向「${l.transformed.name}」：${l.transformed.plainSummary}` : ""}`,
    `【原文辞句与取辞依据】${keyYaoSection} 大象辞「${l.primary.xiangCi}」可作为眼下把握分寸的行动锚点。`,
    `【世应与细节线索】世爻落第 ${shiLine.position} 爻（${shiLine.relative}${shiLine.branch}${shiLine.element}，临${shiLine.spirit}），应爻落第 ${yingLine.position} 爻（${yingLine.relative}${yingLine.branch}${yingLine.element}）。${spiritHint ? `${spiritHint}。` : ""}${voidHint}`,
    `（说明：这是本地排卦初解，提供一种对照生活去观察的角度，不打分、不做定命判断。）`,
  ];

  const notice = [
    `守住大象辞分寸：「${l.primary.xiangCi}」。`,
    spiritHint ? `世爻临${shiLine.spirit}：${spiritHint}。` : `关注第 ${shiLine.position} 爻（世爻）代表的自身站位与节奏。`,
    movingLines.length > 0 && l.transformed
      ? `局面正在从「${l.primary.shortName}」向「${l.transformed.shortName}」过渡，留出适应变化的时间窗口。`
      : `静卦重在把眼前这一步做踏实，不必为了求动而强行改线。`,
  ];

  const revisitDate = resolveRevisitDate(
    opts.revisitAt,
    method === "day"
      ? fmtDate(now)
      : method === "week"
        ? addDays(now, 7)
        : method === "month"
          ? monthEndDate(now)
          : addDays(now, 10),
  );

  const claims: LocalClaim[] = [
    {
      claim: `在接下来的观察窗口里，核心体验会贴近「${l.primary.shortName}」所提示的节奏：${l.primary.plainSummary}`,
      revisit_at: revisitDate,
      look_for: `对照现实里发生的关键节点，看看「${l.primary.xiangCi}」有没有提醒到你容易忽略的一面。`,
    },
  ];
  if (l.transformed) {
    claims.push({
      claim: `事情推进中会逐步显现「${l.transformed.shortName}」的趋向：${l.transformed.plainSummary}`,
      revisit_at: revisitDate,
      look_for: `回看阶段收尾时，局面转向是否接近「${l.transformed.name}」所描述的状态。`,
    });
  }

  return { reading: paragraphs.join("\n\n"), notice, claims };
}

/** 100% local, zero-network calm baseline interpreter for Bazi, Ziwei, and Liuyao charts. */
export function interpretChart(chartData: ChartData, opts: InterpretOptions = {}): LocalInterpretation {
  if (chartData.kind === "bazi") return interpretBazi(chartData, opts);
  if (chartData.kind === "ziwei") return interpretZiwei(chartData, opts);
  return interpretLiuyao(chartData, opts);
}

// ───────────── First-Impression Mirror (初识镜像) ─────────────

/**
 * Generate 3 plain-Chinese, grounded, non-superstitious self-reflection hypotheses
 * from Bazi + Ziwei + current date for first-time birth onboarding ("初识镜像").
 */
export function buildFirstImpressionMirror(
  bazi: BaziChartData,
  ziwei: ZiweiChartData,
  now = new Date(),
): MirrorHypothesis[] {
  const dm = bazi.dayMaster;
  const stemInfo = STEM_PROFILE[dm.stem] ?? STEM_PROFILE["甲"]!;
  const sortedEl = [...bazi.elements].sort((a, b) => b.percent - a.percent);
  const topEl = sortedEl[0]!;
  const lowEl = sortedEl[sortedEl.length - 1]!;
  const domGod = dominantTenGod(bazi);
  const godInfo = TENGOD_STYLE[domGod] ?? TENGOD_STYLE["比肩"]!;

  const ming = findPalaceByBranch(ziwei, ziwei.mingBranch) ?? ziwei.palaces[0]!;
  const shen = findPalaceByBranch(ziwei, ziwei.shenBranch) ?? ming;
  const mingEff = effectiveMajorStars(ziwei, ming);
  const leadStar = mingEff.stars[0] ?? "天机";
  const leadStarInfo = ZIWEI_STAR_PROFILE[leadStar] ?? ZIWEI_STAR_PROFILE["天机"]!;
  const jiPal = findSihuaPalace(ziwei, "忌");
  const luPal = findSihuaPalace(ziwei, "禄");
  const activeDy = bazi.dayun.find((u) => u.active) ?? bazi.dayun[0];
  const lyPal = ziwei.focus?.liuyueBranch ? findPalaceByBranch(ziwei, ziwei.focus.liuyueBranch) : undefined;

  const h1: MirrorHypothesis = {
    id: "mirror-1",
    index: 1,
    title: `${stemInfo.short}，带着${leadStar}式的做事习惯`,
    body: `从这两个镜头合看，你日常里大概${stemInfo.style}；同时在面对重要选择时，又很像${leadStar}那样「${leadStarInfo.trait}」。你可以对照自己平时进入心流或最顺手的工作状态看看，贴或不贴都很正常。`,
    source_cue: `八字日主${dm.stem}${dm.element}（${dm.strength}）+ 紫微命宫${mingEff.borrowed ? "借对宫" : ""}${mingEff.stars.join("、") || "辅星"}`,
  };

  const h2: MirrorHypothesis = {
    id: "mirror-2",
    index: 2,
    title: jiPal ? `在「${jiPal.palace.name}」这件事上，容易比旁人更费心` : `压力上来时，容易在「${godInfo.label}」上用力过猛`,
    body: `${leadStarInfo.friction}；加上原局里「${domGod}」与${topEl.element}偏重，${godInfo.cue}${jiPal ? `，而在「${jiPal.palace.name}」相关事务上往往标准更高、容易反复琢磨` : ""}。这不算缺点，只是提醒你留意哪里最容易悄悄耗电。`,
    source_cue: `八字主调${domGod}（${topEl.element}${topEl.percent}%/${lowEl.element}${lowEl.percent}%）+ 紫微身宫「${shen.name}」${jiPal ? `与${jiPal.star}化忌落「${jiPal.palace.name}」` : ""}`,
  };

  const monthLabel = `${now.getUTCFullYear()}年${now.getUTCMonth() + 1}月`;
  const h3: MirrorHypothesis = {
    id: "mirror-3",
    index: 3,
    title: lyPal ? `近期这阵子，注意力容易被拉回「${lyPal.name}」与节奏校准` : `这一阶段的功课，更偏向调稳节奏而不是硬加码`,
    body: `${activeDy ? `大阶段处在 ${activeDy.stem}${activeDy.branch} 运（${activeDy.tenGod}），` : ""}${bazi.liuyue ? `叠加 ${bazi.liuyue.term}月（${bazi.liuyue.stem}${bazi.liuyue.branch}·${bazi.liuyue.tenGod}）` : `放在 ${monthLabel} 这个节点`}来看，${lyPal ? `你的关注点很容易落到「${lyPal.name}」相关的现实事务上` : "适合先理顺眼前最消耗精力的一两件事"}。${luPal ? `如果最近觉得有点卡，不妨先从「${luPal.palace.name}」这类相对顺手的切口动起来。` : "先从小步可验证的调整开始，会比一下子推翻重来轻松得多。"}`,
    source_cue: `八字${activeDy ? `大运${activeDy.stem}${activeDy.branch}` : "原局"}${bazi.liuyue ? `/流月${bazi.liuyue.stem}${bazi.liuyue.branch}` : ""} + 紫微${lyPal ? `流月落「${lyPal.name}(${lyPal.branch})」` : `${ziwei.bureau}`}`,
  };

  return [h1, h2, h3];
}

// ───────────── Mirror → VOICE.md & self/practice.md Guidance (§寸7) ─────────────

/** Exact VOICE_PREFS identifiers from clients/web/src/lib/voice.ts. */
export type MirrorVoicePrefId = "shorter" | "firmer" | "gentler" | "reasons" | "casual" | "prose";

export interface MirrorFeedbackInput {
  hypothesis_id: string;
  feeling: string;
  owner_note?: string;
}

export interface MirrorVoiceSuggestionData {
  recommended_prefs: MirrorVoicePrefId[];
  rationale: string;
  draft_rules: string[];
}

export interface MirrorPracticeSuggestionData {
  title: string;
  body: string;
  markdown_snippet: string;
}

export interface MirrorGuidance {
  voice_suggestion: MirrorVoiceSuggestionData;
  practice_suggestion: MirrorPracticeSuggestionData;
}

const VOICE_RULE_BY_PREF: Record<MirrorVoicePrefId, string> = {
  shorter: "先给结论和最要紧的一两点，三五句能说清的不拉长篇幅。",
  firmer: "遇到取舍直接给判断和利弊，少铺垫、少用含糊词稀释。",
  gentler: "压力大或疲惫时先稳住节奏接住状态，再把事实和建议摊开说。",
  reasons: "给判断时顺手附上一两句现实依据，方便对照核验。",
  casual: "像熟悉的朋友商量事情那样自然表达，不用公文腔或说教口吻。",
  prose: "用连贯整句把重点讲透，简单问题不拆成冗长列表。",
};

const VOICE_LABEL_BY_PREF: Record<MirrorVoicePrefId, string> = {
  shorter: "再短一点",
  firmer: "别太软",
  gentler: "语气缓一点",
  reasons: "多给依据",
  casual: "口语一点",
  prose: "少用列表",
};

function addPrefUnique(list: MirrorVoicePrefId[], pref: MirrorVoicePrefId) {
  if (pref === "firmer") {
    const idx = list.indexOf("gentler");
    if (idx >= 0) list.splice(idx, 1);
  } else if (pref === "gentler") {
    const idx = list.indexOf("firmer");
    if (idx >= 0) list.splice(idx, 1);
  }
  if (!list.includes(pref)) list.push(pref);
}

/**
 * Derive a §寸7-compliant communication style suggestion (ZERO chart terms / pillars / stars)
 * and a calm monthly practice suggestion from natal mirror structure + owner feedback.
 */
export function buildMirrorGuidance(
  bazi: BaziChartData,
  ziwei: ZiweiChartData,
  _hypotheses: readonly MirrorHypothesis[],
  feedbackList: readonly MirrorFeedbackInput[] = [],
  now = new Date(),
): MirrorGuidance {
  const dm = bazi.dayMaster;
  const domGod = dominantTenGod(bazi);
  const ming = findPalaceByBranch(ziwei, ziwei.mingBranch) ?? ziwei.palaces[0]!;
  const mingEff = effectiveMajorStars(ziwei, ming);
  const leadStar = mingEff.stars[0] ?? "天机";

  const decisiveScore =
    (["甲", "庚", "丙"].includes(dm.stem) ? 1 : 0) +
    (["武曲", "七杀", "破军", "紫微"].includes(leadStar) ? 1 : 0) +
    (["七杀", "比肩", "偏财"].includes(domGod) ? 1 : 0);

  const analyticalScore =
    (["丁", "辛", "癸", "己"].includes(dm.stem) ? 1 : 0) +
    (["天机", "巨门", "太阴", "天梁"].includes(leadStar) ? 1 : 0) +
    (["偏印", "正印", "正官"].includes(domGod) ? 1 : 0);

  const gentleNeed =
    dm.strength === "偏弱" ||
    ["乙", "丁", "癸"].includes(dm.stem) ||
    ["天同", "太阴", "天梁"].includes(leadStar);

  const proseNeed =
    ["乙", "壬", "戊"].includes(dm.stem) ||
    ["天同", "天府", "天相", "贪狼"].includes(leadStar) ||
    ["食神", "伤官"].includes(domGod);

  const basePrefs: MirrorVoicePrefId[] = [];
  if (decisiveScore >= 2) {
    addPrefUnique(basePrefs, "firmer");
    addPrefUnique(basePrefs, "shorter");
    if (analyticalScore >= 1) addPrefUnique(basePrefs, "reasons");
  } else if (analyticalScore >= 2) {
    addPrefUnique(basePrefs, "reasons");
    addPrefUnique(basePrefs, gentleNeed ? "gentler" : "shorter");
  } else if (gentleNeed) {
    addPrefUnique(basePrefs, "gentler");
    addPrefUnique(basePrefs, "prose");
  } else if (proseNeed) {
    addPrefUnique(basePrefs, "casual");
    addPrefUnique(basePrefs, "prose");
  } else {
    addPrefUnique(basePrefs, "shorter");
    addPrefUnique(basePrefs, "reasons");
  }

  // §寸1: owner's own feedback words take precedence over lens-derived baseline preferences
  const ownerPrefs: MirrorVoicePrefId[] = [];
  let resonantCount = 0;
  let notQuiteCount = 0;
  let noteMatched = false;

  for (const fb of feedbackList) {
    if (fb.feeling === "resonant") resonantCount++;
    else if (fb.feeling === "not_quite") notQuiteCount++;
    const note = (fb.owner_note ?? "").trim();
    if (!note) continue;
    if (/直接|干脆|利落|别绕|果断|少废话|直说/.test(note)) {
      addPrefUnique(ownerPrefs, "firmer");
      noteMatched = true;
    }
    if (/温和|缓一点|别太冲|先接住|柔和|耐心|慢一点/.test(note)) {
      addPrefUnique(ownerPrefs, "gentler");
      noteMatched = true;
    }
    if (/简短|短一点|精简|少说|抓重点/.test(note)) {
      addPrefUnique(ownerPrefs, "shorter");
      noteMatched = true;
    }
    if (/依据|理由|原因|逻辑|说清|细一点|框架/.test(note)) {
      addPrefUnique(ownerPrefs, "reasons");
      noteMatched = true;
    }
    if (/口语|像朋友|自然|别太正式|别端着|轻松/.test(note)) {
      addPrefUnique(ownerPrefs, "casual");
      noteMatched = true;
    }
    if (/少用列表|整句|自然段|别列一堆/.test(note)) {
      addPrefUnique(ownerPrefs, "prose");
      noteMatched = true;
    }
  }

  const prefs: MirrorVoicePrefId[] = [];
  if (noteMatched) {
    for (const p of ownerPrefs) addPrefUnique(prefs, p);
    for (const p of basePrefs) {
      if (prefs.length >= 3) break;
      if ((p === "firmer" && prefs.includes("gentler")) || (p === "gentler" && prefs.includes("firmer"))) continue;
      addPrefUnique(prefs, p);
    }
  } else if (notQuiteCount > resonantCount) {
    addPrefUnique(prefs, "reasons");
    addPrefUnique(prefs, "prose");
  } else {
    for (const p of basePrefs) addPrefUnique(prefs, p);
  }

  const finalPrefs = prefs.slice(0, 3);
  const pickedLabels = finalPrefs.map((p) => VOICE_LABEL_BY_PREF[p]).join("、");
  const rationale =
    noteMatched
      ? `已结合你刚才写下的补充感受做了校准，建议把沟通口吻落在「${pickedLabels}」，让日常交流更贴合你的推进节奏。`
      : resonantCount > 0 && resonantCount >= notQuiteCount
        ? `结合你标记贴合的初识观察，建议日常沟通偏向「${pickedLabels}」：重点清晰、减少多余拉扯，需要你拍板时一目了然。`
        : notQuiteCount > resonantCount
          ? `你对初识观察保留了不同感受，先给一个偏稳妥的起手口吻（${pickedLabels}），按你平时的聊天习惯随时增减。`
          : `根据你日常偏好的推进与消化节奏，建议先试「${pickedLabels}」这组口吻；一切以你实际聊起来顺手为准。`;

  const draft_rules = finalPrefs.map((p) => VOICE_RULE_BY_PREF[p]);

  // Grounded, calm monthly practice suggestion aligned with primary rhythm (no fatalism, no scoring)
  const ym = `${now.getUTCFullYear()}-${String(now.getUTCMonth() + 1).padStart(2, "0")}`;
  let practiceTitle: string;
  let practiceAction: string;
  let practiceNotice: string;
  if (decisiveScore >= 2) {
    practiceTitle = "重要拍板前留十分钟缓冲";
    practiceAction = "每逢高优先级选择或情绪上头时，先把结论写下来放十分钟，确认有没有漏掉身边人的步调再发出去。";
    practiceNotice = "观察这一个月里，留出缓冲的那几次是否减少了返工和无谓摩擦。";
  } else if (analyticalScore >= 2) {
    practiceTitle = "把反复推演落成三行事实";
    practiceAction = "感觉脑子里同一个问题转了超过两圈时，停下来在纸上只写三行：已知事实、待核实的一件事、今天可做的小动作。";
    practiceNotice = "留意写下来之后，心里的紧绷感有没有明显落下去，启动是不是更顺一点。";
  } else if (gentleNeed) {
    practiceTitle = "每天保住一段不被打断的恢复空档";
    practiceAction = "在日程里固定留出 20 分钟不看消息、不接新任务的安静空档，允许自己先收口手头一件事再谈下一件。";
    practiceNotice = "月末回看，精力更稳的那几天，通常对应着怎样的作息和边界。";
  } else {
    practiceTitle = "给并行事项设一个收口锚点";
    practiceAction = "每周初只圈定一两件必须收尾的主线，其余新点子先放进备忘，不在同一周同时铺开太多条线。";
    practiceNotice = "留意少开新坑、把旧坑填实之后，整体的踏实感有没有上来。";
  }

  const practiceBody = `${practiceAction}${practiceNotice}这只是一条温和的月度小练习，月底复盘时觉得合手就留着，不合手随时换掉。`;
  const markdown_snippet = [
    `### ${ym} 功课：${practiceTitle}`,
    `- 做法：${practiceAction}`,
    `- 留意：${practiceNotice}`,
    `- 回看：月底复盘时核对这条有没有真的帮上忙，不合手就换掉。`,
  ].join("\n");

  return {
    voice_suggestion: {
      recommended_prefs: finalPrefs,
      rationale,
      draft_rules,
    },
    practice_suggestion: {
      title: practiceTitle,
      body: practiceBody,
      markdown_snippet,
    },
  };
}

