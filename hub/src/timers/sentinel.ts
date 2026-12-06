// Sentinel (§底4.2, 03 「timers 和 Sentinel」), ported from core/src/sentinel.ts: pure code, no model. Every 5 minutes it
// looks for things that need me and sends one fixed-template alert. Each key re-fires at most every `again` (default
// 6 h); a condition that clears drops its key, so the next failure alerts again.
//
// Changes from core: alerts go through an injected sink (03: push `alert_ops` / `alert_security`; until push lands,
// notify.admin), not a hard-coded Feishu chat; the user-identity probe is injected (it lives in the Feishu plugin);
// the backup check reads backup-staging/ (W1c backup.ts). The off-site pull check waits for backup sync to nodes.
import { existsSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { BACKUP_RE } from "../backup.ts";
import { all, db, kvGet, kvSet, one } from "../db/ambient.ts";
import { home } from "../home.ts";
import { quietConf } from "../ledgers/conf.ts";
import { log } from "../log.ts";
import * as notify from "../notify.ts";
import { holdNotice, IMPORT_SRC, importActive } from "../import/quiet.ts";
import { localMidnight, localStamp } from "../time.ts";

const EVERY_MS = 5 * 60_000;
const H = 3600_000;
const STALE_TASK_MS = 20 * 60_000;

export type TaskStaleKind = "waiting_node" | "interrupted" | "waiting_card" | "stuck_running";

export interface Finding {
  key: string; text: string; again?: number; cat?: "alert_ops" | "alert_security";
  /** Optional structured classification (e.g. 4-state task staleness). */
  kind?: TaskStaleKind | "db_rollback" | "db_quick_check";
  /** whoever found it already told me then: that counts as the alert, and `again` runs from it */
  told?: number;
}
export type AlertSink = (cat: "alert_ops" | "alert_security", text: string) => void | Promise<void>;

export interface SentinelOpts {
  /** false when the user identity (lark-cli) isn't authorized; omitted = not checked (no Feishu) */
  userReady?: () => Promise<boolean>;
  alert?: AlertSink;
  now?: () => number;
}

export async function checks(o: SentinelOpts = {}): Promise<Finding[]> {
  const now = o.now?.() ?? Date.now(), out: Finding[] = [];
  // SQLite WAL silent-rollback / unclean-startup quick_check anomalies (db.ts)
  const curDb = db();
  if (curDb.rollbackInfo) {
    const rb = curDb.rollbackInfo;
    out.push({
      key: `db.rollback.${rb.expected.count}`,
      again: 24 * H,
      cat: "alert_security",
      kind: "db_rollback",
      text: `检测到 SQLite 数据库回退（期望标记 #${rb.expected.count}，当前 ${rb.found ? `#${rb.found.count}` : "无"}）${rb.walBackupPath ? "，已备份原 WAL" : ""}，请立即核查磁盘与备份。`,
    });
  }
  if (curDb.quickCheckResult && !curDb.quickCheckResult.ok) {
    out.push({
      key: "db.quick_check",
      again: 12 * H,
      cat: "alert_ops",
      kind: "db_quick_check",
      text: `SQLite 启动快速检查异常：${curDb.quickCheckResult.messages.slice(0, 2).join("；")}`,
    });
  }
  // approvals waiting a long time (expiry itself belongs to approvals)
  for (const a of all("SELECT id, title, ts, expires_at FROM approvals WHERE status='pending' AND ts < ?", now - 2 * H))
    out.push({ key: `appr.${a.id}`, again: 24 * H,
      text: `审批 #${a.id}「${a.title ?? ""}」等了 ${Math.round((now - a.ts) / H)} 小时${a.expires_at ? `，${localStamp(a.expires_at).slice(5, 16)} 过期` : ""}。` });
  // conversational runs that look stuck (node tasks are watched through tasks.last_output_at)
  for (const r of all("SELECT id, lane, role, started FROM runs WHERE status='running' AND COALESCE(role,'') <> 'task' AND started < ?", now - 20 * 60_000))
    out.push({ key: `run.${r.id}`, text: `一轮对话（${r.role ?? "?"}，${r.lane ?? "?"}）跑了 ${Math.round((now - r.started) / 60_000)} 分钟还没结束，可能卡住了。` });
  // 4-state task staleness classification:
  // 1) waiting_node (or running on an offline/non-online node)
  // 2) interrupted (awaiting resume or cancel)
  // 3) waiting (aged pending approval/question card or orphaned waiting state)
  // 4) truly stuck online running
  const taskRows = all(
    `SELECT t.id, t.status, t.node, t.attempt, t.last_output_at, t.started, t.ts, n.status AS node_status
       FROM tasks t
       LEFT JOIN nodes n ON n.device_id = t.node
      WHERE t.status IN ('waiting_node', 'interrupted', 'waiting', 'running')`,
  );
  for (const t of taskRows) {
    const refTs = Number(t.last_output_at ?? t.started ?? t.ts ?? now);
    const ageMs = Math.max(0, now - refTs);
    const mins = Math.max(1, Math.round(ageMs / 60_000));
    const status = String(t.status);
    const nodeStatus = t.node_status == null ? null : String(t.node_status);
    const nodeOffline = nodeStatus !== null && nodeStatus !== "online";

    if (status === "waiting_node" || (status === "running" && nodeOffline)) {
      const waitRef = Number(t.started ?? t.ts ?? now);
      const waitAge = Math.max(0, now - waitRef);
      if (waitAge > STALE_TASK_MS) {
        const waitMins = Math.max(1, Math.round(waitAge / 60_000));
        out.push({
          key: `task.waiting_node.${t.id}`,
          kind: "waiting_node",
          again: 6 * H,
          text: `任务 ${t.id} 等待节点 ${t.node ?? "?"} 上线已 ${waitMins} 分钟（节点当前离线）。`,
        });
      }
      continue;
    }

    if (status === "interrupted") {
      if (ageMs > STALE_TASK_MS) {
        out.push({
          key: `task.interrupted.${t.id}`,
          kind: "interrupted",
          again: 12 * H,
          text: `任务 ${t.id} 已中断 ${mins} 分钟，等待继续或取消。`,
        });
      }
      continue;
    }

    if (status === "waiting") {
      const card = one(
        "SELECT id, ts FROM approvals WHERE task_id = ? AND status = 'pending' AND kind IN ('glance', 'ask') ORDER BY id ASC LIMIT 1",
        t.id,
      );
      if (card) {
        const cardAge = Math.max(0, now - Number(card.ts ?? now));
        if (cardAge > 2 * H) {
          out.push({
            key: `task.waiting.${t.id}`,
            kind: "waiting_card",
            again: 24 * H,
            text: `任务 ${t.id} 正在等用户处理卡片 #${card.id}（已等 ${Math.max(1, Math.round(cardAge / H))} 小时）。`,
          });
        }
      } else if (ageMs > STALE_TASK_MS) {
        out.push({
          key: `task.waiting.${t.id}`,
          kind: "waiting_card",
          again: 6 * H,
          text: `任务 ${t.id} 处于等待状态已 ${mins} 分钟（未找到待处理卡片），需要看一眼。`,
        });
      }
      continue;
    }

    // status === "running" && online (or unknown node in minimal fixtures)
    if (ageMs > STALE_TASK_MS) {
      out.push({
        key: `task.${t.id}`,
        kind: "stuck_running",
        text: `任务 ${t.id}（节点 ${t.node ?? "local"} 在线）已 ${mins} 分钟没有回传，可能卡住了，需要看一眼。`,
      });
    }
  }
  const bad = Number(one("SELECT COUNT(*) n FROM outbox WHERE status IN ('failed','unknown') AND ts > ?", now - 24 * H)?.n ?? 0);
  if (bad) out.push({ key: "outbox.failed", again: 12 * H, text: `过去 24 小时有 ${bad} 条消息没发出去（failed / unknown）。` });
  // LLM proxy error rate over 30 minutes
  // `sbot import`'s own calls don't count: it reports its failures in `sbot import status` (rules_only) ※
  const u = one("SELECT COUNT(*) n, SUM(CASE WHEN status>=400 THEN 1 ELSE 0 END) bad FROM usage WHERE source='proxy' AND ts > ? AND COALESCE(requester_id,'') <> ?", now - 30 * 60_000, IMPORT_SRC)!;
  if (u.n >= 5 && u.bad / u.n > 0.3) out.push({ key: "proxy.errors", again: 2 * H, text: `最近 30 分钟模型调用 ${u.n} 次，失败 ${u.bad} 次（上游或者额度有问题）。` });
  // budget: alert only, never refuse (限5)
  const cost = Number(one("SELECT COALESCE(SUM(cost),0) c FROM usage WHERE ts >= ?", localMidnight(now))?.c ?? 0);
  const { budget } = quietConf();
  if (budget > 0 && cost >= budget * 0.8)
    out.push({ key: `budget.${localStamp(now).slice(0, 10)}`, again: 24 * H, text: `今天模型花费 $${cost.toFixed(2)}，到了每日预算 $${budget} 的 ${Math.round(cost / budget * 100)}%。` });
  if (o.userReady && !(await o.userReady()))
    out.push({ key: "lark.user", again: 24 * H, cat: "alert_security", text: "飞书用户授权不在（或过期了）：读群和以我的身份发消息都停着。授权好了这条会自己消失。" });
  // the nightly backup (sbot backup, from a timer outside the hub)
  const st = home().staging;
  const files = existsSync(st) ? readdirSync(st).filter((n) => BACKUP_RE.test(n)).sort() : [];
  const newest = files.length ? statSync(join(st, files[files.length - 1]!)).mtimeMs : 0;
  if (newest && now - newest > 30 * H)
    out.push({ key: "backup.nightly", again: 24 * H, text: `夜间备份 ${Math.round((now - newest) / H)} 小时没出新的了（上一份 ${files[files.length - 1]}）。` });
  // code jobs whose last run failed (gave_up already sent its own notice)
  for (const r of all("SELECT k, v FROM kv WHERE k LIKE 'job.%.last'")) {
    let v: any;
    try { v = JSON.parse(r.v); } catch { continue; }
    if (v?.outcome === "failed") out.push({ key: `${r.k}.${v.at}`, again: 24 * H, told: v.told, text: `定时任务 ${String(r.k).slice(4, -5)} 上次（${localStamp(v.at).slice(5, 16)}）失败了：${v.err ?? ""}` });
  }
  return out;
}

export class Sentinel {
  #timer?: NodeJS.Timeout;
  #first?: NodeJS.Timeout;
  #ticking?: Promise<void>;
  #o: SentinelOpts;
  constructor(o: SentinelOpts = {}) { this.#o = o; }

  start() { this.#timer = setInterval(() => void this.tick(), EVERY_MS); this.#first = setTimeout(() => void this.tick(), 60_000); }
  stop() { clearInterval(this.#timer); clearTimeout(this.#first); }

  tick(): Promise<void> {
    // Prevent overlapping ticks from racing on sentinel.state or emitting duplicate alerts.
    if (this.#ticking) return this.#ticking;
    this.#ticking = this.#runTick().finally(() => { this.#ticking = undefined; });
    return this.#ticking;
  }

  async #runTick() {
    try {
      const now = this.#o.now?.() ?? Date.now();
      const found = await checks(this.#o);
      const keys = new Set(found.map((f) => f.key));
      const state: Record<string, number> = JSON.parse(kvGet("sentinel.state") ?? "{}");
      for (const k of Object.keys(state)) if (!keys.has(k)) delete state[k];        // recovered → may alert again later
      for (const f of found) if (f.told) state[f.key] ??= f.told;
      const fresh = found.filter((f) => !state[f.key] || now - state[f.key]! > (f.again ?? 6 * H));
      for (const cat of ["alert_security", "alert_ops"] as const) {
        const these = fresh.filter((f) => (f.cat ?? "alert_ops") === cat);
        if (!these.length) continue;
        const text = `**🔔 巡检**\n${these.map((f) => `- ${f.text}`).join("\n")}`;
        // while `sbot import` runs nothing goes out (09); the alert waits in `sbot import status` ※
        if (importActive()) holdNotice(text);
        else try { await (this.#o.alert ? this.#o.alert(cat, text) : notify.admin(text)); }
        catch (e) { log("sentinel", "alert failed", { err: String((e as Error)?.message ?? e).slice(0, 200) }); continue; }
        for (const f of these) state[f.key] = now;
      }
      if (fresh.length) log("sentinel", "alerted", { keys: fresh.map((f) => f.key) });
      kvSet("sentinel.state", JSON.stringify(state));
      // what the console shows as open items
      kvSet("sentinel.findings", JSON.stringify(found.map((f) => ({ key: f.key, text: f.text, since: state[f.key] ?? now }))));
      kvSet("sentinel.last", String(now));
    } catch (e) { log("sentinel", "tick failed", { err: String((e as Error)?.message ?? e).slice(0, 300) }); }
  }
}
