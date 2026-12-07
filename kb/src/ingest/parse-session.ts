// Agent session log parser: distills claude / codex / pi JSONL transcripts into user and assistant turns.
// Supports both in-memory strings and streaming file reads so large JSONL logs use O(1) memory in Phase 1.
import { createReadStream } from "node:fs";
import { createInterface } from "node:readline";

export function cleanSessionText(s: string, maxLen: number): string {
  return s
    .replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, "")
    .replace(/<command-[^>]+>[\s\S]*?<\/command-[^>]+>/g, "")
    .replace(/```[\s\S]*?```/g, "[code]")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, maxLen);
}

export interface SessionTurns {
  userTurns: string[];
  asstTurns: string[];
  projHint: string;
}

interface ParseState {
  userTurns: string[];
  asstTurns: string[];
  projHint: string;
  abortedExcluded: boolean;
}

function consumeSessionLine(
  kind: string,
  line: string,
  state: ParseState,
  isExcluded: (s: string) => boolean,
): void {
  if (!line.trim()) return;
  let obj: Record<string, unknown>;
  try {
    obj = JSON.parse(line) as Record<string, unknown>;
  } catch {
    return;
  }
  if (kind === "claude") {
    const msg = obj.message as { content?: unknown } | undefined;
    if (!msg || typeof msg !== "object") return;
    const c = msg.content;
    if (obj.type === "user") {
      const rawTxt =
        typeof c === "string"
          ? c
          : Array.isArray(c)
            ? c
                .filter((x): x is { type?: string; text?: string } => Boolean(x && typeof x === "object" && (x as { type?: string }).type === "text"))
                .map((x) => x.text ?? "")
                .join(" ")
            : "";
      const t = cleanSessionText(rawTxt, 400);
      if (t.length >= 8 && !isExcluded(t)) state.userTurns.push(t);
    } else if (obj.type === "assistant" && Array.isArray(c)) {
      const rawTxt = c
        .filter((x): x is { type?: string; text?: string } => Boolean(x && typeof x === "object" && (x as { type?: string }).type === "text"))
        .map((x) => x.text ?? "")
        .join(" ");
      const t = cleanSessionText(rawTxt, 480);
      if (t.length >= 20 && !isExcluded(t)) state.asstTurns.push(t);
    }
  } else if (kind === "codex") {
    const payload = obj.payload as { cwd?: unknown; role?: unknown; content?: unknown } | undefined;
    if (obj.type === "session_meta" && payload?.cwd) {
      state.projHint = String(payload.cwd);
      if (isExcluded(state.projHint)) {
        state.userTurns.length = 0;
        state.abortedExcluded = true;
      }
    } else if (obj.type === "response_item" && payload && Array.isArray(payload.content)) {
      const rawTxt = payload.content
        .filter((x): x is { type?: string; text?: string } => {
          const ty = x && typeof x === "object" ? (x as { type?: string }).type : "";
          return ty === "input_text" || ty === "output_text" || ty === "text";
        })
        .map((x) => x.text ?? "")
        .join(" ");
      const t = cleanSessionText(rawTxt, 450);
      if (t.length < 8 || t.startsWith("# AGENTS") || t.startsWith("<environment_context") || isExcluded(t)) {
        return;
      }
      if (payload.role === "user") state.userTurns.push(t);
      else if (payload.role === "assistant") state.asstTurns.push(t);
    }
  } else if (kind === "pi") {
    if (obj.type === "session" && obj.cwd) state.projHint = String(obj.cwd);
    else if (obj.type === "message" && obj.message && typeof obj.message === "object") {
      const msg = obj.message as { role?: unknown; content?: unknown };
      const c = msg.content;
      const rawTxt =
        typeof c === "string"
          ? c
          : Array.isArray(c)
            ? c
                .filter((x): x is { type?: string; text?: string } => Boolean(x && typeof x === "object" && (x as { type?: string }).type === "text"))
                .map((x) => x.text ?? "")
                .join(" ")
            : "";
      const t = cleanSessionText(rawTxt, 420);
      if (t.length >= 8 && !isExcluded(t)) {
        if (msg.role === "user") state.userTurns.push(t);
        else if (msg.role === "assistant") state.asstTurns.push(t);
      }
    }
  }
}

export function parseSessionJsonl(
  kind: string,
  raw: string,
  parentName: string,
  isExcluded: (s: string) => boolean,
): SessionTurns {
  const state: ParseState = { userTurns: [], asstTurns: [], projHint: parentName, abortedExcluded: false };
  for (const line of raw.split("\n")) {
    consumeSessionLine(kind, line, state, isExcluded);
    if (state.abortedExcluded) break;
  }
  return { userTurns: state.userTurns, asstTurns: state.asstTurns, projHint: state.projHint };
}

/** Stream-parse a JSONL session log file line-by-line so large logs never load whole buffers into RAM. */
export async function parseSessionJsonlFile(
  kind: string,
  filePath: string,
  parentName: string,
  isExcluded: (s: string) => boolean,
): Promise<SessionTurns> {
  const state: ParseState = { userTurns: [], asstTurns: [], projHint: parentName, abortedExcluded: false };
  const stream = createReadStream(filePath, { encoding: "utf8" });
  const rl = createInterface({ input: stream, crlfDelay: Infinity });
  try {
    for await (const line of rl) {
      consumeSessionLine(kind, line, state, isExcluded);
      if (state.abortedExcluded) break;
    }
  } catch {
    // ignore mid-read truncation or unreadable file
  } finally {
    rl.close();
    stream.destroy();
  }
  return { userTurns: state.userTurns, asstTurns: state.asstTurns, projHint: state.projHint };
}
