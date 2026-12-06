// Restart the local launchd hub/node/relay when the main checkout they run from has moved past the code they loaded.
// living-refresh --sync-main fast-forwards the checkout every few minutes, but the daemons keep running whatever they
// imported at start, so merged fixes stayed invisible until someone restarted them by hand.
//
// Per service and per round: which commit did the running process load (our own record for that pid, else the HEAD
// reflog entry in force when the process started), did anything in its import closure change since, and is the hub
// idle. Busy → defer and remember since when; deferred longer than the cap → restart anyway. Only launchd jobs whose
// entry script lives in this checkout are touched, so CI and other machines see no-ops.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { specifiers } from "../import-check.ts";

export type ServiceName = "relay" | "hub" | "node";
// Same order as scripts/install-mac-services.sh boots them: relay, then hub, then node.
export const SERVICES: readonly ServiceName[] = ["relay", "hub", "node"];
export const serviceLabel = (s: ServiceName): string => `com.untread.${s}`;
export const MAX_DEFER_MS = 2 * 60 * 60 * 1000;

export type LaunchdJob = { pid: number | null; programArgs: string[] };

/** launchd and process lookups, injectable so tests never call launchctl. */
export type ServiceHost = {
  /** null when no such job is loaded */
  job(label: string): LaunchdJob | null;
  /** epoch ms the process started, null when unknown */
  startedAt(pid: number): number | null;
  kickstart(label: string): { ok: boolean; error?: string };
};

export type IdleState = { idle: boolean; reason: string };
export type IdleProbe = () => IdleState;

/** What we know about one service: process `pid` runs code equivalent to `sha` for its own files. */
export type ServiceRecord = { pid: number | null; sha: string | null; pendingSince?: number };
export type RestartState = Partial<Record<string, ServiceRecord>>;

export type RestartEvent = {
  service: ServiceName;
  action: "restarted" | "deferred" | "failed";
  reason: string;
  files: string[];
  forced: boolean;
};

export type SyncServicesOptions = {
  repoDir: string;
  state: RestartState;
  host: ServiceHost;
  idle: IdleProbe;
  /** HEAD before this round's fast-forward; base for a process whose start can't be placed in the reflog */
  fallbackBaseSha?: string | null;
  now?: number;
  maxDeferMs?: number;
  log?: (line: string) => void;
};

function git(cwd: string, args: string[]): { ok: boolean; out: string } {
  const r = spawnSync("git", args, { cwd, encoding: "utf8", timeout: 30_000, maxBuffer: 10 * 1024 * 1024 });
  return { ok: r.status === 0 && !r.error, out: (r.stdout ?? "").trim() };
}

const UNITS = ["protocol", "executors", "hub", "node", "relay", "kb"];
const PKG_DIR: Record<string, string> = {
  "@ut/protocol": "protocol", "@ut/executors": "executors", "@ut/hub": "hub", "@ut/node": "node",
  "@ut/relay": "relay", "@ut/kb": "kb", "@sbot/protocol": "protocol", "@sbot/hub": "hub", "@sbot/node": "node",
  "@sbot/relay": "relay", "@sbot/kb": "kb",
};

const isFile = (p: string): boolean => {
  try { return statSync(p).isFile(); } catch { return false; }
};

/**
 * Files a service's process can have loaded: the static import closure of its entry (relative and @ut/* imports,
 * read from the checkout as it is now) plus everything under its own directory except tests and the README, which
 * covers what it reads at runtime by path (hub's db/*.sql, seed/, import/PROMPT.md; node's adapter extension).
 */
export function serviceFiles(repoDir: string, service: ServiceName, entryRel = `${service}/src/main.ts`): {
  closure: Set<string>;
  owns: (file: string) => boolean;
} {
  const root = resolve(repoDir);
  const closure = new Set<string>();
  const wholeUnits = new Set<string>();
  const queue = [entryRel];
  while (queue.length > 0) {
    const rel = queue.pop()!;
    if (closure.has(rel)) continue;
    const abs = join(root, rel);
    if (!isFile(abs)) continue;
    closure.add(rel);
    if (!/\.(?:m?[jt]s)$/.test(rel)) continue;
    for (const spec of specifiers(readFileSync(abs, "utf8"))) {
      let target: string | null = null;
      if (spec.startsWith(".")) {
        target = relative(root, resolve(dirname(abs), spec));
      } else {
        const pkg = Object.keys(PKG_DIR).find((p) => spec === p || spec.startsWith(p + "/"));
        if (!pkg) continue; // node: builtins and npm packages; node_modules is not touched by a fast-forward
        const rest = spec.slice(pkg.length + 1);
        // a bare package import goes through package.json exports; count the whole unit rather than resolve them
        if (!rest) { wholeUnits.add(PKG_DIR[pkg]!); continue; }
        target = join(PKG_DIR[pkg]!, rest);
      }
      if (target && !target.startsWith("..") && !isAbsolute(target)) queue.push(target.split("\\").join("/"));
    }
  }
  const ownDirs = new Set([service, ...wholeUnits]);
  const owns = (file: string): boolean => {
    if (file === "package.json") return true;
    const top = file.split("/")[0]!;
    if (!ownDirs.has(top) || !UNITS.includes(top)) return false;
    return !file.startsWith(`${top}/test/`) && file !== `${top}/README.md`;
  };
  return { closure, owns };
}

/** The commit HEAD pointed at when `atMs` happened, from the HEAD reflog (fast-forwards and checkouts both land there). */
export function headAt(repoDir: string, atMs: number): string | null {
  const r = git(repoDir, ["log", "-g", "--date=unix", "--format=%H%x09%gd", "HEAD"]);
  if (!r.ok || !r.out) return null;
  for (const line of r.out.split("\n")) {
    const m = line.match(/^([0-9a-f]{40})\tHEAD@\{(\d+)\}$/);
    if (!m) continue;
    if (Number(m[2]) * 1000 <= atMs) return m[1]!; // newest first: the first entry not after the start is the one
  }
  return null;
}

function changedFiles(repoDir: string, from: string, to: string): string[] | null {
  const r = git(repoDir, ["diff", "--name-only", `${from}..${to}`]);
  if (!r.ok) return null;
  return r.out ? r.out.split("\n").map((f) => f.trim()).filter(Boolean) : [];
}

function entryOf(repoDir: string, service: ServiceName, args: string[]): string | null {
  let root: string;
  try { root = realpathSync(repoDir); } catch { return null; }
  const suffix = `${service}/src/main.ts`;
  for (const a of args) {
    if (!a.endsWith(suffix)) continue;
    let abs: string;
    try { abs = realpathSync(a); } catch { abs = resolve(a); }
    const rel = relative(root, abs).split("\\").join("/");
    if (rel && !rel.startsWith("..") && !isAbsolute(rel)) return rel;
  }
  return null;
}

const fmtDuration = (ms: number): string => {
  const m = Math.floor(ms / 60_000);
  return m >= 60 ? `${Math.floor(m / 60)}h${String(m % 60).padStart(2, "0")}m` : `${m}m`;
};

const fileList = (files: string[]): string =>
  files.length <= 3 ? files.join(", ") : `${files.slice(0, 3).join(", ")} +${files.length - 3}`;

export function syncServices(opts: SyncServicesOptions): { state: RestartState; events: RestartEvent[] } {
  const repoDir = resolve(opts.repoDir);
  const now = opts.now ?? Date.now();
  const maxDefer = opts.maxDeferMs ?? MAX_DEFER_MS;
  const log = opts.log ?? ((line: string) => console.log(line));
  const state: RestartState = { ...opts.state };
  const events: RestartEvent[] = [];

  // The daemons load whatever is on disk: restarting into a feature branch or uncommitted edits is not ours to do.
  const branch = git(repoDir, ["rev-parse", "--abbrev-ref", "HEAD"]);
  const head = git(repoDir, ["rev-parse", "HEAD"]);
  const dirty = git(repoDir, ["status", "--porcelain", "--untracked-files=no"]);
  if (!branch.ok || branch.out !== "main" || !head.ok || !dirty.ok || dirty.out !== "") return { state, events };
  const headSha = head.out;

  let idle: IdleState | null = null;
  for (const service of SERVICES) {
    const label = serviceLabel(service);
    const job = opts.host.job(label);
    if (!job) continue;
    const entry = entryOf(repoDir, service, job.programArgs);
    if (!entry) continue; // runs from another checkout or an installed copy
    if (job.pid == null) { delete state[label]; continue; } // not running: launchd starts it on current code

    const rec = state[label];
    let base: string | null = rec && rec.pid === job.pid ? rec.sha : null;
    if (!base) {
      const started = opts.host.startedAt(job.pid);
      base = started != null ? headAt(repoDir, started) : null;
    }
    base ??= opts.fallbackBaseSha ?? null;
    if (!base) continue; // can't tell what it loaded; don't guess
    if (base === headSha) { state[label] = { pid: job.pid, sha: headSha }; continue; }

    const changed = changedFiles(repoDir, base, headSha);
    if (changed == null) continue; // base commit gone (gc'd reflog); leave it alone rather than guess
    const { closure, owns } = serviceFiles(repoDir, service, entry);
    const hits = changed.filter((f) => closure.has(f) || owns(f));
    if (hits.length === 0) { state[label] = { pid: job.pid, sha: headSha }; continue; }

    const range = `${base.slice(0, 7)}..${headSha.slice(0, 7)}`;
    idle ??= opts.idle();
    const pendingSince = rec && rec.pid === job.pid && rec.pendingSince ? rec.pendingSince : now;
    const waited = now - pendingSince;
    if (!idle.idle && waited < maxDefer) {
      state[label] = { pid: job.pid, sha: base, pendingSince };
      log(`living-refresh restart: ${label} deferred (${idle.reason}; waiting ${fmtDuration(waited)} of ${fmtDuration(maxDefer)}) | ${range} | ${fileList(hits)}`);
      events.push({ service, action: "deferred", reason: idle.reason, files: hits, forced: false });
      continue;
    }

    const forced = !idle.idle;
    const why = forced ? `still busy after ${fmtDuration(waited)} (${idle.reason}), restarting anyway` : idle.reason;
    log(`living-refresh restart: ${label} restarting pid=${job.pid} (${why}) | ${range} | ${fileList(hits)}`);
    const kicked = opts.host.kickstart(label);
    if (!kicked.ok) {
      state[label] = { pid: job.pid, sha: base, pendingSince };
      log(`living-refresh restart: ${label} kickstart failed: ${kicked.error ?? "unknown error"}`);
      events.push({ service, action: "failed", reason: kicked.error ?? "unknown error", files: hits, forced });
      continue;
    }
    const after = opts.host.job(label);
    state[label] = { pid: after?.pid ?? null, sha: headSha };
    log(`living-refresh restart: ${label} restarted pid=${after?.pid ?? "?"} on ${headSha.slice(0, 7)}`);
    events.push({ service, action: "restarted", reason: why, files: hits, forced });
  }
  return { state, events };
}

// ── real host (macOS launchd) ──

/** `launchctl list <label>` prints PID and ProgramArguments (not the job's environment); exit status 0 = loaded. */
export function parseLaunchctlList(out: string): LaunchdJob {
  const pidM = out.match(/"PID"\s*=\s*(\d+);/);
  const args: string[] = [];
  const argsM = out.match(/"ProgramArguments"\s*=\s*\(([\s\S]*?)\);/);
  if (argsM) for (const m of argsM[1]!.matchAll(/"((?:[^"\\]|\\.)*)"/g)) args.push(m[1]!.replace(/\\(.)/g, "$1"));
  return { pid: pidM ? Number(pidM[1]) : null, programArgs: args };
}

/** `ps -o etime=`: [[dd-]hh:]mm:ss */
export function parseEtime(s: string): number | null {
  const m = s.trim().match(/^(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+)$/);
  if (!m) return null;
  return ((Number(m[1] ?? 0) * 24 + Number(m[2] ?? 0)) * 60 + Number(m[3])) * 60 + Number(m[4]);
}

const NO_JOBS: ServiceHost = { job: () => null, startedAt: () => null, kickstart: () => ({ ok: false, error: "no launchd" }) };

export function launchdHost(): ServiceHost {
  if (process.platform !== "darwin") return NO_JOBS;
  const uid = typeof process.getuid === "function" ? process.getuid() : 0;
  return {
    job(label) {
      const r = spawnSync("launchctl", ["list", label], { encoding: "utf8", timeout: 10_000 });
      if (r.status !== 0 || r.error) return null;
      return parseLaunchctlList(r.stdout ?? "");
    },
    startedAt(pid) {
      const r = spawnSync("ps", ["-o", "etime=", "-p", String(pid)], { encoding: "utf8", timeout: 10_000 });
      const secs = r.status === 0 ? parseEtime(r.stdout ?? "") : null;
      return secs == null ? null : Date.now() - secs * 1000;
    },
    kickstart(label) {
      const r = spawnSync("launchctl", ["kickstart", "-k", `gui/${uid}/${label}`], { encoding: "utf8", timeout: 60_000 });
      return r.status === 0 && !r.error ? { ok: true } : { ok: false, error: (r.stderr || r.stdout || String(r.error ?? "")).trim() };
    },
  };
}

/** The hub's data dir from its plist: only the UT_HOME key is extracted, nothing else of the job's environment. */
export function hubHomeFromPlist(homeDir = homedir()): string | null {
  const plist = join(homeDir, "Library", "LaunchAgents", `${serviceLabel("hub")}.plist`);
  if (!existsSync(plist)) return null;
  for (const key of ["UT_HOME", "SBOT_HOME"]) {
    const r = spawnSync("plutil", ["-extract", `EnvironmentVariables.${key}`, "raw", "-o", "-", plist], { encoding: "utf8", timeout: 10_000 });
    const v = (r.stdout ?? "").trim();
    if (r.status === 0 && v) return v;
  }
  return null;
}

/**
 * Idle = no run in `running` and no inbox row in `processing` (hub/src/db/v1.sql). Coding tasks on the node are runs
 * too, so one check covers all three daemons. The database is opened read-only and closed right away; nothing of the
 * hub's secrets or keys is read.
 */
export function hubDbIdle(dbPath: string | null): IdleState {
  if (!dbPath || !existsSync(dbPath)) return { idle: false, reason: "hub db not found" };
  const sqlite = process.getBuiltinModule("node:sqlite") as typeof import("node:sqlite");
  let db: DatabaseSync | null = null;
  try {
    db = new sqlite.DatabaseSync(dbPath, { readOnly: true, timeout: 2000 });
    const runs = (db.prepare("SELECT COUNT(*) AS n FROM runs WHERE status = 'running'").get() as { n: number }).n;
    const inputs = (db.prepare("SELECT COUNT(*) AS n FROM inbox WHERE status = 'processing'").get() as { n: number }).n;
    if (runs > 0 || inputs > 0) return { idle: false, reason: `${runs} run(s) running, ${inputs} input(s) processing` };
    return { idle: true, reason: "hub idle" };
  } catch (err) {
    return { idle: false, reason: `hub db unreadable: ${(err as Error).message}` };
  } finally {
    try { db?.close(); } catch { /* already closed */ }
  }
}

export function hubDbPath(hubHome: string | null): string | null {
  if (!hubHome) return null;
  const ut = join(hubHome, "db", "ut.db");
  const sbot = join(hubHome, "db", "sbot.db");
  return existsSync(ut) ? ut : existsSync(sbot) ? sbot : null; // same fallback as hub/src/home.ts
}

export const launchdIdleProbe: IdleProbe = () => hubDbIdle(hubDbPath(hubHomeFromPlist()));
