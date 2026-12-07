// Materialized document relation graph (`doc_relations`) & incremental Wiki `dirty_entities` tracking.
// Directions 1 (Wiki) & 2 (Matters) are joined at read time on Hub; Directions 3 (Family/Exports) &
// 4 (People/Repos/Wikilinks) are materialized here cleanly without N*M quadratic blowup.
import type { DatabaseSync } from "node:sqlite";
import type { KbConfig } from "../types.ts";
import { computeFamilyMeta, formatGroupForKind } from "./family.ts";

const NON_COMPILABLE_DOMAINS = new Set(["archive:legacy", "ref:external", "study:personal"]);

/**
 * Mark an entity dirty for incremental Layer 1 Wiki compilation.
 * Skips null/empty entities and excluded domains (`archive:legacy`, `ref:external`, `study:personal`).
 */
export function touchDirtyEntity(
  db: DatabaseSync,
  entityId: string | null | undefined,
  domain: string,
  reason: string,
  nowIso = new Date().toISOString(),
): boolean {
  if (!entityId || NON_COMPILABLE_DOMAINS.has(domain)) return false;
  db.prepare(`
    INSERT INTO dirty_entities(entity_id, domain, reason, dirty_since, last_touch_at, change_count)
    VALUES (?, ?, ?, ?, ?, 1)
    ON CONFLICT(entity_id) DO UPDATE SET
      domain = excluded.domain,
      reason = excluded.reason,
      last_touch_at = excluded.last_touch_at,
      change_count = dirty_entities.change_count + 1
  `).run(entityId, domain, reason.slice(0, 120), nowIso, nowIso);
  return true;
}

interface RelArtifactRow {
  id: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  mount_id: string;
  sensitivity: string;
  uri: string;
  title: string;
  doc_family_id: string;
  lifecycle_status: string;
  superseded_by: string | null;
}

const MAX_PAIRWISE_FAMILY_SIZE = 20;

/**
 * Materialize `same_family` and `superseded_by` edges for a set of families.
 * For large families (>20 members), links each non-canonical member to the canonical winner instead of N^2 pairs.
 */
function materializeFamilyEdges(
  db: DatabaseSync,
  familyIds: Iterable<string>,
  nowIso: string,
): number {
  const fams = [...new Set([...familyIds].filter((f) => f && !f.startsWith("fam:single:")))];
  if (fams.length === 0) return 0;

  const selMembers = db.prepare(`
    SELECT id, lifecycle_status, superseded_by
    FROM artifacts
    WHERE doc_family_id = ?
    ORDER BY CASE lifecycle_status WHEN 'canonical' THEN 0 WHEN 'draft' THEN 1 WHEN 'superseded' THEN 2 ELSE 3 END, id ASC
  `);
  const delFamRels = db.prepare(`
    DELETE FROM doc_relations
    WHERE rel_type IN ('same_family', 'superseded_by')
      AND (src_id = ? OR dst_id = ?)
  `);
  const insRel = db.prepare(`
    INSERT OR REPLACE INTO doc_relations(src_id, dst_id, rel_type, weight, meta_json, updated_at)
    VALUES (?, ?, ?, ?, ?, ?)
  `);

  let written = 0;
  for (const famId of fams) {
    const members = selMembers.all(famId) as unknown as {
      id: string;
      lifecycle_status: string;
      superseded_by: string | null;
    }[];
    for (const m of members) {
      delFamRels.run(m.id, m.id);
    }
    if (members.length < 2) continue;

    // superseded_by edges
    for (const m of members) {
      if (m.superseded_by && m.superseded_by !== m.id) {
        insRel.run(m.id, m.superseded_by, "superseded_by", 1.0, JSON.stringify({ doc_family_id: famId }), nowIso);
        written++;
      }
    }

    // same_family edges
    if (members.length <= MAX_PAIRWISE_FAMILY_SIZE) {
      for (let i = 0; i < members.length; i++) {
        const a = members[i]!;
        for (let j = i + 1; j < members.length; j++) {
          const b = members[j]!;
          const meta = JSON.stringify({ doc_family_id: famId });
          insRel.run(a.id, b.id, "same_family", 1.0, meta, nowIso);
          insRel.run(b.id, a.id, "same_family", 1.0, meta, nowIso);
          written += 2;
        }
      }
    } else {
      const hub = members[0]!;
      const meta = JSON.stringify({ doc_family_id: famId, star: true });
      for (let i = 1; i < members.length; i++) {
        const other = members[i]!;
        insRel.run(other.id, hub.id, "same_family", 1.0, meta, nowIso);
        insRel.run(hub.id, other.id, "same_family", 1.0, meta, nowIso);
        written += 2;
      }
    }
  }
  return written;
}

/**
 * Materialize `same_source_export` ONLY between `lifecycle_status = 'canonical'` winners sharing `exportKey`
 * across distinct `formatGroup`s (e.g. `方案.pptx` <-> `方案.pdf`), avoiding N*M quadratic explosion.
 */
function materializeCrossFormatExports(db: DatabaseSync, cfg: KbConfig | undefined, nowIso: string): number {
  db.exec("DELETE FROM doc_relations WHERE rel_type = 'same_source_export';");

  const canonicals = db
    .prepare(`
      SELECT id, kind, category, domain, entity_id, mount_id, sensitivity, uri, title,
             doc_family_id, lifecycle_status, superseded_by
      FROM artifacts
      WHERE lifecycle_status = 'canonical'
        AND doc_family_id != ''
        AND doc_family_id NOT LIKE 'fam:single:%'
    `)
    .all() as unknown as RelArtifactRow[];

  const byExportKey = new Map<string, { id: string; formatGroup: string }[]>();
  for (const row of canonicals) {
    const meta = computeFamilyMeta(
      {
        id: row.id,
        kind: row.kind,
        category: row.category,
        domain: row.domain,
        entityId: row.entity_id,
        mountId: row.mount_id,
        sensitivity: row.sensitivity,
        uri: row.uri,
        title: row.title,
      },
      cfg,
    );
    if (!meta.exportKey) continue;
    const list = byExportKey.get(meta.exportKey) ?? [];
    list.push({ id: row.id, formatGroup: meta.formatGroup });
    byExportKey.set(meta.exportKey, list);
  }

  const insRel = db.prepare(`
    INSERT OR REPLACE INTO doc_relations(src_id, dst_id, rel_type, weight, meta_json, updated_at)
    VALUES (?, ?, 'same_source_export', 1.0, ?, ?)
  `);

  let written = 0;
  for (const [exportKey, group] of byExportKey.entries()) {
    if (group.length < 2) continue;
    // Deduplicate to at most one canonical representative per formatGroup
    const byFormat = new Map<string, string>();
    for (const item of group) {
      if (!byFormat.has(item.formatGroup)) byFormat.set(item.formatGroup, item.id);
    }
    if (byFormat.size < 2) continue;
    const entries = [...byFormat.entries()];
    for (let i = 0; i < entries.length; i++) {
      const [fmtA, idA] = entries[i]!;
      for (let j = i + 1; j < entries.length; j++) {
        const [fmtB, idB] = entries[j]!;
        insRel.run(idA, idB, JSON.stringify({ export_key: exportKey, src_format: fmtA, dst_format: fmtB }), nowIso);
        insRel.run(idB, idA, JSON.stringify({ export_key: exportKey, src_format: fmtB, dst_format: fmtA }), nowIso);
        written += 2;
      }
    }
  }
  return written;
}

/**
 * Materialize Direction 4 (`authored_by`, `mentions_person`, `links_repo`, `links_to`) from `graph_edges`.
 */
function materializeGraphDocRelations(db: DatabaseSync, nowIso: string): number {
  db.exec(
    "DELETE FROM doc_relations WHERE rel_type IN ('authored_by', 'mentions_person', 'links_repo', 'links_to');",
  );

  const insRel = db.prepare(`
    INSERT OR REPLACE INTO doc_relations(src_id, dst_id, rel_type, weight, meta_json, updated_at)
    VALUES (?, ?, ?, ?, '{}', ?)
  `);

  let written = 0;

  // 1. collaborates_on (person <-> artifact) -> authored_by (weight >= 0.8) / mentions_person (< 0.8)
  const personEdges = db
    .prepare(`
      SELECT g.src, g.dst, g.weight
      FROM graph_edges g
      JOIN entities e ON e.id = g.src AND e.kind = 'person'
      JOIN artifacts a ON a.id = g.dst
      WHERE g.rel = 'collaborates_on'
    `)
    .all() as unknown as { src: string; dst: string; weight: number }[];
  for (const e of personEdges) {
    const relType = Number(e.weight) >= 0.8 ? "authored_by" : "mentions_person";
    insRel.run(e.dst, e.src, relType, Number(e.weight) || 1.0, nowIso);
    written++;
  }

  // 2. has_artifact (repo entity -> artifact) -> links_repo (artifact -> repo)
  const repoEdges = db
    .prepare(`
      SELECT g.src, g.dst, g.weight
      FROM graph_edges g
      JOIN entities e ON e.id = g.src AND e.kind = 'repo'
      JOIN artifacts a ON a.id = g.dst
      WHERE g.rel = 'has_artifact'
    `)
    .all() as unknown as { src: string; dst: string; weight: number }[];
  for (const e of repoEdges) {
    insRel.run(e.dst, e.src, "links_repo", Number(e.weight) || 1.0, nowIso);
    written++;
  }

  // 3. links_to (artifact -> artifact wikilinks)
  const linkEdges = db
    .prepare(`
      SELECT g.src, g.dst, g.weight
      FROM graph_edges g
      JOIN artifacts a1 ON a1.id = g.src
      JOIN artifacts a2 ON a2.id = g.dst
      WHERE g.rel = 'links_to' AND g.src != g.dst
    `)
    .all() as unknown as { src: string; dst: string; weight: number }[];
  for (const e of linkEdges) {
    insRel.run(e.src, e.dst, "links_to", Number(e.weight) || 1.0, nowIso);
    written++;
  }

  return written;
}

/**
 * Synchronize `graph_edges(rel = 'has_artifact')` and `doc_relations(rel_type = 'links_repo')`
 * whenever an artifact's `entity_id` is reassigned or cleared (`null`).
 */
export function syncArtifactEntityEdges(
  db: DatabaseSync,
  artifactId: string,
  nextEntityId: string | null,
  nowIso: string,
): void {
  db.prepare("DELETE FROM graph_edges WHERE dst = ? AND rel = 'has_artifact'").run(artifactId);
  db.prepare("DELETE FROM doc_relations WHERE src_id = ? AND rel_type = 'links_repo'").run(artifactId);
  if (!nextEntityId) return;

  db.prepare(
    "INSERT OR REPLACE INTO graph_edges(src, dst, rel, weight) VALUES (?, ?, 'has_artifact', 1.0)",
  ).run(nextEntityId, artifactId);

  const ent = db
    .prepare("SELECT kind FROM entities WHERE id = ?")
    .get(nextEntityId) as { kind: string } | undefined;
  if (ent?.kind === "repo") {
    db.prepare(`
      INSERT OR REPLACE INTO doc_relations(src_id, dst_id, rel_type, weight, meta_json, updated_at)
      VALUES (?, ?, 'links_repo', 1.0, '{}', ?)
    `).run(artifactId, nextEntityId, nowIso);
  }
}

/** Remove `doc_relations` rows referencing pruned or deleted artifacts. */
export function cleanupOrphanDocRelations(db: DatabaseSync): number {
  const res = db
    .prepare(`
      DELETE FROM doc_relations
      WHERE src_id NOT IN (SELECT id FROM artifacts)
         OR (
           dst_id NOT IN (SELECT id FROM artifacts)
           AND dst_id NOT IN (SELECT id FROM entities)
         )
    `)
    .run();
  return Number(res.changes ?? 0);
}

/**
 * Incrementally synchronize `doc_relations` for affected families/artifacts and refresh exports + graph edges.
 */
export function syncDocRelations(
  db: DatabaseSync,
  opts: {
    affectedFamilyIds?: Iterable<string>;
    prunedArtifactIds?: Iterable<string>;
    cfg?: KbConfig;
    nowIso?: string;
    includeGraphEdges?: boolean;
  } = {},
): number {
  const nowIso = opts.nowIso ?? new Date().toISOString();
  let written = 0;

  if (opts.prunedArtifactIds) {
    const delPruned = db.prepare("DELETE FROM doc_relations WHERE src_id = ? OR dst_id = ?");
    for (const pid of opts.prunedArtifactIds) {
      delPruned.run(pid, pid);
    }
  }

  if (opts.affectedFamilyIds) {
    written += materializeFamilyEdges(db, opts.affectedFamilyIds, nowIso);
  }
  written += materializeCrossFormatExports(db, opts.cfg, nowIso);
  if (opts.includeGraphEdges !== false) {
    written += materializeGraphDocRelations(db, nowIso);
  }
  cleanupOrphanDocRelations(db);
  return written;
}

/** Full idempotent rebuild of `doc_relations` across every family, export pair, person, repo, and wikilink. */
export function rebuildAllDocRelations(
  db: DatabaseSync,
  cfg?: KbConfig,
  nowIso = new Date().toISOString(),
): number {
  const fams = db
    .prepare(
      "SELECT DISTINCT doc_family_id FROM artifacts WHERE doc_family_id != '' AND doc_family_id NOT LIKE 'fam:single:%'",
    )
    .all() as unknown as { doc_family_id: string }[];
  db.exec("DELETE FROM doc_relations WHERE rel_type IN ('same_family', 'superseded_by');");
  let written = 0;
  written += materializeFamilyEdges(
    db,
    fams.map((f) => f.doc_family_id),
    nowIso,
  );
  written += materializeCrossFormatExports(db, cfg, nowIso);
  written += materializeGraphDocRelations(db, nowIso);
  cleanupOrphanDocRelations(db);
  return written;
}

export { formatGroupForKind };
