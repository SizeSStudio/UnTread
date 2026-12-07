// Source: multi-agent session logs (Antigravity summary DB, claude / codex / pi JSONL) distilled into digests + events.
// Phase 1 streams JSONL files outside SQLite tx; Phase 2 commits inside the single atomic tx with collision-free IDs.
import { existsSync, readdirSync, statSync } from "node:fs";
import { basename, relative, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { expandHome } from "../../config.ts";
import { domainDefaultSensitivity } from "../../db.ts";
import type { KbConfig } from "../../types.ts";
import type { IngestContext } from "../context.ts";
import { parseSessionJsonlFile, type SessionTurns } from "../parse-session.ts";
import type { Routing, SessionRouter } from "../routing.ts";
import type { ExistingArtifactRow, IngestOptions } from "../types.ts";
import { DECISION_CUE_RE, HANDOFF_RE, sha256Short, walkFiles } from "../util.ts";
import { upsertArtifactFull } from "../writer.ts";

/**
 * Collision-free session artifact ID.
 * Codex (`rollout-YYYY-MM-DDTHH-MM-SS-<uuid>.jsonl`) and Pi logs share long date prefixes that used to
 * collide when truncated to 18 chars; hashing the relative path guarantees uniqueness across subdirs too.
 */
export function sessionArtifactId(kind: string, filePath: string, baseDir?: string): string {
  const stem = basename(filePath, ".jsonl");
  const relKey = baseDir ? relative(baseDir, filePath).replace(/\\/g, "/") : filePath.replace(/\\/g, "/");
  const hash = sha256Short(relKey).slice(0, 12);
  const safeStem = stem.replace(/[^a-zA-Z0-9._-]+/g, "-").slice(0, 40);
  return `art:session:${kind}:${safeStem}:${hash}`;
}

export function sessionEventKey(kind: string, filePath: string, baseDir?: string): string {
  const stem = basename(filePath, ".jsonl");
  const relKey = baseDir ? relative(baseDir, filePath).replace(/\\/g, "/") : filePath.replace(/\\/g, "/");
  const hash = sha256Short(relKey).slice(0, 12);
  return `sess:${kind}:${stem}:${hash}`;
}

interface AntigravityRow {
  conversation_id: string;
  title: string;
  preview: string;
  step_count: number;
  last_modified_time: string;
  workspace_uris: string;
}

interface DiscoveredJsonlSession {
  aid: string;
  eventKey: string;
  fp: string;
  mtime: number;
  bytes: number;
  unchanged: boolean;
  turns?: SessionTurns;
}

export interface DiscoveredSessionSource {
  kind: "claude" | "codex" | "pi" | "antigravity";
  healthy: boolean;
  antigravityRows?: AntigravityRow[];
  jsonlSessions?: DiscoveredJsonlSession[];
  subagentsDropped: number;
  sessionRawBytes: number;
}

/** Phase 1 (lock-free, async): stream-read session JSONLs and snapshot Antigravity summary DB without holding KB write tx. */
export async function discoverSessions(
  cfg: KbConfig,
  routing: Routing,
  existingById: Map<string, ExistingArtifactRow>,
  opts: IngestOptions,
  shouldAbort?: () => boolean,
): Promise<DiscoveredSessionSource[]> {
  const { isExcluded } = routing;
  const cutoffMs = Date.now() - cfg.sessionLookbackDays * 86400_000;
  const out: DiscoveredSessionSource[] = [];

  for (const src of cfg.agentLogSources) {
    if (shouldAbort?.()) break;
    const base = expandHome(src.path);
    if (!existsSync(base)) {
      out.push({ kind: src.kind, healthy: false, subagentsDropped: 0, sessionRawBytes: 0 });
      continue;
    }

    if (src.kind === "antigravity") {
      let agyDb: DatabaseSync | null = null;
      try {
        agyDb = new DatabaseSync(base, { readOnly: true });
        agyDb.exec("PRAGMA busy_timeout = 2500; PRAGMA query_only = ON;");
        const rows = agyDb
          .prepare(`
            SELECT conversation_id, title, preview, step_count, last_modified_time, workspace_uris
            FROM conversation_summaries
            WHERE nesting_depth = 0 AND title != ''
            ORDER BY last_modified_time DESC LIMIT 80
          `)
          .all() as unknown as AntigravityRow[];
        out.push({
          kind: "antigravity",
          healthy: true,
          antigravityRows: rows,
          subagentsDropped: 0,
          sessionRawBytes: 0,
        });
      } catch {
        // Fail-closed: summary DB locked/unavailable -> mark unhealthy so prior sessions are NOT pruned.
        out.push({ kind: "antigravity", healthy: false, subagentsDropped: 0, sessionRawBytes: 0 });
      } finally {
        if (agyDb) {
          try { agyDb.close(); } catch { /* ignore */ }
        }
      }
      continue;
    }

    try {
      readdirSync(base);
    } catch {
      out.push({ kind: src.kind, healthy: false, subagentsDropped: 0, sessionRawBytes: 0 });
      continue;
    }

    let subagentsDropped = 0;
    let sessionRawBytes = 0;
    const jsonlSessions: DiscoveredJsonlSession[] = [];

    for (const fp of walkFiles(base, [], 5, new Set([".jsonl"]))) {
      if (shouldAbort?.()) break;
      let st;
      try {
        st = statSync(fp);
      } catch {
        continue;
      }
      if (st.mtimeMs < cutoffMs || st.size < 1024 || isExcluded(fp)) continue;
      const parentName = basename(resolve(fp, ".."));
      if (parentName === "subagents" || fp.includes("/subagents/")) {
        subagentsDropped++;
        continue;
      }
      sessionRawBytes += st.size;
      const aid = sessionArtifactId(src.kind, fp, base);
      const eventKey = sessionEventKey(src.kind, fp, base);
      const mtime = Math.floor(st.mtimeMs);
      const prev = existingById.get(aid);
      if (!opts.forceReindex && prev && prev.mtime === mtime && prev.bytes === st.size && prev.uri === fp) {
        jsonlSessions.push({ aid, eventKey, fp, mtime, bytes: st.size, unchanged: true });
        continue;
      }
      const turns = await parseSessionJsonlFile(src.kind, fp, parentName, isExcluded);
      jsonlSessions.push({ aid, eventKey, fp, mtime, bytes: st.size, unchanged: false, turns });
    }

    out.push({
      kind: src.kind,
      healthy: true,
      jsonlSessions,
      subagentsDropped,
      sessionRawBytes,
    });
  }

  return out;
}

/** Phase 2 (atomic tx): apply discovered session digests & events to SQLite. */
export function applyDiscoveredSessions(
  ctx: IngestContext,
  discovered: DiscoveredSessionSource[],
  matchSessionRoute: SessionRouter,
): void {
  const { cfg, opts, runId, existingById, n } = ctx;
  const { isExcluded } = ctx.routing;
  const { insertEvent, touchSeen } = ctx.st;
  const cutoffMs = ctx.nowMs - cfg.sessionLookbackDays * 86400_000;

  for (const src of discovered) {
    if (!src.healthy) continue;
    ctx.completedScopes.add(`sessions:${src.kind}`);
    n.subagentsDropped += src.subagentsDropped;
    n.sessionRawBytes += src.sessionRawBytes;

    if (src.kind === "antigravity") {
      for (const r of src.antigravityRows ?? []) {
        const ms = Date.parse(String(r.last_modified_time || "")) || ctx.nowMs;
        if (ms < cutoffMs) continue;
        const cid = String(r.conversation_id);
        const ws = String(r.workspace_uris || "");
        const title = String(r.title).trim();
        const preview = String(r.preview || "").replace(/\s+/g, " ").trim().slice(0, 300);
        if (isExcluded(`${ws} ${title}`)) continue;
        const { domain, entityId } = matchSessionRoute(ws, title);
        const ts = new Date(ms).toISOString().slice(0, 16).replace("T", " ");
        const aid = `art:session:antigravity:${cid}`;
        insertEvent.run(
          `sess:agy:${cid}`,
          "agent_session",
          domain,
          entityId,
          ts,
          "antigravity",
          title.slice(0, 140),
          aid,
          0,
          domainDefaultSensitivity(domain),
        );
        const prev = existingById.get(aid);
        const digest = `# [antigravity] ${title}\n- 会话 ID: \`${cid}\` · 步数: ${r.step_count} · 更新: ${ts}\n- 工作区: ${ws}\n\n## 摘要预览\n${preview}`;
        if (!opts.forceReindex && prev && prev.mtime === ms && prev.domain === domain && prev.entity_id === entityId) {
          const nextSens =
            prev.sensitivity === "private_self" || domain === "study:personal"
              ? "private_self"
              : domainDefaultSensitivity(domain);
          touchSeen.run(runId, entityId, domain, nextSens, aid);
          n.incrementalSkipped++;
        } else {
          upsertArtifactFull(ctx, {
            id: aid,
            kind: "session_digest",
            category: "ai_output",
            domain,
            entityId,
            mountId: "sessions:antigravity",
            uri: `conversation://${cid}`,
            title: `[Antigravity ${ts.slice(5, 10)}] ${title.slice(0, 64)}`,
            summary: preview.slice(0, 140) || title,
            mtime: ms,
            bytes: Buffer.byteLength(digest),
            text: digest,
            headings: ["摘要预览"],
            parseNote: `steps=${r.step_count}`,
          });
        }
      }
      continue;
    }

    for (const s of src.jsonlSessions ?? []) {
      const prev = existingById.get(s.aid);
      if (s.unchanged && prev) {
        const prevDomain = String(prev.domain || "study:personal");
        const nextSens =
          prev.sensitivity === "private_self" || prevDomain === "study:personal"
            ? "private_self"
            : domainDefaultSensitivity(prevDomain);
        touchSeen.run(runId, prev.entity_id, prev.domain, nextSens, s.aid);
        n.incrementalSkipped++;
        continue;
      }
      if (!s.turns) continue;
      const { userTurns, asstTurns, projHint } = s.turns;
      const firstIntent = userTurns[0];
      if (!firstIntent) continue;
      const isHandoff = HANDOFF_RE.test(firstIntent);
      if (isHandoff) n.handoffsTagged++;
      const { domain, entityId, isWorktree } = matchSessionRoute(projHint, firstIntent);
      if (isWorktree) n.worktreesMerged++;

      const decisionTurns = [...userTurns, ...asstTurns].filter((t) => DECISION_CUE_RE.test(t));
      const ts = new Date(s.mtime).toISOString().slice(0, 16).replace("T", " ");
      const lastAsst = asstTurns[asstTurns.length - 1];
      const digestText = [
        `# [${src.kind}] ${firstIntent.slice(0, 90)}`,
        `- 时间: ${ts} · 原始大小: ${(s.bytes / 1024).toFixed(1)} KB · 轮次: ${userTurns.length}u/${asstTurns.length}a`,
        `- 归属实体: ${entityId ?? "未归属"} (${domain})${isWorktree ? " · 已从 worktree 归并" : ""}${isHandoff ? " · 框架接续/盲审" : ""}`,
        `\n## 首条意图\n${firstIntent}`,
        decisionTurns.length
          ? `\n## 架构决策与结论 (${decisionTurns.length})\n${decisionTurns.slice(0, 4).map((d) => `- ${d}`).join("\n")}`
          : "",
        lastAsst ? `\n## 最终结论摘录\n${lastAsst}` : "",
      ]
        .filter(Boolean)
        .join("\n");

      n.sessionDistilledBytes += Buffer.byteLength(digestText);
      insertEvent.run(
        s.eventKey,
        isHandoff ? "handoff" : "agent_session",
        domain,
        entityId,
        ts,
        src.kind,
        firstIntent.slice(0, 140),
        s.aid,
        decisionTurns.length,
        domainDefaultSensitivity(domain),
      );

      if (!isHandoff && (decisionTurns.length > 0 || userTurns.length >= 2)) {
        upsertArtifactFull(ctx, {
          id: s.aid,
          kind: "session_digest",
          category: "ai_output",
          domain,
          entityId,
          mountId: `sessions:${src.kind}`,
          uri: s.fp,
          title: `[${src.kind} ${ts.slice(5, 10)}] ${firstIntent.slice(0, 60)}`,
          summary: (lastAsst ?? firstIntent).slice(0, 140),
          mtime: s.mtime,
          bytes: s.bytes,
          text: digestText,
          headings: ["首条意图", "架构决策与结论", "最终结论摘录"],
          parseNote: `raw=${(s.bytes / 1024).toFixed(1)}KB -> ${(Buffer.byteLength(digestText) / 1024).toFixed(1)}KB`,
        });
      }
    }
  }
}
