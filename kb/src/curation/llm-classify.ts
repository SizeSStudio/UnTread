// Zero-dependency Node writer facade for validated L3 batch LLM classification results (`/node/v1/kb/apply-l3`).
// Wave 1-0 compilable stub — completed in w1-curation while allowing w1-api to compile cleanly in parallel.
import type { DatabaseSync } from "node:sqlite";
import type { DocClass, KbConfig, KbDocSummaryRow } from "../types.ts";

export interface ApplyL3Item {
  artifact_id: string;
  expected_content_sha256: string;
  expected_blob_sha256: string;
  cache_key: string;
  taxonomy_version: string;
  model: string;
  entity_id: string | null;
  doc_class: DocClass;
  confidence: number;
  reason: string;
}

export interface ApplyL3Result {
  ok: true;
  applied: number;
  skipped_stale: number;
  updated_docs: KbDocSummaryRow[];
}

/** Apply Hub-validated L3 batch results inside a Node write tx with optimistic hash + non-L1 guards. */
export function applyL3Results(
  _db: DatabaseSync,
  items: readonly ApplyL3Item[],
  _cfg?: KbConfig,
): ApplyL3Result {
  return {
    ok: true,
    applied: 0,
    skipped_stale: items.length,
    updated_docs: [],
  };
}
