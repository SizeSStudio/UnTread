// 4-state document lifecycle detection & provably transitive 2-stage canonical election within a doc_family_id.
// Zero Condorcet cycles: versioned and unversioned candidates each have a strict total order, and their two
// unique maxima are compared once with a 60s living-trunk grace rule.
import { basename, extname } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { LIFECYCLE_STATUSES, type KbConfig, type LifecycleSource, type LifecycleStatus } from "../types.ts";
import { parseVersionTokens, type VersionTokens } from "./family.ts";

export type BaseLifecycleState = LifecycleStatus | "active_candidate";

export interface LifecycleOverrideHint {
  override_lifecycle?: string | null;
  pin_canonical?: number | null;
}

export interface LifecycleBaseInput {
  kind: string;
  category: string;
  domain: string;
  uri: string;
  title?: string;
  parseNote?: string;
  existingLifecycleStatus?: string;
  tokens: VersionTokens;
  override?: LifecycleOverrideHint | null;
}

export interface LifecycleBaseResult {
  state: BaseLifecycleState;
  source: LifecycleSource;
  pinned: boolean;
}

export interface FamilyElectionCandidate {
  id: string;
  mtime: number;
  tokens: VersionTokens;
  base: LifecycleBaseResult;
}

export interface FamilyElectionOutcome {
  id: string;
  lifecycleStatus: LifecycleStatus;
  lifecycleSource: LifecycleSource;
  supersededBy: string | null;
}

const LIFECYCLE_SET = new Set<string>(LIFECYCLE_STATUSES);

export function isValidLifecycleStatus(v: unknown): v is LifecycleStatus {
  return typeof v === "string" && LIFECYCLE_SET.has(v);
}

const LEGACY_PATH_RE =
  /(?:^|\/)(?:_?archive[sd]?|old|bak|backup|deprecated|obsolete|history|归档|历史归档|已结项|废弃)(?:\/|$)/i;
const LEGACY_NAME_RE =
  /(?:^|[\s._-]|(?<=[\u4e00-\u9fff]))(?:deprecated|obsolete|legacy|已废弃|已作废|作废)(?=$|[\s._-]|[\u4e00-\u9fff])/i;

const DRAFT_PATH_RE = /(?:^|\/)(?:scratch|drafts?|wip|tmp|temp)(?:\/|$)/i;
const OS_TEMP_ROOT_RE =
  /^(?:\/(?:private\/)?(?:var\/)?tmp\/|[a-z]:\/(?:windows\/temp|users\/[^/]+\/appdata\/local\/temp)\/)/i;
const SHORT_OR_HANDOFF_NOTE_RE = /(?:handoff|short_session|框架接续|盲审)/i;

export const LIVING_TRUNK_GRACE_MS = 60_000;

/**
 * Determine a single document's base lifecycle state before family canonical election.
 * Legacy & draft docs never compete for canonical unless explicitly human-pinned.
 */
export function detectLifecycleBase(input: LifecycleBaseInput): LifecycleBaseResult {
  const ov = input.override;
  if (ov && Number(ov.pin_canonical ?? 0) === 1) {
    return { state: "canonical", source: "human", pinned: true };
  }
  if (ov && isValidLifecycleStatus(ov.override_lifecycle)) {
    return { state: ov.override_lifecycle, source: "human", pinned: false };
  }

  const normUri = String(input.uri || "").replace(/^file:\/\//i, "").replace(/\\/g, "/");
  const pathForDraftCheck = normUri.replace(OS_TEMP_ROOT_RE, "");
  const isRemote = /^(?:https?|feishu|conversation|git|mailto):/i.test(normUri);
  const base = isRemote ? "" : basename(normUri);
  const stem = base ? basename(base, extname(base)) : "";
  const title = String(input.title || "");

  if (
    input.domain === "archive:legacy" ||
    input.category === "archive" ||
    LEGACY_PATH_RE.test(normUri) ||
    (base && (LEGACY_NAME_RE.test(base) || LEGACY_NAME_RE.test(stem))) ||
    LEGACY_NAME_RE.test(title)
  ) {
    return { state: "legacy", source: "auto", pinned: false };
  }

  const isDraftSession =
    input.kind === "session_digest" &&
    (input.existingLifecycleStatus === "draft" ||
      SHORT_OR_HANDOFF_NOTE_RE.test(String(input.parseNote || "")) ||
      SHORT_OR_HANDOFF_NOTE_RE.test(title));

  if (DRAFT_PATH_RE.test(pathForDraftCheck) || input.tokens.isDraftName || isDraftSession) {
    return { state: "draft", source: "auto", pinned: false };
  }

  return { state: "active_candidate", source: "auto", pinned: false };
}

function compareIdDesc(aId: string, bId: string): number {
  // Higher return value means `a` wins -> ascending ID wins tie-break (-id order).
  if (aId < bId) return 1;
  if (aId > bId) return -1;
  return 0;
}

/**
 * Strict total order on versioned candidates (`major !== null || dateStamp !== null || explicitFinal === 1`).
 * Positive means `a` beats `b`.
 * Tuple: [hasSemver (1>0), major ?? -1, minor ?? -1, patch ?? -1, explicitFinal (1>0), finalRev, isCopy===0?1:0, dateStamp ?? -1, mtime, -id].
 */
export function compareVersioned(a: FamilyElectionCandidate, b: FamilyElectionCandidate): number {
  const aHasSemver = a.tokens.major !== null ? 1 : 0;
  const bHasSemver = b.tokens.major !== null ? 1 : 0;
  if (aHasSemver !== bHasSemver) return aHasSemver - bHasSemver;

  const aMajor = a.tokens.major ?? -1;
  const bMajor = b.tokens.major ?? -1;
  if (aMajor !== bMajor) return aMajor - bMajor;

  const aMinor = a.tokens.major !== null ? a.tokens.minor : -1;
  const bMinor = b.tokens.major !== null ? b.tokens.minor : -1;
  if (aMinor !== bMinor) return aMinor - bMinor;

  const aPatch = a.tokens.major !== null ? a.tokens.patch : -1;
  const bPatch = b.tokens.major !== null ? b.tokens.patch : -1;
  if (aPatch !== bPatch) return aPatch - bPatch;

  if (a.tokens.explicitFinal !== b.tokens.explicitFinal) {
    return a.tokens.explicitFinal - b.tokens.explicitFinal;
  }

  if (a.tokens.finalRev !== b.tokens.finalRev) {
    return a.tokens.finalRev - b.tokens.finalRev;
  }

  const aNotCopy = a.tokens.isCopy === 0 ? 1 : 0;
  const bNotCopy = b.tokens.isCopy === 0 ? 1 : 0;
  if (aNotCopy !== bNotCopy) return aNotCopy - bNotCopy;

  const aDate = a.tokens.dateStamp ?? -1;
  const bDate = b.tokens.dateStamp ?? -1;
  if (aDate !== bDate) return aDate - bDate;

  if (a.mtime !== b.mtime) return a.mtime - b.mtime;

  return compareIdDesc(a.id, b.id);
}

/**
 * Strict total order on unversioned candidates. Positive means `a` beats `b`.
 * Tuple: [isCopy === 0 ? 1 : 0, mtime, -id].
 */
export function compareUnversioned(a: FamilyElectionCandidate, b: FamilyElectionCandidate): number {
  const aNotCopy = a.tokens.isCopy === 0 ? 1 : 0;
  const bNotCopy = b.tokens.isCopy === 0 ? 1 : 0;
  if (aNotCopy !== bNotCopy) return aNotCopy - bNotCopy;

  if (a.mtime !== b.mtime) return a.mtime - b.mtime;

  return compareIdDesc(a.id, b.id);
}

function isVersioned(tokens: VersionTokens): boolean {
  return tokens.major !== null || tokens.dateStamp !== null || tokens.explicitFinal === 1;
}

function pickBest(
  list: readonly FamilyElectionCandidate[],
  cmp: (a: FamilyElectionCandidate, b: FamilyElectionCandidate) => number,
): FamilyElectionCandidate | null {
  if (list.length === 0) return null;
  let best = list[0]!;
  for (let i = 1; i < list.length; i++) {
    const cur = list[i]!;
    if (cmp(cur, best) > 0) best = cur;
  }
  return best;
}

/**
 * Provably transitive, permutation-invariant 2-stage canonical election within one `doc_family_id`.
 * Stage 1: human `pin_canonical = 1` wins immediately.
 * Stage 2: partition remaining `active_candidate` rows into `versioned` vs `unversioned`, elect each partition's
 * strict-total-order maximum, then let `bestUnversioned` beat `bestVersioned` iff
 * `bestUnversioned.isCopy === 0 && bestUnversioned.mtime > bestVersioned.mtime + 60_000`.
 */
export function electFamilyCanonical(
  candidates: readonly FamilyElectionCandidate[],
): { winnerId: string | null; outcomes: FamilyElectionOutcome[] } {
  if (candidates.length === 0) return { winnerId: null, outcomes: [] };

  // Stage 1: Human pin wins immediately (deterministic tie-break if somehow >1 pinned)
  const pinned = candidates.filter((c) => c.base.pinned);
  const humanCanonical = candidates.filter((c) => !c.base.pinned && c.base.source === "human" && c.base.state === "canonical");
  const active = candidates.filter((c) => c.base.state === "active_candidate");

  let winner: FamilyElectionCandidate | null = null;
  if (pinned.length > 0) {
    winner = pickBest(pinned, (a, b) => (a.mtime !== b.mtime ? a.mtime - b.mtime : compareIdDesc(a.id, b.id)));
  } else if (humanCanonical.length > 0) {
    winner = pickBest(humanCanonical, (a, b) => (a.mtime !== b.mtime ? a.mtime - b.mtime : compareIdDesc(a.id, b.id)));
  } else if (active.length > 0) {
    // Stage 2: Partition into versioned vs unversioned
    const versioned = active.filter((c) => isVersioned(c.tokens));
    const unversioned = active.filter((c) => !isVersioned(c.tokens));
    const bestVersioned = pickBest(versioned, compareVersioned);
    const bestUnversioned = pickBest(unversioned, compareUnversioned);

    if (bestVersioned && bestUnversioned) {
      if (bestUnversioned.tokens.isCopy === 0 && bestUnversioned.mtime > bestVersioned.mtime + LIVING_TRUNK_GRACE_MS) {
        winner = bestUnversioned;
      } else {
        winner = bestVersioned;
      }
    } else {
      winner = bestVersioned ?? bestUnversioned;
    }
  }

  const winnerId = winner?.id ?? null;
  const outcomes: FamilyElectionOutcome[] = [];

  for (const c of candidates) {
    if (c.base.source === "human") {
      if (c.base.pinned) {
        if (c.id === winnerId) {
          outcomes.push({ id: c.id, lifecycleStatus: "canonical", lifecycleSource: "human", supersededBy: null });
        } else {
          outcomes.push({ id: c.id, lifecycleStatus: "superseded", lifecycleSource: "auto", supersededBy: winnerId });
        }
      } else if (c.base.state === "canonical") {
        if (c.id === winnerId) {
          outcomes.push({ id: c.id, lifecycleStatus: "canonical", lifecycleSource: "human", supersededBy: null });
        } else {
          outcomes.push({ id: c.id, lifecycleStatus: "superseded", lifecycleSource: "auto", supersededBy: winnerId });
        }
      } else if (c.base.state === "superseded") {
        outcomes.push({
          id: c.id,
          lifecycleStatus: "superseded",
          lifecycleSource: "human",
          supersededBy: winnerId && winnerId !== c.id ? winnerId : null,
        });
      } else {
        // human legacy or human draft
        outcomes.push({
          id: c.id,
          lifecycleStatus: c.base.state as LifecycleStatus,
          lifecycleSource: "human",
          supersededBy: null,
        });
      }
      continue;
    }

    if (c.base.state === "legacy" || c.base.state === "draft") {
      outcomes.push({
        id: c.id,
        lifecycleStatus: c.base.state,
        lifecycleSource: "auto",
        supersededBy: null,
      });
      continue;
    }

    // active_candidate
    if (c.id === winnerId) {
      outcomes.push({ id: c.id, lifecycleStatus: "canonical", lifecycleSource: "auto", supersededBy: null });
    } else {
      outcomes.push({
        id: c.id,
        lifecycleStatus: "superseded",
        lifecycleSource: "auto",
        supersededBy: winnerId,
      });
    }
  }

  return { winnerId, outcomes };
}

interface FamilyArtifactRow {
  id: string;
  kind: string;
  category: string;
  domain: string;
  uri: string;
  title: string;
  mtime: number;
  parse_note: string;
  version_rank: string;
  lifecycle_status: string;
  lifecycle_source: string;
  superseded_by: string | null;
}

interface OverrideLifecycleRow {
  target_key: string;
  override_lifecycle: string | null;
  pin_canonical: number;
}

function loadOverridesForArtifacts(db: DatabaseSync, ids: readonly string[]): Map<string, LifecycleOverrideHint> {
  const map = new Map<string, LifecycleOverrideHint>();
  if (ids.length === 0) return map;
  const keys: string[] = [];
  for (const id of ids) {
    keys.push(`doc:${id}`, `artifact:${id}`);
  }
  const placeholders = keys.map(() => "?").join(", ");
  const rows = db
    .prepare(
      `SELECT target_key, override_lifecycle, pin_canonical FROM human_overrides WHERE target_key IN (${placeholders})`,
    )
    .all(...keys) as unknown as OverrideLifecycleRow[];
  for (const r of rows) {
    const aid = r.target_key.startsWith("doc:") ? r.target_key.slice(4) : r.target_key.slice(9);
    // Prefer `doc:` over legacy `artifact:`
    if (r.target_key.startsWith("doc:") || !map.has(aid)) {
      map.set(aid, { override_lifecycle: r.override_lifecycle, pin_canonical: r.pin_canonical });
    }
  }
  return map;
}

/**
 * Re-run 2-stage transitive canonical election for one `doc_family_id` and persist any lifecycle changes.
 * Returns the IDs of artifacts whose lifecycle_status / lifecycle_source / superseded_by changed.
 */
export function recomputeFamily(
  db: DatabaseSync,
  docFamilyId: string,
  _cfg?: KbConfig,
): { winnerId: string | null; changedIds: string[]; memberIds: string[] } {
  if (!docFamilyId) return { winnerId: null, changedIds: [], memberIds: [] };
  const rows = db
    .prepare(`
      SELECT id, kind, category, domain, uri, title, mtime, parse_note, version_rank,
             lifecycle_status, lifecycle_source, superseded_by
      FROM artifacts
      WHERE doc_family_id = ?
      ORDER BY id ASC
    `)
    .all(docFamilyId) as unknown as FamilyArtifactRow[];
  if (rows.length === 0) return { winnerId: null, changedIds: [], memberIds: [] };

  const ovMap = loadOverridesForArtifacts(
    db,
    rows.map((r) => r.id),
  );

  const candidates: FamilyElectionCandidate[] = rows.map((r) => {
    const tokens = parseVersionTokens(r.version_rank);
    const base = detectLifecycleBase({
      kind: r.kind,
      category: r.category,
      domain: r.domain,
      uri: r.uri,
      title: r.title,
      parseNote: r.parse_note,
      existingLifecycleStatus: r.lifecycle_status,
      tokens,
      override: ovMap.get(r.id) ?? null,
    });
    return { id: r.id, mtime: Number(r.mtime) || 0, tokens, base };
  });

  const { winnerId, outcomes } = electFamilyCanonical(candidates);
  const byId = new Map(rows.map((r) => [r.id, r]));
  const upd = db.prepare(`
    UPDATE artifacts
    SET lifecycle_status = ?, lifecycle_source = ?, superseded_by = ?
    WHERE id = ?
  `);

  const changedIds: string[] = [];
  for (const out of outcomes) {
    const prev = byId.get(out.id);
    if (!prev) continue;
    const prevSup = prev.superseded_by ?? null;
    if (
      prev.lifecycle_status !== out.lifecycleStatus ||
      prev.lifecycle_source !== out.lifecycleSource ||
      prevSup !== out.supersededBy
    ) {
      upd.run(out.lifecycleStatus, out.lifecycleSource, out.supersededBy, out.id);
      changedIds.push(out.id);
    }
  }

  return { winnerId, changedIds, memberIds: rows.map((r) => r.id) };
}

/**
 * Recompute canonical election across every non-empty `doc_family_id` in the database.
 */
export function recomputeAllFamilies(
  db: DatabaseSync,
  cfg?: KbConfig,
): { familiesProcessed: number; changedCount: number } {
  const fams = db
    .prepare("SELECT DISTINCT doc_family_id FROM artifacts WHERE doc_family_id != '' ORDER BY doc_family_id ASC")
    .all() as unknown as { doc_family_id: string }[];
  let changedCount = 0;
  for (const f of fams) {
    const res = recomputeFamily(db, f.doc_family_id, cfg);
    changedCount += res.changedIds.length;
  }
  return { familiesProcessed: fams.length, changedCount };
}
