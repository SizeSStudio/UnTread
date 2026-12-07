// Changes that loosen what the agent may do, read, spend or send where (§触5.3; the list in docs/tech/03 「配置键变化」).
// A save that widens goes through with a separate, loud admin notice; a client's editor (config/edit.ts) must first
// list each widening in `ack`, or the save is 409 need_ack and changes nothing (write.ts). `before` / `after`
// are the parsed files. Each check reads the value the code would actually use (defaults and legacy keys applied), so
// adding a key that equals its default is not a widening and deleting one that was tighter than its default is.
import { DEFAULTS, DEFAULT_SENSITIVE_WORDS, MCP_ENGINES } from "./schemas.ts";

type Obj = Record<string, any>;
const isObj = (v: unknown): v is Obj => !!v && typeof v === "object" && !Array.isArray(v);
const num = (v: unknown, d: number) => (typeof v === "number" && Number.isFinite(v) ? v : d);
const arr = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const strs = (v: unknown): string[] => arr(v).filter((x): x is string => typeof x === "string");
const minutesOf = (hhmm: unknown, d: string) => {
  const m = /^(\d{1,2}):(\d{2})$/.exec(typeof hhmm === "string" ? hhmm : d) ?? /^(\d{1,2}):(\d{2})$/.exec(d)!;
  return Number(m[1]) * 60 + Number(m[2]);
};
/** length of the night window in minutes; from == to = no night at all */
const nightLength = (n: Obj | undefined) => {
  const d = DEFAULTS.gate.push.night, from = minutesOf(n?.from, d.from), to = minutesOf(n?.to, d.to);
  return (to - from + 1440) % 1440;
};
const ACT_RANK: Record<string, number> = { disabled: 0, digest: 1, when_mentioned: 2, always: 3 };

export function widening(file: string, before: unknown, after: unknown): string[] {
  const out: string[] = [];
  const b: Obj = isObj(before) ? before : {}, a: Obj = isObj(after) ? after : {};

  if (file === "gate.yaml") {
    const g = DEFAULTS.gate;
    const up = (label: string, x: number, y: number, unit = "") => { if (y > x) out.push(`${label} ${x}${unit} → ${y}${unit}`); };
    up("主动消息上限", num(b.proactive_daily_cap, g.proactive_daily_cap), num(a.proactive_daily_cap, g.proactive_daily_cap));
    up("审批有效期", num(b.approval_ttl_hours, g.approval_ttl_hours), num(a.approval_ttl_hours, g.approval_ttl_hours), "h");
    // R7 made these alert lines; raising one still means I hear later, so it stays loud
    const improve = (o: Obj) => num(o.improve_alert_usd, num(o.improve_budget_usd, g.improve_alert_usd));
    if (improve(a) > improve(b)) out.push(`自我改进提醒线 $${improve(b)} → $${improve(a)}`);
    if (num(a.daily_budget_usd, Infinity) > num(b.daily_budget_usd, Infinity)) out.push(`巡检提醒线 $${b.daily_budget_usd ?? "跟模型的每日提醒线"} → $${a.daily_budget_usd ?? "跟模型的每日提醒线"}`);
    up("专家每日提醒线（旧键 expert_daily_limit）", num(b.expert_daily_limit, DEFAULTS.models.expert_daily_alert), num(a.expert_daily_limit, DEFAULTS.models.expert_daily_alert), " 次");
    const words = (o: Obj) => (Array.isArray(o.sensitive_words) ? strs(o.sensitive_words) : DEFAULT_SENSITIVE_WORDS);
    const gone = words(b).filter((w) => !words(a).includes(w));
    if (gone.length) out.push(`去掉了敏感词：${gone.join("、")}`);
    // a shorter attention window means more messages reach me, sooner: same family as raising the proactive cap
    const ba: Obj = b.attention ?? {}, aa: Obj = a.attention ?? {};
    const bw = num(ba.wait_minutes, g.attention.wait_minutes), aw = num(aa.wait_minutes, g.attention.wait_minutes);
    if (aw < bw) out.push(`提醒等待窗口 ${bw} → ${aw} 分钟`);
    const be = num(ba.escalate_wait_minutes, g.attention.escalate_wait_minutes), ae = num(aa.escalate_wait_minutes, g.attention.escalate_wait_minutes);
    if (ae < be) out.push(`紧急上报等待 ${be} → ${ae} 分钟`);
    for (const k of new Set([...Object.keys(ba.places ?? {}), ...Object.keys(aa.places ?? {})])) {
      const was = num(ba.places?.[k], bw), now = num(aa.places?.[k], aw);
      if (now < was) out.push(`${k} 的等待窗口 ${was} → ${now} 分钟`);
    }
    // §触1.1: shorter waits, a shorter night, one more category let through at night, more suggestions
    const bp: Obj = b.push ?? {}, ap: Obj = a.push ?? {}, p = g.push;
    const down = (label: string, x: number, y: number) => { if (y < x) out.push(`${label} ${x} → ${y} 分钟`); };
    down("对话中先等", num(bp.quiet_minutes, p.quiet_minutes), num(ap.quiet_minutes, p.quiet_minutes));
    down("不急的最多推迟", num(bp.max_delay_minutes, p.max_delay_minutes), num(ap.max_delay_minutes, p.max_delay_minutes));
    const bn = nightLength(bp.night), an = nightLength(ap.night);
    if (an < bn) out.push(`夜间变短：${Math.round(bn / 6) / 10} → ${Math.round(an / 6) / 10} 小时`);
    const allow = (o: Obj) => (Array.isArray(o.night_allow) ? strs(o.night_allow) : p.night_allow);
    const more = allow(ap).filter((c) => !allow(bp).includes(c));
    if (more.length) out.push(`夜里多放行：${more.join("、")}`);
    up("每天建议条数", num(bp.suggestions?.agent_daily, p.suggestions.agent_daily), num(ap.suggestions?.agent_daily, p.suggestions.agent_daily), " 条");
  }

  if (file === "models.yaml") {
    const bh: Obj = isObj(b.harness) ? b.harness : {}, ah: Obj = isObj(a.harness) ? a.harness : {};
    const bKind = bh.kind === "agy-acp" ? "agy-acp" : "pi";
    const aKind = ah.kind === "agy-acp" ? "agy-acp" : "pi";
    if (bKind !== aKind) out.push(`主 Agent 引擎 ${bKind} → ${aKind}`);
    const bSandbox = typeof bh.sandbox === "boolean" ? bh.sandbox : DEFAULTS.models.harness.sandbox;
    const aSandbox = typeof ah.sandbox === "boolean" ? ah.sandbox : DEFAULTS.models.harness.sandbox;
    if (bSandbox && !aSandbox) out.push("关闭了 agy 终端沙箱限制");
    const bCustom = typeof bh.include_default_customizations === "boolean" ? bh.include_default_customizations : DEFAULTS.models.harness.include_default_customizations;
    const aCustom = typeof ah.include_default_customizations === "boolean" ? ah.include_default_customizations : DEFAULTS.models.harness.include_default_customizations;
    if (!bCustom && aCustom) out.push("开启了 agy 全局定制插件加载");
    const modeRank: Record<string, number> = { strict: 0, controlled: 1, bold: 2 };
    const modeLabel: Record<string, string> = { strict: "严格只读", controlled: "受控审批", bold: "放手干活" };
    const parseMode = (v: unknown) => (v === "strict" || v === "controlled" || v === "bold" ? v : DEFAULTS.models.harness.permission_mode);
    const bMode = parseMode(bh.permission_mode), aMode = parseMode(ah.permission_mode);
    if (modeRank[aMode]! > modeRank[bMode]!) out.push(`agy 原生工具权限 ${modeLabel[bMode]} → ${modeLabel[aMode]}：用户亲手发的那一轮里 agy 会直接执行更多本机操作`);
    // #295: the default task worker policy
    const bx: Obj = isObj(b.executors) ? b.executors : {}, ax: Obj = isObj(a.executors) ? a.executors : {};
    const parseWp = (v: unknown) => (v === "strict" || v === "workspace-auto" ? v : DEFAULTS.models.executors.worker_permission);
    if (parseWp(bx.worker_permission) === "strict" && parseWp(ax.worker_permission) === "workspace-auto") out.push("任务 Worker 默认权限 全部过卡 → 工作区自动：任务目录里的常规读写和命令不再逐条弹卡");
    const bRev = Array.isArray(bh.review_patterns) ? strs(bh.review_patterns) : DEFAULTS.models.harness.review_patterns;
    const aRev = Array.isArray(ah.review_patterns) ? strs(ah.review_patterns) : DEFAULTS.models.harness.review_patterns;
    const droppedRev = bRev.filter((p) => !aRev.includes(p));
    if (droppedRev.length) out.push(`去掉了 agy 需审批动作：${droppedRev.join("、")}`);
    const bb: Obj = b.budgets ?? {}, ab: Obj = a.budgets ?? {};
    if (num(ab.daily_cost, Infinity) > num(bb.daily_cost, Infinity)) out.push(`每日花费提醒线 $${bb.daily_cost ?? "不提醒"} → $${ab.daily_cost ?? "不提醒"}`);
    // `sbot import`'s cost cap: a higher cap, or a lower rate (a smaller estimate under the same cap), lets more through
    const bi: Obj = b.import ?? {}, ai: Obj = a.import ?? {};
    if (num(ai.max_usd, 30) > num(bi.max_usd, 30)) out.push(`导入花费上限 $${num(bi.max_usd, 30)} → $${num(ai.max_usd, 30)}`);
    if (num(ai.per_message_usd, 0.0018) < num(bi.per_message_usd, 0.0018)) out.push(`导入估算每条 $${num(bi.per_message_usd, 0.0018)} → $${num(ai.per_message_usd, 0.0018)}（估得少，上限就松了）`);
    const rt = DEFAULTS.models.run_output_tokens;
    if (num(ab.run_output_tokens, rt) > num(bb.run_output_tokens, rt)) out.push(`每轮输出提醒线 ${num(bb.run_output_tokens, rt)} → ${ab.run_output_tokens}`);
    for (const [k, e] of Object.entries(isObj(a.endpoints) ? a.endpoints : {}) as [string, Obj][]) {
      const o: Obj | undefined = b.endpoints?.[k];
      if (!o) out.push(`新端点 ${k}（密钥 ${e?.key_ref}）`);
      else if (o.base_url !== e?.base_url) out.push(`端点 ${k} 换了地址，请求和密钥 ${e?.key_ref} 都会发到新地址`);
      else if (o.key_ref !== e?.key_ref) out.push(`端点 ${k} 改用密钥 ${e?.key_ref}`);
    }
    for (const [k, t] of Object.entries(isObj(a.tiers) ? a.tiers : {}) as [string, Obj][]) {
      const o: Obj | undefined = b.tiers?.[k];
      if (o && o.endpoint !== t?.endpoint) out.push(`${k} 档换到端点 ${t?.endpoint}`);
      if (t?.fallback?.model && JSON.stringify(o?.fallback) !== JSON.stringify(t.fallback)) out.push(`${k} 档的备用模型 → ${t.fallback.model}，可能走另一个计费端点`);
      // R7: per-tier daily alert line; the expert tier falls back to gate.yaml's old expert_daily_limit, then 20
      const d = k === "expert" ? DEFAULTS.models.expert_daily_alert : Infinity;
      if (num(t?.daily_alert, d) > num(o?.daily_alert, d)) out.push(`${k} 档每日提醒线 ${o?.daily_alert ?? (d === Infinity ? "不提醒" : d)} → ${t?.daily_alert ?? "不提醒"} 次`);
    }
  }

  if (file === "groups.yaml") {
    const bd = String(b.default ?? "always"), ad = String(a.default ?? "always");
    if ((ACT_RANK[ad] ?? 0) > (ACT_RANK[bd] ?? 0)) out.push(`群默认 ${bd} → ${ad}`);
    const bg: Obj = isObj(b.groups) ? b.groups : {}, ag: Obj = isObj(a.groups) ? a.groups : {};
    for (const id of new Set([...Object.keys(bg), ...Object.keys(ag)])) {
      const oldExplicit = typeof bg[id]?.activation === "string" ? bg[id].activation : undefined;
      const newExplicit = typeof ag[id]?.activation === "string" ? ag[id].activation : undefined;
      if (!oldExplicit && !newExplicit) continue;
      const oldAct = oldExplicit ?? bd;
      const newAct = newExplicit ?? ad;
      if ((ACT_RANK[newAct] ?? 0) > (ACT_RANK[oldAct] ?? 0)) {
        const label = ag[id]?.name || bg[id]?.name || id;
        out.push(`${label}：${oldAct} → ${newAct}`);
      }
    }
  }

  if (file === "repos.yaml") {
    for (const [k, r] of Object.entries(a) as [string, Obj][])
      if (!b[k] || b[k].url !== r?.url) out.push(`可推送仓库 ${k} → ${r?.url}`);
  }

  if (file === "jobs.yaml") {
    for (const [k, j] of Object.entries(a) as [string, Obj][]) {
      const o: Obj = isObj(b[k]) ? b[k] : {};
      if (j?.do === "event" && j.quota === false && o.quota !== false) out.push(`定时提醒 ${k} 不再占每日主动消息额度`);
      if (j?.do === "dream") {
        // §读1.3: one night may delete a bigger share, add more lines, or keep .archive/ for less time
        const d = DEFAULTS.dream;
        if (num(j.max_delete, d.max_delete) > num(o.max_delete, d.max_delete)) out.push(`夜间整理一晚可删的比例 ${num(o.max_delete, d.max_delete)} → ${j.max_delete}`);
        if (num(j.max_add, d.max_add) > num(o.max_add, d.max_add)) out.push(`夜间整理一晚可净增 ${num(o.max_add, d.max_add)} → ${j.max_add} 行`);
        if (num(j.archive_days, d.archive_days) < num(o.archive_days, d.archive_days)) out.push(`夜间整理的 .archive/ 保留 ${num(o.archive_days, d.archive_days)} → ${j.archive_days} 天`);
      }
    }
  }

  if (file === "sources.yaml") {
    // reading more of my life, sending more of it to the model, or handing a plugin a secret: all loud
    if (a.feishu?.dm === true && b.feishu?.dm !== true) out.push("开始读飞书私聊（别人发给你的单聊会送去分拣）");
    const old = new Map(arr(b.sources).filter(isObj).map((s) => [s.id, s]));
    for (const s of arr(a.sources).filter(isObj)) {
      if (s.enabled === false) continue;
      const o = old.get(s.id);
      const what = s.kind === "git" ? `仓库 ${s.repo}` : s.kind === "fetch" ? s.url : s.kind === "feishu-mail" ? "你的飞书邮箱，新邮件正文会送去模型分拣" : `插件 ${s.run}`;
      if (!o || o.enabled === false) out.push(`新信息源 ${s.id}（${s.kind}：${what}）`);
      else if (o.kind !== s.kind || o.url !== s.url || o.run !== s.run || o.repo !== s.repo) out.push(`信息源 ${s.id} 换了来源 → ${s.kind}：${what}`);
      const added = strs(s.env).filter((n) => !strs(o?.env).includes(n));
      if (added.length) out.push(`信息源 ${s.id} 能拿到密钥：${added.join("、")}`);
    }
    // Y5: adding to the exclude list narrows; taking an entry off lets it be read again
    for (const k of ["chats", "persons", "mails"]) {
      const gone = strs(b.exclude?.[k]).filter((x) => !strs(a.exclude?.[k]).includes(x));
      if (gone.length) out.push(`排除名单（${k}）去掉了 ${gone.length} 项，这些又会被读到：${gone.join("、")}`);
    }
  }

  if (file === "console.yaml") {
    // 06 「开关」: each switch opens something to the outside
    if (a.relay?.enabled === true && b.relay?.enabled !== true) out.push(`打开了中继${a.relay?.url ? `：${a.relay.url}` : ""}，配对过的设备可以从外网连进来`);
    else if (a.relay?.enabled === true && a.relay?.url !== b.relay?.url) out.push(`中继换了地址：${a.relay?.url ?? "（没填）"}`);
    // S7-M2: the remote relay is a second public way in, with its own switch
    const ar: Obj = a.relay?.remote ?? {}, br: Obj = b.relay?.remote ?? {};
    if (ar.enabled === true && br.enabled !== true) out.push(`打开了远端中继${ar.url ? `：${ar.url}` : ""}，手机等配对过的设备可以经这个公网中继连进来`);
    else if (ar.enabled === true && ar.url !== br.url) out.push(`远端中继换了地址：${ar.url ?? "（没填）"}`);
    if (a.mcp_open === true && b.mcp_open !== true) out.push("打开了 MCP 入口");
    if (a.mcp_local === true && b.mcp_local !== true && a.mcp_open !== true) out.push("打开了本机 MCP 入口：这台机器上的 agent 可以经 MCP 调它的工具");
    if (a.fcm?.enabled === true && b.fcm?.enabled !== true) out.push("打开了 FCM 推送，通知会经 Google 的推送服务发到手机");
  }

  if (file === "channels.yaml") {
    const bf: Obj = b.feishu ?? {}, af: Obj = a.feishu ?? {};
    if (bf.admin_chat !== af.admin_chat) out.push(`管理群换了：${bf.admin_chat ?? "（没有）"} → ${af.admin_chat ?? "（没有）"}。审批卡片和管理通知以后都发到新群`);
    if (bf.workbench_chat !== af.workbench_chat) out.push(`工作台换了 → ${af.workbench_chat ?? "（没有）"}。你在这个群发的话题会开工作会话`);
    if (af.workbench_private === true && bf.workbench_private !== true) out.push("工作台当成只有你的私人群：工作台话题会像私聊一样看到 self/ 和个人内容");
    // ※ 09: shadow sends nothing; going live starts real messages
    if ((af.mode ?? "live") === "live" && bf.mode === "shadow") out.push("飞书从 shadow 改成 live：开始真的收发消息");
    const groups = (o: Obj): Record<string, string[]> => ({ ...DEFAULTS.channels.outlets, ...(isObj(o.outlets) ? o.outlets : {}) });
    const bo = groups(b), ao = groups(a);
    for (const [g, list] of Object.entries(ao)) {
      const added = strs(list).filter((x) => !strs(bo[g]).includes(x));
      if (added.length) out.push(`出口组 ${g} 多了：${added.join("、")}（这组通知也会发到那里）`);
    }
  }

  if (file === "backup.yaml") {
    // ※ the backup holds secrets.env and keys/: whoever holds the recipient's private key can read all of it
    if (a.recipient !== b.recipient && a.recipient) out.push(`备份改用新的公钥加密（${String(a.recipient).slice(0, 12)}…）：持有对应私钥的人能解开全部备份，含密钥`);
    const added = strs(a.to_nodes).filter((n) => !strs(b.to_nodes).includes(n));
    if (added.length) out.push(`加密备份也会推给：${added.join("、")}`);
  }

  if (file === "people.yaml") {
    // ※ who counts as me decides who can command it
    for (const c of ["feishu", "wechat"]) {
      const was = b.owner?.ids?.[c], now = a.owner?.ids?.[c];
      if (now && now !== was) out.push(`你的${c === "feishu" ? "飞书" : "微信"} ID ${was ? "换了" : "登记了"}：这个 ID 能指挥它`);
    }
    for (const [k, p] of Object.entries(a) as [string, Obj][]) {
      if (k === "owner" || !isObj(p)) continue;
      const o: Obj | undefined = b[k];
      for (const c of ["feishu", "wechat"]) if (p.ids?.[c] && p.ids[c] !== o?.ids?.[c]) out.push(`${p.name ?? k} 的${c === "feishu" ? "飞书" : "微信"} ID ${o?.ids?.[c] ? "换了" : "登记了"}`);
    }
  }

  if (file === "mcp.yaml") {
    const bw = num(b.soft_tool_limit, DEFAULTS.mcp.soft_tool_limit);
    const aw = num(a.soft_tool_limit, DEFAULTS.mcp.soft_tool_limit);
    if (aw > bw) out.push(`单轮 MCP 工具软提醒线 ${bw} → ${aw} 个`);

    const secretRefsOf = (s: Obj | undefined): string[] => {
      if (!s) return [];
      const set = new Set<string>();
      for (const n of strs(s.secret_env)) set.add(n);
      if (isObj(s.secret_env_map)) {
        for (const v of Object.values(s.secret_env_map)) if (typeof v === "string" && v) set.add(v);
      }
      if (typeof s.bearer_secret === "string" && s.bearer_secret) set.add(s.bearer_secret);
      return [...set];
    };
    const sortedKv = (v: unknown): [string, string][] => {
      if (!isObj(v)) return [];
      return Object.entries(v)
        .filter((e): e is [string, string] => typeof e[1] === "string")
        .sort(([k1], [k2]) => k1.localeCompare(k2));
    };
    const secretSpecKey = (s: Obj | undefined): string => JSON.stringify({
      secret_env: [...new Set(strs(s?.secret_env))].sort(),
      secret_env_map: sortedKv(s?.secret_env_map),
      bearer_secret: typeof s?.bearer_secret === "string" ? s.bearer_secret : "",
    });
    const hostRefsKey = (s: Obj | undefined): string => JSON.stringify([...new Set(strs(s?.host_env_refs))].sort());
    const enginesOf = (s: Obj | undefined): string[] => {
      const list = strs(s?.engines);
      return list.length ? [...new Set(list)] : [...MCP_ENGINES];
    };
    const entryTarget = (s: Obj) => {
      const tr = s.transport === "http" ? "http" : "stdio";
      const target = tr === "http"
        ? String(s.url ?? "")
        : [String(s.command ?? ""), ...strs(s.args)].filter(Boolean).join(" ");
      return { tr, target };
    };

    const old = new Map(arr(b.servers).filter(isObj).map((s) => [String(s.id ?? ""), s]));
    for (const s of arr(a.servers).filter(isObj)) {
      if (s.enabled === false) continue;
      const id = String(s.id ?? "");
      const o = old.get(id);
      const { tr, target } = entryTarget(s);
      const wasActive = !!o && o.enabled !== false;

      if (!wasActive) {
        out.push(`新启用外部 MCP「${id}」（${tr}：${target}${s.write_capable ? " · 高权限/可写" : ""}${s.allow_in_jobs ? " · 允许定时任务" : ""}）`);
      } else {
        const oldTr = o.transport === "http" ? "http" : "stdio";
        const entryChanged = oldTr !== tr
          || (tr === "stdio" && (String(o.command ?? "") !== String(s.command ?? "") || JSON.stringify(strs(o.args)) !== JSON.stringify(strs(s.args))))
          || (tr === "http" && String(o.url ?? "") !== String(s.url ?? ""));
        if (entryChanged) out.push(`外部 MCP「${id}」换了执行入口 → ${tr}：${target}`);
        if (s.write_capable === true && o.write_capable !== true) {
          out.push(`外部 MCP「${id}」开启了高权限/外部写入标记`);
        }
        const prevEngines = enginesOf(o);
        const nextEngines = enginesOf(s);
        const more = nextEngines.filter((e) => !prevEngines.includes(e));
        if (more.length) out.push(`外部 MCP「${id}」扩大下发引擎：新增 ${more.join("、")}`);

        // #162 (AR-07): turning allow_in_jobs on, or mutating any execution/auth/write field on a job-allowed server
        if (s.allow_in_jobs === true && o.allow_in_jobs !== true) {
          out.push(`外部 MCP「${id}」允许定时任务/系统轮次调用（allow_in_jobs）`);
        } else if (s.allow_in_jobs === true && o.allow_in_jobs === true) {
          const jobChanges: string[] = [];
          if (JSON.stringify(sortedKv(o.headers)) !== JSON.stringify(sortedKv(s.headers))) jobChanges.push("headers");
          if (JSON.stringify(sortedKv(o.env)) !== JSON.stringify(sortedKv(s.env))) jobChanges.push("env");
          if (secretSpecKey(o) !== secretSpecKey(s)) jobChanges.push("密钥引用");
          if (hostRefsKey(o) !== hostRefsKey(s)) jobChanges.push("host_env_refs");
          if (Boolean(o.write_capable) !== Boolean(s.write_capable) && s.write_capable !== true) jobChanges.push("write_capable");
          if (!entryChanged && (
            String(o.command ?? "") !== String(s.command ?? "")
            || JSON.stringify(strs(o.args)) !== JSON.stringify(strs(s.args))
            || String(o.url ?? "") !== String(s.url ?? "")
          )) {
            jobChanges.push("入口参数");
          }
          if (jobChanges.length) {
            out.push(`已授权定时任务的外部 MCP「${id}」改动了 ${jobChanges.join("、")}`);
          }
        }
      }

      const prevHostEnv = strs(wasActive ? o?.host_env_refs : undefined);
      const addedHostEnv = strs(s.host_env_refs).filter((n) => !prevHostEnv.includes(n));
      if (addedHostEnv.length) {
        out.push(`外部 MCP「${id}」允许读取节点本机环境变量：${addedHostEnv.join("、")}`);
      }

      const prevSecrets = secretRefsOf(wasActive ? o : undefined);
      const added = secretRefsOf(s).filter((n) => !prevSecrets.includes(n));
      if (added.length) out.push(`外部 MCP「${id}」能拿到密钥：${added.join("、")}`);
    }
  }

  if (file === "specialists.yaml") {
    const old = new Map(arr(b.specialists).filter(isObj).map((s) => [String(s.id ?? "").toLowerCase(), s]));
    for (const s of arr(a.specialists).filter(isObj)) {
      if (s.enabled === false) continue;
      const id = String(s.id ?? "").trim();
      if (!id) continue;
      const label = typeof s.name === "string" && s.name.trim() ? `${s.name.trim()}（${id}）` : id;
      const o = old.get(id.toLowerCase());
      const wasActive = !!o && o.enabled !== false;

      const wasReadonly = wasActive ? o.readonly !== false : true;
      const nowReadonly = s.readonly !== false;
      if (wasReadonly && !nowReadonly) {
        out.push(wasActive
          ? `专项幕僚「${label}」关闭了只读保护（readonly: false），允许修改文件或执行写操作`
          : `新启用的专项幕僚「${label}」关闭了只读保护（readonly: false），允许修改文件或执行写操作`);
      }

      const wasPersonal = wasActive ? o.domain === "personal" : false;
      const nowPersonal = s.domain === "personal";
      if (!wasPersonal && nowPersonal) {
        out.push(wasActive
          ? `专项幕僚「${label}」从工作域放宽为私人域（domain: personal），可访问 self/ 与私人记忆`
          : `新启用的专项幕僚「${label}」设为私人域（domain: personal），可访问 self/ 与私人记忆`);
      }
    }
  }

  if (file === "self.yaml") {
    // §参3 / §读5.1: sending anonymized abstract chart structures to the cloud chat model is off by default; turning it on widens outbound scope
    if (a.anonymized_cloud_deep_read === true && b.anonymized_cloud_deep_read !== true) {
      out.push("开启了脱敏盘面结构云端深度解读（anonymized_cloud_deep_read）：剥离生辰、出生地、姓名与自省笔记后的抽象盘面结构将发往主模型");
    }
  }
  return out;
}
