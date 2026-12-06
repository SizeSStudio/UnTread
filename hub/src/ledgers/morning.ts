// The morning brief's facts (§触1.1, §觉2), ported from core/src/digest.ts morningText, and the 今天 view next to it
// (GET /api/v1/morning). core held quota-capped messages in kv and merged them in here; the hub's push queue does
// that now (night rows → morningFacts), so that part isn't ported. Dream's diff line belongs to memory/dream (W5b).
import type { MorningRes } from "../../../protocol/api/ledgers.ts";
import { KbCapability } from "../../../protocol/node/kb.ts";
import { all, db, one } from "../db/ambient.ts";
import { jobsConf } from "../config/load.ts";
import { localNow, localStamp } from "../time.ts";
import { easeView, headSeq } from "../api/views.ts";
import { outlookView, readingView, timerView } from "../api/ledger-views.ts";
import { ruleOf } from "../push/table.ts";
import { periodReadingsText } from "../lens/lens.ts";
import { redact } from "../tools/redact.ts";
import { matterReviewConf } from "./conf.ts";
import { eventsMorningText } from "./events.ts";
import { MAIN_OPEN, OPEN_MATTER } from "./matters.ts";
import { morningOutlookText } from "./reflect.ts";
import { dateMs, startOfDay, today } from "./life.ts";
import { tidyPending } from "./tidy.ts";

const DAY = 86400_000;
const list = (xs: string[]) => (xs.length ? xs.map((x) => `- ${x}`).join("\n") : "（无）");

function hasOnlineKb(): boolean {
  try {
    for (const r of all("SELECT status, extra_json FROM nodes WHERE status = 'online' AND extra_json IS NOT NULL")) {
      const extra = JSON.parse(String(r.extra_json)) as { kb?: unknown };
      const parsed = KbCapability.safeParse(extra?.kb);
      if (parsed.success && parsed.data.ready) return true;
    }
  } catch { /* ignore */ }
  return false;
}

/** The ledgers' half of the brief (push's half is morningFacts). Text for the main agent, not for me directly. */
export function morningText(now = Date.now()): string {
  const sod = startOfDay(now);
  const appr = all("SELECT id, title, ts FROM approvals WHERE status='pending' ORDER BY id");
  // the hub's tasks have no `question` (core's did): a task's question is its open approval, listed above
  const tasks = all("SELECT id, status, goal FROM tasks WHERE status NOT IN ('done','failed','cancelled') ORDER BY ts");
  const done = all("SELECT id, status, goal FROM tasks WHERE ended>=? AND status IN ('done','failed') ORDER BY ended", now - DAY);
  const fus = all("SELECT id, due_at, note FROM timers WHERE kind='followup' AND status='pending' AND due_at < ? ORDER BY due_at", sod + DAY);
  const matters = all(`SELECT id, title, status, (SELECT COUNT(*) FROM matters k WHERE k.parent_id=matters.id AND k.${OPEN_MATTER}) kids FROM matters WHERE ${MAIN_OPEN} ORDER BY id`);
  const fyiSources = all(
    `SELECT id, ts, source, place, actor, topic, summary FROM events
     WHERE ts >= ? AND matter_id IS NULL AND level = 'fyi' AND state <> 'dropped' AND (domain IS NULL OR domain = 'work')
     ORDER BY ts DESC, id DESC LIMIT 8`,
    now - DAY,
  );
  const y = localStamp(now - DAY).slice(0, 10);
  const cost = Number(one("SELECT COALESCE(SUM(cost),0) c FROM usage WHERE ts>=? AND ts<?", sod - DAY, sod)?.c ?? 0);
  const lens = periodReadingsText(today(now));
  const tidy = tidyPending();
  const kbOnline = hasOnlineKb();
  const fyiBlock = fyiSources.length
    ? `\n## 过去 24 小时其他信息源抓取（含 fyi 邮件/同步，最多 8 条）\n${list(fyiSources.map((e) => {
        const loc = [e.place, e.actor].filter(Boolean).join(" · ");
        const topic = e.topic ? `「${e.topic}」` : "";
        return `[${e.source}]${topic}${loc ? ` ${loc}` : ""}：${redact(String(e.summary ?? "")).slice(0, 120)}`;
      }))}`
    : "";
  const kbHint = kbOnline
    ? "当前 ut-kb 联邦知识库在线，可按需调用 kb_recent(days=2) 或 kb_timeline(limit=10) 核对近期项目与文档动向（遵循 work_only 范围与外部不可信语料围栏）。"
    : "若 ut-kb 联邦知识库在线，可按需调用 kb_recent(days=2) 或 kb_timeline(limit=10) 核对近期项目与文档动向。";
  return `## 等我批的审批（${appr.length}）
${list(appr.map((a) => `#${a.id} ${a.title ?? ""}（${localStamp(a.ts).slice(5)}）`))}
## 没结束的任务（${tasks.length}）
${list(tasks.map((t) => `#${t.id} ${t.status}：${String(t.goal ?? "").slice(0, 60)}`))}
## 过去 24 小时结束的任务
${list(done.map((t) => `#${t.id} ${t.status === "done" ? "完成" : "失败"}：${String(t.goal ?? "").slice(0, 60)}`))}
## 今天到点的提醒
${list(fus.map((f) => `${localStamp(f.due_at).slice(11)} ${f.note ?? ""}`))}
## 进行中的事
${list(matters.map((m) => `#${m.id} ${m.title}（${m.status}${m.kids ? `，下面 ${m.kids} 件子事` : ""}）`))}
${eventsMorningText(now - DAY)}${fyiBlock}
## 昨天（${y}）模型花费
$${cost.toFixed(2)}
${tidy ? `## 事的整理\n${tidy} 条等我看（在客户端）\n` : ""}
${lens ? `## 今日一卦（镜头，今早写进解读账本的原文）\n${lens}\n\n` : ""}${morningOutlookText()}

现在 ${localNow(now)}
写法：简短，先说要紧的（要我拍板的、等我回的、今天到点的）；按事说，不按群说；没有就一两句问候带过，不要硬凑。${matterReviewConf().on ? "「事的整理」最多提一句，不要复述内容，也不要替我决定。" : "反复出现的话头只提一句「要不要起个局」，我说要再 matter_open(topic=…)。"}${kbHint}只用上面的事实（及工具核实结果），不编造。${lens ? "今日一卦已单独推送深度精读版，早报里不再重复展开（若已出结果最多一句话带过或略过；若还没出来或失败了提一句即可）。" : ""}今日留意放最后，最多 1 条，没有就不写。`;
}

/** GET /api/v1/morning — what the 今天 view shows next to the brief. Counts are computed on read. */
export function morningView(blobs: string, date = today()): Omit<MorningRes, "seq"> & { seq: number } {
  const d = db();
  const from = dateMs(date), to = dateMs(date, true);
  const jobs = Object.entries(jobsConf()).filter(([, j]) => j?.do === "morning").map(([n]) => n);
  const ev = jobs.length
    ? one(`SELECT lane, run_id, ts FROM inbox WHERE source='job' AND (${jobs.map(() => "source_msg_id LIKE ?").join(" OR ")}) AND ts BETWEEN ? AND ? ORDER BY id DESC LIMIT 1`,
      ...jobs.map((n) => `${n}:%`), from, to)
    : undefined;
  let brief: MorningRes["brief"] = null;
  if (ev?.run_id) {
    const t = one("SELECT id FROM threads WHERE lane=?", ev.lane);
    const item = one("SELECT id, ts FROM run_items WHERE run_id=? ORDER BY id DESC LIMIT 1", ev.run_id);
    brief = { run_id: String(ev.run_id), thread_id: t ? String(t.id) : null, item_ref: item ? `item:${item.id}` : null, ts: Number(item?.ts ?? ev.ts) };
  }
  const night = all("SELECT cat, COUNT(*) n FROM push_queue WHERE state='night' GROUP BY cat ORDER BY cat");
  return {
    seq: headSeq(d),
    date,
    brief,
    readings: all("SELECT * FROM readings WHERE horizon='day' AND period=? ORDER BY id", date).map((r) => readingView(d, blobs, r)),
    outlooks: all("SELECT * FROM outlooks WHERE horizon='day' AND period=? ORDER BY id", date).map((r) => outlookView(d, r)),
    ease: easeView(one("SELECT v FROM kv WHERE k = 'ease'")),
    night: night.filter((r) => ruleOf(String(r.cat)).replay).map((r) => ({ cat: String(r.cat), n: Number(r.n) })),
    // 知道就好: night rows that aren't replayed, they wait in the client's inbox
    fyi: night.filter((r) => !ruleOf(String(r.cat)).replay).reduce((s, r) => s + Number(r.n), 0),
    tidy_pending: tidyPending(),
    suggestions_new: Number(one("SELECT COUNT(*) n FROM suggestions WHERE status='new'")?.n ?? 0),
    timers: all("SELECT * FROM timers WHERE kind='followup' AND status='pending' AND due_at BETWEEN ? AND ? ORDER BY due_at", from, to)
      .map((r) => timerView(r)).filter((t): t is NonNullable<typeof t> => !!t),
  };
}
