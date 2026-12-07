// Human L1 doc-meta override & rule-learning facade (`/node/v1/kb/apply-meta`).
// Wave 1-0 compilable stub — completed in w1-curation while allowing w1-api to compile cleanly in parallel.
import type { DatabaseSync } from "node:sqlite";
import type {
  DocClass,
  KbConfig,
  KbDocSummaryRow,
  LifecycleStatus,
  RuleMatchField,
} from "../types.ts";

export interface ApplyDocMetaRule {
  match_field: RuleMatchField;
  pattern: string;
}

export interface ApplyDocMetaInput {
  artifact_id: string;
  entity_id?: string | null;
  doc_class?: DocClass;
  lifecycle_status?: LifecycleStatus;
  pin_canonical?: boolean;
  note?: string;
  remember_rule?: ApplyDocMetaRule;
}

export interface ApplyDocMetaResult {
  ok: true;
  doc: KbDocSummaryRow;
  affected_docs: KbDocSummaryRow[];
  rule_applied_count: number;
  wiki_queued: boolean;
}

export type DocMetaErrorCode =
  | "not_found"
  | "conflicting_meta"
  | "unknown_entity"
  | "invalid_rule"
  | "not_implemented";

export class DocMetaError extends Error {
  readonly code: DocMetaErrorCode;
  readonly status: number;
  constructor(code: DocMetaErrorCode, message: string, status?: number) {
    super(message);
    this.name = "DocMetaError";
    this.code = code;
    this.status =
      status ??
      (code === "not_found"
        ? 404
        : code === "invalid_rule"
          ? 400
          : code === "not_implemented"
            ? 501
            : 409);
  }
}

/** Apply an L1 human metadata override, recompute family & dirty_entities, and optionally learn a routing rule. */
export function applyDocMetaOverride(
  _db: DatabaseSync,
  _input: ApplyDocMetaInput,
  _cfg?: KbConfig,
): ApplyDocMetaResult {
  throw new DocMetaError("not_implemented", "applyDocMetaOverride is not implemented in Wave 1-0 stub");
}
