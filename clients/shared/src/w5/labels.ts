// Words for the W5 statuses and kinds (protocol/api/entities.ts comments). Unknown values show as they came (a newer
// hub may add some). Plain TS.

const pick = (m: Record<string, string>) => (v: string | null | undefined): string => (v ? m[v] ?? v : "");

export const eventLevel = pick({ fyi: "知道就好", watch: "留意", reply: "要回", decide: "要拍板" });
export const eventState = pick({ open: "没完", done: "办完", dropped: "不管了", seen: "看过" });
export const eventKind = pick({ ask: "问", decision: "决定", commitment: "答应", progress: "进展", risk: "风险", deadline: "期限", info: "消息" });
export const matterStatus = pick({ open: "开着", active: "在动", paused: "停着", closing: "收尾", reviewed: "复盘过", done: "完了", dropped: "不做了", merged: "并走了" });
export const opKind = pick({ merge: "合并", attach: "挂到主线", main: "设为主线", detach: "拆出", status: "改状态", event: "挪事件", move: "挪", topic: "话头", rename: "改名" });
export const tidyKind = pick({ group: "该不该并", stale: "好久没动", old_ask: "老问题", suspect: "可疑", topic: "话头" });
export const domainName = pick({ work: "工作", personal: "私人", family: "家人", friends: "朋友", body: "身体", mind: "心" });
export const lineKind = pick({
  said: "我说", said_group: "群里", note: "随手记", sent: "发出", approval: "审批", task: "任务", matter: "事", event: "事件",
  outlook: "前瞻", revisit: "回看", review: "复盘",
});
export const horizonName = pick({ day: "今天", week: "这周", month: "这个月", matter: "这件事" });
export const feelingName = pick({ resonant: "说中了", neutral: "一般", not_yet: "还没到", not_quite: "不太像" });
export const selfStatus = pick({ candidate: "候选", endorsed: "认", seeing_off: "送一程", faded: "淡了", let_go: "放下了", dropped: "不是我" });
export const selfKind = pick({ habit: "习气", rhythm: "节律" });
export const sideName = pick({ drain: "耗", nourish: "养" });
export const suggestionStatus = pick({ new: "新", acted: "去做了", dismissed: "不要了", expired: "过了" });
export const dismissalKind = pick({ suggestion: "建议", outlook_item: "前瞻", tidy: "整理", self_candidate: "看法候选", proposal: "提案", learned: "学到的" });
export const dismissalStatus = pick({ active: "不再提", reraised: "又提了一次", final: "不再提（定了）", lifted: "恢复了" });
export const learnedKind = pick({ insight: "体会", style: "说话方式", reminder_pref: "提醒习惯", example: "例子", memory_edit: "记忆改动", triage_rule: "分拣纠错" });
export const learnedStatus = pick({ live: "在用", vetoed: "否掉了", superseded: "被新的换掉" });
export const proposalStatus = pick({
  proposed: "等批", held: "先挂着（对不上）", approved: "批了", live: "上线中", kept: "留下了", rolled_back: "回滚了", rejected: "拒了",
  expired: "过期", superseded: "被新的换掉", conflict: "冲突",
});
export const readingStatus = pick({ queued: "排着", running: "在看", done: "好了", failed: "没成" });
export const lensName = pick({ bazi: "八字", ziwei: "紫微", liuyao: "六爻", agent: "只看事实" });
const LENS_METHODS: Record<string, Record<string, string>> = {
  bazi: { natal: "四柱本命", year: "流年运势", month: "流月运势", day: "日运", liunian: "流年运势", liuyue: "流月运势" },
  ziwei: { natal: "本命盘", year: "流年盘", month: "流月盘", zhanbu: "紫占" },
  liuyao: { cast: "观象系辞", day: "日运", week: "周运", month: "月运" },
};
const GENERIC_LENS_METHODS: Record<string, string> = {
  natal: "本命盘", zhanbu: "紫占", cast: "观象系辞", day: "日运", week: "周运", month: "月运", year: "流年",
};
export function lensMethodName(lens: string | null | undefined, method: string | null | undefined): string {
  if (!method) return "";
  if (lens && LENS_METHODS[lens]?.[method]) return LENS_METHODS[lens]![method]!;
  return GENERIC_LENS_METHODS[method] ?? method;
}
export const castMethodName = pick({ coins: "三钱法", dayan: "大衍筮法", time: "时间起卦", random: "随机起卦" });
export const interpretationModeLabel = pick({
  offline_llm: "离线深度解读",
  local_ollama: "本机模型深解",
  anonymized_llm: "脱敏结构深解",
  local_engine: "本地排盘初解",
});
export const sourceSlotName = pick({
  ai: "模型判断", lens: "镜头视角", facts: "客观事实", body: "身体信号", others: "他人反馈", mine: "我的直觉",
});
export const reviewKind = pick({ day: "日", week: "周", month: "月", matter: "事收" });
export const bodyKind = pick({ daily_summary: "日汇总", checkup: "体检", symptom: "不舒服", note: "感受" });
export const bodySource = pick({ owner_chat: "我说的", upload: "上传的", device_sync: "Health Connect" });
export const timerStatus = pick({ pending: "等着", done: "到点了", cancelled: "取消了", missed: "错过", skipped: "跳过", skipped_by_check: "检查后跳过" });
export const importStatus = pick({ applying: "导入中", applied: "导入了", failed: "失败", undone: "撤销了" });

/** $ with two decimals (usage is USD, itself.ts) */
export const money = (n: number | null | undefined) => (n === null || n === undefined ? "—" : `$${n.toFixed(2)}`);
export function tokens(n: number | null | undefined): string {
  if (n === null || n === undefined) return "—";
  return n >= 1_000_000 ? `${(n / 1_000_000).toFixed(1)}M` : n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n);
}
export function bytes(n: number | null | undefined): string {
  if (n === null || n === undefined) return "";
  return n >= 1 << 20 ? `${(n / (1 << 20)).toFixed(1)} MiB` : n >= 1024 ? `${(n / 1024).toFixed(1)} KiB` : `${n} B`;
}
