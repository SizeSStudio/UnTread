// Pure watermark-aware delta briefing for Multi-Agent War Rooms (v0.27, inspired by Eta conversations/briefing.ts).
//
// Key invariants:
// 1. Collects room messages with `seq > participant.last_seq` (up to 100 earlier rows, 2,000 chars/row
//    with explicit omission/truncation notices).
// 2. Watermark lock invariant: if an earlier peer reply is still IN_FLIGHT (`queued` | `working`), lock `seen`
//    so the watermark does NOT advance past that row, inject `- <label> is still answering...`, and never drop
//    its final text once it lands.
// 3. Annotates each earlier message with `(to X; X replied / Y still answering)` and closes the earlier section
//    with a clear `(The above is background...)` delimiter so agents do not hijack peers' turns.

export const MAX_BRIEFING_ROWS = 100;
export const MAX_BRIEFING_ROW_CHARS = 2_000;

export const IN_FLIGHT_MESSAGE_STATUSES: ReadonlySet<string> = new Set(["queued", "working"]);

export const BACKGROUND_DELIMITER =
  "(The above is background: handled already, or not for you. Answer only the message below, unless it asks you to take up something above.)";

export interface BriefingMessage {
  id: string;
  seq: number;
  author_kind: string;
  author_id: string;
  author_label: string;
  kind: string;
  text: string;
  mentions: readonly string[];
  reply_to_id?: string | null;
  task_id?: string | null;
  status: string;
  meta_json?: string | null;
}

export interface BriefingInput {
  roomTitle: string;
  roomGoal?: string | null;
  /** The participant `agent_id` being woken. */
  me: string;
  /** Current watermark (`participant.last_seq`). */
  lastSeq: number;
  /** Room messages with `seq > lastSeq`, ordered oldest-first (may include `trigger`). */
  rows: readonly BriefingMessage[];
  /** The message that triggered this wake or steer. */
  trigger: BriefingMessage;
  /** Resolve a human-readable label for a participant `agent_id`. */
  agentLabel: (agentId: string) => string;
  /** Optional read-only list of room members (for orientation). */
  members?: readonly { agent_id: string; label: string; kind: string }[];
  /** Optional prior room decisions (for orientation when `lastSeq === 0`). */
  decisions?: readonly string[];
}

export interface BriefingResult {
  text: string;
  /** Updated watermark for `room_participants.last_seq` (locked if an earlier IN_FLIGHT row existed). */
  seen: number;
  /** True when watermark advancement was held back because a peer reply is still `queued` or `working`. */
  watermarkLocked: boolean;
  /** Number of earlier background rows omitted because more than 100 accumulated. */
  omittedCount: number;
}

function parseMeta(raw: string | null | undefined): Record<string, unknown> {
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

function stringList(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string" && x.length > 0) : [];
}

function clipRowText(text: string, seq: number): string {
  if (text.length <= MAX_BRIEFING_ROW_CHARS) return text;
  const omitted = text.length - MAX_BRIEFING_ROW_CHARS;
  return `${text.slice(0, MAX_BRIEFING_ROW_CHARS)}... (omitted ${omitted} chars, seq ${seq})`;
}

function kindPrefix(row: BriefingMessage): string {
  if (row.kind === "decision") return "[Decision] ";
  if (row.kind === "task_card") return row.task_id ? `[Task ${row.task_id}] ` : "[Task] ";
  if (row.kind === "steer") return "[Steer] ";
  return "";
}

/**
 * Compute `(to X, Y; X replied; Y still answering)` for an earlier room row so the woken agent
 * knows who was addressed and whether peers already handled or are currently handling it.
 */
function addresseeAnnotation(
  row: BriefingMessage,
  input: Pick<BriefingInput, "me" | "rows" | "agentLabel">,
): string {
  const meta = parseMeta(row.meta_json);
  const woke = Array.isArray(meta.woke)
    ? stringList(meta.woke)
    : row.kind === "mention"
      ? [...row.mentions]
      : [];
  const joined = stringList(meta.joined);
  const targets = [...new Set([...woke, ...joined])];
  if (targets.length === 0) return "";

  const displayName = (id: string) => (id === input.me ? "you" : input.agentLabel(id));
  const toList = targets.map((id) =>
    id === input.me ? `${input.agentLabel(id)} — you` : input.agentLabel(id),
  );

  const peerReplies = input.rows.filter(
    (reply) =>
      reply.author_kind === "agent" &&
      reply.reply_to_id === row.id &&
      targets.includes(reply.author_id),
  );

  const replied = targets.filter((id) =>
    peerReplies.some(
      (reply) =>
        reply.author_id === id &&
        !IN_FLIGHT_MESSAGE_STATUSES.has(reply.status) &&
        reply.status !== "error" &&
        reply.text.trim() !== "",
    ),
  );

  const answering = targets.filter(
    (id) =>
      !replied.includes(id) &&
      peerReplies.some(
        (reply) => reply.author_id === id && IN_FLIGHT_MESSAGE_STATUSES.has(reply.status),
      ),
  );

  const notes: string[] = [`to ${toList.join(", ")}`];
  if (replied.length > 0) notes.push(`${replied.map(displayName).join(", ")} replied`);
  if (answering.length > 0) notes.push(`${answering.map(displayName).join(", ")} still answering`);
  return `(${notes.join("; ")})`;
}

/**
 * Build a pure watermark-aware delta briefing for a woken room participant.
 */
export function buildBriefing(input: BriefingInput): BriefingResult {
  const ordered = [...input.rows]
    .filter((r) => r.seq > input.lastSeq)
    .sort((a, b) => a.seq - b.seq);

  const earlier: Array<{ seq: number; text: string }> = [];
  let seen = input.lastSeq;
  let blocked = false;

  for (const row of ordered) {
    const mine = row.author_kind === "agent" && row.author_id === input.me;
    if (row.id === input.trigger.id || mine) {
      if (!blocked) seen = Math.max(seen, row.seq);
      continue;
    }

    if (IN_FLIGHT_MESSAGE_STATUSES.has(row.status)) {
      blocked = true;
      // Another agent answering the same trigger in parallel is not an earlier background message,
      // though `blocked = true` still locks our watermark so we will see their finished reply next turn.
      if (row.reply_to_id === input.trigger.id) continue;
      const targetRow = ordered.find((other) => other.id === row.reply_to_id);
      const about = targetRow ? ` (${targetRow.author_label}'s message above)` : "";
      earlier.push({
        seq: row.seq,
        text: `- ${row.author_label} is still answering${about}...`,
      });
      continue;
    }

    if (!blocked) seen = Math.max(seen, row.seq);
    if (row.text.trim() === "") continue;

    const note = addresseeAnnotation(row, input);
    const prefix = kindPrefix(row);
    const body = clipRowText(row.text, row.seq);
    earlier.push({
      seq: row.seq,
      text: `- ${row.author_label}: ${prefix}${body}${note ? ` ${note}` : ""}`,
    });
  }

  // If trigger was not included in `rows`, advance `seen` past it only when watermark is not locked.
  if (!blocked && input.trigger.seq > seen) {
    seen = input.trigger.seq;
  }

  const omittedCount = Math.max(0, earlier.length - MAX_BRIEFING_ROWS);
  const kept = omittedCount > 0 ? earlier.slice(omittedCount) : earlier;

  const parts: string[] = [`[war_room: ${input.roomTitle}]`];
  if (input.lastSeq === 0) {
    if (input.roomGoal && input.roomGoal.trim()) {
      parts.push(`Goal: ${clipRowText(input.roomGoal.trim(), 0)}`);
    }
    if (input.members && input.members.length > 0) {
      parts.push(
        `Members: ${input.members.map((m) => `${m.label} (${m.agent_id}, ${m.kind})`).join(", ")}`,
      );
    }
    if (input.decisions && input.decisions.length > 0) {
      parts.push(
        "Recorded decisions:",
        ...input.decisions.slice(-20).map((d) => `- ${d}`),
      );
    }
  }

  if (kept.length > 0) {
    parts.push(
      "Since you last looked:",
      ...(omittedCount > 0
        ? [
            `(${omittedCount} earlier messages omitted, seq ${earlier[0]!.seq}–${earlier[omittedCount - 1]!.seq}; read room history if needed)`,
          ]
        : []),
      ...kept.map((item) => item.text),
      BACKGROUND_DELIMITER,
      "",
    );
  }

  parts.push(
    `${input.trigger.author_label} says:`,
    input.trigger.text,
  );

  return {
    text: parts.join("\n"),
    seen,
    watermarkLocked: blocked,
    omittedCount,
  };
}
