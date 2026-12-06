// Pure deterministic routing and @mention resolution for Multi-Agent War Rooms (v0.27).
// Zero DB access so rules are transparent, shared, and exhaustively unit-testable.

/** Default maximum agent-to-agent (or cross-boundary task→room) wakes per root owner message. */
export const DEFAULT_WAKE_BUDGET = 5;
export const WAKE_BUDGET = DEFAULT_WAKE_BUDGET;

export type RouteReason = "mentions" | "steward" | "sole_member" | "no_route";

export type BudgetVerdict = "wake" | "wake_last" | "capped";

export interface RoomRoutingMember {
  agent_id: string;
  label: string;
  kind?: string;
}

export interface RouteRoomInput {
  /** Current room participant agent_ids, in join order. */
  members: readonly string[];
  /** Mentioned agent_ids (may contain non-members, which are always filtered out). */
  mentions: readonly string[];
  /** Room steward agent_id, or null/empty for none. */
  steward: string | null;
}

export interface RoomRouting {
  /** Agents to wake, in mention/priority order. Guaranteed subset of `members`. */
  targets: string[];
  /** Valid room members explicitly named by @mention. */
  named: string[];
  /** Why these targets were selected (or why nobody was woken). */
  reason: RouteReason;
  /** Human-readable explanation when `targets` is empty (or non-obvious). */
  explanation?: string;
}

export interface ParsedMentions {
  /** Resolved participant `agent_id`s in order of first appearance (deduplicated). */
  ids: string[];
  /** Raw matched mention tokens (without leading `@`). */
  matched: string[];
  /** Unresolved `@tokens` that matched no current room member (strangers are never auto-added). */
  unknown: string[];
}

/** Characters that may precede an `@mention` (avoids matching email addresses like `user@host`). */
const BEFORE_AT_FORBIDDEN = /[A-Za-z0-9._%+-]/;

/** Characters that terminate a bare `@token` when no known member label prefix matches. */
const TOKEN_CHAR = /[^@\s，。！？；：、（）()[\]{}<>"'`~!#$%^&*=+|\\/?,.;:]/;

/** Characters allowed inside an agent_id token (e.g. `specialist:auditor`, `node:local:claude`). */
const AGENT_ID_CHAR = /[A-Za-z0-9_.:-]/;

/**
 * Resolve explicit mention identifiers (with or without leading `@`) against current room members.
 * Supports exact `agent_id`, case-insensitive `agent_id`, and case-insensitive `label` (English/Chinese).
 * When multiple members share a label, prefers `kind === "main"` then the first matching member.
 * If `selfId` is provided, the sender is never included in `ids`.
 */
export function resolveNamed(
  wanted: readonly string[],
  members: readonly RoomRoutingMember[],
  selfId?: string,
): { ids: string[]; unknown: string[] } {
  const ids: string[] = [];
  const unknown: string[] = [];
  const seen = new Set<string>();

  for (const raw of wanted) {
    const trimmed = raw.trim().replace(/^@+/, "").trim();
    if (!trimmed) continue;
    const lower = trimmed.toLowerCase();

    const byExactId = members.find((m) => m.agent_id === trimmed);
    const byLowerId = byExactId ?? members.find((m) => m.agent_id.toLowerCase() === lower);
    let found = byLowerId;
    if (!found) {
      const byLabel = members.filter((m) => m.label.trim().toLowerCase() === lower);
      found = byLabel.find((m) => m.kind === "main") ?? byLabel[0];
    }

    if (!found) {
      unknown.push(raw.trim());
      continue;
    }
    if (selfId && found.agent_id === selfId) continue;
    if (!seen.has(found.agent_id)) {
      seen.add(found.agent_id);
      ids.push(found.agent_id);
    }
  }
  return { ids, unknown };
}

function isMentionBoundary(afterChar: string | undefined): boolean {
  if (afterChar === undefined) return true;
  return !TOKEN_CHAR.test(afterChar);
}

/**
 * Parse `@mention` directives from free text against current room members.
 * Supports:
 * - `@agent_id` (including colons/hyphens such as `@specialist:auditor`, `@node:local:claude`)
 * - `@label` (case-insensitive Chinese & English names, including labels containing spaces via longest match)
 * - `@"Quoted Label"` for explicit multi-word names
 * Never auto-adds strangers: unrecognized `@names` are returned in `unknown`.
 */
export function parseMentions(
  text: string,
  members: readonly RoomRoutingMember[],
  selfId?: string,
): ParsedMentions {
  const ids: string[] = [];
  const matched: string[] = [];
  const unknown: string[] = [];
  const seenIds = new Set<string>();
  const seenUnknown = new Set<string>();

  // Pre-build candidates sorted longest-first so multi-word or prefixed names match greedily.
  const candidates: Array<{ keyLower: string; len: number; member: RoomRoutingMember; isId: boolean }> = [];
  for (const member of members) {
    const idTrim = member.agent_id.trim();
    if (idTrim) {
      candidates.push({ keyLower: idTrim.toLowerCase(), len: idTrim.length, member, isId: true });
    }
    const labelTrim = member.label.trim();
    if (labelTrim && labelTrim.toLowerCase() !== idTrim.toLowerCase()) {
      candidates.push({ keyLower: labelTrim.toLowerCase(), len: labelTrim.length, member, isId: false });
    }
  }
  candidates.sort((a, b) => {
    if (b.len !== a.len) return b.len - a.len;
    if (a.isId !== b.isId) return a.isId ? -1 : 1;
    if (a.member.kind === "main" && b.member.kind !== "main") return -1;
    if (b.member.kind === "main" && a.member.kind !== "main") return 1;
    return 0;
  });

  const lowerText = text.toLowerCase();

  for (let i = 0; i < text.length; i++) {
    if (text[i] !== "@") continue;
    if (i > 0 && BEFORE_AT_FORBIDDEN.test(text[i - 1]!)) continue;

    const restStart = i + 1;
    if (restStart >= text.length) continue;

    // 1. Quoted mention: @"Label With Spaces"
    if (text[restStart] === '"' || text[restStart] === "'") {
      const quote = text[restStart]!;
      const endQuote = text.indexOf(quote, restStart + 1);
      if (endQuote > restStart + 1) {
        const inner = text.slice(restStart + 1, endQuote).trim();
        if (inner) {
          const res = resolveNamed([inner], members, selfId);
          if (res.ids.length > 0) {
            const id = res.ids[0]!;
            if (!seenIds.has(id)) {
              seenIds.add(id);
              ids.push(id);
              matched.push(inner);
            }
          } else if (res.unknown.length > 0 && !seenUnknown.has(inner)) {
            seenUnknown.add(inner);
            unknown.push(inner);
          }
          i = endQuote;
          continue;
        }
      }
    }

    // 2. Longest-prefix match against known room member agent_ids and labels (case-insensitive)
    let matchedCand: (typeof candidates)[number] | undefined;
    for (const c of candidates) {
      if (!lowerText.startsWith(c.keyLower, restStart)) continue;
      const afterIdx = restStart + c.len;
      const afterChar = afterIdx < text.length ? text[afterIdx] : undefined;
      if (c.isId) {
        if (afterChar !== undefined && AGENT_ID_CHAR.test(afterChar)) continue;
      } else if (!isMentionBoundary(afterChar)) {
        continue;
      }
      matchedCand = c;
      break;
    }

    if (matchedCand) {
      const rawMatched = text.slice(restStart, restStart + matchedCand.len);
      if (!selfId || matchedCand.member.agent_id !== selfId) {
        if (!seenIds.has(matchedCand.member.agent_id)) {
          seenIds.add(matchedCand.member.agent_id);
          ids.push(matchedCand.member.agent_id);
          matched.push(rawMatched);
        }
      }
      i = restStart + matchedCand.len - 1;
      continue;
    }

    // 3. Fallback: capture unknown token so caller knows a stranger was mentioned (never auto-added)
    let end = restStart;
    while (end < text.length && (AGENT_ID_CHAR.test(text[end]!) || TOKEN_CHAR.test(text[end]!))) {
      // Stop on sentence punctuation even if inside ASCII set (like trailing '.' or ':')
      if (/[.,;:!?]/.test(text[end]!) && (end + 1 >= text.length || /\s/.test(text[end + 1]!))) break;
      end++;
    }
    const token = text.slice(restStart, end).trim();
    if (token && !seenUnknown.has(token)) {
      seenUnknown.add(token);
      unknown.push(token);
    }
    if (end > restStart) i = end - 1;
  }

  return { ids, matched, unknown };
}

/**
 * Pure deterministic room routing rule:
 * 1. `@mentioned` current room members (never auto-add strangers),
 * 2. else `steward` (only if currently a member),
 * 3. else sole member if `members.length === 1`,
 * 4. else wake nobody & return a clear explanation.
 */
export function routeOwnerMessage(input: RouteRoomInput): RoomRouting {
  const memberSet = new Set(input.members);
  const named: string[] = [];
  const seen = new Set<string>();
  for (const id of input.mentions) {
    if (memberSet.has(id) && !seen.has(id)) {
      seen.add(id);
      named.push(id);
    }
  }

  if (named.length > 0) {
    return { targets: named, named, reason: "mentions" };
  }
  if (input.steward && memberSet.has(input.steward)) {
    return { targets: [input.steward], named: [], reason: "steward" };
  }
  if (input.members.length === 1) {
    return { targets: [input.members[0]!], named: [], reason: "sole_member" };
  }

  const explanation = input.members.length === 0
    ? "房间内当前没有成员，未唤醒任何智能体。"
    : input.steward
      ? `未 @ 指定在场成员，且当前管家「${input.steward}」不在房间成员列表中，未唤醒任何智能体；请 @ 指定成员或重新设置管家。`
      : "未 @ 指定成员且房间未设置管家（存在多名成员），未唤醒任何智能体；请使用 @成员名 指定回复者。";
  return { targets: [], named: [], reason: "no_route", explanation };
}

/**
 * Anti-loop wake budget verdict for agent-to-agent mentions and cross-boundary task→room wakes.
 * `spent` counts the wake being judged (1-indexed). On `spent === budget`, wakes with a final-wake warning.
 * Beyond `budget`, writes message to timeline without waking anyone until the owner speaks again.
 */
export function judgeMention(spent: number, budget: number = DEFAULT_WAKE_BUDGET): BudgetVerdict {
  const cap = Math.max(0, Math.floor(budget));
  if (cap === 0 || spent > cap) return "capped";
  return spent === cap ? "wake_last" : "wake";
}

/**
 * Returns targets that are all currently busy (so the message will queue behind in-flight replies).
 */
export function heldFor(targets: readonly string[], isBusy: (agentId: string) => boolean): string[] {
  return targets.length > 0 && targets.every(isBusy) ? [...targets] : [];
}
