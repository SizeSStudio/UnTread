// Source: multi-agent session logs (Antigravity summary DB + brainDir transcripts, claude / codex / pi JSONL)
// distilled into digests + events. Phase 1 streams JSONL files outside SQLite tx (and delegates single-stream 2-pass
// archival + digestion to vault/archive.ts when Vault is enabled); Phase 2 commits inside the single atomic tx.
import { existsSync, readdirSync, statSync } from "node:fs";
import { basename, join, relative, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { expandHome } from "../../config.ts";
import { isCatchAllOrNull } from "../../curation/ingest-hook.ts";
import { domainDefaultSensitivity } from "../../db.ts";
import type { ClassificationSource, DocClass, InboxState, KbConfig } from "../../types.ts";
import type { IngestContext } from "../context.ts";
import { parseSessionJsonlFile, type SessionTurns } from "../parse-session.ts";
import type { Routing, SessionRouter } from "../routing.ts";
import type { ExistingArtifactRow, IngestOptions } from "../types.ts";
import { DECISION_CUE_RE, HANDOFF_RE, sha256Short, walkFiles } from "../util.ts";
import { applyHumanOverride, upsertArtifactFull } from "../writer.ts";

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

export interface AntigravityRow {
  conversation_id: string;
  title: string;
  preview: string;
  step_count: number;
  last_modified_time: string;
  workspace_uris: string;
  transcriptPath?: string;
  transcriptMtime?: number;
  transcriptBytes?: number;
  fromBrainOnly?: boolean;
  unchanged?: boolean;
  turns?: SessionTurns;
}

export interface DiscoveredJsonlSession {
  aid: string;
  eventKey: string;
  fp: string;
  parentName: string;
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

function statAntigravityTranscript(
  brainBase: string | null,
  cid: string,
): { transcriptPath: string; transcriptMtime: number; transcriptBytes: number } | null {
  if (!brainBase || !cid || cid.includes("/") || cid.includes("\\") || cid === "." || cid === "..") {
    return null;
  }
  const fp = join(brainBase, cid, ".system_generated", "logs", "transcript.jsonl");
  try {
    const st = statSync(fp);
    if (!st.isFile() || st.size <= 0) return null;
    return {
      transcriptPath: fp,
      transcriptMtime: Math.floor(st.mtimeMs),
      transcriptBytes: st.size,
    };
  } catch {
    return null;
  }
}

/** Phase 1 (lock-free, async): discover session JSONLs (and Antigravity summary DB + brainDir transcripts). */
export async function discoverSessions(
  cfg: KbConfig,
  routing: Routing,
  existingById: Map<string, ExistingArtifactRow>,
  opts: IngestOptions,
  shouldAbort?: () => boolean,
): Promise<DiscoveredSessionSource[]> {
  const { isExcluded } = routing;
  const cutoffMs = Date.now() - cfg.sessionLookbackDays * 86400_000;
  const vaultEnabled = Boolean(opts.blobStore || cfg.vault);
  const out: DiscoveredSessionSource[] = [];

  for (const src of cfg.agentLogSources) {
    if (shouldAbort?.()) break;
    const base = src.path ? expandHome(src.path) : "";
    const brainBase = src.brainDir ? expandHome(src.brainDir) : null;

    if (src.kind === "antigravity") {
      const hasSummaryPath = Boolean(base && existsSync(base));
      const hasBrainDir = Boolean(brainBase && existsSync(brainBase));
      if (!hasSummaryPath && !hasBrainDir) {
        out.push({ kind: "antigravity", healthy: false, subagentsDropped: 0, sessionRawBytes: 0 });
        continue;
      }

      let dbHealthy = false;
      let rows: AntigravityRow[] = [];
      if (hasSummaryPath) {
        let agyDb: DatabaseSync | null = null;
        try {
          agyDb = new DatabaseSync(base, { readOnly: true });
          agyDb.exec("PRAGMA busy_timeout = 2500; PRAGMA query_only = ON;");
          rows = agyDb
            .prepare(`
              SELECT conversation_id, title, preview, step_count, last_modified_time, workspace_uris
              FROM conversation_summaries
              WHERE nesting_depth = 0 AND title != ''
              ORDER BY last_modified_time DESC LIMIT 80
            `)
            .all() as unknown as AntigravityRow[];
          dbHealthy = true;
        } catch {
          // Fail-closed: configured summary DB locked/unavailable -> mark unhealthy so prior sessions are NOT pruned.
          out.push({ kind: "antigravity", healthy: false, subagentsDropped: 0, sessionRawBytes: 0 });
          continue;
        } finally {
          if (agyDb) {
            try { agyDb.close(); } catch { /* ignore */ }
          }
        }
      }

      let sessionRawBytes = 0;
      const seenCids = new Set<string>();
      for (const r of rows) {
        const cid = String(r.conversation_id);
        seenCids.add(cid);
        const tr = statAntigravityTranscript(brainBase, cid);
        if (tr) {
          r.transcriptPath = tr.transcriptPath;
          r.transcriptMtime = tr.transcriptMtime;
          r.transcriptBytes = tr.transcriptBytes;
          sessionRawBytes += tr.transcriptBytes;
        }
      }

      let brainHealthy = false;
      if (hasBrainDir && brainBase) {
        try {
          const entries = readdirSync(brainBase, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
          brainHealthy = true;
          for (const entry of entries) {
            if (shouldAbort?.()) break;
            if (!entry.isDirectory() || entry.name.startsWith(".") || seenCids.has(entry.name)) continue;
            const tr = statAntigravityTranscript(brainBase, entry.name);
            if (!tr) continue;
            if (tr.transcriptMtime < cutoffMs || isExcluded(tr.transcriptPath)) continue;
            sessionRawBytes += tr.transcriptBytes;
            const aid = `art:session:antigravity:${entry.name}`;
            const prev = existingById.get(aid);
            const needsVaultBackfill = Boolean(
              vaultEnabled &&
                (!prev ||
                  prev.vault_status !== "stored" ||
                  (prev.sensitivity === "private_self" && !prev.blob_key.startsWith("personal/"))),
            );
            const unchanged = Boolean(
              !opts.forceReindex &&
                !needsVaultBackfill &&
                prev &&
                prev.mtime === tr.transcriptMtime &&
                prev.bytes === tr.transcriptBytes,
            );
            const turns =
              !unchanged && !vaultEnabled
                ? await parseSessionJsonlFile("antigravity", tr.transcriptPath, entry.name, isExcluded)
                : undefined;
            rows.push({
              conversation_id: entry.name,
              title: entry.name,
              preview: "",
              step_count: 0,
              last_modified_time: new Date(tr.transcriptMtime).toISOString(),
              workspace_uris: "",
              transcriptPath: tr.transcriptPath,
              transcriptMtime: tr.transcriptMtime,
              transcriptBytes: tr.transcriptBytes,
              fromBrainOnly: true,
              unchanged,
              ...(turns ? { turns } : {}),
            });
          }
        } catch {
          brainHealthy = false;
        }
      }

      out.push({
        kind: "antigravity",
        healthy: dbHealthy || (!base && brainHealthy),
        antigravityRows: rows,
        subagentsDropped: 0,
        sessionRawBytes,
      });
      continue;
    }

    if (!base || !existsSync(base)) {
      out.push({ kind: src.kind, healthy: false, subagentsDropped: 0, sessionRawBytes: 0 });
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
      if (st.mtimeMs < cutoffMs || st.size <= 0 || isExcluded(fp)) continue;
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
      const needsVaultBackfill = Boolean(
        vaultEnabled &&
          (!prev ||
            prev.vault_status !== "stored" ||
            (prev.sensitivity === "private_self" && !prev.blob_key.startsWith("personal/"))),
      );
      if (
        !opts.forceReindex &&
        !needsVaultBackfill &&
        prev &&
        prev.mtime === mtime &&
        prev.bytes === st.size &&
        prev.uri === fp
      ) {
        jsonlSessions.push({ aid, eventKey, fp, parentName, mtime, bytes: st.size, unchanged: true });
        continue;
      }
      // When Vault is enabled, defer reading to archivePendingFilesAndSessions (single-stream 2-pass pipeline).
      const turns = vaultEnabled ? undefined : await parseSessionJsonlFile(src.kind, fp, parentName, isExcluded);
      jsonlSessions.push({ aid, eventKey, fp, parentName, mtime, bytes: st.size, unchanged: false, turns });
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
        const summaryMs = Date.parse(String(r.last_modified_time || "")) || ctx.nowMs;
        const effectiveMtime = Math.max(summaryMs, r.transcriptMtime ?? 0);
        if (effectiveMtime < cutoffMs) continue;
        const cid = String(r.conversation_id);
        const aid = `art:session:antigravity:${cid}`;
        const prev = existingById.get(aid);

        // Unchanged brainDir-only transcript: mirror jsonlSessions touchSeen fast-path without re-routing empty turns.
        if (r.fromBrainOnly && r.unchanged && prev) {
          const prevDomain = String(prev.domain || "study:personal");
          const prevSens =
            prev.sensitivity === "private_self" || prevDomain === "study:personal"
              ? "private_self"
              : domainDefaultSensitivity(prevDomain);
          const directOv = ctx.overrides.get(`doc:${aid}`) || ctx.overrides.get(`artifact:${aid}`);
          const hasL1EntityOverride = Boolean(directOv && (directOv.reassign_entity || directOv.reassign_domain));
          const resolvedPrev = hasL1EntityOverride
            ? applyHumanOverride(ctx, aid, prev.domain, prev.entity_id)
            : { domain: prev.domain, entityId: prev.entity_id };
          const touchSens =
            prevSens === "private_self" || resolvedPrev.domain === "study:personal"
              ? "private_self"
              : domainDefaultSensitivity(resolvedPrev.domain);
          const vaultSatisfiedBrain =
            !ctx.blobStore ||
            !r.transcriptPath ||
            (prev.vault_status === "stored" &&
              (touchSens !== "private_self" || prev.blob_key.startsWith("personal/")));
          touchSeen.run(runId, resolvedPrev.entityId, resolvedPrev.domain, touchSens, aid);
          if (!vaultSatisfiedBrain && touchSens === "private_self" && prev.blob_key !== "" && !prev.blob_key.startsWith("personal/")) {
            const sha = prev.blob_sha256 || "";
            if (sha && r.transcriptPath) {
              const newKey = `personal/${sha.slice(0, 2)}/${sha}`;
              ctx.db
                .prepare("UPDATE artifacts SET blob_key = ?, blob_bytes = 0, vault_status = 'pending' WHERE id = ?")
                .run(newKey, aid);
              ctx.st.enqueueVaultUpload.run(
                newKey,
                aid,
                r.transcriptPath,
                0,
                sha,
                "gzip",
                "private_self",
                "privacy_escalation_rearchive",
                ctx.nowIso,
              );
            } else {
              ctx.db
                .prepare("UPDATE artifacts SET blob_key = '', blob_bytes = 0, vault_status = 'pending' WHERE id = ?")
                .run(aid);
            }
          }
          n.incrementalSkipped++;
          continue;
        }
        if (r.fromBrainOnly && (!r.turns || r.turns.abortedExcluded)) {
          continue;
        }

        const ws = String(r.workspace_uris || r.turns?.projHint || "");
        const rawTitle = r.fromBrainOnly
          ? (r.turns?.userTurns[0] ?? r.turns?.asstTurns[0] ?? cid)
          : String(r.title).trim();
        const title = rawTitle.trim() || cid;
        const preview = r.fromBrainOnly
          ? (r.turns?.asstTurns[r.turns.asstTurns.length - 1] ?? r.turns?.userTurns[0] ?? "").slice(0, 300)
          : String(r.preview || "").replace(/\s+/g, " ").trim().slice(0, 300);
        if (isExcluded(`${ws} ${title}`)) continue;

        const routed = matchSessionRoute(ws, title);
        const resolved = applyHumanOverride(ctx, aid, routed.domain, routed.entityId);
        const directOv = ctx.overrides.get(`doc:${aid}`) || ctx.overrides.get(`artifact:${aid}`);
        const hasL1EntityOverride = Boolean(directOv && (directOv.reassign_entity || directOv.reassign_domain));
        const preserveL3 = Boolean(
          prev &&
            prev.classification_source === "l3_llm" &&
            isCatchAllOrNull(resolved.entityId, cfg) &&
            !hasL1EntityOverride,
        );
        const effEntityId = preserveL3 && prev ? prev.entity_id : resolved.entityId;
        const effDomain = preserveL3 && prev ? prev.domain : resolved.domain;
        const nextSens =
          prev?.sensitivity === "private_self" ||
          routed.domain === "study:personal" ||
          effDomain === "study:personal"
            ? "private_self"
            : domainDefaultSensitivity(effDomain);

        const ts = new Date(effectiveMtime).toISOString().slice(0, 16).replace("T", " ");
        insertEvent.run(
          `sess:agy:${cid}`,
          "agent_session",
          effDomain,
          effEntityId,
          ts,
          "antigravity",
          title.slice(0, 140),
          aid,
          0,
          nextSens,
        );

        const vaultSatisfied =
          !ctx.blobStore ||
          !r.transcriptPath ||
          (prev?.vault_status === "stored" &&
            (nextSens !== "private_self" || prev.blob_key.startsWith("personal/")));

        const digest = `# [antigravity] ${title}\n- 会话 ID: \`${cid}\` · 步数: ${r.step_count} · 更新: ${ts}\n- 工作区: ${ws}\n\n## 摘要预览\n${preview}`;
        const storedBytesField = r.transcriptBytes ?? Buffer.byteLength(digest);
        if (
          !opts.forceReindex &&
          vaultSatisfied &&
          prev &&
          prev.mtime === effectiveMtime &&
          (preserveL3 || (prev.domain === resolved.domain && prev.entity_id === resolved.entityId))
        ) {
          touchSeen.run(runId, effEntityId, effDomain, nextSens, aid);
          n.incrementalSkipped++;
        } else {
          const sameUnchangedAgy = Boolean(prev && prev.mtime === effectiveMtime);
          const l3BackfillAgy =
            sameUnchangedAgy && preserveL3 && prev
              ? {
                  domain: prev.domain,
                  entityId: prev.entity_id,
                  docClass: prev.doc_class as DocClass,
                  docClassConfidence: prev.doc_class_confidence,
                  entityConfidence: prev.entity_confidence,
                  classificationSource: "l3_llm" as ClassificationSource,
                  classificationReason: prev.classification_reason,
                  inboxState: prev.inbox_state as InboxState,
                }
              : {};
          upsertArtifactFull(ctx, {
            id: aid,
            kind: "session_digest",
            category: "ai_output",
            domain: routed.domain,
            entityId: routed.entityId,
            mountId: "sessions:antigravity",
            uri: `conversation://${cid}`,
            title: `[Antigravity ${ts.slice(5, 10)}] ${title.slice(0, 64)}`,
            summary: preview.slice(0, 140) || title,
            mtime: effectiveMtime,
            bytes: storedBytesField,
            text: digest,
            headings: ["摘要预览"],
            parseNote: r.transcriptPath ? `steps=${r.step_count}, raw=${(storedBytesField / 1024).toFixed(1)}KB` : `steps=${r.step_count}`,
            ...l3BackfillAgy,
          });
        }
      }
      continue;
    }

    for (const s of src.jsonlSessions ?? []) {
      const prev = existingById.get(s.aid);
      const prevDomain = String(prev?.domain || "study:personal");
      const prevSens =
        prev?.sensitivity === "private_self" || prevDomain === "study:personal"
          ? "private_self"
          : domainDefaultSensitivity(prevDomain);
      const vaultSatisfiedForUnchanged =
        !ctx.blobStore ||
        (prev?.vault_status === "stored" &&
          (prevSens !== "private_self" || prev.blob_key.startsWith("personal/")));

      if (s.unchanged && prev && vaultSatisfiedForUnchanged) {
        const directOv = ctx.overrides.get(`doc:${s.aid}`) || ctx.overrides.get(`artifact:${s.aid}`);
        const hasL1EntityOverride = Boolean(directOv && (directOv.reassign_entity || directOv.reassign_domain));
        const resolvedPrev = hasL1EntityOverride
          ? applyHumanOverride(ctx, s.aid, prev.domain, prev.entity_id)
          : { domain: prev.domain, entityId: prev.entity_id };
        const touchSens =
          prevSens === "private_self" || resolvedPrev.domain === "study:personal"
            ? "private_self"
            : domainDefaultSensitivity(resolvedPrev.domain);
        touchSeen.run(runId, resolvedPrev.entityId, resolvedPrev.domain, touchSens, s.aid);
        // Never leave a newly private_self session mapped to a plaintext sessions/* or work/* vault key.
        if (
          ctx.blobStore &&
          touchSens === "private_self" &&
          prev.blob_key !== "" &&
          !prev.blob_key.startsWith("personal/")
        ) {
          const sha = prev.blob_sha256 || "";
          if (sha) {
            const newKey = `personal/${sha.slice(0, 2)}/${sha}`;
            ctx.db
              .prepare("UPDATE artifacts SET blob_key = ?, blob_bytes = 0, vault_status = 'pending' WHERE id = ?")
              .run(newKey, s.aid);
            ctx.st.enqueueVaultUpload.run(
              newKey,
              s.aid,
              s.fp,
              0,
              sha,
              "gzip",
              "private_self",
              "privacy_escalation_rearchive",
              ctx.nowIso,
            );
          } else {
            ctx.db
              .prepare("UPDATE artifacts SET blob_key = '', blob_bytes = 0, vault_status = 'pending' WHERE id = ?")
              .run(s.aid);
          }
        }
        n.incrementalSkipped++;
        continue;
      }
      if (!s.turns || s.turns.abortedExcluded) continue;
      const { userTurns, asstTurns, projHint } = s.turns;
      if (userTurns.length === 0 && asstTurns.length === 0 && !ctx.vaultPhase1.byArtifactId.has(s.aid)) {
        continue;
      }
      const firstIntent = userTurns[0] ?? asstTurns[0] ?? basename(s.fp, ".jsonl");
      const isHandoff = Boolean(userTurns[0] && HANDOFF_RE.test(userTurns[0]));
      if (isHandoff) n.handoffsTagged++;
      const { domain, entityId, isWorktree } = matchSessionRoute(projHint, firstIntent);
      if (isWorktree) n.worktreesMerged++;

      const resolved = applyHumanOverride(ctx, s.aid, domain, entityId);
      const directOv = ctx.overrides.get(`doc:${s.aid}`) || ctx.overrides.get(`artifact:${s.aid}`);
      const hasL1EntityOverride = Boolean(directOv && (directOv.reassign_entity || directOv.reassign_domain));
      const preserveL3 = Boolean(
        prev &&
          prev.classification_source === "l3_llm" &&
          isCatchAllOrNull(resolved.entityId, cfg) &&
          !hasL1EntityOverride,
      );
      const effDomain = preserveL3 && prev ? prev.domain : resolved.domain;
      const effEntityId = preserveL3 && prev ? prev.entity_id : resolved.entityId;
      const eventSens =
        prev?.sensitivity === "private_self" || domain === "study:personal" || effDomain === "study:personal"
          ? "private_self"
          : domainDefaultSensitivity(effDomain);

      const decisionTurns = [...userTurns, ...asstTurns].filter((t) => DECISION_CUE_RE.test(t));
      const ts = new Date(s.mtime).toISOString().slice(0, 16).replace("T", " ");
      const lastAsst = asstTurns[asstTurns.length - 1];
      const digestText = [
        `# [${src.kind}] ${firstIntent.slice(0, 90)}`,
        `- 时间: ${ts} · 原始大小: ${(s.bytes / 1024).toFixed(1)} KB · 轮次: ${userTurns.length}u/${asstTurns.length}a`,
        `- 归属实体: ${effEntityId ?? "未归属"} (${effDomain})${isWorktree ? " · 已从 worktree 归并" : ""}${isHandoff ? " · 框架接续/盲审" : ""}`,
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
        effDomain,
        effEntityId,
        ts,
        src.kind,
        firstIntent.slice(0, 140),
        s.aid,
        decisionTurns.length,
        eventSens,
      );

      // Archive ALL sessions 100% losslessly; handoff/short sessions are marked draft/draft_scratch
      // so raw transcripts stay preserved in Vault without polluting canonical search.
      const isShortOrHandoff = isHandoff || (decisionTurns.length === 0 && userTurns.length < 2);
      const sameUnchangedJsonl = Boolean(
        prev && prev.mtime === s.mtime && prev.bytes === s.bytes && prev.uri === s.fp,
      );
      const l3BackfillJsonl =
        sameUnchangedJsonl && preserveL3 && prev
          ? {
              domain: prev.domain,
              entityId: prev.entity_id,
              docClass: prev.doc_class as DocClass,
              docClassConfidence: prev.doc_class_confidence,
              entityConfidence: prev.entity_confidence,
              classificationSource: "l3_llm" as ClassificationSource,
              classificationReason: prev.classification_reason,
              inboxState: prev.inbox_state as InboxState,
            }
          : {};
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
        parseNote: `raw=${(s.bytes / 1024).toFixed(1)}KB -> ${(Buffer.byteLength(digestText) / 1024).toFixed(1)}KB${s.turns.largeLinesSkipped ? `, large_lines=${s.turns.largeLinesSkipped}` : ""}`,
        ...(isShortOrHandoff
          ? {
              docClass: "draft_scratch" as const,
              docClassConfidence: 0.95,
              lifecycleStatus: "draft" as const,
              lifecycleSource: "auto" as const,
            }
          : {}),
        ...l3BackfillJsonl,
      });
    }
  }
}
