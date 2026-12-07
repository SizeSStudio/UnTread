// R1 (§读5.1, 底线): who may see self/, charts, birth info, body records, the timeline and the other owner-level data
// whole. The one place that decides it; tools, prompt assembly and the ledger tools all ask here. Rule:
//   whole   — a turn I typed in a place that shows personal things whole: a client (console:*) or my Feishu DM
//   summary — a turn I typed in a shared place (workbench, admin chat), and every run a timer, approval, task or
//             system event started (job@ / system@): item level at most, a line or two, never the whole file
//   none    — anything else: another person's conversation, or a source label this file doesn't know (fail closed)
// Writes of owner-level data need `whole`, with one exception: appending a frozen row or a candidate that reads
// nothing back (outlook_submit, crosscheck_submit, self_candidate) runs at `summary` too, because the timers'
// rhythm writes them (the morning's 今日留意, a review's crosscheck, a night candidate) ※ (ledgers/tools.ts).
import { posix } from "node:path";
import { colOf, seesPersonal, type Col } from "../turn.ts";

export type Access = "whole" | "summary" | "none";

/** how many lines a summary may carry (底线: 「只提一两句」) and how long each line may be */
export const SUMMARY_LINES = 2;
export const SUMMARY_CHARS = 120;

/** The access a run with this source label has in this lane. Unknown label → colOf says others → none. */
export function accessFor(src: string, lane: string): Access {
  return colAccess(colOf(src), lane);
}

/** Same rule from a column (what the tool layer carries). */
export function colAccess(col: Col, lane: string): Access {
  if (col === "typed") return seesPersonal(lane) ? "whole" : "summary";
  if (col === "system") return "summary";
  return "none";
}

/** Paths are judged relative to agent-home; absolute paths into agent-home are folded to that form first. */
export function relToAgentHome(path: string, agentHome?: string): string {
  let p = path.replace(/\\/g, "/").trim();
  if (agentHome) {
    const ah = agentHome.replace(/\\/g, "/").replace(/\/$/, "");
    if (p === ah) return ".";
    if (p.startsWith(ah + "/")) p = p.slice(ah.length + 1);
  }
  return posix.normalize(p).replace(/^\.\//, "");
}

// What only I may read whole: self/ (habits, rhythms, charts, practice, outlooks, reviews, body summaries…), studies/
// (owner-only personal study wikis: study:ai / study:tradition), body records, the timeline, birth data (config/self.yaml;
// commandGuard keeps config/ out of reach anyway), the owner-only attachment area for body originals (private/), and
// VOICE.md (§寸7: the prompt carries it into my own turns; as a file it is read and changed only where I see personal
// things whole, never by dream or in others' talks).
const PRIVATE: RegExp[] = [
  /^VOICE\.md$/, /^self(\/|$)/, /^studies(\/|$)/, /^body(\/|$)/, /(^|\/)timeline(\.md)?(\/|$)/, /(^|\/)self\.ya?ml$/, /(^|\/)birth[^/]*$/, /(^|\/)private\/body(\/|$)/,
];
export const isPrivatePath = (path: string, agentHome?: string): boolean => PRIVATE.some((re) => re.test(relToAgentHome(path, agentHome)));

/**
 * The path guard for file tools. undefined = allowed; otherwise the reason, returned to the model as-is.
 * `shared`: a turn I typed in a shared place (turn.ts privacyCol passes "system" for it), so the reason says where.
 */
export function selfGuard(path: string, col: Col, agentHome?: string, shared = false): string | undefined {
  if (col === "typed") return undefined;
  const rel = relToAgentHome(path, agentHome);
  if (!PRIVATE.some((re) => re.test(rel))) return undefined;
  if (shared) return `这里是工作台或管理群，不是私聊也不是客户端：${rel} 在这里读不了整份；用 self_list 看具体条目，最多提一两句。`;
  return col === "system"
    ? `这个文件（${rel}）只在我亲手发消息的那一轮整份读。定时任务、审批、任务和系统事件触发的这一轮读不了整份；用 self_list 看具体条目，只引用相关的一两条。`
    : `这里不是我的对话，self/、身体记录和时间线都读不到（${rel}）。`;
}

/** The refusal for a whole read or a write of owner-level data `what` at this access; undefined = go ahead. */
export function refuseWhole(access: Access, what: string): string | undefined {
  if (access === "whole") return undefined;
  return access === "summary"
    ? `${what}只在我亲手发消息、而且在私聊或客户端里的那一轮整份读写。这一轮（定时任务、审批、任务、系统事件，或者共享的地方）最多看一两句；具体条目用 self_list。`
    : `这里不是我的对话，${what}一点都看不到。`;
}

/**
 * Owner-level text as this access may see it: whole as is; summary = the first SUMMARY_LINES non-empty lines, each
 * cut to SUMMARY_CHARS, and a line saying it was cut; none = nothing at all (not even that there is something).
 */
export function guardText(access: Access, text: string): string {
  if (access === "whole") return text;
  if (access === "none") return "";
  const lines = text.split("\n").map((l) => l.trim()).filter((l) => l && !/^#+\s*$/.test(l) && !/^---$/.test(l));
  const head = lines.slice(0, SUMMARY_LINES).map((l) => (l.length > SUMMARY_CHARS ? `${l.slice(0, SUMMARY_CHARS)}…` : l));
  return lines.length > SUMMARY_LINES || head.some((l) => l.endsWith("…"))
    ? `${head.join("\n")}\n（只给一两句：这一轮读不了整份）`
    : head.join("\n");
}
