// The main agent's 读参觉改 tools, ported from core/src/tools.ts (红尘里修) and core/src/dream.ts (self_candidate),
// plus crosscheck_submit, suggest and body_note, which are new in W5. Who may use which follows R1 (memory/self-guard.ts):
//   whole only   — self_page, self_profile, self_mark, review_submit, the revisits, body_note: a turn I typed in the
//                  client or my DM (refuseWhole), the rest are refused
//   summary      — self_list, timeline_query, readings_query in a timer / system run or a shared place: item level,
//                  short lines, capped (guardText for free text)
//   append-only  — outlook_submit, crosscheck_submit, self_candidate also run in system runs: they write a frozen row
//                  or a candidate and read nothing back, which the rhythm needs (the morning's 今日留意, a review's
//                  crosscheck, a night candidate) ※
// Nothing here is available in others' conversations.
import { z } from "zod";
import { sourcesConf } from "../config/load.ts";
import { one } from "../db/ambient.ts";
import { ACT_LABEL, groupsReviewSummary } from "../channels/feishu/observer.ts";
import { colAccess, guardText, refuseWhole } from "../memory/self-guard.ts";
import { OWNER_SRC, resolveCite } from "../memory/pages.ts";
import { registerTool, toolNamed, type ToolCtx } from "../tools/registry.ts";
import { CAST_METHODS, LENSES, LensRefused, readingText, readingsQuery, requestReading, revisitReading } from "../lens/lens.ts";
import { addBodyNote } from "./body.ts";
import { CROSSCHECK_KINDS, SLOTS, revisitCrosscheck, submitCrosscheck } from "./crosscheck.ts";
import {
  DOMAINS, TIMELINE_KINDS, addNote, dateMs, markSelfItem, periodOk, revisitOutlook, selfItemsText, submitOutlook, submitReview,
  timelineText, upsertCandidate,
} from "./life.ts";
import { localStamp, parseLocal } from "../time.ts";
import { redact } from "../tools/redact.ts";
import {
  listSelfText, profileForm, readSelfText, restoreSelfPage, rollbackProfile, saveProfileForm, selfHistoryText, writeSelfPage,
} from "./self.ts";
import { suggest } from "./suggest.ts";
import { LEVELS } from "./events.ts";
import { familyIds } from "./matters.ts";
import { attachMatters, closeMatter, detachMatter, eventAction, mergeMatters, moveEvent, renameMatter, undoOp, type Actor } from "./matter-ops.ts";
import { VERDICTS, recordCorrection, withdrawCorrection, type Verdict } from "../improve/corrections.ts";

const access = (ctx: ToolCtx) => (ctx.specialist?.domain === "work" && ctx.col === "typed" ? "summary" : colAccess(ctx.col, ctx.lane));
/** the refusal for owner-level work outside a whole turn, as the tool's answer */
const wholeOnly = (ctx: ToolCtx, what: string) => { const r = refuseWhole(access(ctx), what); return r ? `error: ${r}` : undefined; };
const DAY = 86400_000;

/** "YYYY-MM-DD", "YYYY-MM" or "YYYY-MM-DD HH:MM" → ms (start, or end when `end`) */
function when(s: string | undefined, dflt: number, end = false): number {
  if (!s) return dflt;
  if (/^\d{4}-\d{2}$/.test(s)) {
    if (!end) return dateMs(`${s}-01`);
    const [y, m] = s.split("-").map(Number) as [number, number];
    const next = m === 12 ? `${y + 1}-01-01` : `${y}-${String(m + 1).padStart(2, "0")}-01`;
    return dateMs(next) - 1;
  }
  if (/^\d{4}-\d{2}-\d{2}$/.test(s)) return dateMs(s, end);
  const t = parseLocal(s);
  if (t === undefined || t === null) throw new Error(`时间看不懂：${s}（要 2026-11-18、2026-11 或 "2026-11-18 09:30"）`);
  return t;
}

function profileText(values: Record<string, any>, hash: string, history: { sha: string; subject: string }[], head = ""): string {
  const b = values.birth, l = values.lenses ?? {};
  const birth = b && typeof b === "object" ? Object.entries(b).map(([k, v]) => `  ${k}: ${String(v)}`).join("\n") : "  （还没填）";
  const lenses = Object.entries(LENSES).map(([id, d]) => {
    const x = l[id] ?? {};
    return `  ${id}（${d.zh}）：${x.enabled === false ? "关" : "开"}${x.profile?.cast ? `，起卦 ${x.profile.cast}` : ""}${x.profile?.notes ? `，备注：${String(x.profile.notes).slice(0, 120)}` : ""}`;
  }).join("\n");
  return `${head}出生信息：\n${birth}\n镜头：\n${lenses}\n版本 ${hash}；历史：\n${history.slice(0, 8).map((h) => `  ${h.sha} ${h.subject}`).join("\n") || "  （无）"}`;
}

export function registerLedgerTools() {
  if (toolNamed("note_add")) return;   // tests and main both call it

  registerTool({
    name: "note_add", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "随手记：把我顺口说的生活、状态记下来（「记一下：今天心里有点乱」「今天跑了 5 公里」），尽量用我的原话。进时间线，复盘和节律会用。",
    schema: z.object({
      text: z.string().min(1).max(2000).describe("我的原话"),
      domain: z.enum(DOMAINS).optional().describe("work 工作 / family 家庭 / friends 朋友 / body 身体 / mind 心"),
      matter_id: z.number().int().positive().optional(), people: z.array(z.string().max(60)).max(10).optional(),
    }),
    async exec(a, ctx) { return `记下了（随手记 #${addNote({ text: a.text, domain: a.domain, matterId: a.matter_id, people: a.people, src: ctx.src, runId: ctx.run_id })}）`; },
  });

  registerTool({
    name: "timeline_query", level: "L0", readOnly: true, cols: { typed: true, system: true, others: false },
    description: "顺着我的时间线往回看：我说过的、随手记、以我名义发出的、审批、任务、事、前瞻、复盘。复盘用，也用来回答「这半年我和 X 的沟通」「去年此时」。不含日历。",
    schema: z.object({
      from: z.string().max(20).optional().describe("YYYY-MM-DD、YYYY-MM 或 \"YYYY-MM-DD HH:MM\"；默认 7 天前"),
      to: z.string().max(20).optional().describe("同上；默认现在"),
      kinds: z.array(z.enum(TIMELINE_KINDS)).optional(),
      matter_id: z.number().int().positive().optional(), domain: z.enum(DOMAINS).optional(), q: z.string().max(100).optional().describe("子串，比如一个人名"),
      limit: z.number().int().min(1).max(500).default(200),
    }),
    async exec(a, ctx) {
      const now = Date.now(), whole = access(ctx) === "whole";
      const domain = ctx.specialist?.domain === "work" ? "work" : a.domain;
      // R1: outside a whole turn, item level only — fewer and shorter lines; work-domain specialist stays strictly in work domain
      return timelineText({ from: when(a.from, now - 7 * DAY), to: when(a.to, now, true), kinds: a.kinds, matter: a.matter_id, domain, q: a.q,
        limit: whole ? a.limit : Math.min(a.limit, 40) }, whole ? 200 : 80);
    },
  });

  const LEVEL_ZH: Record<string, string> = { fyi: "知道就行", watch: "要盯", reply: "要你回", decide: "要你拍板" };

  registerTool({
    name: "events_query", level: "L0", readOnly: true, cols: { typed: true, system: true, others: false },
    description: "查询近期抓取到的所有外部事件（含邮件、SDLC、飞书群动态，包括 fyi / seen 和尚未挂到事的条目），以及已启用信息源的最近轮询状态与飞书群观察开关状态。",
    schema: z.object({
      days: z.number().int().min(1).max(90).default(7).describe("回看天数，默认 7"),
      source: z.string().max(60).optional().describe("按来源筛选，如 lark-email / sdlc / feishu"),
      level: z.enum(["fyi", "watch", "reply", "decide"]).optional(),
      state: z.enum(["open", "seen", "done", "dropped"]).optional(),
      q: z.string().max(100).optional().describe("按摘要/地点/人物/话题子串过滤"),
      limit: z.number().int().min(1).max(100).default(30),
    }),
    async exec(a, ctx) {
      const now = Date.now();
      const since = now - a.days * DAY;
      const workOnly = ctx.col === "system" || access(ctx) !== "whole";
      const where: string[] = ["ts >= ?"];
      const args: (string | number)[] = [since];
      if (workOnly) where.push("domain = 'work'");
      if (a.source) { where.push("source = ?"); args.push(a.source); }
      if (a.level) { where.push("level = ?"); args.push(a.level); }
      if (a.state) { where.push("state = ?"); args.push(a.state); }
      if (a.q) {
        const like = `%${a.q.replace(/[\\%_]/g, (ch) => `\\${ch}`)}%`;
        where.push("(summary LIKE ? ESCAPE '\\' OR COALESCE(place, '') LIKE ? ESCAPE '\\' OR COALESCE(actor, '') LIKE ? ESCAPE '\\' OR COALESCE(topic, '') LIKE ? ESCAPE '\\')");
        args.push(like, like, like, like);
      }
      const rows = ctx.db.all<{
        id: number; ts: number; source: string; place: string | null; actor: string | null;
        level: string; state: string; topic: string | null; summary: string; matter_id: number | null;
      }>(
        `SELECT id, ts, source, place, actor, level, state, topic, summary, matter_id
         FROM events WHERE ${where.join(" AND ")} ORDER BY ts DESC, id DESC LIMIT ?`,
        ...args, a.limit,
      );

      const evLines = rows.length
        ? rows.map((e) => {
            const stamp = localStamp(Number(e.ts)).slice(5, 16);
            const lvl = LEVEL_ZH[e.level] ?? e.level;
            const loc = [e.place, e.actor].filter(Boolean).join(" · ");
            const topic = e.topic ? `「${e.topic}」` : "";
            const matter = e.matter_id ? ` [事#${e.matter_id}]` : "";
            const summary = redact(e.summary).slice(0, workOnly ? 160 : 240);
            return `- #${e.id} [${stamp}] [${e.source}] [${lvl}/${e.state}]${topic}${matter}${loc ? ` ${loc}` : ""}：${summary}`;
          }).join("\n")
        : "（近期内没有符合条件的抓取事件）";

      let enabledSources: ReturnType<typeof sourcesConf>["sources"] = [];
      try { enabledSources = sourcesConf().sources.filter((s) => s.enabled !== false); } catch { /* no sources.yaml */ }
      const srcLines = enabledSources.length
        ? enabledSources.map((s) => {
            const rawLast = ctx.db.kvGet(`source.${s.id}.last`);
            if (!rawLast) return `- ${s.id}（${s.kind}）：已启用，尚未拉取`;
            try {
              const l = JSON.parse(rawLast) as { at?: number; ok?: boolean; n?: number; err?: string };
              const at = l.at ? localStamp(l.at).slice(5, 16) : "?";
              return l.ok
                ? `- ${s.id}（${s.kind}）：正常，上次 ${at} 拉取 ${l.n ?? 0} 条`
                : `- ${s.id}（${s.kind}）：异常（${at}，${redact(String(l.err ?? "")).slice(0, 80)}）`;
            } catch {
              return `- ${s.id}（${s.kind}）：已启用`;
            }
          }).join("\n")
        : "（暂无已启用的信息源）";

      const g = groupsReviewSummary(ctx.db);
      const obsLine = g.reviewed
        ? `飞书群观察：监听中（默认 ${ACT_LABEL[g.default_act]} · 已发现 ${g.total} 个群，全部 ${g.always} / 摘要 ${g.digest} / 敏感词关闭 ${g.disabled}）`
        : `飞书群观察：待用户确认开启（已发现 ${g.total} 个群）`;

      return [
        `## 近期抓取事件（近 ${a.days} 天，共 ${rows.length} 条${workOnly ? "，仅 work 域" : ""}）`,
        evLines,
        "",
        "## 信息源与飞书观察状态",
        srcLines,
        `- ${obsLine}`,
      ].join("\n");
    },
  });

  // #161: fixing the ledger from what he just said, instead of sending him to the client. Every change is a matter_op
  // (undoable with op_undo); a correction of triage also teaches it (improve/corrections.ts). Owner turns only; outside
  // a whole turn (a shared place) personal events and matters are left alone, as events_query hides them there.
  const err = (e: unknown) => String((e as Error)?.message ?? e).slice(0, 200);
  const actorOf = (ctx: ToolCtx, why: string): Actor => ({ by: ctx.src, why });
  const learnedLine = (r: { signal: number; cases: number; learned: number | null }) =>
    `\n已记成分拣纠错：信号 #${r.signal}${r.cases ? `，回放样本 ${r.cases} 条` : ""}${r.learned ? `，规则 #${r.learned}（下一批分拣就用，我可以在「学到的」里否掉）` : ""}`;

  registerTool({
    name: "event_resolve", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "按我刚说的改事件（events_query 里的 #id，可一次几条）：state done（我已经回了 / 办了）、dropped（误报、闲聊、不用跟进）；level 改级别；matter_id 换挂到别的事，null 摘下来。why 写我的原话。每条改动都有操作号，可以用 op_undo 撤销，回复里把操作号告诉我。我是在纠正分拣（「这个我回了」「这是闲聊」）时 learn 保持 true，会记成纠错样本和一条分拣规则；rule 可写一句从我的话里提炼的通用规则（写行为，不写人名以外的私事）。事情本身办完了、不是系统判错时 learn=false。",
    schema: z.object({
      event_ids: z.array(z.number().int().positive()).min(1).max(20),
      state: z.enum(["done", "dropped", "open", "seen"]).optional(),
      level: z.enum(LEVELS).optional(),
      matter_id: z.number().int().positive().nullable().optional().describe("换挂到这件事；null 摘下来"),
      why: z.string().min(1).max(500).describe("我的原话"),
      verdict: z.enum(VERDICTS).optional().describe("ignore 不该提 / already_replied 我回过了 / wrong_level / wrong_matter；不填按 state 推"),
      rule: z.string().max(300).optional(),
      learn: z.boolean().default(true),
    }),
    async exec(a, ctx) {
      if (a.state === undefined && a.level === undefined && a.matter_id === undefined) return "error: 至少要给 state、level 或 matter_id 之一";
      const whole = access(ctx) === "whole", by = actorOf(ctx, a.why);
      const ops: number[] = [], done: number[] = [], lines: string[] = [];
      for (const id of [...new Set(a.event_ids)]) {
        const e = one("SELECT id, domain FROM events WHERE id=?", id);
        if (!e) { lines.push(`- #${id}：没有这个事件`); continue; }
        if (!whole && e.domain === "personal") { lines.push(`- #${id}：私事，在我的私聊或客户端里改`); continue; }
        const mine: number[] = [];
        try {
          if (a.state || a.level) mine.push(eventAction(id, { state: a.state, level: a.level }, by));
          if (a.matter_id !== undefined) mine.push(moveEvent(id, a.matter_id, by));
        } catch (x) { lines.push(`- #${id}：${err(x)}`); }
        if (mine.length) {
          ops.push(...mine); done.push(id);
          const now = one("SELECT state, level, matter_id FROM events WHERE id=?", id)!;
          lines.push(`- #${id} → ${now.state} / ${LEVEL_ZH[now.level] ?? now.level}${now.matter_id ? ` / 事#${now.matter_id}` : ""}（操作 ${mine.map((o) => `#${o}`).join("、")}）`);
        }
      }
      let tail = "";
      const verdict: Verdict | undefined = a.verdict ?? (a.state === "dropped" ? "ignore" : a.state === "done" ? "already_replied"
        : a.matter_id !== undefined ? "wrong_matter" : a.level ? "wrong_level" : undefined);
      if (a.learn && verdict && done.length) {
        try { tail = learnedLine(recordCorrection(ctx.db, ctx.h.blobs, { verdict, eventIds: done, quote: a.why, rule: a.rule, opIds: ops, runId: ctx.run_id })); }
        catch (x) { tail = `\n（纠错没记上：${err(x)}）`; }
      }
      return `${done.length ? `改好了 ${done.length} 条，可以撤销（op_undo）：` : "没有改动："}\n${lines.join("\n")}${tail}`;
    },
  });

  registerTool({
    name: "matter_update", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "按我刚说的整理一件事：close 收掉（status done 办完 / dropped 放下，dropped 连带关掉还开着的事件，同类以后不再自动建）；merge 把它并进 target；attach 挂到主线 target 下；detach 从主线拆出来；rename 改名 title。why 写我的原话。有操作号，可以用 op_undo 撤销，告诉我操作号。我说这件事是误立的（「这是闲聊，不是要跟进的事」）时用 close + dropped，learn 保持 true，会记成分拣纠错；rule 同 event_resolve。",
    schema: z.object({
      action: z.enum(["close", "merge", "attach", "detach", "rename"]),
      matter_id: z.number().int().positive(),
      status: z.enum(["done", "dropped"]).optional().describe("close 用"),
      target: z.number().int().positive().optional().describe("merge 并进它 / attach 挂到它下面"),
      title: z.string().max(60).optional().describe("rename 用"),
      why: z.string().min(1).max(500).describe("我的原话"),
      rule: z.string().max(300).optional(),
      learn: z.boolean().default(true),
    }),
    async exec(a, ctx) {
      const whole = access(ctx) === "whole", by = actorOf(ctx, a.why);
      const m = one("SELECT id, title, domain FROM matters WHERE id=?", a.matter_id);
      if (!m) return `error: 没有事 #${a.matter_id}`;
      const t = a.target ? one("SELECT id, domain FROM matters WHERE id=?", a.target) : undefined;
      if (!whole && (m.domain === "personal" || t?.domain === "personal")) return "error: 私事在我的私聊或客户端里整理";
      // the events it held, taken before close moves them, for the lesson
      const evIds = a.action === "close" && a.status === "dropped"
        ? (() => { const f = familyIds(Number(m.id)); return f.length ? ctx.db.all<{ id: number }>(`SELECT id FROM events WHERE matter_id IN (${f.map(() => "?").join(",")}) ORDER BY ts LIMIT 20`, ...f).map((r) => Number(r.id)) : []; })()
        : [];
      let op = 0;
      try {
        switch (a.action) {
          case "close": if (!a.status) return "error: close 要带 status（done 或 dropped）"; op = closeMatter(Number(m.id), a.status, by); break;
          case "merge": if (!a.target) return "error: merge 要带 target"; op = mergeMatters([Number(m.id)], a.target, by); break;
          case "attach": if (!a.target) return "error: attach 要带 target"; op = attachMatters([Number(m.id)], a.target, by); break;
          case "detach": op = detachMatter(Number(m.id), by); break;
          case "rename": if (!a.title?.trim()) return "error: rename 要带 title"; op = renameMatter(Number(m.id), a.title, by); break;
        }
      } catch (x) { return `error: ${err(x)}`; }
      const after = one("SELECT status, title, parent_id, merged_into FROM matters WHERE id=?", m.id);
      let tail = "";
      if (a.learn && a.action === "close" && a.status === "dropped") {
        try { tail = learnedLine(recordCorrection(ctx.db, ctx.h.blobs, { verdict: "ignore", eventIds: evIds, matterId: Number(m.id), quote: a.why, rule: a.rule, opIds: [op], runId: ctx.run_id })); }
        catch (x) { tail = `\n（纠错没记上：${err(x)}）`; }
      }
      return `好了：事 #${m.id}「${after?.title ?? m.title}」${after?.status ? ` → ${after.status}` : ""}${after?.merged_into ? `（并进 #${after.merged_into}）` : after?.parent_id ? `（在 #${after.parent_id} 下）` : ""}，操作 #${op}，可以用 op_undo 撤销。${tail}`;
    },
  });

  registerTool({
    name: "op_undo", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "撤销一次事 / 事件的改动（event_resolve、matter_update 回复里的操作号，或客户端改动记录里的）。我说「改错了」「撤回刚才那个」时用。那次改动带来的分拣纠错规则会一起否掉。后面有操作动过同样的事时会被拒，先撤后面的。",
    schema: z.object({ op_id: z.number().int().positive(), why: z.string().max(300).optional() }),
    async exec(a, ctx) {
      const o = one("SELECT id, summary, touches_json, undone_at FROM matter_ops WHERE id=?", a.op_id);
      if (!o) return `error: 没有操作 #${a.op_id}`;
      if (o.undone_at) return `error: 操作 #${a.op_id} 已经撤销过了`;
      if (access(ctx) !== "whole") {
        const ids = (JSON.parse(String(o.touches_json ?? "[]")) as string[]).filter((t) => /^m\d+$/.test(t)).map((t) => Number(t.slice(1)));
        if (ids.length && one(`SELECT 1 FROM matters WHERE domain='personal' AND id IN (${ids.map(() => "?").join(",")})`, ...ids)) return "error: 动过私事的操作在我的私聊或客户端里撤";
      }
      try { undoOp(a.op_id, ctx.src); } catch (x) { return `error: ${err(x)}`; }
      const w = withdrawCorrection(ctx.db, a.op_id, { by: ctx.src, agentHome: ctx.h.agentHome });
      return `撤销了操作 #${a.op_id}：${o.summary ?? ""}${w.vetoed || w.cases ? `\n它带来的分拣纠错一起撤了（规则 ${w.vetoed} 条，样本 ${w.cases} 条）` : ""}`;
    },
  });

  registerTool({
    name: "outlook_submit", level: "L1", readOnly: false, cols: { typed: true, system: true, others: false },
    description: "写下前瞻条目（day 最多 1 条；week / month / matter 每段最多 3 条）。写下即冻结，下一次复盘时拿出来回看。按 skills/outlook/SKILL.md 写。",
    schema: z.object({
      horizon: z.enum(["day", "week", "month", "matter"]), period: z.string().max(20).describe("day 2026-11-18 · week 2026-W47 · month 2026-11 · matter matter:3"),
      items: z.array(z.object({
        text: z.string().min(1).max(400), why_refs: z.array(z.string().max(200)).max(8).default([]).describe("matter:3、outlook:12、habit:5、note:8、approval:20，或一句事实"),
        look_for: z.string().max(300).optional(), revisit_at: z.string().max(20).optional().describe("YYYY-MM-DD"),
      })).min(1).max(3),
    }),
    async exec(a, ctx) {
      if (!periodOk(a.horizon, a.period)) return `error: ${a.horizon} 的 period 要像 ${{ day: "2026-11-18", week: "2026-W47", month: "2026-11", matter: "matter:3" }[a.horizon]}`;
      const ids = submitOutlook({ horizon: a.horizon, period: a.period, items: a.items, runId: ctx.run_id, lane: ctx.lane,
        matterId: a.horizon === "matter" ? Number(a.period.slice(7)) : undefined });
      return `记下了：前瞻 ${ids.map((i) => `#${i}`).join("、")}（写下后不改）`;
    },
  });

  registerTool({
    name: "outlook_revisit", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "回看一条前瞻时我的感受（我的原话；「没什么感觉」「还看不出来」也算）。只追加，不改前瞻本身。",
    schema: z.object({ outlook_id: z.number().int().positive(), text: z.string().min(1).max(2000), feeling: z.enum(["resonant", "neutral", "not_yet"]).optional() }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "前瞻回看");
      if (no) return no;
      revisitOutlook(a.outlook_id, { text: a.text, feeling: a.feeling, src: ctx.src, runId: ctx.run_id });
      return `记下了（前瞻 #${a.outlook_id} 的回看）`;
    },
  });

  registerTool({
    name: "lens_reading", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: `请一门镜头看一看（内置八字 bazi、紫微 ziwei、六爻 liuyao 确定性排盘，本机离线执行器在线时走深度解读，否则立即给出本地排盘初解并落账）。镜头：${Object.entries(LENSES).map(([k, d]) => `${k}=${d.zh}（${Object.entries(d.methods).map(([m, v]) => `${m}: ${v.zh}`).join("；")}）`).join(" · ")}。我要看时用，或起局时我想为这件事起一卦。cast / zhanbu：一件具体的事一次（渎则不告），事情本身变了才再看（changed_because）。可选 cast_method（六爻起卦方式：${Object.keys(CAST_METHODS).join("/")}）与 revisit_at（YYYY-MM-DD 约定回看日期）。day / week / month / year 可带 period；定时任务每段已经看过一次，先用 readings_query 查。要生辰的方法用 self_profile 里的；缺什么在私聊里问我。`,
    schema: z.object({
      lens: z.enum(["bazi", "ziwei", "liuyao"]).or(z.string().max(40)),
      method: z.string().max(40).optional(),
      question: z.string().min(4).max(1000).describe("具体的事，尽量用我的话"),
      matter_id: z.number().int().positive().optional(),
      horizon: z.enum(["year", "month", "week", "day"]).optional(),
      period: z.string().max(20).optional(),
      cast_method: z.enum(["dayan", "coins", "time", "random"]).optional().describe("六爻起卦方法"),
      revisit_at: z.string().regex(/^\d{4}-\d{2}-\d{2}$/).optional().describe("约定回看日期 YYYY-MM-DD"),
      changed_because: z.string().max(300).optional(),
    }),
    async exec(a, ctx) {
      try {
        const id = requestReading({
          lens: a.lens, method: a.method, question: a.question, matterId: a.matter_id,
          horizon: a.horizon, period: a.period, castMethod: a.cast_method, revisitAt: a.revisit_at,
          mode: "auto", changedBecause: a.changed_because,
          originLane: ctx.lane, originTurn: JSON.stringify(ctx.turn), requestedBy: "owner",
        });
        const row = one("SELECT * FROM readings WHERE id=?", id);
        if (row?.status === "done") {
          const text = guardText(access(ctx), readingText(row, access(ctx) === "whole"));
          return `已写入解读账本（本地排盘初解，写下后不改）：\n\n${text}`;
        }
        return `已排上：解读 #${id}，结果会回到这个对话。先跟我说一声在看，不要编结果。`;
      } catch (e) {
        if (e instanceof LensRefused) return `error: ${e.message}`;
        throw e;
      }
    },
  });

  registerTool({
    name: "readings_query", level: "L0", readOnly: true, cols: { typed: true, system: true, others: false },
    description: "查解读账本：以前镜头的看法（当时写下的原文）和我回看时说的话。可按 lens、period（2026-12 / 2026-W49 / 2026-12-03）或事筛。full=true 整份给（只在我的私聊和客户端）。",
    schema: z.object({
      lens: z.string().max(40).optional(), period: z.string().max(20).optional(), matter_id: z.number().int().positive().optional(),
      limit: z.number().int().min(1).max(30).default(10), full: z.boolean().default(false),
    }),
    async exec(a, ctx) {
      const acc = access(ctx);
      const text = readingsQuery({ lens: a.lens, period: a.period, matterId: a.matter_id, limit: a.limit, full: a.full && acc === "whole" });
      return guardText(acc, text) || "（没有）";
    },
  });

  registerTool({
    name: "reading_revisit", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "回看一条镜头看法时我的感受（「有感应」「没什么感觉」「还看不出来」或一段话都算）。只记我的话；不替我下结论，不打分。claim_idx = 哪一条到时回看。",
    schema: z.object({ reading_id: z.number().int().positive(), claim_idx: z.number().int().nonnegative().optional(), text: z.string().min(1).max(2000).describe("我的原话"),
      feeling: z.enum(["resonant", "neutral", "not_yet"]).optional() }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "解读回看");
      if (no) return no;
      revisitReading(a.reading_id, { claimIdx: a.claim_idx ?? null, text: a.text, feeling: a.feeling, src: ctx.src, runId: ctx.run_id });
      return `记下了（解读 #${a.reading_id} 的回看）`;
    },
  });

  registerTool({
    name: "crosscheck_submit", level: "L1", readOnly: false, cols: { typed: true, system: true, others: false },
    description: `互参（§参2）：把几面放在一起对照，写进互参账本，写下即冻结。几面都可选，有什么、有用才拿：${SLOTS.join(" / ")}（facts 事实与时间线，ai 只凭事实的推理，lens 镜头看法（reading_ids），body 身体，others 他人原话，mine 我的话）。refs 写出处（matter:3、reading:12、body:5、msg:…、note:8）。agreements 对得上的、divergences 对不上的（最值得看）、blind_spots 缺了哪一面（老实写，不借机提议开新信息源或放宽权限）、suggestion 一小步或问我的一个问题。说不清的放 disputes（A 出处日期 对 B 出处日期），不投票。在起局、前瞻、复盘、事收里用，或我让你合起来看看时用；不占主动消息额度，大多时候不用端给我。`,
    schema: z.object({
      kind: z.enum(CROSSCHECK_KINDS), matter_id: z.number().int().positive().optional(), outlook_id: z.number().int().positive().optional(),
      person_id: z.number().int().positive().optional(), question: z.string().max(1000).optional(),
      sources: z.array(z.object({ slot: z.enum(SLOTS), refs: z.array(z.string().max(120)).max(30).default([]) })).min(1).max(6),
      reading_ids: z.array(z.number().int().positive()).max(10).optional(),
      agreements: z.string().max(4000).optional(), divergences: z.string().max(4000).optional(), blind_spots: z.string().max(2000).optional(),
      suggestion: z.string().max(1000).optional(),
      disputes: z.array(z.object({
        a: z.object({ ref: z.string().max(120), date: z.string().max(20).optional() }), b: z.object({ ref: z.string().max(120), date: z.string().max(20).optional() }),
        note: z.string().max(300).optional(),
      })).max(20).optional(),
    }),
    async exec(a, ctx) {
      const id = submitCrosscheck({ kind: a.kind, matterId: a.matter_id, outlookId: a.outlook_id, personId: a.person_id, question: a.question,
        sources: a.sources, readingIds: a.reading_ids, agreements: a.agreements, divergences: a.divergences, blindSpots: a.blind_spots,
        suggestion: a.suggestion, disputes: a.disputes, runId: ctx.run_id });
      return `记下了：互参 #${id}（写下后不改，回看由我来）`;
    },
  });

  registerTool({
    name: "crosscheck_revisit", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "回看一条互参时我的感受：resonant 有感应 / neutral 没什么感觉 / not_yet 还看不出来，加我的原话。只追加。",
    schema: z.object({ crosscheck_id: z.number().int().positive(), feeling: z.enum(["resonant", "neutral", "not_yet"]), text: z.string().max(2000).optional() }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "互参回看");
      if (no) return no;
      revisitCrosscheck(a.crosscheck_id, { feeling: a.feeling, text: a.text });
      return `记下了（互参 #${a.crosscheck_id} 的回看）`;
    },
  });

  registerTool({
    name: "review_submit", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "聊完（或我不想聊）后给复盘落档。owner_words = 我的原话（没聊就空着：记成未聊，绝不替我写）。agent_notes 只在聊过之后写。noticings：提到的每条习气 / 节律以及谁先看见（记成我先看见要引我的原话）。按 skills/review/SKILL.md 写。",
    schema: z.object({
      kind: z.enum(["day", "week", "month", "matter"]), period: z.string().max(20).describe("day 2026-11-18 · week 2026-W47 · month 2026-11 · matter matter:3"),
      matter_id: z.number().int().positive().optional(), facts: z.string().min(1).max(6000).describe("事实初稿，按我的更正改过"),
      owner_words: z.array(z.string().max(2000)).max(40).default([]), agent_notes: z.string().max(3000).optional(),
      noticings: z.array(z.object({
        item_id: z.number().int().positive().optional().describe("self_list 里的 id"), item_text: z.string().min(1).max(300),
        who: z.enum(["owner", "agent"]), prompted: z.boolean().default(false).describe("是你开放式地问了之后我说的（仍算我的）"),
        quote: z.string().max(500).optional().describe("who=owner 时：owner_words 里我的那句"),
      })).max(12).default([]),
      questions: z.array(z.object({ q: z.string().max(300), response: z.enum(["talked", "short", "declined", "none"]) })).max(10).default([]),
    }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "复盘");
      if (no) return no;
      if (!periodOk(a.kind, a.period)) return `error: ${a.kind} 的 period 要像 ${{ day: "2026-11-18", week: "2026-W47", month: "2026-11", matter: "matter:3" }[a.kind]}`;
      const r = submitReview({ kind: a.kind, period: a.period, matterId: a.matter_id ?? (a.kind === "matter" ? Number(a.period.slice(7)) : undefined), facts: a.facts,
        ownerWords: a.owner_words, agentNotes: a.agent_notes, noticings: a.noticings, questions: a.questions, runId: ctx.run_id });
      return `复盘 #${r.id} 落档：${r.rel}${a.owner_words.length ? "" : "（未聊）"}${r.hints.length ? `\n\n${r.hints.join("\n")}` : ""}`;
    },
  });

  registerTool({
    name: "self_list", level: "L0", readOnly: true, cols: { typed: true, system: "self-items", others: false },
    description: "列出习气和节律条目，带 id 和状态（candidate 候选 / endorsed 认可 / seeing_off 送一程 / faded 淡了 / let_go 放下 / dropped 不认）。前瞻、起局、复盘只引用认可的；送一程的只在我问时提；淡了的不再引用；放下的除非我自己提起，不提。",
    schema: z.object({ kind: z.enum(["habit", "rhythm"]).optional(), status: z.array(z.enum(["candidate", "endorsed", "seeing_off", "dropped", "faded", "let_go"])).optional() }),
    async exec(a) { return selfItemsText({ kind: a.kind, statuses: a.status }); },
  });

  registerTool({
    name: "self_mark", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "改一条习气 / 节律的状态，只在我本人在这场对话里这么说时（「这条我认」→ endorsed，「这条不对」→ dropped 不认，「这条放下」「不用再背着了」→ let_go，「先放着」→ candidate；送一程后「还是提醒我吧」→ endorsed；淡了的「还在」→ endorsed；放下的只有「恢复」才回到 endorsed）。不认是看错了；放下是也许对，但我选择不再背着。",
    schema: z.object({ id: z.number().int().positive(), status: z.enum(["endorsed", "dropped", "candidate", "let_go"]), owner_quote: z.string().min(1).max(500).describe("我要这么改的原话"), note: z.string().max(300).optional() }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "习气 / 节律的状态");
      if (no) return no;
      return markSelfItem(a.id, a.status, a.note ? `${a.note}；我说：${a.owner_quote}` : `我说：${a.owner_quote}`, ctx.src);
    },
  });

  registerTool({
    name: "self_candidate", level: "L1", readOnly: false, cols: { typed: true, system: "self-items", others: false },
    description: "提一条习气或节律候选，或给已有的加证据（带 id）。写行为，不写性格（「这三次……」，不是「你是个……的人」）。证据：review:N、note:N、approval:N、msg:<id> 或 journal/YYYY-MM-DD.md:行。有我自己的原话一条就够；从记录推断的至少 2 条。只有我能认可，你只能提。",
    schema: z.object({
      id: z.number().int().positive().optional(), kind: z.enum(["habit", "rhythm"]), text: z.string().min(4).max(300),
      evidence: z.array(z.string().max(200)).min(1).max(12), reason: z.string().min(1).max(200), side: z.enum(["drain", "nourish"]).optional(),
    }),
    async exec(a) {
      if (/你是(个|一个)?.{0,10}的人|性格|人格|天生/.test(a.text)) return "error: 写行为（什么时候、发生了什么、多常见），不写性格";
      let ownerSaid = false;
      for (const ref of a.evidence) {
        const m = /^(review|note|approval|msg):(.+)$/.exec(ref.trim());
        if (!m) {
          if (!/^journal\/\d{4}-\d{2}-\d{2}\.md(:\d+)?$/.test(ref.trim())) return `error: 看不懂的证据：${ref}`;
          // W5d: a journal line I typed is my own words (§读1.3, the same rule dream uses)
          if (/:\d+$/.test(ref.trim())) { try { if (OWNER_SRC.test(resolveCite(ref).src)) ownerSaid = true; } catch (e) { return `error: ${(e as Error).message}`; } }
          continue;
        }
        const key = m[2]!;
        if (m[1] === "review") { const r = one("SELECT owner_words_json FROM reviews WHERE id=?", Number(key)); if (!r) return `error: 没有 ${ref}`; if ((JSON.parse(r.owner_words_json ?? "[]") as unknown[]).length) ownerSaid = true; }
        if (m[1] === "note") { const r = one("SELECT src FROM life_notes WHERE id=?", Number(key)); if (!r) return `error: 没有 ${ref}`; if (String(r.src).startsWith("owner@")) ownerSaid = true; }
        if (m[1] === "approval") { const r = one("SELECT revise_notes FROM approvals WHERE id=?", key); if (!r) return `error: 没有 ${ref}`; if (r.revise_notes) ownerSaid = true; }
        if (m[1] === "msg") { const r = one("SELECT sender_kind FROM messages WHERE id=?", key); if (!r) return `error: 没有 ${ref}`; if (r.sender_kind === "owner") ownerSaid = true; }
      }
      if (!ownerSaid && !a.id && a.evidence.length < 2) return "error: 从记录推断的至少要 2 条证据（或者有我自己的原话）";
      const id = upsertCandidate({ id: a.id, kind: a.kind, text: a.text, evidence: a.evidence, ownerSaid, side: a.side ?? null });
      return `好了，条目 #${id}（候选，等我认）`;
    },
  });

  registerTool({
    name: "self_profile", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: `读或改我的出生信息和镜头设置（config/self.yaml），在我的私聊或客户端、我要时用。get 看现在的。set 只改你传的；排盘要日期、时间、性别和经度（place 写已知城市会自动填经度和时区），被拒时会列出缺什么、哪里不对，照着问我。改了会生成新的 profile_version，以前的看法照原样留着。rollback 用 history 里的 sha 放回旧版本。每次改动都是一次 git 提交。lenses.<lens>.cast：${Object.entries(CAST_METHODS).map(([k, v]) => `${k}=${v}`).join("，")}；"" 清掉。`,
    schema: z.object({
      action: z.enum(["get", "set", "rollback"]),
      birth: z.object({
        date: z.string().max(10).optional().describe("1990-05-09，按 calendar 的历法"), time: z.string().max(5).optional().describe("24 小时制，09:40"),
        calendar: z.enum(["solar", "lunar"]).optional(), leap_month: z.boolean().optional(), gender: z.enum(["male", "female"]).optional(),
        place: z.string().max(60).optional(), longitude: z.number().optional(), timezone: z.number().int().optional(),
        shichen: z.string().max(20).optional().describe("传统十二时辰（如 chen / 辰时）"),
        birth_time_uncertain: z.boolean().optional().describe("出生时间不确定标记"),
      }).optional(),
      clear: z.array(z.enum(["place", "timezone", "leap_month", "calendar", "shichen", "birth_time_uncertain"])).default([]).describe("要去掉的出生信息字段"),
      clear_birth: z.boolean().default(false).describe("整份去掉出生信息；只在我这么说时"),
      lenses: z.record(z.string(), z.object({ enabled: z.boolean().optional(), cast: z.enum(["", ...Object.keys(CAST_METHODS)] as [string, ...string[]]).optional(), notes: z.string().max(500).optional() })).optional(),
      sha: z.string().max(40).optional().describe("rollback 用"),
    }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "出生信息和镜头设置");
      if (no) return no;
      const show = async (head = "") => { const f = await profileForm(); return profileText(f.values as Record<string, any>, f.hash, f.history, head); };
      if (a.action === "get") return show();
      const said = (r: { changed: boolean }) => (r.changed ? "改好了，可以回滚。以前的看法不动。\n" : "没有变化。\n");
      if (a.action === "rollback") {
        if (!a.sha) return "error: rollback 要带 sha（get 里的历史）";
        return show(said(await rollbackProfile(ctx.db, a.sha, { source: "chat", actor: `run:${ctx.run_id}`, ack: [] })));
      }
      const values: Record<string, unknown> = {};
      if (a.clear_birth) values.birth = null;
      else if (a.birth || a.clear.length) values.birth = { ...(a.birth ?? {}), ...Object.fromEntries(a.clear.map((k) => [k, null])) };
      if (a.lenses) {
        for (const id of Object.keys(a.lenses)) if (!LENSES[id]) return `error: 没有这门镜头：${id}`;
        values.lenses = Object.fromEntries(Object.entries(a.lenses).map(([id, p]) => [id, {
          ...(p.enabled !== undefined ? { enabled: p.enabled } : {}),
          ...(p.cast !== undefined || p.notes !== undefined ? { profile: { ...(p.cast !== undefined ? { cast: p.cast } : {}), ...(p.notes !== undefined ? { notes: p.notes } : {}) } } : {}),
        }]));
      }
      if (!Object.keys(values).length) return "error: set 要带 birth、clear、clear_birth 或 lenses";
      const cur = await profileForm();
      return show(said(await saveProfileForm(ctx.db, { values, hash: cur.hash, ack: [] }, { source: "chat", actor: `run:${ctx.run_id}` })));
    },
  });

  registerTool({
    name: "self_page", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "self/ 下我自己的页面（功课、笔记、镜头心得、命盘、复盘……），以及根目录的 VOICE.md（跟我说话的口吻，§寸7），在我的私聊或客户端、我要时用。list 看目录；read 读整个文件（长的分段，照提示的 offset 接着读），原样给我看；write 写 .md 页面（replace 或 append）；history；rollback 回到 history 里的 sha。每次写都是单独的 git 提交。VOICE.md 只在我点头或亲口要你改口吻时写，只写怎么说话（依据只记 readings id 和我原话的日期），最多 3000 字，写完告诉我改了哪条和版本号。会被拒的：根目录其他文件、habits.md / rhythms.md（生成的，用 self_mark）、charts/ 和 outlooks/（冻结）、reviews/（review_submit 落档）、body/（身体页改）。",
    schema: z.object({
      action: z.enum(["list", "read", "write", "history", "rollback"]), path: z.string().max(300).default("self").describe("self/ 下，比如 self/practice.md；或者 VOICE.md"),
      text: z.string().max(100_000).optional(), mode: z.enum(["replace", "append"]).default("replace"), offset: z.number().int().min(0).default(0), sha: z.string().max(40).optional(),
    }),
    // the guards see the path too (selfGuard), on top of the whole-turn check in exec
    touches: (a) => (a.action === "write" || a.action === "rollback" ? { write: [a.path] } : { read: [a.path] }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "self/ 的页面");
      if (no) return no;
      const o = { source: "chat" as const, actor: `run:${ctx.run_id}` };
      if (a.action === "list") return listSelfText(a.path);
      if (a.action === "read") return readSelfText(a.path, a.offset);
      if (a.action === "history") return selfHistoryText(a.path);
      if (a.action === "rollback") return a.sha ? restoreSelfPage(a.path, a.sha, o) : "error: rollback 要带 sha（history 里的）";
      if (a.text === undefined) return "error: write 要带 text";
      const r = await writeSelfPage(a.path, a.text, { mode: a.mode, ...o });
      return r.changed ? `写好了 ${r.page.path}（版本 ${r.sha}，可以回滚）` : `${r.page.path} 没有变化`;
    },
  });

  registerTool({
    name: "body_note", level: "L1", readOnly: false, cols: { typed: true, system: false, others: false },
    description: "身体记录里的一句话（§读5.2）：我说的身体感受或症状（「这两天睡不好」「膝盖又疼了」），尽量用我的原话。只记，不诊断。",
    schema: z.object({ kind: z.enum(["note", "symptom"]).default("note"), summary: z.string().min(1).max(1000), date: z.string().regex(/^\d{4}-\d{2}-\d{2}$/).optional() }),
    async exec(a, ctx) {
      const no = wholeOnly(ctx, "身体记录");
      if (no) return no;
      const r = addBodyNote({ kind: a.kind, summary: a.summary, date: a.date });
      return `记下了（身体记录 #${r.id}）`;
    },
  });

  registerTool({
    name: "suggest", level: "L1", readOnly: false, cols: { typed: true, system: true, others: false },
    description: "给我提一条建议：你想到我可能想做的一件事。每天最多几条（gate.yaml push.suggestions），我说过不要了的不再提（换个说法也算同一条）。text 说要做什么，why_now 为什么是现在，opener 是我点「去做」时替我说的第一句话。会进客户端的建议页，并推一条。",
    schema: z.object({
      text: z.string().min(1).max(1000), why_now: z.string().max(500).optional(), opener: z.string().max(2000).optional(),
      domain: z.enum(["work", "personal"]).default("work"), matter_id: z.number().int().positive().optional(), refs: z.array(z.string().max(120)).max(20).optional(),
    }),
    async exec(a, ctx) {
      const r = suggest({ text: a.text, whyNow: a.why_now, opener: a.opener, domain: a.domain, matterId: a.matter_id, refs: a.refs, runId: ctx.run_id });
      return `提了：建议 #${r.id}`;
    },
  });
}
