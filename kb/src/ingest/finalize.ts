// End of run: people entities, completedScopes-only pruning with 30% mass-prune circuit breaker,
// legacy ghost entity cleanup, event domain/sensitivity sync, wikilinks, claim evolution, and atomic stats/meta record.
import { basename } from "node:path";
import { runTemporalClaimEvolution } from "../claims.ts";
import { deleteArtifactAndChunks } from "../db.ts";
import { safeJsonObject } from "../query.ts";
import type { IngestContext } from "./context.ts";
import type { CountRow, IngestStats, PruneCircuitBreakerTrip, SumRow } from "./types.ts";
import { isNonPersonName } from "./util.ts";
import { registerEntity } from "./writer.ts";

export const DEFAULT_MAX_PRUNE_RATIO = 0.3;

export interface PruneVanishedResult {
  prunedVanished: number;
  pruneCircuitBreakers: PruneCircuitBreakerTrip[];
}

function normPath(p: string): string {
  return p.replace(/\\/g, "/").replace(/\/+$/, "");
}

function isInsideRoot(uri: string, root: string): boolean {
  const u = normPath(uri);
  const r = normPath(root);
  return u === r || u.startsWith(`${r}/`);
}

export function registerPeople(ctx: IngestContext): void {
  const { db, peopleSeen } = ctx;
  const { ownerEntityId, ownerLegacyIds } = ctx.routing;
  const { moveEdgeSrc, delEdgesBySrc, moveEdgeDst, delEdgesByDst, delNonHumanEntity, delEdgesTouching, delEntity } = ctx.st;
  // 9. Register auto-discovered People entities, canonicalize owner, prune stale bots / external strangers
  for (const [pid, p] of peopleSeen.entries()) {
    const srcs = [...p.sources];
    const aliases = [...p.aliases];
    const extraAliases = aliases.filter((a) => a.toLowerCase() !== p.name.toLowerCase()).slice(0, 2);
    const summary = p.isOwner
      ? `本人 / Owner${extraAliases.length ? `（别名: ${extraAliases.join(" / ")} · ` : "（"}来源：${srcs.slice(0, 4).join("、")}）`
      : `协作者（来源：${srcs.slice(0, 4).join("、")}）`;
    registerEntity(ctx, pid, "person", p.domain, p.name, summary, aliases, { sources: srcs, isOwner: Boolean(p.isOwner) });
  }
  if (peopleSeen.has(ownerEntityId)) {
    for (const oldId of ownerLegacyIds) {
      moveEdgeSrc.run(ownerEntityId, oldId);
      delEdgesBySrc.run(oldId);
      moveEdgeDst.run(ownerEntityId, oldId);
      delEdgesByDst.run(oldId);
      delNonHumanEntity.run(oldId);
    }
  }
  const existingAutoPeople = db
    .prepare("SELECT id, name, meta_json FROM entities WHERE kind = 'person' AND source = 'auto'")
    .all() as unknown as { id: string; name: string; meta_json: string }[];
  for (const row of existingAutoPeople) {
    const pid = String(row.id);
    const name = String(row.name || "");
    const meta = (() => {
      try {
        return JSON.parse(row.meta_json || "{}") as { sources?: unknown };
      } catch {
        return {};
      }
    })();
    const srcs = Array.isArray(meta.sources) ? meta.sources.map(String) : [];
    const isBot = isNonPersonName(name);
    const isLegacySplitOwner = ownerLegacyIds.has(pid);
    const onlyExternalGit = srcs.length > 0 && srcs.every((s) => s.startsWith("git:") && !peopleSeen.has(pid));
    // Only prune unseen collaborators when ALL enabled online sources succeeded cleanly (fail-closed on timeout/error).
    const unseenFullRun = ctx.allOnlineSucceeded && !peopleSeen.has(pid);
    if (isBot || isLegacySplitOwner || onlyExternalGit || unseenFullRun) {
      delEdgesTouching.run(pid, pid);
      delEntity.run(pid);
    }
  }
}

/**
 * Prune vanished artifacts ONLY inside scopes that completed cleanly in this run, guarded by a 30%
 * per-scope mass-prune circuit breaker to prevent mass wipes when a mount/source returns unexpectedly empty.
 */
export function pruneVanished(ctx: IngestContext): PruneVanishedResult {
  const { db, opts, runId, originNode, existingById, completedScopes, completedRepoRoots } = ctx;
  const { delUnlockedClaimsByArt, delViewsByArt, delFeishuEventsByArt } = ctx.st;

  const maxPruneRatio = Math.max(0, Math.min(1, opts.maxPruneRatio ?? DEFAULT_MAX_PRUNE_RATIO));
  const allowMassPrune = Boolean(opts.allowMassPrune);

  const priorByMount = new Map<string, number>();
  const priorByRepoRoot = new Map<string, number>();
  for (const prev of existingById.values()) {
    if ((prev.origin_node || "local") !== originNode) continue;
    priorByMount.set(prev.mount_id, (priorByMount.get(prev.mount_id) ?? 0) + 1);
    if (prev.mount_id.startsWith("repo:")) {
      for (const root of completedRepoRoots) {
        if (isInsideRoot(prev.uri, root)) {
          priorByRepoRoot.set(root, (priorByRepoRoot.get(root) ?? 0) + 1);
          break;
        }
      }
    }
  }

  const vanishedRows = db
    .prepare("SELECT id, mount_id, uri FROM artifacts WHERE last_seen_run != ? AND origin_node = ?")
    .all(runId, originNode) as unknown as { id: string; mount_id: string; uri: string }[];

  const vanishedByScope = new Map<string, { ids: string[]; priorCount: number }>();
  for (const v of vanishedRows) {
    const vid = String(v.id);
    const mountId = String(v.mount_id || "");
    if (completedScopes.has(mountId)) {
      const rec = vanishedByScope.get(mountId) ?? { ids: [], priorCount: priorByMount.get(mountId) ?? 0 };
      rec.ids.push(vid);
      vanishedByScope.set(mountId, rec);
      continue;
    }
    // Whole repo directory removed inside a healthy, readable repoRoot: evaluate against that repoRoot's total prior count.
    if (mountId.startsWith("repo:")) {
      const matchedRoot = completedRepoRoots.find((root) => isInsideRoot(String(v.uri || ""), root));
      if (matchedRoot) {
        const scopeKey = `repo-root:${matchedRoot}`;
        const rec = vanishedByScope.get(scopeKey) ?? { ids: [], priorCount: priorByRepoRoot.get(matchedRoot) ?? 0 };
        rec.ids.push(vid);
        vanishedByScope.set(scopeKey, rec);
      }
    }
  }

  let prunedVanished = 0;
  const pruneCircuitBreakers: PruneCircuitBreakerTrip[] = [];

  for (const [scope, { ids, priorCount }] of vanishedByScope.entries()) {
    if (ids.length === 0) continue;
    const ratio = priorCount > 0 ? ids.length / priorCount : 0;
    if (!allowMassPrune && priorCount > 0 && ratio > maxPruneRatio) {
      pruneCircuitBreakers.push({ scope, priorCount, vanishedCount: ids.length, ratio });
      console.warn(
        `[kb-ingest] mass-prune circuit breaker tripped for scope "${scope}": ${ids.length}/${priorCount} (${(ratio * 100).toFixed(1)}%) exceeds ${(maxPruneRatio * 100).toFixed(0)}% threshold; preserving all existing rows.`,
      );
      continue;
    }
    for (const vid of ids) {
      deleteArtifactAndChunks(db, vid);
      delUnlockedClaimsByArt.run(vid);
      delViewsByArt.run(vid);
      delFeishuEventsByArt.run(vid);
      ctx.prunedArtifactIds.add(vid);
      prunedVanished++;
    }
  }

  // Clean orphaned claims/views whose source_artifact was deleted (preserves human_locked claims and is_view online views).
  db.exec(`
    DELETE FROM claims
    WHERE human_locked = 0
      AND source_artifact IS NOT NULL
      AND source_artifact NOT IN (SELECT id FROM artifacts);
    DELETE FROM views
    WHERE source_artifact IS NOT NULL
      AND source_artifact NOT LIKE 'art:online:%'
      AND source_artifact NOT IN (SELECT id FROM artifacts);
  `);

  if (!opts.skipOnline) {
    db.exec(`
      DELETE FROM events
      WHERE kind IN ('feishu_chat', 'feishu_dm', 'feishu_mail')
        AND artifact_id IS NOT NULL
        AND artifact_id NOT IN (SELECT id FROM artifacts);
    `);
  }
  db.exec(`
    DELETE FROM events
    WHERE kind = 'git_commit'
      AND entity_id IN (SELECT id FROM entities WHERE domain IN ('ref:external', 'archive:legacy'));
    UPDATE events
    SET domain = (SELECT e.domain FROM entities e WHERE e.id = events.entity_id),
        sensitivity = CASE
          WHEN events.sensitivity = 'private_self' OR events.kind = 'feishu_dm' OR IFNULL(events.event_key, '') LIKE '%feishu:dm:%' THEN 'private_self'
          WHEN (SELECT e.domain FROM entities e WHERE e.id = events.entity_id) LIKE 'work:%' THEN 'public_work'
          WHEN (SELECT e.domain FROM entities e WHERE e.id = events.entity_id) = 'study:personal' THEN 'private_self'
          ELSE 'standard'
        END
    WHERE entity_id IS NOT NULL
      AND agent != 'human'
      AND EXISTS (SELECT 1 FROM entities e WHERE e.id = events.entity_id);
    UPDATE events SET sensitivity = 'private_self'
      WHERE domain = 'study:personal'
        OR kind = 'feishu_dm'
        OR IFNULL(event_key, '') LIKE '%feishu:dm:%'
        OR artifact_id IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm');
    UPDATE events SET sensitivity = 'public_work'
      WHERE domain LIKE 'work:%'
        AND sensitivity != 'private_self'
        AND kind != 'feishu_dm'
        AND IFNULL(event_key, '') NOT LIKE '%feishu:dm:%';
    UPDATE events SET sensitivity = 'standard'
      WHERE domain NOT LIKE 'work:%'
        AND domain != 'study:personal'
        AND sensitivity != 'private_self'
        AND kind != 'feishu_dm';
  `);

  pruneLegacyGhostEntities(ctx);
  return { prunedVanished, pruneCircuitBreakers };
}

/**
 * Remove superseded `source='auto'` ghost entities listed in active entities' `meta_json.legacyIds`
 * (e.g. old dated `ent:proj:2026-*` ids) once they have 0 artifacts, 0 human-locked claims, and 0 override refs.
 */
export function pruneLegacyGhostEntities(ctx: IngestContext): number {
  const { db, nowIso } = ctx;
  const {
    getEntityInfo,
    countArtifactsByEntity,
    countLockedClaimsByEntity,
    countOverridesByEntity,
    repointEventsEntity,
    repointClaimsEntity,
    repointViewsEntity,
    delEdgesTouching,
    delEntity,
  } = ctx.st;

  const freshRows = db
    .prepare("SELECT id, meta_json FROM entities WHERE updated_at = ? AND kind != 'person'")
    .all(nowIso) as unknown as { id: string; meta_json: string }[];

  let pruned = 0;
  for (const row of freshRows) {
    const meta = safeJsonObject(row.meta_json) as { legacyIds?: unknown };
    if (!Array.isArray(meta.legacyIds)) continue;
    for (const rawLid of meta.legacyIds) {
      const lid = String(rawLid || "").trim();
      if (!lid || lid === row.id) continue;
      const info = getEntityInfo.get(lid) as
        | { kind: string; domain: string; source: string; updated_at: string }
        | undefined;
      if (!info || info.source !== "auto" || info.updated_at === nowIso) continue;
      const artCnt = Number((countArtifactsByEntity.get(lid) as unknown as CountRow | undefined)?.n ?? 0);
      if (artCnt > 0) continue;
      const lockedCnt = Number((countLockedClaimsByEntity.get(lid) as unknown as CountRow | undefined)?.n ?? 0);
      if (lockedCnt > 0) continue;
      const ovCnt = Number((countOverridesByEntity.get(lid) as unknown as CountRow | undefined)?.n ?? 0);
      if (ovCnt > 0) continue;
      repointEventsEntity.run(row.id, lid);
      repointClaimsEntity.run(row.id, lid);
      repointViewsEntity.run(row.id, lid);
      delEdgesTouching.run(lid, lid);
      delEntity.run(lid);
      pruned++;
    }
  }
  return pruned;
}

export function linkAndEvolveClaims(ctx: IngestContext): void {
  const { db, pendingLinks, titleIndexForLinks } = ctx;
  const { insertEdge } = ctx.st;
  // 11. Wikilink edges & Temporal Claim Evolution
  for (const pl of pendingLinks) {
    const key = basename(pl.target, ".md").toLowerCase();
    const dst = titleIndexForLinks.get(key);
    if (dst && dst !== pl.srcArt) insertEdge.run(pl.srcArt, dst, "links_to", 1.0);
  }
  runTemporalClaimEvolution(db);
}

/** Computes and records run stats atomically inside Phase 2's transaction (legacy wiki-view runs in Phase 3 only if opted in). */
export function finishRun(ctx: IngestContext, pruneRes: PruneVanishedResult): IngestStats {
  const { db, cfg, opts, t0, nowIso, onlineStatuses, n } = ctx;
  const enableWikiView = opts.enableLegacyWikiView ?? cfg.enableLegacyWikiView ?? false;

  const countOf = (tbl: string) =>
    Number((db.prepare(`SELECT COUNT(*) AS n FROM ${tbl}`).get() as unknown as CountRow | undefined)?.n ?? 0);
  const totalParsedChars = Number(
    (db.prepare("SELECT COALESCE(SUM(parsed_chars), 0) AS s FROM artifacts").get() as unknown as SumRow | undefined)
      ?.s ?? 0,
  );
  const archiveIndexed = Number(
    (
      db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE category = 'archive'").get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );
  const peopleDiscovered = Number(
    (
      db.prepare("SELECT COUNT(*) AS n FROM entities WHERE kind = 'person'").get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );

  const stats: IngestStats = {
    elapsedMs: Math.round(performance.now() - t0),
    incrementalSkipped: n.incrementalSkipped,
    incrementalUpdated: n.incrementalUpdated,
    prunedVanished: pruneRes.prunedVanished,
    pruneCircuitBreakers: pruneRes.pruneCircuitBreakers,
    duplicatesDetected: Number(
      (
        db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE duplicate_of IS NOT NULL").get() as unknown as
          | CountRow
          | undefined
      )?.n ?? 0,
    ),
    entities: countOf("entities"),
    peopleDiscovered,
    artifacts: countOf("artifacts"),
    events: countOf("events"),
    claims: countOf("claims"),
    claimsSuperseded: Number(
      (
        db.prepare("SELECT COUNT(*) AS n FROM claims WHERE status = 'superseded'").get() as unknown as
          | CountRow
          | undefined
      )?.n ?? 0,
    ),
    claimsDisputed: Number(
      (
        db.prepare("SELECT COUNT(*) AS n FROM claims WHERE status = 'disputed'").get() as unknown as
          | CountRow
          | undefined
      )?.n ?? 0,
    ),
    views: countOf("views"),
    edges: countOf("graph_edges"),
    chunks: countOf("chunks"),
    totalParsedChars,
    sessionRawBytes: n.sessionRawBytes,
    sessionDistilledBytes: n.sessionDistilledBytes,
    subagentsDropped: n.subagentsDropped,
    handoffsTagged: n.handoffsTagged,
    worktreesMerged: n.worktreesMerged,
    officeParsed: n.officeParsed,
    officeCacheHits: n.officeCacheHits,
    ocrUsedCount: Number(
      (
        db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE parse_note LIKE '%ocr=true%'").get() as unknown as
          | CountRow
          | undefined
      )?.n ?? 0,
    ),
    officeErrors: n.officeErrors,
    reposDiscovered: n.reposDiscovered,
    projectsDiscovered: n.projectsDiscovered,
    aiArtifactsIndexed: n.aiArtifactsIndexed,
    archiveIndexed,
    onlineSourcesIndexed: n.onlineSourcesIndexed,
    wikiViewPages: 0,
    wikiViewCommit: enableWikiView ? "pending" : "disabled",
  };
  const setMeta = db.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES(?, ?)");
  setMeta.run("last_ingest_at", nowIso);
  setMeta.run("last_stats", JSON.stringify(stats));
  if (!opts.skipOnline) setMeta.run("online_sources_status", JSON.stringify(onlineStatuses));
  return stats;
}
