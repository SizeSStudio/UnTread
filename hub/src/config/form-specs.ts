// What each config file's form looks like (§触5.6). Labels and help are written for me: what the setting controls,
// its default, what turning it up or down does. Types, ranges and required-ness come from the zod schemas (form.ts
// enrich), and hub/test/config.test.ts fails if the two drift apart. Ported from core/src/config-form-specs.ts with the
// Y11 key changes. Public repo: examples here are made up.
import type { FormField, FormSpec, FieldOption } from "../../../protocol/api/config-form.ts";
import { DEFAULTS, MCP_ENGINES, MCP_GROUPS, PUSH_CATS } from "./schemas.ts";

type Extra = Partial<FormField>;
const text = (key: string, label: string, help: string, o: Extra = {}): FormField => ({ key, type: "text", label, help, ...o });
const num = (key: string, label: string, help: string, o: Extra = {}): FormField => ({ key, type: "number", label, help, ...o });
const bool = (key: string, label: string, help: string, o: Extra = {}): FormField => ({ key, type: "bool", label, help, ...o });
const group = (key: string, label: string, help: string, fields: FormField[], o: Extra = {}): FormField => ({ key, type: "group", label, help, fields, ...o });

const ACT_RANK = ["disabled", "digest", "when_mentioned", "always"];
const ACTIVATION: FieldOption[] = [
  { value: "always", label: "全部", help: "每条消息都送去分拣，要紧的会提醒你或起草回复。" },
  { value: "when_mentioned", label: "只看 @我", help: "只处理 @你 的消息，其余不送模型。" },
  { value: "digest", label: "摘要", help: "不逐条处理，只进定时摘要。" },
  { value: "disabled", label: "关闭", help: "完全不碰，连消息都不拉。" },
];
const PUSH_LABELS: Record<string, string> = {
  ask: "等你回、要你拍板", approval: "审批卡", owner_followup: "你定了时间的 follow-up", agent_followup: "它自己定的 follow-up",
  alert_security: "安全告警", alert_ops: "运维告警", notice: "通知", task_end: "任务完成、失败", morning: "早报", tidy: "整理卡",
  fyi: "知道就好的提醒", suggestion: "建议", reflect: "复盘、前瞻开场", task: "你发起的任务卡住", due_ask: "夜里就到期的",
};

const WEEKDAYS: FieldOption[] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"].map((label, value) => ({ value, label }));
const JOB_KINDS: FieldOption[] = [
  { value: "morning", label: "早报", help: "代码汇总今天的事实，主 agent 写好发给你。" },
  { value: "event", label: "定时提醒", help: "到点把你写的一段话交给主 agent，由它跟你说。" },
  { value: "dream", label: "夜间整理", help: "整理记忆：合并、修订 agent-home 里的页面，每处改动都有 git 记录。" },
  { value: "dream_diff", label: "整理结果通知", help: "把昨晚整理改了什么发到管理通知。" },
  { value: "matter_review", label: "每日整理事项", help: "看一遍手上的事，发一张建议卡片。你点之前什么都不会变。" },
  { value: "review_day", label: "日复盘", help: "到点开始当天的复盘对话。" },
  { value: "review_week", label: "周复盘", help: "复盘这一周，并看下周。" },
  { value: "review_month", label: "月复盘", help: "复盘这个月，并看下个月。" },
  { value: "health_card", label: "健康周报", help: "把运行指标发到管理通知。" },
  { value: "improve", label: "自我改进", help: "攒够信号后提改进提案，要你批准才生效。" },
  { value: "improve_review", label: "改进回看", help: "回看已生效的提案有没有变好。" },
  { value: "backup", label: "备份", help: "加密快照，存本机并推给配置的节点。" },
  { value: "lens_day", label: "今日一卦", help: "六爻看今天，记进解读账本，并进早报。不需要生辰。" },
  { value: "lens_week", label: "下周一卦", help: "六爻看下一周，记进解读账本，并进周日的复盘和前瞻。不需要生辰。" },
  { value: "lens_month", label: "月度看法", help: "六爻看这个月；填了生辰再加紫微流月。记进解读账本，并进月复盘。" },
];
const D = DEFAULTS.dream;

const jobs: FormField = {
  key: ".", type: "map", label: "定时任务", removable: true, titleFrom: "do", rowMeta: "job", inline: ["enabled", "every", "weekday", "day", "at"],
  keyField: { label: "任务名", help: "只用来识别这个任务，小写字母开头。", placeholder: "weekly_note", patternHint: "小写字母开头，只用小写字母、数字和下划线" },
  add: {
    label: "添加定时任务", suggestKey: ["do"], defaults: { every: "day", at: "09:00", do: "event" },
    steps: [
      { title: "做什么", fields: ["do"] },
      { title: "写清楚", help: "定时提醒要写到点说什么；任务名只用来识别。", fields: ["$key", "text"] },
      { title: "什么时候", fields: ["every", "weekday", "day", "at", "check"] },
    ],
  },
  fields: [
    bool("enabled", "启用", "关掉后不再触发，设置都留着，随时能打开。默认开。", { default: true }),
    { key: "do", type: "select", label: "做什么", help: "这个任务到点执行的动作，建好后不能改。", options: JOB_KINDS, open: true, required: true, createOnly: true },
    { key: "every", type: "select", label: "频率", help: "每天、每周某天或每月某天。", required: true, default: "day" },
    { key: "weekday", type: "select", label: "周几", help: "每周的哪一天。", default: 0, options: WEEKDAYS, showIf: { key: "every", in: ["week"] } },
    num("day", "几号", "每月的哪一天。这个月没有这一天（比如 31 号）就跳过。", { default: 1, unit: "号", showIf: { key: "every", in: ["month"] } }),
    { key: "at", type: "time", label: "时间", help: "按你的时区。主当时不在线错过的记一笔，不补跑。", required: true },
    text("text", "到点说什么", "交给主 agent 的内容，写成对它说的话。", { showIf: { key: "do", in: ["event"] }, placeholder: "提醒我看一下这周的账单" }),
    text("check", "先跑的检查", "到点先在本机节点跑这条命令：退出 0 且没有输出就当没事，不叫模型；有输出就带进这次运行。脚本出错照常跑，并记一条运维告警。不填就每次都跑。", {
      advanced: true, placeholder: "scripts/has-new-bills.sh" }),
    bool("quota", "占主动消息额度", "开着时算进每日主动消息上限，超了就压到第二天早报。关掉后这条提醒不受上限约束。默认开。", {
      default: true, advanced: true, showIf: { key: "do", in: ["event"] }, widen: { when: "off", note: "这条提醒不再受每日主动消息上限约束，当天额度用完也会发。" } }),
    text("lane", "发到哪条会话", "内部的会话标识，默认是主对话。这里只显示，要改去「高级 › 查看原文」。", { readonly: true, advanced: true, placeholder: "主对话" }),
    num("retry_hours", "上游出错重试多久", "遇到限流、5xx、断网时，从原定时间起重试这么久，但不会拖进下一轮。调大更不容易漏，调小更早放弃。默认 2。", { default: 2, unit: "小时", advanced: true }),
    num("max_delete", "一晚最多删多少", "夜间整理一晚最多删掉多少比例的行，超了这次不提交、告诉你。默认 0.2。调大整理得更狠。", {
      default: D.max_delete, advanced: true, showIf: { key: "do", in: ["dream"] }, widen: { when: "up", note: "夜间整理一晚可以删掉更多。" } }),
    num("max_add", "一晚最多净增几行", "夜间整理一晚最多净增多少行。默认 6。", {
      default: D.max_add, unit: "行", advanced: true, showIf: { key: "do", in: ["dream"] }, widen: { when: "up", note: "夜间整理一晚可以加更多。" } }),
    num("archive_days", ".archive/ 留多久", "整理挪走的页面在 .archive/ 里留这么多天再清。默认 90。", {
      default: D.archive_days, unit: "天", advanced: true, showIf: { key: "do", in: ["dream"] }, widen: { when: "down", note: "整理挪走的页面会更早清掉。" } }),
    num("limit", "每天最多几条建议", "卡片上放几条。调大一次看得多，调小负担轻。默认 5。", { extra: true, default: 5, min: 1, integer: true, unit: "条", showIf: { key: "do", in: ["matter_review"] } }),
    num("first_limit", "第一张卡片几条", "第一次整理积压多，可以多放一些。默认 12。", { extra: true, default: 12, min: 1, integer: true, unit: "条", showIf: { key: "do", in: ["matter_review"] } }),
    num("stale_days", "多久没动静算搁置", "一件事这么多天没新进展，就建议你看看要不要收。调小提醒更勤。默认 30。", { extra: true, default: 30, min: 1, integer: true, unit: "天", showIf: { key: "do", in: ["matter_review"] } }),
    num("ask_days", "导入的待回复看多久", "导入进来的「要你回」，这么多天内的才提。默认 7。", { extra: true, default: 7, min: 1, integer: true, unit: "天", showIf: { key: "do", in: ["matter_review"] } }),
    { key: "tier", type: "select", label: "用哪档模型", help: "不选时平常用读取档，第一次用执行档。档位越高越贵。", extra: true, advanced: true, showIf: { key: "do", in: ["matter_review"] },
      options: [{ value: "light", label: "读取" }, { value: "work", label: "执行" }, { value: "chat", label: "总控" }, { value: "expert", label: "专家" }] },
    num("min_signals", "攒够几个信号才跑", "新信号少于这个数就不提案。默认 10。", { extra: true, default: 10, min: 1, integer: true, unit: "个", advanced: true, showIf: { key: "do", in: ["improve"] } }),
    num("max_days", "最多隔几天", "隔了这么多天，信号不够也跑一次。默认 28。", { extra: true, default: 28, min: 1, integer: true, unit: "天", advanced: true, showIf: { key: "do", in: ["improve"] } }),
  ],
};

const tier = (key: string, label: string, help: string, alert?: number): FormField => group(key, label, help, [
  { key: "endpoint", type: "select", label: "端点", help: "这一档的请求发到哪个端点。", optionsFrom: "endpoints" },
  text("model", "模型", "端点认识的模型名。保存后下一次调用起生效。", { placeholder: "provider/model-name" }),
  group("price", "价格", "只用来算花费和提醒，不影响调用。单位都是美元 / 百万 token。填了就要同时有输入和输出价。", [
    num("in", "输入", "", { unit: "$/M" }), num("out", "输出", "", { unit: "$/M" }),
    num("cache_read", "缓存读", "", { unit: "$/M" }), num("cache_write", "缓存写", "", { unit: "$/M" }),
  ]),
  num("context", "上下文窗口", "这个模型一次能读多少 token，决定对话什么时候压缩。默认 200000。填得比实际大会报错，填小会更早压缩。", { default: 200000, unit: "token", advanced: true }),
  num("max_tokens", "单次输出上限", "一次回复最多多少 token。默认 16000。", { default: 16000, unit: "token", advanced: true }),
  num("thinking_budget", "思考预算", "先想再答的模型不限着想，可能把整次输出都花在思考上、一个字答不出。填了，这一档的请求由代理打开思考并限在这么多 token，输出上限跟着加这么多。不填就原样转发。", { unit: "token", advanced: true }),
  num("daily_alert", "每天提醒线", `这一档一天调用到这么多次就提醒你，照样能用。${alert ? `默认 ${alert}。` : "不填就不提醒。"}`, {
    ...(alert ? { default: alert } : {}), unit: "次/天", usage: `calls_today_${key}`, advanced: true, widen: { when: "up", clearing: true, note: "这一档要用得更多才会提醒你。" } }),
  group("fallback", "备用模型", "这一档报「用量到上限」时，这一次请求改走它，别的错误不切。默认不配。它可能走另一个计费端点，花费照常记账。", [
    { key: "endpoint", type: "select", label: "端点", help: "不选就用这一档自己的端点。", optionsFrom: "endpoints" },
    text("model", "模型", "备用模型的名字。清空就是不用备用模型。"),
    group("price", "价格", "不填就按这一档的价格记账。", [num("in", "输入", "", { unit: "$/M" }), num("out", "输出", "", { unit: "$/M" })]),
  ], { extra: true, advanced: true }),
]);

const P = DEFAULTS.gate.push, M = DEFAULTS.measure;
const push = group("push", "什么时候推给你", "不急的消息先等一会儿、夜里先攒着，急的照发（§触1.1）。缩短等待、缩短夜间、夜里多放行一类、调高建议条数算放宽。", [
  num("quiet_minutes", "对话中先等", `你正在跟它说话时，不急的推送先等这么久。默认 ${P.quiet_minutes}。`, { default: P.quiet_minutes, unit: "分钟", widen: { when: "down", note: "推送会更早打断你。" } }),
  num("max_delay_minutes", "不急的最多推迟", `不急的消息从入队起最多推迟这么久。默认 ${P.max_delay_minutes}。`, { default: P.max_delay_minutes, unit: "分钟", widen: { when: "down", note: "不急的消息会更早推给你。" } }),
  group("night", "夜间", "夜里不急的攒进早报，只放行下面选的几类。", [
    { key: "from", type: "time", label: "从", help: `默认 ${P.night.from}。`, default: P.night.from },
    { key: "to", type: "time", label: "到", help: `默认 ${P.night.to}。`, default: P.night.to },
    num("awake_minutes", "夜里醒着", `夜里你在客户端有操作，这么久内当你醒着。默认 ${P.night.awake_minutes}。`, { default: P.night.awake_minutes, unit: "分钟", advanced: true }),
  ]),
  { key: "night_allow", type: "multiselect", label: "夜里照发的", help: "这几类夜里也推。默认：你定了时间的 follow-up、你发起的任务卡住、夜里就到期的、安全告警。",
    default: P.night_allow, options: PUSH_CATS.map((c) => ({ value: c, label: PUSH_LABELS[c] ?? c })), widen: { when: "add", note: "夜里会多推这一类。" } },
  group("presence", "在场", "你在客户端前台、最近有操作时，就不推飞书和手机，只在客户端计数。", [
    bool("enabled", "看在场", "默认开。", { default: P.presence.enabled }),
    num("away_seconds", "多久没操作算走开", `默认 ${P.presence.away_seconds}。`, { default: P.presence.away_seconds, unit: "秒", advanced: true }),
  ]),
  { key: "snooze_tonight", type: "time", label: "暂缓到今晚", help: `卡片选「今晚」时几点再推。默认 ${P.snooze_tonight}。`, default: P.snooze_tonight },
  group("suggestions", "建议", "它主动给的建议。", [
    num("agent_daily", "每天最多几条", `默认 ${P.suggestions.agent_daily}。`, { default: P.suggestions.agent_daily, unit: "条", widen: { when: "up", note: "它每天可以给更多建议。" } }),
    num("expire_days", "几天后过期", `没处理的建议过这么多天收起。默认 ${P.suggestions.expire_days}。`, { default: P.suggestions.expire_days, unit: "天" }),
  ]),
]);

const outlets = (key: string, label: string, help: string, d: string[]): FormField => ({
  key, type: "tags", label, help: `${help}默认：${d.join("、")}。`, default: d, placeholder: "client 或 渠道:目标，按回车",
  patternHint: "写 client，或 渠道[:目标]，比如 feishu:dm", widen: { when: "add", note: "这组通知也会发到新加的地方。" },
});

export const FORM_SPECS: Record<string, FormSpec> = {
  "jobs.yaml": {
    file: "jobs.yaml", title: "定时任务", summary: "早报、夜间整理这些按时间自动跑的事。改完下一轮生效。",
    sections: [{ title: "任务", help: "暂时不想要就关开关，不用删。时间都按你的时区。", fields: [jobs] }],
  },

  "gate.yaml": {
    file: "gate.yaml", title: "闸门与推送", summary: "它能多主动、什么时候推给你、审批多久失效。没填的项用默认值。",
    sections: [
      { title: "主动找你", fields: [
        num("proactive_daily_cap", "每天主动消息上限", "到点提醒、任务完成通知这类不是回应你的消息，一天最多发几条，超出的进第二天早报。任务来问你、早报本身不算。默认 6。调大打扰更多，调小更安静。", {
          default: 6, unit: "条/天", usage: "proactive_today", widen: { when: "up", note: "它每天可以主动找你更多次。" } }),
        group("attention", "提醒前等多久", "有些消息你自己会看会回。等一会儿，你已经回应了就不再提醒。审批不受影响，草稿照样要你点发送。", [
          num("wait_minutes", "普通提醒等待", "要提醒或要起草的消息，等这么久你还没回应才动。默认 30，0 是不等。调小提醒来得快但更打扰，调大更安静但可能晚知道。", {
            default: 30, unit: "分钟", widen: { when: "down", note: "提醒会来得更早、更多。" } }),
          num("escalate_wait_minutes", "紧急消息等待", "紧急消息等多久才到你那里。默认 0，也就是立刻。", { default: 0, unit: "分钟", widen: { when: "down", note: "紧急消息会更快打断你。" } }),
          { key: "places", type: "kv", label: "单独设置的地方", help: "给某个群、信息源或别人的私聊单独定等待分钟数，比上面的优先。设短了算放宽。", valueType: "number", unit: "分钟",
            keyField: { label: "地方", optionsFrom: "places" } },
        ]),
        push,
      ] },
      { title: "审批", fields: [
        num("approval_ttl_hours", "审批多久失效", "卡片等你这么久没点就作废。默认 12。调大旧草稿还能批，但内容可能已经过时。", { default: 12, unit: "小时", widen: { when: "up", note: "更旧的草稿还能被批准发出，内容可能已经过时。" } }),
        num("send_by_hours", "批准后多久内要发出", "批准了但这么久还没发出去（比如渠道断了），就不再发。默认 2。", { default: 2, unit: "小时" }),
        text("hold_text", "等我过目时先回对方的话", "别人会话里的回复要先给你过目时，对方先收到这一句。固定文字，不由模型写。", { placeholder: DEFAULTS.gate.hold_text }),
        text("hold_timeout_text", "过目超时后回对方的话", "那张卡到期你没点，对方收到这一句。固定文字，不由模型写。", { placeholder: DEFAULTS.gate.hold_timeout_text }),
      ] },
      { title: "花费", fields: [
        num("improve_alert_usd", "自我改进提醒线", "一次自我改进（提案加回放）花到这个数就提醒你，照样跑完。默认 $3。", { default: 3, unit: "美元/次", widen: { when: "up", note: "自我改进要花得更多才会提醒你。" } }),
      ] },
      { title: "敏感词", fields: [
        { key: "sensitive_words", type: "tags", label: "敏感词", help: "群名含这些词的群默认完全不读，邮件也会避开。默认是下面这些词。去掉一个，相应的群可能开始送去模型。",
          default: DEFAULTS.gate.sensitive_words, placeholder: "输入后按回车", widen: { when: "remove", note: "群名含这个词的群不再自动关闭，消息可能开始送去模型。" } },
      ] },
    ],
  },

  "groups.yaml": {
    file: "groups.yaml", title: "群观察", summary: "它怎么看你所在的群。没单独设置的群走默认档。",
    sections: [
      { title: "默认档位", fields: [
        { key: "default", type: "segment", label: "没单独设置的群", help: "默认「全部」。群名含敏感词的群仍然关闭，外部群和免打扰群仍然只出摘要，不受这里影响。档位越往左，读得越多、送模型的消息越多。",
          options: ACTIVATION, default: "always", widen: { when: "up", rank: ACT_RANK, note: "所有没单独设置的群都会多读，更多消息送去模型。" } },
        bool("reviewed", "首次过目已完成", "第一次开始读群前，确认卡片会设置它。这里只显示。", { readonly: true }),
      ] },
      { title: "每个群", help: "按最近 7 天的消息数排序。选「默认」就回到上面的档位。", fields: [{
        key: "groups", type: "map", label: "群", keysFrom: "chats", inline: ["activation"], dropWhenOnly: ["name"], fillName: true,
        keyField: { label: "群", patternHint: "群 ID 要以 oc_ 开头" },
        fields: [
          { key: "activation", type: "segment", label: "观察方式", help: "这个群的档位。", options: ACTIVATION, widen: { when: "up", rank: ACT_RANK, note: "这个群会多读，更多消息送去模型。" } },
          text("name", "群名", "保存时自动记下，方便看文件时认群。", { readonly: true }),
          text("reply", "回复方式", "这里只显示，要改去「高级 › 查看原文」。", { readonly: true, advanced: true }),
        ],
      }] },
    ],
  },

  "sources.yaml": {
    file: "sources.yaml", title: "信息源", summary: "群消息之外，它还从哪里看事。读到的内容只进分拣、记成事件，不能发任何东西。",
    sections: [
      { title: "飞书观察", fields: [group("feishu", "飞书", "", [
        bool("dm", "读别人发给我的私聊", "打开后，别人发给你的单聊会送去模型分拣；需要回复时可自动起草发送审批卡（须你点发送才发出）。你和它自己的私聊不算。默认关。", { default: false, widen: { when: "on", note: "别人发给你的私聊内容会开始送去模型。" } }),
        group("draft", "自动起草回复", "消息在等待窗内仍未回复时，自动起草回复并发出发送审批卡；所有草稿均须你本人点「发送」才会发出，绝不自动直发。", [
          bool("group", "群聊自动起草", "观察群里有人等你回时，自动起草回复审批卡。默认开。", { default: DEFAULTS.sources.feishu.draft.group }),
          bool("dm", "私聊自动起草", "已开启读私聊时，别人私聊等你回也会自动起草回复审批卡。默认开。", { default: DEFAULTS.sources.feishu.draft.dm }),
        ]),
        group("reaction_ack", "表情回应自动关闭", "你对飞书待回消息点确认类表情后，自动把对应事件标为已处理并作废待发草稿；只认你本人点的表情，他人点不关闭。", [
          bool("enabled", "启用表情自动关闭", "关掉后不再按表情回应自动关闭待回事件，只认文字回复和手动操作。默认开。", { default: DEFAULTS.sources.feishu.reaction_ack.enabled }),
          { key: "emojis", type: "tags", label: "确认类表情", help: `飞书表情类型名（不区分大小写），点中列表里的任意一个就视为已确认回应。默认：${DEFAULTS.sources.feishu.reaction_ack.emojis.join("、")}。`, default: DEFAULTS.sources.feishu.reaction_ack.emojis, placeholder: "输入表情名后按回车，如 OK、Get、LGTM" },
          { key: "levels", type: "multiselect", label: "自动关闭的级别", help: "只自动关闭选中的事件级别。「要你拍板」通常需要实质决定，默认不自动关，需要时可勾选加入。", default: DEFAULTS.sources.feishu.reaction_ack.levels, options: [
            { value: "reply", label: "要你回" },
            { value: "decide", label: "要你拍板" },
          ] },
        ]),
      ])] },
      { title: "其他来源", help: "暂时不想读就关开关。新来源第一次只记下起点，不回溯旧内容。", fields: [{
        key: "sources", type: "list", label: "信息源", identity: "id", removable: true, titleFrom: "kind", rowMeta: "source", inline: ["enabled"],
        add: {
          label: "添加信息源", suggestKey: ["repo", "run", "url", "kind"], defaults: { kind: "git", every: "30m", domain: "work" },
          steps: [
            { title: "哪一类", fields: ["kind"] },
            { title: "从哪里读", help: "只有你选的内容会被读取。", fields: ["repo", "url", "run", "env", "args"] },
            { title: "怎么读", fields: ["id", "every", "domain"] },
          ],
        },
        fields: [
          bool("enabled", "启用", "关掉就暂停读取，设置和进度都留着。默认开。", { default: true, widen: { when: "on", note: "这个来源会重新开始读取。" } }),
          text("id", "名字", "用来识别这个来源，建好后不能改。", { required: true, createOnly: true, placeholder: "release-notes", patternHint: "小写字母开头，可用字母、数字、_ 和 -，2～32 个字符" }),
          { key: "kind", type: "select", label: "类型", help: "建好后不能改，想换就新建一个。", required: true, createOnly: true, options: [
            { value: "git", label: "代码仓库", help: "仓库任何分支的新提交。" },
            { value: "fetch", label: "网页", help: "一个网页新出现的文字。" },
            { value: "feishu-mail", label: "飞书邮箱", help: "你的收件箱和已发送，只读。邮件正文会送去模型分拣。" },
            { value: "command", label: "插件", help: "运行已经装好的插件。插件只能由你在机器上安装。" },
          ] },
          { key: "every", type: "duration", label: "多久看一次", help: "默认 30 分钟。调短更及时，模型花费也更高。", default: "30m" },
          { key: "domain", type: "select", label: "归到", help: "记成工作的事还是私人的事。默认工作。", default: "work", options: [{ value: "work", label: "工作" }, { value: "personal", label: "私人" }] },
          { key: "repo", type: "picker", label: "仓库", help: "从「代码仓库」配置里选。", optionsFrom: "repos", showIf: { key: "kind", in: ["git"] } },
          text("url", "网址", "http 或 https 开头。地址里别带密钥。", { placeholder: "https://example.com/changelog", patternHint: "要以 http:// 或 https:// 开头", showIf: { key: "kind", in: ["fetch"] } }),
          { key: "run", type: "picker", label: "插件", help: "插件目录里已经装好的插件。", optionsFrom: "plugins", patternHint: "插件目录名：小写字母、数字、_ 和 -", showIf: { key: "kind", in: ["command"] } },
          { key: "env", type: "multiselect", label: "给它的密钥", help: "插件只拿到这里勾选的密钥。模型端点和渠道的密钥不能给插件，所以不在列表里。", optionsFrom: "plugin_secrets", showIf: { key: "kind", in: ["command"] }, widen: { when: "add", note: "这个插件能读到新勾选的密钥。" } },
          { key: "args", type: "kv", label: "插件参数", help: "原样传给插件，具体填什么看插件说明。", valueType: "text", showIf: { key: "kind", in: ["command"] }, keyField: { label: "参数名" } },
        ],
      }] },
      { title: "不读的", help: "这里列的群、人、邮箱，不管别处怎么设都不读（Y5）。加进来是收紧；去掉一项算放宽。", fields: [group("exclude", "排除名单", "", [
        { key: "chats", type: "tags", label: "群", help: "群 ID。", optionsFrom: "chats", placeholder: "oc_ 开头的群 ID", widen: { when: "remove", note: "这个群又会被读到。" } },
        { key: "persons", type: "tags", label: "人", help: "人的 ID。和他们的私聊、他们在群里的话都不读。", optionsFrom: "persons", widen: { when: "remove", note: "这个人的消息又会被读到。" } },
        { key: "mails", type: "tags", label: "邮箱", help: "发件人地址或 @域名。", placeholder: "@example.com", widen: { when: "remove", note: "这个邮箱来的邮件又会被读到。" } },
      ])] },
    ],
  },

  "people.yaml": {
    file: "people.yaml", title: "人", summary: "它认识的人。认人只看 ID，名字只用于显示。",
    sections: [
      { title: "你自己", fields: [group("owner", "你", "", [
        text("name", "名字", "它怎么称呼你。"),
        group("ids", "身份", "你的 ID 决定谁能指挥它，这里不能改。确实要换，去「高级 › 查看原文」。", [
          text("feishu", "飞书 ID", "", { readonly: true }), text("wechat", "微信 ID", "", { readonly: true }),
        ]),
      ])] },
      { title: "其他人", help: "这里的信息决定它怎么对待这个人。只是见过的人不用加，他们在「生活 › 人」里。", fields: [{
        key: ".", type: "map", label: "人", extra: true, excludeKeys: ["owner"], removable: true,
        keyField: { label: "标识", help: "只用来识别，建好后不变。", placeholder: "lao-wang", pattern: "^[a-z0-9][a-z0-9_-]*$", patternHint: "小写字母或数字开头，可用字母、数字、_ 和 -" },
        add: { label: "添加一个人", suggestKey: [], steps: [{ title: "是谁", help: "最好从见过的人里选，ID 不会填错。", fields: ["$key", "name", "ids"] }, { title: "什么关系", fields: ["relation", "importance", "wechat_remark"] }] },
        fields: [
          text("name", "名字", "显示用的名字。"),
          group("ids", "身份", "它靠这些 ID 认人。", [
            { key: "feishu", type: "picker", label: "飞书", help: "从见过的人里选，也可以直接填 ou_ 开头的 ID。", optionsFrom: "persons", open: true, pattern: "^ou_", patternHint: "飞书 ID 以 ou_ 开头" },
            text("wechat", "微信", "这个人的微信 ID。"),
          ]),
          text("relation", "关系", "你们是什么关系，写给它看的。", { suggest: ["家人", "伴侣", "朋友", "同事", "上级", "下属", "客户", "合作方"] }),
          { key: "importance", type: "select", label: "重要程度", help: "选「重要」后，发给这个人的内容会先过专家把关，意见显示在审批卡片上。不选就是普通。", options: [{ value: "high", label: "重要" }] },
          text("wechat_remark", "微信备注", "你在微信里给 TA 的唯一备注，发消息时用来找人和核对。", { advanced: true }),
        ],
      }] },
    ],
  },

  "channels.yaml": {
    file: "channels.yaml", title: "渠道与出口", summary: "通知发到哪些地方；飞书用哪个群做管理、哪个群做工作台。",
    sections: [
      { title: "出口组", help: "代码只说「发给管理通知」或「发给主对话」，发到哪些地方在这里定。客户端总在里面。", fields: [group("outlets", "出口组", "", [
        outlets("main", "主对话", "主动找你的消息发到这些地方。", DEFAULTS.channels.outlets.main),
        outlets("admin", "管理通知", "配置改动、告警、上线通知发到这些地方。", DEFAULTS.channels.outlets.admin),
      ])] },
      { title: "飞书", help: "只能从它已知的群里选。列表里没有的话，先把机器人拉进群，等下一次同步。", fields: [group("feishu", "飞书", "", [
        { key: "admin_chat", type: "picker", label: "管理群", help: "审批卡片、配置改动、巡检告警都发到这里。换群后这些都跟着走，选错会收不到审批。", optionsFrom: "chats", widen: { when: "change", note: "审批卡片和所有管理通知都会发到新群，群里的人都能看到。" } },
        { key: "workbench_chat", type: "picker", label: "工作台", help: "你在这个话题群里开的话题，每个都是一条独立的工作会话。", optionsFrom: "chats", widen: { when: "change", note: "工作会话的内容会发到新群，群里的人都能看到。" } },
        bool("workbench_private", "工作台只有我", "工作台群里只有你和机器人时打开：你在工作台话题里亲手发的那一轮，跟私聊一样能看整份 self/、用全部知识库、记笔记、切省心。群里有别人时别开。默认关。", { default: false, advanced: true, widen: { when: "on", note: "工作台话题会像私聊一样看到你的个人内容；群里的人也能看到回复。" } }),
        bool("app_links", "卡上带「在 App 里打开」", "等你回、审批这类紧急卡片上多一个按钮，点了在手机或电脑上的 UnTread 里打开同一张卡。链接里只有卡的类型和编号，没有内容。手机要先能连上主（第二中继）才有用。默认关。", { default: false, advanced: true }),
        { key: "mode", type: "segment", label: "收发", help: "live 是真的收发；shadow 不连长连接、不收卡片回调、发出去的只记日志，测试用。默认 live。", default: "live",
          options: [{ value: "live", label: "真的收发" }, { value: "shadow", label: "只记日志" }], advanced: true, widen: { when: "change", note: "飞书的收发方式变了；从 shadow 改成 live 会开始真的发消息。" } },
      ])] },
    ],
  },

  "repos.yaml": {
    file: "repos.yaml", title: "代码仓库", summary: "任务能拿到哪些仓库的副本，批准后推送到哪里。",
    sections: [{ title: "仓库", help: "加在这里后，任务就能拿到副本。推送仍然要你在卡片上批准，而且只推到 ut/ 或 sbot/ 开头的分支。", fields: [{
      key: ".", type: "map", label: "仓库", removable: true,
      keyField: { label: "名字", help: "任务和信息源用这个名字指代仓库。", placeholder: "my-project", pattern: "^[A-Za-z0-9][A-Za-z0-9._-]*$", patternHint: "字母或数字开头，可用字母、数字、. _ -" },
      add: { label: "添加仓库", suggestKey: [], steps: [{ title: "哪个仓库", fields: ["$key", "url", "branch"] }] },
      fields: [
        text("url", "地址", "git 能访问的地址。地址里别带密码或 token。", { placeholder: "git@github.com:team/project.git", widen: { when: "change", note: "批准的推送会发到这个地址，任务也会拿到这里的代码。" } }),
        text("branch", "主分支", "任务从这个分支开始。默认 main。", { placeholder: "main" }),
      ],
    }] }],
  },

  "console.yaml": {
    file: "console.yaml", title: "外部入口", summary: "这几个开关都会向外打开一点东西，默认全关，打开算放宽。",
    sections: [
      { title: "中继", fields: [group("relay", "中继", "配对过的设备经中继从外网连进来，内容端到端加密，中继看不到。", [
        bool("enabled", "用中继", "默认关。", { default: false, widen: { when: "on", note: "配对过的设备可以从外网连进来。" } }),
        text("url", "地址", "wss:// 加主机名和路径，以 /v1/hub 结尾。", { placeholder: "wss://relay.example.com/v1/hub", widen: { when: "change", note: "设备改从这个中继连进来。" } }),
        group("remote", "远端中继（给手机）", "主同时再连一个公网上的中继（比如 VPS 上的），上面那个留给本机桌面。给手机出的配对码带这个地址。令牌在 secrets.env 的 RELAY_REMOTE_TOKEN，只能在这台机器上改。改了下次启动生效。", [
          bool("enabled", "用远端中继", "默认关。关着时主不往这个地址发起任何连接。", { default: false, widen: { when: "on", note: "手机等配对过的设备可以经这个公网中继连进来。" } }),
          text("url", "地址", "wss:// 加主机名和路径，以 /v1/hub 结尾。", { placeholder: "wss://relay.example.com/v1/hub", widen: { when: "change", note: "手机改从这个中继连进来。" } }),
        ]),
      ])] },
      { title: "其他", fields: [
        bool("mcp_local", "本机 MCP 入口", "只让这台机器上的节点（本机的 Antigravity、Claude Code、Codex 经 ut-node mcp）直接调它的工具，按定时任务那一列给权限（看不到 self/，对外发照样走审批卡）。别的机器不受影响。默认关。", { default: false, widen: { when: "on", note: "本机的其他 agent 可以经 MCP 调它的工具。" } }),
        bool("mcp_open", "MCP 入口（所有节点）", "让所有配对过的节点上的 agent 都能经 MCP 直接调它。默认关；只想给本机用就开上面那个。", { default: false, widen: { when: "on", note: "别的 agent 可以经 MCP 调它。" } }),
        group("fcm", "FCM 推送", "手机通知经 Google 的推送服务发。关着时推送走飞书。", [
          bool("enabled", "用 FCM", "默认关。", { default: false, widen: { when: "on", note: "通知会经 Google 的推送服务发到手机。" } }),
        ]),
      ] },
    ],
  },

  "backup.yaml": {
    file: "backup.yaml", title: "备份", summary: "每晚加密备份一次，存本机并推给选的节点。只有持有私钥的人能解开。",
    sections: [{ title: "备份", fields: [
      text("recipient", "加密用的公钥", "age 公钥，age1 开头。私钥留在你手上，主上没有，所以主自己也解不开备份。不填就不备份，每晚提醒一次。", {
        placeholder: "age1…", patternHint: "age 公钥：age1 开头", widen: { when: "change", note: "持有新私钥的人能解开全部备份，含密钥。" } }),
      { key: "to_nodes", type: "tags", label: "推给哪些节点", help: "加密后的备份推到这些节点上存。", optionsFrom: "nodes", widen: { when: "add", note: "加密备份也会存到这个节点。" } },
    ] }],
  },

  "self.yaml": {
    file: "self.yaml", title: "分寸", summary: "节奏和分寸的默认值（§寸8）。只有你改。出生信息和镜头在各自的页面。",
    sections: [
      { title: "节奏", fields: [
        { key: "month", type: "segment", label: "按什么分月", help: "月复盘、月度看法按公历月还是节气月。默认公历。", default: "gregorian",
          options: [{ value: "gregorian", label: "公历" }, { value: "solar_term", label: "节气" }] },
      ] },
      { title: "默认值", fields: [group("measure", "分寸", "", [
        num("fade_days", "多久算淡了", `一项这么多天没再提起就算淡了（§寸4）。默认 ${M.fade_days}。`, { default: M.fade_days, unit: "天" }),
        num("see_off_after", "几次后送一程", `默认 ${M.see_off_after}（§寸3）。`, { default: M.see_off_after, unit: "次" }),
        num("restore_after", "几次后恢复", `默认 ${M.restore_after}。`, { default: M.restore_after, unit: "次" }),
        group("settle", "沉降", "这么久没动静就沉下去（§寸4）。", [
          num("matter_quiet_days", "事", `默认 ${M.settle.matter_quiet_days}。`, { default: M.settle.matter_quiet_days, unit: "天" }),
          num("topic_days", "话题", `默认 ${M.settle.topic_days}。`, { default: M.settle.topic_days, unit: "天" }),
          num("followup_days", "follow-up", `默认 ${M.settle.followup_days}。`, { default: M.settle.followup_days, unit: "天" }),
          num("ledger_days", "账本", `默认 ${M.settle.ledger_days}。`, { default: M.settle.ledger_days, unit: "天" }),
        ], { advanced: true }),
        num("ease_flip", "切省心时翻几条", `默认 ${M.ease_flip}（§寸6）。`, { default: M.ease_flip, unit: "条", advanced: true }),
        num("infer_min_convs", "推断至少来自几场对话", `默认 ${M.infer_min_convs}（§改1）。`, { default: M.infer_min_convs, unit: "场", advanced: true }),
        num("dismiss_window", "比对多少条不要了的", `出建议前跟最近这么多条你说不要的比一遍。默认 ${M.dismiss_window}。`, { default: M.dismiss_window, unit: "条", advanced: true }),
        num("breaker", "同一错误几次就停", `同一个错误连续这么多次，停下这个循环问你（Y8）。默认 ${M.breaker}。`, { default: M.breaker, unit: "次", advanced: true }),
        num("stuck_minutes", "多久没动静算卡住", `任务这么久没输出就进「需要你处理」。默认 ${M.stuck_minutes}。`, { default: M.stuck_minutes, unit: "分钟", advanced: true }),
        num("tidy_wait_minutes", "整理卡等早报多久", `早报过这么久还没出，整理卡自己发。默认 ${M.tidy_wait_minutes}。`, { default: M.tidy_wait_minutes, unit: "分钟", advanced: true }),
      ])] },
    ],
  },

  "models.yaml": {
    file: "models.yaml", title: "模型与 Harness", summary: "主 Agent 运行引擎（内置 Pi 或 Antigravity 订阅）与各档模型配置。改动下一次调用起生效。",
    sections: [
      { title: "主 Agent Harness", help: "选择主对话与分拣的运行引擎：内置 Pi 走自定义 API Key，Antigravity (agy acp) 直接复用本机官方登录与订阅额度。", fields: [group("harness", "运行引擎", "", [
        { key: "kind", type: "select", label: "主引擎", help: "默认内置 Pi；切到 Antigravity (agy acp) 即可免 API Key 复用本机官方订阅。", default: DEFAULTS.models.harness.kind,
          options: [
            { value: "pi", label: "内置 Pi（API Key）" },
            { value: "agy-acp", label: "Antigravity（agy acp 订阅）" },
          ], widen: { when: "change", note: "主 Agent 运行引擎将切换。" } },
        text("model", "主对话模型", "Antigravity 模式下默认使用的模型（如 gemini-4-neon、gemini-4-carbon、gemini-4-hydrogen、claude-sonnet-5-5）。", { default: DEFAULTS.models.harness.model, placeholder: "gemini-4-neon" }),
        { key: "thought_level", type: "select", label: "默认思考深度", help: "Antigravity 会话默认思考强度。", default: DEFAULTS.models.harness.thought_level,
          options: [
            { value: "low", label: "低 (low)" },
            { value: "medium", label: "中 (medium)" },
            { value: "high", label: "高 (high)" },
            { value: "xhigh", label: "极高 (xhigh)" },
          ] },
        bool("triage_via_harness", "高频分拣也走 agy 订阅", "开启后，飞书消息分拣、承诺检测与轻量账本调用改由 agy 暖进程执行（默认用 Hydrogen 模型），不消耗额外 API 费用。", { default: DEFAULTS.models.harness.triage_via_harness }),
        text("triage_model", "分拣模型", "高频分拣与轻量任务使用的 agy 模型名，推荐 gemini-4-hydrogen-low。", { default: DEFAULTS.models.harness.triage_model, placeholder: "gemini-4-hydrogen-low" }),
        group("tier_models", "各档映射模型", "可选：为 chat/work/light/expert/bulk 单独指定 agy 模型名。", [
          text("chat", "主对话 (chat)", "", { placeholder: "gemini-4-neon" }),
          text("work", "干活 (work)", "", { placeholder: "gemini-4-carbon" }),
          text("light", "轻量 (light)", "", { placeholder: "gemini-4-hydrogen" }),
          text("expert", "专家 (expert)", "", { placeholder: "gemini-4-neon" }),
          text("bulk", "批量导入 (bulk)", "", { placeholder: "gemini-4-hydrogen" }),
        ], { advanced: true }),
        { key: "permission_mode", type: "segment", label: "原生工具权限", help: "只管用户亲手发的那一轮；他人会话、定时任务和系统事件始终最严。放手干活（默认）：任意目录读写、常规命令、本机已装 skills/MCP 与 CLI 直接执行，仅命中下方显式配置的审批规则时才弹看一眼卡。受控审批：越出工作区写入、危险命令、外部写入 MCP 弹审批卡。严格只读：仅放行只读原生工具和知识库。四条硬底线三种模式均生效。", default: DEFAULTS.models.harness.permission_mode,
          options: [{ value: "bold", label: "放手干活" }, { value: "controlled", label: "受控审批" }, { value: "strict", label: "严格只读" }], widen: { when: "up", rank: ["strict", "controlled", "bold"], note: "放宽原生工具权限后，用户亲手发的那一轮里 agy 会直接执行更多本机操作。" } },
        { key: "review_patterns", type: "tags", label: "需要审批的动作", help: "默认空。在「放手干活」或「受控审批」模式下，只有你想对特定高危动作（如 rm -rf、git push、某 MCP 工具名或正则）弹出看一眼审批卡时才填；留空则不做额外拦截。", default: DEFAULTS.models.harness.review_patterns, placeholder: "输入关键词或正则后按回车", advanced: true, widen: { when: "remove", note: "去掉后会减少需要看一眼审批的动作。" } },
        bool("sandbox", "启用 agy 终端沙箱", "默认关闭（不再把 agy acp 锁死在无网的隔离目录）。有强隔离需求时可手动开启，给 agy acp 加上 --sandbox。", { default: DEFAULTS.models.harness.sandbox, advanced: true, widen: { when: "off", note: "关闭后 agy 不再启用终端沙箱限制。" } }),
        bool("include_default_customizations", "加载本机 agy 定制", "默认开启：加载 ~/.gemini、~/.agents 里已装的 skills、插件和 MCP。仅在用户亲手发的一轮可用，密钥与对外发送红线照旧生效。", { default: DEFAULTS.models.harness.include_default_customizations, advanced: true, widen: { when: "on", note: "开启后会加载本机全局 agy 插件、规则与 MCP。" } }),
        text("binary", "agy 可执行路径", "默认 agy，可填绝对路径。", { default: DEFAULTS.models.harness.binary, advanced: true, placeholder: "agy" }),
      ])] },
      { title: "执行器路由", help: "选择派活任务（Worker）和镜头解读（六爻 / 紫微）默认使用哪个本机节点执行器；选「自动」时按当前已就绪执行器自动选择与回退。", fields: [group("executors", "任务与镜头执行器", "", [
        { key: "worker", type: "select", label: "默认任务 Worker", help: "发起节点任务且未单次指定执行器时使用。自动：主对话为 Antigravity 时优先 agy，否则按 claude → agy → codex → pi 顺序挑选可用执行器。", default: DEFAULTS.models.executors.worker,
          options: [
            { value: "auto", label: "自动（按可用执行器优先回退）" },
            { value: "agy", label: "Antigravity (agy)" },
            { value: "claude", label: "Claude Code (claude)" },
            { value: "codex", label: "Codex (codex)" },
            { value: "pi", label: "Pi (pi)" },
          ] },
        { key: "lens", type: "select", label: "镜头（六爻 / 紫微）执行器", help: "跑断网镜头解读时使用，仅支持具备断网受限模式的执行器（agy / claude）。自动：主对话为 Antigravity 时优先 agy，否则优先 claude 并自动回退。", default: DEFAULTS.models.executors.lens,
          options: [
            { value: "auto", label: "自动（优先可用受限断网执行器）" },
            { value: "agy", label: "Antigravity (agy)" },
            { value: "claude", label: "Claude Code (claude)" },
            { value: "codex", label: "Codex (codex · 不支持断网镜头)" },
            { value: "pi", label: "Pi (pi · 不支持断网镜头)" },
          ] },
        { key: "worker_permission", type: "segment", label: "任务 Worker 默认权限", help: "派出的后台任务（task_start）没单独指定权限时用。工作区自动（默认）：任务目录里的读、改、只读和常规命令（find、grep、测试、构建）直接放行；删除、sudo、git 推送或改历史、发布、往外传、装全局软件、写到任务目录外、碰密钥仍弹看一眼卡。全部过卡：每个请求都弹卡。只读专项幕僚始终全部过卡；节点 node.yaml 设了 strict 时本机不会被放宽。", default: DEFAULTS.models.executors.worker_permission,
          options: [{ value: "workspace-auto", label: "工作区自动" }, { value: "strict", label: "全部过卡" }], widen: { when: "up", rank: ["strict", "workspace-auto"], note: "放宽后，任务 Worker 在任务目录里的常规读写和命令不再逐条弹卡。" } },
      ])] },
      { title: "本地回环镜头模型（Ollama / OpenAI 兼容）", advanced: true, help: "可选：仅连接本机回环地址（http://127.0.0.1 / localhost / [::1]）上的本地模型做深度镜头解读，零外网出站（§参3）。", fields: [group("local_lens", "本地回环镜头模型", "本机断网执行器（agy / claude）不在线时，若开启此项且填好回环地址与模型名，将优先用本机 Ollama / OpenAI 兼容服务做深度解读。", [
        bool("enabled", "启用本地回环镜头解读", "默认关闭。仅允许本机 http:// 回环端点，不发任何外网请求。", { default: DEFAULTS.models.local_lens.enabled }),
        text("base_url", "回环端点地址", "仅限 http://127.0.0.1、http://localhost 或 http://[::1] 地址，禁止外网地址与账号密码。", { placeholder: "http://127.0.0.1:11434" }),
        text("model", "本地模型名", "本机已拉取的模型名（如 qwen2.5:14b、deepseek-r1:14b）。", { placeholder: "qwen2.5:14b" }),
      ])] },
      { title: "提醒线", help: "到了只提醒，调用照常（R7）。", fields: [group("budgets", "提醒线", "", [
        num("daily_cost", "每天花费提醒线", "今天花到这个数就提醒你。不填就不提醒。", { unit: "美元/天", usage: "cost_today", widen: { when: "up", clearing: true, note: "要花得更多才会提醒你。" } }),
        num("run_output_tokens", "每轮输出提醒线", `一轮对话输出超过这么多 token 就提醒你。默认 ${DEFAULTS.models.run_output_tokens}。`, { default: DEFAULTS.models.run_output_tokens, unit: "token", widen: { when: "up", note: "单轮对话要输出得更多才会提醒你。" } }),
      ])] },
      { title: "四档模型", fields: [group("tiers", "档位", "", [
        tier("chat", "总控", "主对话用这一档，最影响体验。"),
        tier("work", "执行", "任务、起草、解读、夜间整理。"),
        tier("light", "读取", "分拣、摘要、检查、搜索。调用最多，选便宜快的。"),
        tier("expert", "专家", "第二意见：把关、提案、评审。可以不配。", DEFAULTS.models.expert_daily_alert),
        tier("bulk", "批量", "只有导入旧记录时的分拣用，量大，可以换便宜的模型。可以不配，不配就用读取档。"),
      ])] },
      { title: "端点", advanced: true, help: "模型请求发到哪里、用哪个密钥。改这里影响所有用它的档位。", fields: [{
        key: "endpoints", type: "map", label: "端点", removable: true,
        keyField: { label: "名字", placeholder: "main", pattern: "^[A-Za-z0-9][A-Za-z0-9_-]*$", patternHint: "字母或数字开头，可用字母、数字、_ 和 -" },
        add: { label: "添加端点", suggestKey: [], defaults: { auth: "bearer" }, steps: [{ title: "端点", fields: ["$key", "base_url", "auth", "key_ref"] }] },
        fields: [
          text("base_url", "地址", "https 地址；不想写进配置仓库就写 secret:密钥名。", { placeholder: "https://api.example.com", widen: { when: "change", note: "模型请求和密钥都会发到新地址。" } }),
          { key: "auth", type: "select", label: "认证方式", help: "看服务商要求。", options: [{ value: "bearer", label: "Bearer" }, { value: "x-api-key", label: "x-api-key" }] },
          { key: "key_ref", type: "picker", label: "密钥", help: "用哪个密钥。只选名字，值在「模型与密钥」页填，这里看不到。", optionsFrom: "secrets", open: true, patternHint: "大写字母开头，只用大写字母、数字和下划线", widen: { when: "change", note: "这个端点会改用另一个密钥。" } },
        ],
      }] },
      { title: "重建导入", advanced: true, help: "sbot import 用：plan 按这些估成本，估算超过上限 run 就不跑，除非加 --accept-cost。", fields: [group("import", "导入", "", [
        num("max_usd", "花费上限", "plan 的估算超过这个数，run 要你明说 --accept-cost 才跑。默认 30。", { default: 30, unit: "美元", widen: { when: "up", note: "导入估得更贵也不拦。" } }),
        num("per_message_usd", "每条分拣花费", "估算用；W0 实测的数。默认 0.0018。", { default: 0.0018, unit: "美元/条", widen: { when: "down", note: "估得更少，上限就松了。" } }),
        num("per_event_usd", "每件归事花费", "估算用。默认 0（归事和分拣同一次调用）。", { default: 0, unit: "美元/件" }),
        num("per_raw_import_usd", "每个旧 import 重新整理", "原件不是 JSON 时要用执行档重新整理一遍。默认 0.3。", { default: 0.3, unit: "美元/个" }),
      ])] },
    ],
  },

  "mcp.yaml": {
    file: "mcp.yaml",
    title: "外部 MCP 清单",
    summary: "统一维护一套外部生产力 MCP 服务，切换主对话或派活引擎时自动按各家协议下发并保留本机原装 MCP；默认仅用户亲手轮次生效，显式开启「允许定时任务使用」且非可写的只读 MCP 可注入定时任务（system），他人会话与断网镜头始终隔离。",
    sections: [
      {
        title: "全局策略与提醒",
        help: "控制 UnTread 内置上下文/知识库桥接、与本机原装同名 MCP 的去重策略，以及单轮活跃工具数软提醒线。",
        fields: [
          bool("inject_untread", "默认注入 UnTread 上下文与知识库", "默认开启：启动各外部引擎时自动挂载内聚的 UnTread 事项/记忆/受控只读知识库桥接，不额外双挂裸知识库进程。", { default: DEFAULTS.mcp.inject_untread }),
          {
            key: "conflict_policy",
            type: "segment",
            label: "同名 MCP 冲突优先级",
            help: "当某引擎本机已装了同名 MCP 时以哪边为准。默认以 UnTread 清单为准，切到「保留本机原装」则跳过下发该同名项。",
            default: DEFAULTS.mcp.conflict_policy,
            options: [
              { value: "untread", label: "UnTread 清单优先" },
              { value: "native", label: "保留本机原装" },
            ],
          },
          num("soft_tool_limit", "单轮活跃工具软提醒线", `单轮预计暴露工具数超过该值时仅记提醒与轨迹，不阻断运行。默认 ${DEFAULTS.mcp.soft_tool_limit}。`, {
            default: DEFAULTS.mcp.soft_tool_limit,
            unit: "个",
            widen: { when: "up", note: "单轮挂载更多工具才会提示上下文开销。" },
          }),
        ],
      },
      {
        title: "外部 MCP 服务清单",
        help: "凭证只填「模型与密钥」里的密钥名，严禁明文写进 env 或 headers。新增或启用外部 MCP、改动入口或授权新密钥会要求确认。",
        fields: [{
          key: "servers",
          type: "list",
          label: "外部 MCP 服务",
          identity: "id",
          removable: true,
          titleFrom: "id",
          inline: ["enabled"],
          add: {
            label: "添加 MCP 服务",
            suggestKey: ["group", "transport"],
            defaults: { enabled: true, group: "custom", transport: "stdio" },
            steps: [
              { title: "标识与传输方式", help: "给这个服务起个简短名称，选 stdio 或 streamable HTTP。", fields: ["id", "group", "transport"] },
              { title: "连接参数与密钥引用", help: "机密凭证只通过密钥名引用，运行期仅在内存中注入。", fields: ["command", "args", "url", "secret_env", "bearer_secret"] },
              { title: "适用范围", help: "留空则下发给全部可用引擎；按需标注是否可写。", fields: ["engines", "write_capable"] },
            ],
          },
          fields: [
            bool("enabled", "启用", "关闭后暂不下发到任何引擎，配置仍保留。默认开。", { default: true, widen: { when: "on", note: "这个外部 MCP 会重新下发到对应引擎。" } }),
            text("id", "服务名", "用来识别与同名去重，不能使用 untread / ut / sbot / untread-kb / ut-kb / sbot-kb，建好后不能改。", {
              required: true,
              createOnly: true,
              placeholder: "github-work",
              patternHint: "小写字母开头，可用字母、数字、_ 和 -，2～32 个字符",
            }),
            {
              key: "group",
              type: "select",
              label: "分组",
              help: "便于按日历、邮件、文档、代码或知识库分类管理。",
              default: "custom",
              options: MCP_GROUPS.map((g) => ({
                value: g,
                label: ({ calendar: "日历", mail: "邮件", docs: "文档", code: "代码", knowledge: "知识", custom: "自定义" })[g],
              })),
            },
            {
              key: "transport",
              type: "segment",
              label: "传输方式",
              help: "本地命令选 stdio，远程服务选 streamable HTTP。",
              default: "stdio",
              options: [
                { value: "stdio", label: "stdio（本机命令）" },
                { value: "http", label: "HTTP（远程端点）" },
              ],
            },
            text("command", "启动命令", "stdio MCP 的可执行程序名或绝对路径。", {
              placeholder: "npx",
              showIf: { key: "transport", in: ["stdio"] },
              widen: { when: "change", note: "外部 MCP 的执行命令会变更。" },
            }),
            {
              key: "args",
              type: "tags",
              label: "命令参数",
              help: "按顺序传给启动命令的参数，每项按回车添加。",
              placeholder: "输入参数后按回车",
              showIf: { key: "transport", in: ["stdio"] },
              widen: { when: "change", note: "外部 MCP 的启动参数会变更。" },
            },
            text("url", "服务端点 URL", "http(s) 地址；严禁在地址中内嵌账号密码。", {
              placeholder: "https://mcp.example.invalid/v1",
              patternHint: "要以 http:// 或 https:// 开头",
              showIf: { key: "transport", in: ["http"] },
              widen: { when: "change", note: "外部 MCP 会改连到新的 HTTP 地址。" },
            }),
            {
              key: "bearer_secret",
              type: "picker",
              label: "Bearer 鉴权密钥",
              help: "自动拼成 Authorization: Bearer 请求头；只存密钥名，值在「模型与密钥」填写。",
              optionsFrom: "plugin_secrets",
              open: true,
              patternHint: "大写字母开头，只用大写字母、数字和下划线",
              showIf: { key: "transport", in: ["http"] },
              widen: { when: "change", note: "这个 HTTP MCP 会改用新的鉴权密钥。" },
            },
            {
              key: "secret_env",
              type: "multiselect",
              label: "注入的密钥环境变量",
              help: "从「模型与密钥」按名称引用并同名注入子进程环境；系统核心通信密钥不能授权。",
              optionsFrom: "plugin_secrets",
              widen: { when: "add", note: "这个外部 MCP 能拿到新勾选的密钥。" },
            },
            bool("write_capable", "高权限 / 可写入外部", "仅作为治理标记：在「受控审批」模式下自动对该服务的调用弹出看一眼卡；在默认「放手干活」模式下不额外阻断；开启后绝不注入定时任务。", {
              default: false,
              widen: { when: "on", note: "开启后标记该外部 MCP 具备高权限/写入能力。" },
            }),
            bool("allow_in_jobs", "允许定时任务使用（仅只读）", "默认关闭。仅当该服务未标记「高权限 / 可写入外部」且显式开启此开关时，定时任务与系统轮次（job@ / system）才可调用其只读工具；开启此项或改动已授权服务的入口、环境变量、请求头、密钥引用均需二次确认。他人会话始终禁用。", {
              default: false,
              widen: { when: "on", note: "定时任务与系统轮次将可调用该只读外部 MCP。" },
            }),
            {
              key: "engines",
              type: "multiselect",
              label: "下发到哪些引擎",
              help: "不选表示下发到全部支持该传输方式的引擎。",
              options: MCP_ENGINES.map((e) => ({
                value: e,
                label: ({ agy: "Antigravity (agy)", claude: "Claude Code (claude)", codex: "Codex (codex)", pi: "Pi (pi · 仅 stdio)", acp: "自定义 ACP (acp)" })[e],
              })),
            },
            {
              key: "env",
              type: "kv",
              label: "非机密环境变量",
              help: "仅放普通配置键值（如区域、模式）；禁止放任何密钥或令牌。",
              valueType: "text",
              advanced: true,
              showIf: { key: "transport", in: ["stdio"] },
              keyField: { label: "变量名" },
            },
            {
              key: "headers",
              type: "kv",
              label: "非鉴权请求头",
              help: "仅放普通 HTTP Header；鉴权头请使用上方的 Bearer 鉴权密钥。",
              valueType: "text",
              advanced: true,
              showIf: { key: "transport", in: ["http"] },
              keyField: { label: "Header 名" },
            },
            {
              key: "secret_env_map",
              type: "kv",
              label: "密钥环境变量重命名映射",
              help: "左填目标环境变量名，右填「模型与密钥」里的密钥名（如 GITHUB_PERSONAL_ACCESS_TOKEN → WORK_GH_PAT）。",
              valueType: "text",
              advanced: true,
              keyField: { label: "目标变量名" },
            },
            {
              key: "host_env_refs",
              type: "tags",
              label: "节点本机环境变量白名单",
              help: "供节点派活时从目标节点自身环境按变量名读取凭证（Hub 的 secrets.env 永不跨网发送给远端节点）。",
              placeholder: "输入环境变量名后按回车，如 GITHUB_TOKEN",
              advanced: true,
              widen: { when: "add", note: "允许该外部 MCP 在目标节点读取新加入的本机环境变量。" },
            },
            num("estimated_tools", "预计暴露工具数", "用于估算单轮上下文开销与软提醒线比对。默认 8。", {
              default: 8,
              unit: "个",
              advanced: true,
            }),
          ],
        }],
      },
    ],
  },

  "specialists.yaml": {
    file: "specialists.yaml",
    title: "专项幕僚",
    summary: "声明式定义常驻专项角色（如合规审计官、文章审校官）。既支持主对话里大秘书点将派后台任务，也可在左侧栏直连对话；默认工作域且只读，严守 self/ 隔离与 L2 审批红线。",
    sections: [
      {
        title: "专项角色列表",
        help: "新增默认（只读 + 工作域）角色可直接保存；关闭只读限制（允许修改文件）或放宽至私人域会要求二次确认并通知管理出口。",
        fields: [{
          key: "specialists",
          type: "list",
          label: "专项幕僚",
          identity: "id",
          removable: true,
          titleFrom: "name",
          inline: ["enabled", "readonly"],
          add: {
            label: "新建专项角色",
            suggestKey: ["id"],
            defaults: { enabled: true, domain: "work", readonly: true },
            steps: [
              { title: "角色身份", help: "给这位专项幕僚起一个简短标识与显示名称，并用一句话写清何时找它。", fields: ["id", "name", "description"] },
              { title: "审校清单与规范", help: "直接填写角色人设、审校清单和输出格式，或填 agent-home/specialists/<id>.md 引用文件。", fields: ["instructions"] },
              { title: "权限与执行偏好", help: "默认只读 + 工作域（隔离 self/ 与私生活）；按需指定执行器、档位与外部 MCP 白名单。", fields: ["domain", "readonly", "agent", "tier", "mcp_servers"] },
            ],
          },
          fields: [
            bool("enabled", "启用", "关闭后大秘书不会点将它，左侧栏也不再显示，已有配置仍保留。默认开。", { default: true }),
            text("id", "角色标识", "用来识别该角色与大秘书点将（task_start 传 specialist），建好后不能改。", {
              required: true,
              createOnly: true,
              placeholder: "compliance-auditor",
              patternHint: "小写字母开头，可用字母、数字、_ 和 -，2～32 个字符",
            }),
            text("name", "显示名称", "侧栏与对话顶栏展示的名称，如「合规审计官」「文章审校官」。", {
              required: true,
              placeholder: "合规审计官",
            }),
            text("description", "一句话职责", "供主 Agent 判断何时点将，也用于直连会话简介。", {
              required: true,
              placeholder: "审校对外材料与合同条款，按风险等级给出修订建议",
            }),
            text("instructions", "角色规范与审校清单", "支持直接填写完整提示词/清单，或填写指向 agent-home/specialists/<id>.md 的安全相对路径（严禁 .. 跨目录）。", {
              required: true,
              placeholder: "agent-home/specialists/compliance-auditor.md",
            }),
            {
              key: "domain",
              type: "segment",
              label: "作用域",
              help: "默认工作域：严格隔离 self/、命盘、私人 VOICE.md 与个人记忆；切到私人域会触发二次确认。",
              default: "work",
              options: [
                { value: "work", label: "工作域（默认）" },
                { value: "personal", label: "私人域" },
              ],
              widen: { when: "up", rank: ["work", "personal"], note: "放宽到私人域后，该角色直连会话将可访问 self/ 与私人记忆。" },
            },
            bool("readonly", "只读保护", "默认开启：审校/审计类任务仅限只读检查，不可修改文件或提交代码；关闭后允许写操作，需要二次确认。", {
              default: true,
              widen: { when: "off", note: "关闭只读保护后，该专项角色将允许修改文件或执行写操作。" },
            }),
            {
              key: "agent",
              type: "select",
              label: "默认执行器",
              help: "大秘书点将派后台任务时的默认节点执行器；留空或选「自动」按全局路由。",
              options: [
                { value: "auto", label: "自动（按全局配置）" },
                { value: "agy", label: "Antigravity (agy)" },
                { value: "claude", label: "Claude Code (claude)" },
                { value: "codex", label: "Codex (codex)" },
                { value: "pi", label: "Pi (pi)" },
              ],
            },
            {
              key: "tier",
              type: "select",
              label: "直连模型档位",
              help: "侧栏直连对话时默认使用的模型档位；留空走默认总控档。",
              advanced: true,
              options: [
                { value: "chat", label: "总控 (chat)" },
                { value: "work", label: "执行 (work)" },
                { value: "light", label: "读取 (light)" },
                { value: "expert", label: "专家 (expert)" },
              ],
            },
            {
              key: "mcp_servers",
              type: "tags",
              label: "允许的外部 MCP 白名单",
              help: "留空表示不挂载外部 MCP（最小权限）；填写 mcp.yaml 中的服务名后仅下发所选服务（只读模式下仍自动过滤可写 MCP）。",
              optionsFrom: "mcp_servers",
              placeholder: "选择或输入 mcp.yaml 服务名后按回车",
              advanced: true,
            },
          ],
        }],
      },
    ],
  },
};
