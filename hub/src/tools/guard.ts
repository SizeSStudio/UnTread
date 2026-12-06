// Two guards, each in exactly one place (03 tools). selfGuard: who may read self/ whole (R1, §读5.1) — it lives in
// memory/self-guard.ts with the rest of R1 and is re-exported here. commandGuard: where bash and file tools may not
// go (soft boundary, §底3.8) — it looks at where, never at what is written.
//
// commandGuard has two layers (#94, #112, §底3.8):
//   硬红线 (hardRedLine) — secrets.env, keys/, the admin socket / run dirs, any process's environ, channel CLI
//     credentials, secret-looking $UT_* / $SBOT_* variables and env/printenv dumps of them. Refused for everyone,
//     read or write, path or command.
//   状态层 — only the hub's five core state subdirs under $UT_HOME (db/, config/, agent-home/, blobs/,
//     backup-staging/), plus destructive or sweeping access aimed at the home root itself. Sibling / peripheral dirs
//     (ut-issue-ops/, logs/, node/, …) and plain read-only listing of the home root are NOT blocked. Core state subdirs
//     are refused by default; a turn typed in a private place (`ownerRead`) may READ them to troubleshoot.
import { homedir } from "node:os";
import { posix } from "node:path";
import { recordTrace } from "../audit/traces.ts";
import type { Db } from "../db/db.ts";

export { relToAgentHome, selfGuard } from "../memory/self-guard.ts";

export interface GuardTraceCtx {
  db: Db;
  traceId: string;
  tool?: string;
  runId?: string;
  col?: string;
}

export interface GuardEnv {
  sbotHome: string;
  extraDenied?: string[];
  /** a turn typed by the user in a private place (registry: privacyCol === "typed"): core state subdirs may be read */
  ownerRead?: boolean;
  /** what the text is: a path read, a path written, or a command (default — judged by isReadOnlyCommand) */
  access?: "read" | "write" | "cmd";
  /** the directory a command runs in; matched like the command, never judged as a program */
  cwd?: string;
  /** optional audit trace target; when provided, guardCheck() records rule hit/pass without raw command or private text */
  trace?: GuardTraceCtx;
}

export interface HardRedLineEnv {
  sbotHome: string;
  access?: "read" | "write" | "cmd";
  cwd?: string;
}

export interface GuardVerdict {
  layer: "hard" | "state" | "extra";
  name: string;
  reason: string;
  access: "read" | "write" | "cmd";
  /** true when blocked for trying to write/mutate Hub core state (non-readonly command or write access) */
  writeAttempt: boolean;
  /** true when blocked for globbing / recursing / cd-ing across Hub directories */
  sweep?: boolean;
}

const STATE_SUBDIRS = ["db", "config", "agent-home", "blobs", "backup-staging"] as const;
const STATE_SUB_ALT = STATE_SUBDIRS.join("|");
const PATH_END = `(?=[/\\s"'\`),;|&*?]|$)`;

const esc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const norm = (s: string) => s.replace(/\\/g, "/");
const homeOf = (env: { sbotHome: string }) => norm(env.sbotHome).replace(/\/+$/, "");

const refusal = (name: string) => `拒绝：这条命令或路径碰到了 ${name}（密钥和凭证谁都不给碰，§底3.8 硬红线）。换个不碰它的做法。`;

// Sensitive variable expansion or command substitution that must NEVER be stripped from double-quoted/unquoted text.
const UNSAFE_TEXT_EXPANSION_RE = /\$\(|`|\$\{?(?:UT|SBOT)_(?:SECRETS|[A-Z0-9_]*(?:TOKEN|SECRET|PASS|CRED|_KEY)[A-Z0-9_]*)\}?/;
// Pure `$(cat <<'DELIM'\n...\nDELIM\n)` literal carrier (quoted delimiter guarantees zero expansion in POSIX shell).
const QUOTED_CAT_HEREDOC_RE = /^\s*\$\(\s*cat\s+<<-?\s*(?:'([^'\n]+)'|"([^"\n]+)"|\\([^\s;&|'"<>]+))\s*\r?\n([\s\S]*)\)\s*$/;

function isPureQuotedCatHeredoc(raw: string): boolean {
  const m = QUOTED_CAT_HEREDOC_RE.exec(raw);
  if (!m) return false;
  const delim = m[1] ?? m[2] ?? m[3] ?? "";
  if (!delim) return false;
  const body = m[4] ?? "";
  const lines = body.split(/\r?\n/);
  // Find the closing delimiter line; nothing executable may follow it inside $(...)
  let closedAt = -1;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    if (line === delim || line.replace(/^\t+/, "") === delim) {
      closedAt = i;
      break;
    }
  }
  if (closedAt === -1) return false;
  return lines.slice(closedAt + 1).every((l) => l.trim() === "");
}

interface WordPart {
  quote: "single" | "double" | "none";
  value: string;
}

interface ShellToken {
  kind: "op" | "word";
  raw: string;
  parts?: WordPart[];
}

const OP_TOKENS = new Set(["&&", "||", "|", ";", "&", "\n"]);
const REDIR_OP_RE = /^(?:\d*>>?|\d*<&|\d*>&|\d*<>|\d*<|&>>?|<<<|<<-?)$/;

function tokenizeShell(cmd: string): ShellToken[] | null {
  const tokens: ShellToken[] = [];
  const n = cmd.length;
  let i = 0;
  while (i < n) {
    const ch = cmd[i]!;
    if (ch === " " || ch === "\t" || ch === "\r") { i++; continue; }
    if (ch === "\n") { tokens.push({ kind: "op", raw: "\n" }); i++; continue; }
    // Comment until end of line
    if (ch === "#") {
      while (i < n && cmd[i] !== "\n") i++;
      continue;
    }
    // Control operators
    const two = cmd.slice(i, i + 2);
    if (two === "&&" || two === "||") { tokens.push({ kind: "op", raw: two }); i += 2; continue; }
    if (ch === "|" || ch === ";" || ch === "&") {
      if (ch === "&" && (cmd[i + 1] === ">")) {
        const len = cmd[i + 2] === ">" ? 3 : 2;
        tokens.push({ kind: "op", raw: cmd.slice(i, i + len) });
        i += len;
        continue;
      }
      tokens.push({ kind: "op", raw: ch });
      i++;
      continue;
    }
    // Redirections (optional leading fd digit)
    const rest = cmd.slice(i);
    const rm = /^(?:\d*(?:>>|>&|<&|<>|<<<|<<-|<<|>|<))/.exec(rest);
    if (rm) {
      tokens.push({ kind: "op", raw: rm[0]! });
      i += rm[0]!.length;
      continue;
    }
    // Word token (may concatenate unquoted / single-quoted / double-quoted segments)
    const start = i;
    const parts: WordPart[] = [];
    while (i < n) {
      const c = cmd[i]!;
      if (c === " " || c === "\t" || c === "\r" || c === "\n" || c === "|" || c === ";" || c === "&" || c === "<" || c === ">") break;
      if (c === "'") {
        i++;
        const s = i;
        while (i < n && cmd[i] !== "'") i++;
        if (i >= n) return null; // unclosed single quote → fail closed
        parts.push({ quote: "single", value: cmd.slice(s, i) });
        i++;
      } else if (c === '"') {
        i++;
        let val = "";
        let closed = false;
        while (i < n) {
          const dc = cmd[i]!;
          if (dc === "\\" && i + 1 < n) {
            val += dc + cmd[i + 1]!;
            i += 2;
            continue;
          }
          if (dc === '"') { i++; closed = true; break; }
          val += dc;
          i++;
        }
        if (!closed) return null; // unclosed double quote → fail closed
        parts.push({ quote: "double", value: val });
      } else {
        let val = "";
        while (i < n) {
          const uc = cmd[i]!;
          if (uc === " " || uc === "\t" || uc === "\r" || uc === "\n" || uc === "|" || uc === ";" || uc === "&" || uc === "<" || uc === ">" || uc === "'" || uc === '"') break;
          if (uc === "\\" && i + 1 < n) {
            val += uc + cmd[i + 1]!;
            i += 2;
            continue;
          }
          val += uc;
          i++;
        }
        parts.push({ quote: "none", value: val });
      }
    }
    tokens.push({ kind: "word", raw: cmd.slice(start, i), parts });
  }
  return tokens;
}

const wordText = (tok: ShellToken): string => (tok.parts ? tok.parts.map((p) => p.value).join("") : tok.raw);

function isSafeLiteralParts(parts: readonly WordPart[]): boolean {
  for (const p of parts) {
    if (p.quote === "single") continue;
    if (p.quote === "double" && isPureQuotedCatHeredoc(p.value)) continue;
    if (UNSAFE_TEXT_EXPANSION_RE.test(p.value)) return false;
  }
  return true;
}

/** Check if a `--flag=VALUE` / `-mVALUE` token has a safe literal value portion (after `prefixLen` chars). */
function safeFlagValueRaw(tok: ShellToken, prefix: string): string | undefined {
  if (!tok.parts) return undefined;
  // Walk parts until `prefix.length` chars of logical text are consumed, then verify the remainder is safe literal.
  let remain = prefix.length;
  const valParts: WordPart[] = [];
  for (const p of tok.parts) {
    if (remain <= 0) {
      valParts.push(p);
    } else if (p.value.length <= remain) {
      remain -= p.value.length;
    } else {
      valParts.push({ quote: p.quote, value: p.value.slice(remain) });
      remain = 0;
    }
  }
  if (remain > 0 || valParts.length === 0) return undefined;
  return isSafeLiteralParts(valParts) ? `${prefix}<text>` : undefined;
}

const GIT_VAL_OPTS = new Set(["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env"]);

function gitSubcommand(args: readonly string[]): string {
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (GIT_VAL_OPTS.has(a)) { i++; continue; }
    if (a.startsWith("-")) continue;
    return a;
  }
  return "";
}

function extractSimpleCommandWords(line: string): string[] | null {
  // Never strip heredocs fed into pipes (e.g. `cat <<'EOF' | sh`), command substitutions, or multi-command lines.
  if (/[|`]|(\$\()/.test(line)) return null;
  const toks = tokenizeShell(line);
  if (!toks || toks.some((t) => t.kind === "op" && OP_TOKENS.has(t.raw))) return null;
  const words: string[] = [];
  for (let i = 0; i < toks.length; i++) {
    const t = toks[i]!;
    if (t.kind === "op") {
      if (REDIR_OP_RE.test(t.raw)) i++; // skip redirection target
      continue;
    }
    const txt = wordText(t);
    if (!words.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(txt)) continue;
    words.push(txt);
  }
  return words.length ? words : null;
}

function isGhOrGitTextCarrier(bin: string, args: readonly string[]): boolean {
  if (bin === "git") {
    const sub = gitSubcommand(args);
    return sub === "commit" || sub === "tag" || sub === "notes";
  }
  if (bin === "gh") {
    const pos = args.filter((w) => !w.startsWith("-"));
    return (pos[0] === "issue" || pos[0] === "pr" || pos[0] === "release")
      && (pos[1] === "create" || pos[1] === "comment" || pos[1] === "edit");
  }
  return false;
}

function isSafeHeredocHeader(headerLine: string): boolean {
  const words = extractSimpleCommandWords(headerLine);
  if (!words) return false;
  const bin = words[0]!.replace(/^.*\//, "");
  // `cat` is only safe when it has no file operands (so `cat secrets.env <<'EOF'` stays untouched)
  if (bin === "cat") return words.slice(1).every((w) => w === "-" || w.startsWith("-"));
  if (bin === "tee") return true;
  return isGhOrGitTextCarrier(bin, words.slice(1));
}

function isSafeSubHeredocPrefix(prefix: string): boolean {
  const words = extractSimpleCommandWords(prefix);
  if (!words) return false;
  return isGhOrGitTextCarrier(words[0]!.replace(/^.*\//, ""), words.slice(1));
}

/** Strip quoted-delimiter heredoc bodies for safe literal-carrier commands (`cat > file`, `tee`, `gh`, `git`),
 * including `--body "$(cat <<'EOF'\n...\nEOF\n)"` (even when the body itself contains double quotes). */
function stripSafeQuotedHeredocs(cmd: string): string {
  if (!cmd.includes("<<")) return cmd;
  const lines = cmd.split(/\r?\n/);
  const out: string[] = [];
  const subHeredocRe = /(?:--title|-t|--body|-b|--message|-[a-zA-Z]*m)(?:\s+|=)"\$\(\s*cat\s+<<(-?)\s*(?:'([^'\n]+)'|\\([^\s;&|'"<>]+))\s*$/;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    out.push(line);
    const subM = subHeredocRe.exec(line);
    if (subM) {
      const stripTabs = subM[1] === "-";
      const delim = subM[2] ?? subM[3] ?? "";
      const prefix = line.slice(0, subM.index);
      if (delim && isSafeSubHeredocPrefix(prefix)) {
        let end = -1;
        for (let j = i + 1; j < lines.length; j++) {
          const candidate = stripTabs ? lines[j]!.replace(/^\t+/, "") : lines[j]!;
          if (candidate === delim) { end = j; break; }
        }
        // Only strip if `)"` closes immediately on the next line (nothing executable may follow inside `$(...)`)
        if (end !== -1 && end + 1 < lines.length && /^\s*\)"/.test(lines[end + 1]!)) {
          out.push(lines[end]!);
          i = end;
          continue;
        }
      }
      return cmd; // malformed or suspicious command substitution → fail closed
    }
    const m = /<<(-?)\s*(?:'([^'\n]+)'|"([^"\n]+)"|\\([^\s;&|'"<>]+))/.exec(line);
    if (!m || !isSafeHeredocHeader(line)) continue;
    const stripTabs = m[1] === "-";
    const delim = m[2] ?? m[3] ?? m[4] ?? "";
    if (!delim) continue;
    let end = -1;
    for (let j = i + 1; j < lines.length; j++) {
      const candidate = stripTabs ? lines[j]!.replace(/^\t+/, "") : lines[j]!;
      if (candidate === delim) { end = j; break; }
    }
    if (end === -1) return cmd; // unclosed heredoc → fail closed
    out.push(lines[end]!);
    i = end;
  }
  return out.join("\n");
}

function sanitizeSegment(seg: ShellToken[], hasPipe: boolean): string {
  // Collect indices of real command words (excluding redirection ops/targets and leading VAR=val assignments)
  const wordIdxs: number[] = [];
  for (let i = 0; i < seg.length; i++) {
    const t = seg[i]!;
    if (t.kind === "op") {
      if (REDIR_OP_RE.test(t.raw)) i++; // skip redirection target so it is ALWAYS checked verbatim
      continue;
    }
    const txt = wordText(t);
    if (!wordIdxs.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(txt)) continue;
    wordIdxs.push(i);
  }
  if (!wordIdxs.length) return seg.map((t) => t.raw).join(" ");

  const words = wordIdxs.map((idx) => wordText(seg[idx]!));
  const bin = words[0]!.replace(/^.*\//, "");
  const out = seg.map((t) => t.raw);

  const replaceIfSafe = (segIdx: number) => {
    const tok = seg[segIdx];
    if (!tok || tok.kind !== "word" || !tok.parts) return;
    if (isSafeLiteralParts(tok.parts)) out[segIdx] = "<text>";
  };

  if (bin === "gh") {
    const pos: string[] = [];
    for (let k = 1; k < words.length; k++) {
      const w = words[k]!;
      if (w === "--") break;
      if (w.startsWith("-")) {
        if (w === "-R" || w === "--repo" || w === "-t" || w === "--title" || w === "-b" || w === "--body"
          || w === "-F" || w === "--body-file" || w === "-l" || w === "--label" || w === "-a" || w === "--assignee"
          || w === "-B" || w === "--base" || w === "-H" || w === "--head") k++;
        continue;
      }
      pos.push(w);
    }
    const isTextCarrier = (pos[0] === "issue" || pos[0] === "pr" || pos[0] === "release")
      && (pos[1] === "create" || pos[1] === "comment" || pos[1] === "edit");
    if (isTextCarrier) {
      for (let k = 1; k < wordIdxs.length; k++) {
        const w = words[k]!;
        const idx = wordIdxs[k]!;
        if (w === "--") break;
        if (w === "-t" || w === "--title" || w === "-b" || w === "--body") {
          if (k + 1 < wordIdxs.length) { replaceIfSafe(wordIdxs[k + 1]!); k++; }
        } else if (w.startsWith("--title=")) {
          const r = safeFlagValueRaw(seg[idx]!, "--title=");
          if (r) out[idx] = r;
        } else if (w.startsWith("--body=")) {
          const r = safeFlagValueRaw(seg[idx]!, "--body=");
          if (r) out[idx] = r;
        } else if (w.length > 2 && (w.startsWith("-t") || w.startsWith("-b"))) {
          const r = safeFlagValueRaw(seg[idx]!, w.slice(0, 2));
          if (r) out[idx] = r;
        }
      }
    }
  } else if (bin === "git") {
    let subIdx = -1;
    let sub = "";
    for (let k = 1; k < words.length; k++) {
      const w = words[k]!;
      if (GIT_VAL_OPTS.has(w)) { k++; continue; }
      if (w.startsWith("-")) continue;
      sub = w;
      subIdx = k;
      break;
    }
    if (sub === "commit" || sub === "tag" || sub === "notes") {
      for (let k = subIdx + 1; k < wordIdxs.length; k++) {
        const w = words[k]!;
        const idx = wordIdxs[k]!;
        if (w === "--") break;
        if (w === "-m" || w === "--message" || /^-[a-zA-Z]*m$/.test(w)) {
          if (k + 1 < wordIdxs.length) { replaceIfSafe(wordIdxs[k + 1]!); k++; }
        } else if (w.startsWith("--message=")) {
          const r = safeFlagValueRaw(seg[idx]!, "--message=");
          if (r) out[idx] = r;
        } else if (/^-m.+/.test(w)) {
          const r = safeFlagValueRaw(seg[idx]!, "-m");
          if (r) out[idx] = r;
        }
      }
    }
  } else if ((bin === "echo" || bin === "printf") && !hasPipe) {
    // Only strip literal text args when not piped into another program (prevents `echo secrets.env | xargs cat`).
    for (let k = 1; k < wordIdxs.length; k++) {
      const w = words[k]!;
      if (bin === "printf" && w === "-v") { k++; continue; }
      if (k === 1 && bin === "echo" && /^-[neE]+$/.test(w)) continue;
      replaceIfSafe(wordIdxs[k]!);
    }
  }

  return out.join(" ");
}

/**
 * Strip safe literal-text carrier arguments (e.g. `gh issue/pr --title/--body`, `git commit -m`, unpiped `echo`,
 * quoted heredoc bodies for `cat`/`tee`/`gh`/`git`) before guard matching so prose mentioning `secrets.env` or
 * `$SBOT_HOME` does not false-positive. Fail-closed: malformed quotes, command substitutions, secret variable
 * expansions, pipes to executors, and redirection targets are ALWAYS preserved verbatim.
 */
export function sanitizeCommandText(cmd: string): string {
  const noHeredoc = stripSafeQuotedHeredocs(cmd);
  const toks = tokenizeShell(noHeredoc);
  if (!toks) return cmd; // unclosed quotes → fail closed

  // Split into pipelines separated by `;`, `&&`, `||`, `&`, `\n`
  const outParts: string[] = [];
  let pipeline: ShellToken[][] = [[]];
  const flushPipeline = () => {
    const nonEmpty = pipeline.filter((s) => s.length > 0);
    if (!nonEmpty.length) { pipeline = [[]]; return; }
    const hasPipe = nonEmpty.length > 1;
    outParts.push(nonEmpty.map((s) => sanitizeSegment(s, hasPipe)).join(" | "));
    pipeline = [[]];
  };

  for (const tok of toks) {
    if (tok.kind === "op" && tok.raw === "|") {
      pipeline.push([]);
    } else if (tok.kind === "op" && OP_TOKENS.has(tok.raw)) {
      flushPipeline();
      outParts.push(tok.raw);
    } else {
      pipeline[pipeline.length - 1]!.push(tok);
    }
  }
  flushPipeline();
  return outParts.join(" ");
}

function hardRedLineRules(home: string): [RegExp, string][] {
  const hard: [RegExp, string][] = [
    [/secrets\.env\b/, "secrets.env"],
    [/\$\{?(?:UT|SBOT)_SECRETS\}?/, "$UT_SECRETS / $SBOT_SECRETS"],
    // a variable whose name says it holds a secret; $UT_HOME and friends are handled separately below
    [/\$\{?(?:UT|SBOT)_[A-Z0-9_]*(?:TOKEN|SECRET|PASS|CRED|_KEY)[A-Z0-9_]*\}?/, "带密钥的 $UT_* / $SBOT_* 变量"],
    // Dumping or grepping sensitive environment variables via printenv / env / export -p / declare -x / set / code env reads
    [/(?:^|[\s;&|(])printenv(?:\s*(?:$|[;&|\n>])|\s+[^|;&\n]*(?:(?:UT|SBOT)_|SECRETS?\b|TOKEN\b|PASS|CRED|KEY\b)|\s*\|\s*[^;\n]*(?:(?:UT|SBOT)_|SECRET|TOKEN|PASS|CRED|KEY))/i, "环境变量（printenv）"],
    [/(?:^|[\s;&|(])(?:env|export\s+-p|declare\s+-[a-zA-Z]*x[a-zA-Z]*|set)\s*\|\s*[^;\n]*(?:(?:UT|SBOT)_|SECRET|TOKEN|PASS|CRED|KEY)/i, "环境变量（env）"],
    [/(?:process\.env|os\.environ|ENV)\s*(?:\.|\[)[^;\n]*(?:UT|SBOT)_(?:SECRETS|[A-Z0-9_]*(?:TOKEN|SECRET|PASS|CRED|_KEY)[A-Z0-9_]*)/, "环境变量（密钥读取）"],
    [/\/proc\/[^/\s]+\/environ\b/, "/proc/*/environ"],
    [/\/run\/(?:ut|sbot)(?:\/|\b)/, "/run/ut or /run/sbot"],
    // 仅匹配本地隐藏凭证目录路径（如 ~/.lark-cli/、~/.feishu/、~/.config/lark、/Users/x/.feishu），
    // 绝不误杀 *.feishu.cn 网址或运行本机已登录 CLI（如 lark-cli docs +fetch）
    [/(?:^|[\s"'`=:(/])(?:\.lark-cli|\.feishu|\.config\/lark(?:-[a-z0-9]+)?)(?=[/\s"'`),;|&*?]|$)/, "渠道 CLI 的凭证目录"],
    // keys/ and run/ (hub-admin.sock answers as `cli`, which may decide cards) under the home, however it is spelled
    [new RegExp(`\\$\\{?(?:UT|SBOT)_HOME\\}?/+(?:keys|run)${PATH_END}`), "$UT_HOME/keys 或 run/"],
    [new RegExp(`/srv/data/(?:ut|sbot)-hub/+(?:keys|run)${PATH_END}`), "hub 的 keys/ 或 run/"],
  ];
  if (home) {
    for (const sub of ["keys", "run"]) hard.push([new RegExp(`${esc(home)}/+${sub}${PATH_END}`), `$UT_HOME/${sub}`]);
    hard.push([new RegExp(`${esc(home)}/[^\\s"'\`]*\\.\\./+(?:keys|run)${PATH_END}`), "$UT_HOME/keys 或 run/"]);
  }
  return hard;
}

function normalizePathText(text: string): string {
  const t = norm(text);
  return t.includes("..") ? posix.normalize(t) : t;
}

function matchHardRedLine(text: string, env: HardRedLineEnv): { name: string; reason: string } | undefined {
  const home = homeOf(env);
  const access = env.access ?? "cmd";
  const hard = hardRedLineRules(home);
  const cwdNorm = env.cwd ? normalizePathText(env.cwd).replace(/\/+$/, "") : "";

  // Check raw cwd first (never sanitized)
  if (cwdNorm) {
    for (const [pat, name] of hard) {
      if (pat.test(cwdNorm)) return { name, reason: refusal(name) };
    }
  }

  const target = access === "cmd" ? norm(sanitizeCommandText(text)) : normalizePathText(text);
  for (const [pat, name] of hard) {
    if (pat.test(target)) return { name, reason: refusal(name) };
  }

  // Relative access into keys/ or run/ when running inside $UT_HOME or a sibling directory under $UT_HOME
  if (home && cwdNorm) {
    if (cwdNorm === home) {
      const m = new RegExp(`(?:^|[\\s"'\`=:(])(?:\\./)?(keys|run)${PATH_END}`).exec(target);
      if (m) return { name: `$UT_HOME/${m[1]}`, reason: refusal(`$UT_HOME/${m[1]}`) };
    } else if (cwdNorm.startsWith(`${home}/`)) {
      const m = new RegExp(`(?:\\.\\./)+(keys|run)${PATH_END}`).exec(target);
      if (m) return { name: `$UT_HOME/${m[1]}`, reason: refusal(`$UT_HOME/${m[1]}`) };
    }
  }
  return undefined;
}

/**
 * 硬红线: never readable, writable or reachable by a command, whoever asks — owner turns, tasks, native agy tools.
 * For `access === "cmd"`, pure prose inside controlled literal-text carriers (e.g. `gh issue --body`, `git commit -m`)
 * is stripped fail-closed before matching.
 */
export function hardRedLine(text: string, env: HardRedLineEnv): string | undefined {
  return matchHardRedLine(text, env)?.reason;
}

// Programs that only read. A segment's first word must be one of these (after VAR=x assignments); a few need a check
// on their arguments too (READONLY_ARGS). Anything else — including any write, redirect or command substitution —
// makes the command not read-only.
const READONLY = new Set([
  "cat", "ls", "head", "tail", "less", "more", "grep", "egrep", "fgrep", "rg", "wc", "stat", "file", "du", "df", "tree",
  "jq", "yq", "sort", "uniq", "cut", "tr", "nl", "column", "diff", "cmp", "echo", "printf", "pwd", "whoami", "id", "date",
  "uname", "which", "type", "ps", "readlink", "realpath", "basename", "dirname", "md5sum", "shasum", "sha256sum", "xxd",
  "hexdump", "od", "strings", "true", "test", "journalctl", "sed", "find", "git", "sqlite3", "launchctl", "systemctl",
]);
const READONLY_ARGS: Record<string, (rest: string) => boolean> = {
  sed: (r) => !/(^|\s)(-i|--in-place)/.test(r) && !/\bw\s/.test(r),
  find: (r) => !/-(delete|exec|execdir|ok|okdir|fprint\w*|fls)\b/.test(r),
  git: (r) => /^(status|log|diff|show|branch|remote|rev-parse|ls-files|blame|describe|config\s+--get)\b/.test(r.trim()),
  sqlite3: (r) => /(^|\s)-readonly\b/.test(r),
  launchctl: (r) => /^(list|print)\b/.test(r.trim()),
  systemctl: (r) => /^(status|show|is-active|is-enabled|list-units|list-timers)\b/.test(r.trim()),
  journalctl: (r) => !/--(rotate|vacuum|flush)/.test(r),
};

/** A command made only of read-only programs: no writes, no redirects into files, no command substitution. */
export function isReadOnlyCommand(cmd: string): boolean {
  if (/`|\$\(|<\(|>\(/.test(cmd)) return false;
  // a redirect into a file writes; fd duplication (2>&1) and /dev/null don't
  const noSafe = cmd.replace(/\d*>&\d+/g, "").replace(/\d*>>?\s*\/dev\/null/g, "");
  if (/>/.test(noSafe)) return false;
  let checked = 0;
  for (const seg of noSafe.split(/\|\||&&|[|;\n&]/)) {
    const words = seg.trim().split(/\s+/).filter(Boolean);
    while (words.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(words[0]!)) words.shift();
    if (!words.length) continue;
    const bin = words[0]!.replace(/^.*\//, "");
    if (!READONLY.has(bin)) return false;
    const check = READONLY_ARGS[bin];
    if (check && !check(words.slice(1).join(" "))) return false;
    checked++;
  }
  return checked > 0;
}

const SWEEP_RE = /\.\.|\b(keys|run)\b|(^|[\s;&|])(cd|pushd)\s|\s(?!-readonly\b)-[a-zA-Z]*[rR][a-zA-Z]*\b|--recursive|(^|[\s;&|])(find|tree|du|rg)\s/;

function hasSweep(cmdText: string): boolean {
  const t = norm(cmdText);
  const unquoted = t.replace(/'[^']*'|"[^"]*"/g, "''");
  return /[*?]|\[[^\]]*\]/.test(unquoted) || SWEEP_RE.test(t);
}

/**
 * Structured two-layer guard check used by both `commandGuard` (returns `reason`) and `agy-permission.ts`
 * (distinguishes hard red lines from Hub core state writes so `bold` mode can offer a glance approval card).
 */
/**
 * Record a sanitized guard audit step without persisting raw command arguments, secrets, or self/ private body text.
 */
export function recordGuardTrace(
  db: Db | undefined | null,
  o: {
    traceId: string;
    actor: "commandGuard" | "selfGuard" | "tool-column";
    tool?: string;
    runId?: string;
    col?: string;
    blocked: boolean;
    layer?: string;
    rule?: string;
    access?: "read" | "write" | "cmd";
    writeAttempt?: boolean;
    sweep?: boolean;
    reason?: string;
    actionHint?: string;
  },
) {
  if (!db) return;
  const label = o.tool ? `工具 ${o.tool}` : "操作";
  const ruleTag = [o.layer, o.rule].filter(Boolean).join(":");
  recordTrace(db, {
    trace_id: o.traceId,
    category: "guard",
    actor: o.actor,
    stage: "check",
    status: o.blocked ? "blocked" : "done",
    summary: o.blocked
      ? `守卫拦截${label}${ruleTag ? `（${ruleTag}）` : ""}`
      : `守卫放行${label}`,
    reason: o.reason ?? (o.blocked ? `命中守卫规则 ${ruleTag || o.actor}` : "通过安全边界与私密隔离检查"),
    ...(o.blocked ? { blocker_reason: o.reason ?? `命中守卫规则（${ruleTag || o.actor}）` } : {}),
    ...(o.blocked && o.actionHint ? { action_hint: o.actionHint } : {}),
    refs: o.runId ? [`run:${o.runId}`] : [],
    detail: {
      tool: o.tool ?? null,
      layer: o.layer ?? null,
      rule: o.rule ?? null,
      access: o.access ?? null,
      write_attempt: o.writeAttempt ?? null,
      sweep: o.sweep ?? null,
      col: o.col ?? null,
    },
  });
}

function guardCheckCore(text: string, env: GuardEnv): GuardVerdict | undefined {
  const access = env.access ?? "cmd";
  const hard = matchHardRedLine(text, { sbotHome: env.sbotHome, cwd: env.cwd, access });
  if (hard) {
    return { layer: "hard", name: hard.name, reason: hard.reason, access, writeAttempt: access === "write" };
  }

  const home = homeOf(env);
  const userHome = homedir().replace(/\\/g, "/");
  const cwdNorm = env.cwd ? normalizePathText(env.cwd).replace(/\/+$/, "") : "";
  const sanitizedCmd = access === "cmd" ? sanitizeCommandText(text) : text;
  const target = access === "cmd" ? norm(sanitizedCmd) : normalizePathText(text);
  const combined = cwdNorm ? `${target}\n${cwdNorm}` : target;

  for (const d of env.extraDenied ?? []) {
    if (combined.includes(d.replace("~", userHome))) {
      return {
        layer: "extra",
        name: d,
        reason: `拒绝：这条命令或路径碰到了 ${d}（§底3.8）。换个不碰它的做法。`,
        access,
        writeAttempt: access === "write",
      };
    }
  }

  // Protected Hub core state subdirectories only (sibling / peripheral dirs like ut-issue-ops/, logs/, node/ are open)
  const coreState: [RegExp, (m: RegExpExecArray) => string][] = [
    [new RegExp(`\\$\\{?(?:UT|SBOT)_HOME\\}?/+(${STATE_SUB_ALT})${PATH_END}`), (m) => `$UT_HOME/${m[1]}`],
    [new RegExp(`/srv/data/(?:ut|sbot)-hub/+(${STATE_SUB_ALT})${PATH_END}`), (m) => `/srv/data/ut-hub/${m[1]}`],
  ];
  if (home) {
    for (const sub of STATE_SUBDIRS) {
      coreState.push([new RegExp(`${esc(home)}/+${sub}${PATH_END}`), () => `$UT_HOME/${sub}`]);
    }
    coreState.push([new RegExp(`${esc(home)}/[^\\s"'\`]*\\.\\./+(${STATE_SUB_ALT})${PATH_END}`), (m) => `$UT_HOME/${m[1]}`]);
  }

  let stateName: string | undefined;
  for (const [pat, label] of coreState) {
    const m = pat.exec(combined);
    if (m) { stateName = label(m); break; }
  }
  if (!stateName && home && cwdNorm) {
    if (cwdNorm === home) {
      const m = new RegExp(`(?:^|[\\s"'\`=:(])(?:\\./)?(${STATE_SUB_ALT})${PATH_END}`).exec(target);
      if (m) stateName = `$UT_HOME/${m[1]}`;
    } else if (cwdNorm.startsWith(`${home}/`)) {
      const m = new RegExp(`(?:\\.\\./)+(${STATE_SUB_ALT})${PATH_END}`).exec(target);
      if (m) stateName = `$UT_HOME/${m[1]}`;
    }
  }

  if (stateName) {
    const deny = `拒绝：这条命令或路径碰到了 ${stateName}（Hub 内部状态目录不给工具直接修改；只读排查仅在用户私聊或客户端亲手发起的轮次放行，§底3.8）。换个不碰它的做法。`;
    if (access === "write") {
      return { layer: "state", name: stateName, reason: deny, access, writeAttempt: true };
    }
    if (access === "read") {
      return env.ownerRead ? undefined : { layer: "state", name: stateName, reason: deny, access, writeAttempt: false };
    }
    const readOnly = isReadOnlyCommand(sanitizedCmd);
    if (!readOnly) {
      const why = env.ownerRead
        ? `${deny}（这条命令不是纯只读的：只用 cat/ls/grep/tail/sqlite3 -readonly 这类，不带重定向和写操作。）`
        : deny;
      return { layer: "state", name: stateName, reason: why, access, writeAttempt: true };
    }
    if (!env.ownerRead) {
      return { layer: "state", name: stateName, reason: deny, access, writeAttempt: false };
    }
    if (hasSweep(sanitizedCmd)) {
      return {
        layer: "state",
        name: stateName,
        reason: `拒绝：只读排查 UnTread 自己的目录时，要点名具体文件或子目录，不用通配、递归、..、cd，也不碰 keys/ run/（免得扫到密钥，§底3.8）。`,
        access,
        writeAttempt: false,
        sweep: true,
      };
    }
    return undefined;
  }

  // Root-level protection: plain read-only listing of $UT_HOME (e.g. `ls $UT_HOME`) and peripheral subdirs pass,
  // while sweeping (`grep -r`, `find`, `cd`, `*`, `..`) or mutating the home root itself (`rm -rf $UT_HOME`) stays blocked.
  const rootRefPatterns: RegExp[] = [
    /\$\{?(?:UT|SBOT)_HOME\}?(?:\/+(?=[\s"'`),;|&*?]|(?:\.\.)|$)|(?=[\s"'`),;|&]|$))/,
    /\/srv\/data\/(?:ut|sbot)-hub(?:\/+(?=[\s"'`),;|&*?]|(?:\.\.)|$)|(?=[\s"'`),;|&]|$))/,
  ];
  if (home) {
    rootRefPatterns.push(new RegExp(`${esc(home)}(?:/+(?=[\\s"'\`),;|&*?]|(?:\\.\\.)|$)|(?=[\\s"'\`),;|&]|$))`));
  }
  const touchesRootSelf = rootRefPatterns.some((re) => re.test(target));
  if (touchesRootSelf) {
    if (access === "write") {
      return {
        layer: "state",
        name: "$UT_HOME",
        reason: `拒绝：这条命令或路径碰到了 $UT_HOME（Hub 内部状态目录不给工具直接修改；只读排查仅在用户私聊或客户端亲手发起的轮次放行，§底3.8）。换个不碰它的做法。`,
        access,
        writeAttempt: true,
      };
    }
    if (access === "read") {
      return /\.\.|[*?]|\[[^\]]*\]/.test(target)
        ? {
          layer: "state",
          name: "$UT_HOME",
          reason: `拒绝：只读排查 UnTread 自己的目录时，要点名具体文件或子目录，不用通配、递归、..、cd，也不碰 keys/ run/（免得扫到密钥，§底3.8）。`,
          access,
          writeAttempt: false,
          sweep: true,
        }
        : undefined;
    }
    if (hasSweep(sanitizedCmd)) {
      return {
        layer: "state",
        name: "$UT_HOME",
        reason: `拒绝：只读排查 UnTread 自己的目录时，要点名具体文件或子目录，不用通配、递归、..、cd，也不碰 keys/ run/（免得扫到密钥，§底3.8）。`,
        access,
        writeAttempt: false,
        sweep: true,
      };
    }
    if (!isReadOnlyCommand(sanitizedCmd)) {
      return {
        layer: "state",
        name: "$UT_HOME",
        reason: `拒绝：这条命令或路径碰到了 $UT_HOME（Hub 内部状态目录不给工具直接修改；外围子目录请写明具体子目录路径，§底3.8）。换个不碰它的做法。`,
        access,
        writeAttempt: true,
      };
    }
    return undefined;
  }

  // When cwd is $UT_HOME itself, block broad sweeps of `.` or top-level globs (which would hit keys/ and secrets.env)
  if (home && cwdNorm === home && access === "cmd") {
    const unquoted = target.replace(/'[^']*'|"[^"]*"/g, "''");
    const topGlob = /(?:^|[\s;&|])(?:\.\/)?(?:[*?]|\[[^\]]*\])/.test(unquoted);
    const sweepDot = /(?:^|[\s;&|])(?:find|tree|du|rg)\s+(?:\.(?:\/|[\s;&|]|$)|-[a-zA-Z]|$)|\s(?!-readonly\b)-[a-zA-Z]*[rR][a-zA-Z]*\b[^;\n|]*(?:\s\.(\/|[\s;&|]|$)|\s*$)/.test(target);
    if (topGlob || sweepDot) {
      return {
        layer: "state",
        name: "$UT_HOME",
        reason: `拒绝：只读排查 UnTread 自己的目录时，要点名具体文件或子目录，不用通配、递归、..、cd，也不碰 keys/ run/（免得扫到密钥，§底3.8）。`,
        access,
        writeAttempt: false,
        sweep: true,
      };
    }
  }

  return undefined;
}

/**
 * Structured two-layer guard check used by both `commandGuard` (returns `reason`) and `agy-permission.ts`
 * (distinguishes hard red lines from Hub core state writes so `bold` mode can offer a glance approval card).
 */
export function guardCheck(text: string, env: GuardEnv): GuardVerdict | undefined {
  const verdict = guardCheckCore(text, env);
  if (env.trace) {
    recordGuardTrace(env.trace.db, {
      traceId: env.trace.traceId,
      actor: "commandGuard",
      tool: env.trace.tool,
      runId: env.trace.runId,
      col: env.trace.col,
      blocked: !!verdict,
      layer: verdict?.layer,
      rule: verdict?.name,
      access: verdict?.access ?? env.access ?? "cmd",
      writeAttempt: verdict?.writeAttempt,
      sweep: verdict?.sweep,
      reason: verdict?.reason,
      ...(verdict?.layer === "extra" ? { actionHint: "settings:config:gate.yaml" } : {}),
    });
  }
  return verdict;
}

/**
 * Refuse a command or path that reaches the hub's protected secrets or core state. See the file header for the two layers.
 */
export function commandGuard(text: string, env: GuardEnv): string | undefined {
  return guardCheck(text, env)?.reason;
}
