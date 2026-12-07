// Agent session log parser: distills claude / codex / pi / antigravity JSONL transcripts into user and assistant turns.
// Supports both in-memory strings and O(1)-RAM streaming reads with a >512 KiB JSONL line parse guard so giant lines
// never stall JSON.parse while preserving 100% raw bytes in lossless .jsonl.gz Vault archives.
import { createReadStream } from "node:fs";
import { StringDecoder } from "node:string_decoder";

export const MAX_SESSION_JSONL_LINE_CHARS = 524_288; // 512 KiB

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
  abortedExcluded?: boolean;
  largeLinesSkipped?: number;
}

export interface SessionParseState {
  userTurns: string[];
  asstTurns: string[];
  projHint: string;
  abortedExcluded: boolean;
  largeLinesSkipped: number;
}

export function createSessionParseState(parentName: string): SessionParseState {
  return {
    userTurns: [],
    asstTurns: [],
    projHint: parentName,
    abortedExcluded: false,
    largeLinesSkipped: 0,
  };
}

export function finalizeSessionParseState(state: SessionParseState): SessionTurns {
  return {
    userTurns: state.userTurns,
    asstTurns: state.asstTurns,
    projHint: state.projHint,
    ...(state.abortedExcluded ? { abortedExcluded: true } : {}),
    ...(state.largeLinesSkipped > 0 ? { largeLinesSkipped: state.largeLinesSkipped } : {}),
  };
}

function extractTextFromContent(c: unknown): string {
  if (typeof c === "string") return c;
  if (!Array.isArray(c)) return "";
  return c
    .filter((x): x is { type?: string; text?: string } => {
      if (!x || typeof x !== "object") return false;
      const ty = (x as { type?: string }).type;
      return ty === undefined || ty === "text" || ty === "input_text" || ty === "output_text";
    })
    .map((x) => (typeof x.text === "string" ? x.text : ""))
    .join(" ");
}

/**
 * Parse a single JSONL line into `state` for search/digest extraction.
 * Skips JSON.parse whenever `line.length > MAX_SESSION_JSONL_LINE_CHARS` (or `oversizedByteLen` is given),
 * emitting `[large_line: <bytes>B]` while leaving the raw transcript untouched in Vault `.jsonl.gz`.
 */
export function parseSessionJsonlLine(
  kind: string,
  line: string,
  state: SessionParseState,
  isExcluded: (s: string) => boolean,
  oversizedByteLen?: number,
): void {
  if (state.abortedExcluded) return;
  if (oversizedByteLen !== undefined || line.length > MAX_SESSION_JSONL_LINE_CHARS) {
    const byteLen = oversizedByteLen ?? Buffer.byteLength(line, "utf8");
    state.largeLinesSkipped++;
    state.asstTurns.push(`[large_line: ${byteLen}B]`);
    return;
  }
  if (!line.trim()) return;
  let obj: Record<string, unknown>;
  try {
    obj = JSON.parse(line) as Record<string, unknown>;
  } catch {
    return;
  }
  if (!obj || typeof obj !== "object") return;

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
                .filter((x): x is { type?: string; text?: string } =>
                  Boolean(x && typeof x === "object" && (x as { type?: string }).type === "text"),
                )
                .map((x) => x.text ?? "")
                .join(" ")
            : "";
      const t = cleanSessionText(rawTxt, 400);
      if (t.length >= 8 && !isExcluded(t)) state.userTurns.push(t);
    } else if (obj.type === "assistant" && Array.isArray(c)) {
      const rawTxt = c
        .filter((x): x is { type?: string; text?: string } =>
          Boolean(x && typeof x === "object" && (x as { type?: string }).type === "text"),
        )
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
        state.asstTurns.length = 0;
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
                .filter((x): x is { type?: string; text?: string } =>
                  Boolean(x && typeof x === "object" && (x as { type?: string }).type === "text"),
                )
                .map((x) => x.text ?? "")
                .join(" ")
            : "";
      const t = cleanSessionText(rawTxt, 420);
      if (t.length >= 8 && !isExcluded(t)) {
        if (msg.role === "user") state.userTurns.push(t);
        else if (msg.role === "assistant") state.asstTurns.push(t);
      }
    }
  } else if (kind === "antigravity") {
    if (typeof obj.cwd === "string" && obj.cwd.trim()) {
      state.projHint = obj.cwd.trim();
    } else if (typeof obj.workspace_uri === "string" && obj.workspace_uri.trim()) {
      state.projHint = obj.workspace_uri.trim();
    }
    const nestedMsg = obj.message && typeof obj.message === "object" ? (obj.message as Record<string, unknown>) : null;
    const roleRaw = String(nestedMsg?.role ?? obj.role ?? obj.type ?? "").toLowerCase();
    const contentRaw = nestedMsg?.content ?? nestedMsg?.text ?? obj.content ?? obj.text ?? obj.parts;
    const rawTxt = extractTextFromContent(contentRaw);
    const t = cleanSessionText(rawTxt, 450);
    if (t.length >= 8 && !isExcluded(t)) {
      if (roleRaw === "user") state.userTurns.push(t);
      else if (roleRaw === "assistant" || roleRaw === "model") state.asstTurns.push(t);
    }
  }
}

/**
 * Bounded-memory incremental UTF-8 line feeder for streaming JSONL parsing.
 * Drops accumulation of any line exceeding `MAX_SESSION_JSONL_LINE_CHARS` while counting its exact UTF-8 byte length
 * so multi-megabyte lines stay O(1) RAM and still trigger `[large_line: <bytes>B]`.
 */
export class BoundedJsonlLineFeeder {
  private readonly decoder = new StringDecoder("utf8");
  private readonly maxChars: number;
  private readonly onLine: (line: string, oversizedByteLen?: number) => void;
  private buf = "";
  private oversized = false;
  private oversizedBytes = 0;

  constructor(
    onLine: (line: string, oversizedByteLen?: number) => void,
    maxChars: number = MAX_SESSION_JSONL_LINE_CHARS,
  ) {
    this.onLine = onLine;
    this.maxChars = maxChars;
  }

  push(chunk: Buffer): void {
    this.processText(this.decoder.write(chunk));
  }

  end(): void {
    const tail = this.decoder.end();
    if (tail) this.processText(tail);
    if (this.oversized) {
      const bytes = this.oversizedBytes;
      this.oversized = false;
      this.oversizedBytes = 0;
      this.buf = "";
      this.onLine("", bytes);
    } else if (this.buf.length > 0) {
      const line = this.buf.endsWith("\r") ? this.buf.slice(0, -1) : this.buf;
      this.buf = "";
      this.onLine(line);
    }
  }

  private processText(text: string): void {
    let start = 0;
    while (start < text.length) {
      const nl = text.indexOf("\n", start);
      if (nl === -1) {
        this.appendFragment(text.slice(start));
        return;
      }
      const frag = text.slice(start, nl);
      if (this.oversized) {
        const cleanFrag = frag.endsWith("\r") ? frag.slice(0, -1) : frag;
        this.oversizedBytes += Buffer.byteLength(cleanFrag, "utf8");
        const totalBytes = this.oversizedBytes;
        this.oversized = false;
        this.oversizedBytes = 0;
        this.buf = "";
        this.onLine("", totalBytes);
      } else {
        this.appendFragment(frag);
        if (this.oversized) {
          const totalBytes = this.oversizedBytes;
          this.oversized = false;
          this.oversizedBytes = 0;
          this.buf = "";
          this.onLine("", totalBytes);
        } else {
          const line = this.buf.endsWith("\r") ? this.buf.slice(0, -1) : this.buf;
          this.buf = "";
          this.onLine(line);
        }
      }
      start = nl + 1;
    }
  }

  private appendFragment(frag: string): void {
    if (!frag) return;
    if (this.oversized) {
      this.oversizedBytes += Buffer.byteLength(frag, "utf8");
      return;
    }
    if (this.buf.length + frag.length > this.maxChars) {
      this.oversized = true;
      this.oversizedBytes = Buffer.byteLength(this.buf, "utf8") + Buffer.byteLength(frag, "utf8");
      this.buf = "";
      return;
    }
    this.buf += frag;
  }
}

export function parseSessionJsonl(
  kind: string,
  raw: string,
  parentName: string,
  isExcluded: (s: string) => boolean,
): SessionTurns {
  const state = createSessionParseState(parentName);
  for (const line of raw.split("\n")) {
    parseSessionJsonlLine(kind, line, state, isExcluded);
    if (state.abortedExcluded) break;
  }
  return finalizeSessionParseState(state);
}

/** Stream-parse a JSONL session log file line-by-line in O(1) RAM (guards against >512 KiB lines). */
export async function parseSessionJsonlFile(
  kind: string,
  filePath: string,
  parentName: string,
  isExcluded: (s: string) => boolean,
): Promise<SessionTurns> {
  const state = createSessionParseState(parentName);
  const stream = createReadStream(filePath, { highWaterMark: 64 * 1024 });
  const feeder = new BoundedJsonlLineFeeder((line, oversizedBytes) => {
    parseSessionJsonlLine(kind, line, state, isExcluded, oversizedBytes);
  });
  try {
    for await (const rawChunk of stream) {
      const chunk = Buffer.isBuffer(rawChunk) ? rawChunk : Buffer.from(rawChunk as Uint8Array);
      feeder.push(chunk);
      if (state.abortedExcluded) break;
    }
    if (!state.abortedExcluded) feeder.end();
  } catch {
    // ignore mid-read truncation or unreadable file
  } finally {
    stream.destroy();
  }
  return finalizeSessionParseState(state);
}
