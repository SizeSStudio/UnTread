// Curation Phase 2 ingest hook facade + shared weak-entity helper (`isCatchAllOrNull`).
// Wave 1-0 compilable no-op stubs — completed in w1-curation without touching kb/src/ingest.ts.
import type { DatabaseSync } from "node:sqlite";
import type { IngestContext } from "../ingest/context.ts";
import type { KbConfig } from "../types.ts";

/**
 * Shared guard determining whether an incoming deterministic entity assignment is weak (`null`,
 * `defaultWorkEntityId`, or listed in `catchAllEntityIds`) and therefore must NEVER overwrite
 * an existing `classification_source = 'l3_llm'` upgrade on unchanged content.
 */
export function isCatchAllOrNull(entityId: string | null | undefined, cfg: KbConfig): boolean {
  if (entityId == null || entityId === "") return true;
  const defaultWork = cfg.routingRules?.defaultWorkEntityId;
  if (defaultWork && entityId === defaultWork) return true;
  const catchAll = cfg.routingRules?.catchAllEntityIds;
  if (Array.isArray(catchAll) && catchAll.includes(entityId)) return true;
  return false;
}

export interface CurationPhase2Result {
  migrated: boolean;
  classifiedCount: number;
  familiesUpdated: number;
  relationsWritten: number;
  dirtyEntitiesTouched: number;
}

/** Idempotent one-time Wave 1 curation migration (guarded by meta.key = 'curation_v1_migrated'). */
export function migrateCurationV1(
  _db: DatabaseSync,
  _cfg?: KbConfig,
): { migrated: boolean; updated: number } {
  return { migrated: false, updated: 0 };
}

/** Phase 2 synchronous hook inside ingest's BEGIN IMMEDIATE tx: L1/L2 classification, families, lifecycle, relations, dirty_entities. */
export function runCurationPhase2(_ctx: IngestContext): CurationPhase2Result {
  return {
    migrated: false,
    classifiedCount: 0,
    familiesUpdated: 0,
    relationsWritten: 0,
    dirtyEntitiesTouched: 0,
  };
}
