// Deterministic, concurrency-safe living workbench refresher for UnTread.
// Keeps .ut-work/living (arch-reality.json, arch.html, stories-report.json, stories.html)
// automatically synced with origin/main without disturbing a dirty or feature-branch working tree.
//
// Usage:
//   node scripts/living-refresh.ts [--repo <dir>] [--living-dir <dir>] [--ref origin/main]
//     [--no-fetch] [--sync-main] [--no-commit] [--notify] [--force] [--no-restart]
//   With --sync-main, launchd hub/node/relay running from this checkout are restarted (when the hub is idle) once
//   the fast-forward changed code they load; --no-restart or UT_LIVING_NO_RESTART=1 turns that off.
//   node scripts/living-refresh.ts --install-local [--interval 300] [--no-launchd]
//   node scripts/living-refresh.ts --uninstall-local

import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { scanArchitecture } from "./arch-scan.ts";
import type { ArchSnapshot } from "./arch-scan.ts";
import { renderArchHtml } from "./living/arch-html.ts";
import { renderStoriesHtml } from "./living/stories-html.ts";
import {
  launchdHost,
  launchdIdleProbe,
  syncServices,
  type IdleProbe,
  type RestartEvent,
  type RestartState,
  type ServiceHost,
} from "./living/service-restart.ts";
import { checkStories } from "./stories-check.ts";
import type { StoriesReport } from "./stories-check.ts";

const HOOK_START = "# >>> ut-living-refresh >>>";
const HOOK_END = "# <<< ut-living-refresh <<<";
const LAUNCHD_LABEL = "com.untread.living-refresh";
const LOCK_STALE_MS = 10 * 60 * 1000;

export type RefreshOptions = {
  repoDir: string;
  livingDir: string;
  ref?: string;
  noFetch?: boolean;
  syncMain?: boolean;
  noCommit?: boolean;
  notify?: boolean;
  force?: boolean;
  /** with syncMain: restart stale launchd daemons (default on; off with false or UT_LIVING_NO_RESTART=1) */
  restartServices?: boolean;
  serviceHost?: ServiceHost;
  idleProbe?: IdleProbe;
  now?: number;
  log?: (line: string) => void;
};

export type RefreshResult = {
  status: "updated" | "up_to_date" | "skipped_locked";
  targetRef: string;
  targetSha: string;
  shortSha: string;
  branch: string;
  usedEphemeralWorktree: boolean;
  syncedMain: boolean;
  committed: boolean;
  commitSha: string | null;
  newCommits: string[];
  touchedNotes: string[];
  driftedStories: string[];
  brokenStories: string[];
  fetchWarning: string | null;
  notified: string[];
  restarts: RestartEvent[];
};

export type InstallOptions = {
  repoDir: string;
  nodeBin?: string;
  intervalSec?: number;
  installLaunchd?: boolean;
  homeDir?: string;
  skipLaunchctl?: boolean;
};

export type InstallResult = {
  hookPath: string;
  plistPath: string | null;
  launchdLoaded: boolean;
};

export type UninstallResult = {
  hookUpdated: boolean;
  plistRemoved: boolean;
};

type RefreshState = {
  lastTargetSha: string;
  inputHash: string;
  updatedAt: string;
  touchedNotes: string[];
  driftedStories: string[];
  brokenStories: string[];
  /** launchd daemons: which commit each running pid loaded, and since when a restart has been deferred */
  restarts?: RestartState;
};

type PinsFile = {
  pins?: {
    arch?: { id?: string };
    product?: { id?: string };
  };
};

function runGit(
  cwd: string,
  args: string[],
  opts?: { timeoutMs?: number; env?: NodeJS.ProcessEnv },
): { ok: boolean; stdout: string; stderr: string } {
  const r = spawnSync("git", args, {
    cwd,
    encoding: "utf8",
    timeout: opts?.timeoutMs ?? 30_000,
    env: opts?.env ?? process.env,
    maxBuffer: 10 * 1024 * 1024,
  });
  return {
    ok: r.status === 0 && !r.error,
    stdout: (r.stdout ?? "").trim(),
    stderr: (r.stderr ?? "").trim(),
  };
}

function mustGit(cwd: string, args: string[], opts?: { timeoutMs?: number; env?: NodeJS.ProcessEnv }): string {
  const r = runGit(cwd, args, opts);
  if (!r.ok) {
    throw new Error(`git ${args.join(" ")} failed in ${cwd}: ${r.stderr || r.stdout}`);
  }
  return r.stdout;
}

function resolveGitCommonDir(repoDir: string): string {
  const raw = mustGit(repoDir, ["rev-parse", "--git-common-dir"]);
  return resolve(repoDir, raw);
}

function isPidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    const code = (err as NodeJS.ErrnoException).code;
    return code === "EPERM";
  }
}

function acquireLock(lockPath: string): boolean {
  if (existsSync(lockPath)) {
    try {
      const st = statSync(lockPath);
      const raw = readFileSync(lockPath, "utf8").trim();
      const pid = Number(raw.split(/\s+/)[0]);
      if (Date.now() - st.mtimeMs < LOCK_STALE_MS && isPidAlive(pid)) {
        return false;
      }
    } catch {
      // Stale or unreadable lock; overwrite below.
    }
  }
  mkdirSync(dirname(lockPath), { recursive: true });
  writeFileSync(lockPath, `${process.pid} ${new Date().toISOString()}\n`, "utf8");
  return true;
}

function releaseLock(lockPath: string): void {
  try {
    unlinkSync(lockPath);
  } catch {
    // Ignore already removed lock.
  }
}

function readJsonFile<T>(filePath: string): T | null {
  if (!existsSync(filePath)) return null;
  try {
    return JSON.parse(readFileSync(filePath, "utf8")) as T;
  } catch {
    return null;
  }
}

function computeInputHash(livingDir: string): string {
  const hash = createHash("sha256");
  for (const name of ["arch-notes.json", "stories.json", "decisions.md"]) {
    const p = join(livingDir, name);
    hash.update(name);
    hash.update("\0");
    if (existsSync(p)) hash.update(readFileSync(p));
    hash.update("\0");
  }
  return hash.digest("hex").slice(0, 16);
}

function deriveDisplayBranch(repoDir: string, ref: string): string {
  if (ref === "HEAD") {
    const cur = runGit(repoDir, ["rev-parse", "--abbrev-ref", "HEAD"]);
    if (cur.ok && cur.stdout && cur.stdout !== "HEAD") return cur.stdout;
    return "main";
  }
  if (ref.startsWith("refs/heads/")) return ref.slice("refs/heads/".length);
  const fullRemote = ref.match(/^refs\/remotes\/[^/]+\/(.+)$/);
  if (fullRemote?.[1]) return fullRemote[1];
  const slash = ref.indexOf("/");
  if (slash > 0) {
    const maybeRemote = ref.slice(0, slash);
    if (runGit(repoDir, ["remote", "get-url", maybeRemote]).ok) {
      return ref.slice(slash + 1);
    }
  }
  return ref || "main";
}

function maybeFetchRemote(repoDir: string, ref: string): { warning: string | null } {
  const m = ref.match(/^([A-Za-z0-9._-]+)\/([A-Za-z0-9._/-]+)$/);
  if (!m || !m[1] || !m[2]) return { warning: null };
  const remote = m[1];
  const branch = m[2];
  // Only fetch when remote exists in git config.
  const hasRemote = runGit(repoDir, ["remote", "get-url", remote]);
  if (!hasRemote.ok) return { warning: null };

  const ls = runGit(repoDir, ["ls-remote", "--heads", remote, `refs/heads/${branch}`], { timeoutMs: 15_000 });
  if (!ls.ok) {
    return { warning: `ls-remote ${remote}/${branch} failed (offline?): ${ls.stderr || "unknown error"}` };
  }
  const remoteSha = ls.stdout.split(/\s+/)[0] ?? "";
  if (!/^[0-9a-f]{40}$/i.test(remoteSha)) {
    return { warning: null };
  }
  const localRef = runGit(repoDir, ["rev-parse", "--verify", `${remote}/${branch}`]);
  if (localRef.ok && localRef.stdout === remoteSha) {
    return { warning: null };
  }
  const fetched = runGit(repoDir, ["fetch", "--quiet", remote, branch], { timeoutMs: 60_000 });
  if (!fetched.ok) {
    return { warning: `git fetch ${remote} ${branch} failed: ${fetched.stderr || "unknown error"}` };
  }
  return { warning: null };
}

function tryFastForwardMain(repoDir: string, targetSha: string): boolean {
  const branch = runGit(repoDir, ["rev-parse", "--abbrev-ref", "HEAD"]);
  if (!branch.ok || branch.stdout !== "main") return false;
  const head = runGit(repoDir, ["rev-parse", "HEAD"]);
  if (!head.ok || head.stdout === targetSha) return false;
  // Require tracked files to be completely clean (untracked local files like AGENTS.md are left alone unless conflicting).
  const unstaged = runGit(repoDir, ["diff", "--quiet"]);
  const staged = runGit(repoDir, ["diff", "--cached", "--quiet"]);
  if (!unstaged.ok || !staged.ok) return false;

  const merged = runGit(repoDir, ["merge", "--ff-only", "--quiet", targetSha], {
    env: { ...process.env, UT_LIVING_REFRESH_RUNNING: "1" },
  });
  return merged.ok;
}

function isLivingBranchWorktree(livingDir: string): boolean {
  const b = runGit(livingDir, ["rev-parse", "--abbrev-ref", "HEAD"]);
  return b.ok && b.stdout === "ut-living";
}

function sendAgentNotification(recipientId: string, title: string, content: string): boolean {
  const res = spawnSync("agentapi", ["send-message", `--title=${title}`, recipientId, content], {
    encoding: "utf8",
    timeout: 15_000,
    env: process.env,
  });
  return res.status === 0 && !res.error;
}

export function refreshLiving(opts: RefreshOptions): RefreshResult {
  const repoDir = resolve(opts.repoDir);
  const livingDir = resolve(opts.livingDir);
  const targetRef = opts.ref || "origin/main";
  const gitCommonDir = resolveGitCommonDir(repoDir);
  const lockPath = join(gitCommonDir, "ut-living-refresh.lock");
  const statePath = join(gitCommonDir, "ut-living-refresh-state.json");

  if (!acquireLock(lockPath)) {
    return {
      status: "skipped_locked",
      targetRef,
      targetSha: "",
      shortSha: "",
      branch: deriveDisplayBranch(repoDir, targetRef),
      usedEphemeralWorktree: false,
      syncedMain: false,
      committed: false,
      commitSha: null,
      newCommits: [],
      touchedNotes: [],
      driftedStories: [],
      brokenStories: [],
      fetchWarning: null,
      notified: [],
      restarts: [],
    };
  }

  try {
    let fetchWarning: string | null = null;
    if (!opts.noFetch) {
      fetchWarning = maybeFetchRemote(repoDir, targetRef).warning;
    }

    // Resolve target commit; fall back to HEAD when e.g. origin/main does not exist in a local-only test repo.
    let resolvedRef = targetRef;
    let rev = runGit(repoDir, ["rev-parse", "--verify", `${resolvedRef}^{commit}`]);
    if (!rev.ok && targetRef === "origin/main") {
      resolvedRef = "main";
      rev = runGit(repoDir, ["rev-parse", "--verify", "main^{commit}"]);
    }
    if (!rev.ok) {
      resolvedRef = "HEAD";
      rev = runGit(repoDir, ["rev-parse", "--verify", "HEAD^{commit}"]);
    }
    if (!rev.ok) {
      throw new Error(`Unable to resolve commit for ref "${targetRef}" in ${repoDir}`);
    }
    const targetSha = rev.stdout;
    const shortSha = targetSha.slice(0, 7);
    const displayBranch = deriveDisplayBranch(repoDir, resolvedRef);

    const headBefore = runGit(repoDir, ["rev-parse", "HEAD"]).stdout;
    const syncedMain = opts.syncMain && displayBranch === "main" ? tryFastForwardMain(repoDir, targetSha) : false;

    // Every round, not only the one that fast-forwarded: a restart deferred for a busy hub is retried here.
    let restarts: RestartEvent[] = [];
    if (opts.syncMain && opts.restartServices !== false && process.env.UT_LIVING_NO_RESTART !== "1") {
      const st = readJsonFile<RefreshState>(statePath);
      const out = syncServices({
        repoDir,
        state: st?.restarts ?? {},
        host: opts.serviceHost ?? launchdHost(),
        idle: opts.idleProbe ?? launchdIdleProbe,
        fallbackBaseSha: syncedMain ? headBefore : null,
        ...(opts.now != null ? { now: opts.now } : {}),
        ...(opts.log ? { log: opts.log } : {}),
      });
      restarts = out.events;
      writeFileSync(statePath, JSON.stringify({ ...(st ?? {}), restarts: out.state }, null, 2) + "\n", "utf8");
    }

    const prevArch = readJsonFile<{ git?: { sha?: string } }>(join(livingDir, "arch-reality.json"));
    const prevStories = readJsonFile<{ git?: { sha?: string } }>(join(livingDir, "stories-report.json"));
    const prevState = readJsonFile<RefreshState>(statePath);
    const prevArchSha = prevArch?.git?.sha ?? "";
    const prevStoriesSha = prevStories?.git?.sha ?? "";
    const hasStoriesInput = existsSync(join(livingDir, "stories.json"));
    const inputHash = computeInputHash(livingDir);

    const archFresh = prevArchSha === targetSha && existsSync(join(livingDir, "arch.html"));
    const storiesFresh = !hasStoriesInput || (prevStoriesSha === targetSha && existsSync(join(livingDir, "stories.html")));
    const inputsFresh = prevState?.inputHash === inputHash;

    if (!opts.force && archFresh && storiesFresh && inputsFresh) {
      return {
        status: "up_to_date",
        targetRef: resolvedRef,
        targetSha,
        shortSha,
        branch: displayBranch,
        usedEphemeralWorktree: false,
        syncedMain,
        committed: false,
        commitSha: null,
        newCommits: [],
        touchedNotes: [],
        driftedStories: [],
        brokenStories: [],
        fetchWarning,
        notified: [],
        restarts,
      };
    }

    mkdirSync(livingDir, { recursive: true });

    const headNow = runGit(repoDir, ["rev-parse", "HEAD"]).stdout;
    const trackedDirty = runGit(repoDir, ["status", "--porcelain", "--untracked-files=no"]).stdout.length > 0;
    const canScanInPlace = headNow === targetSha && !trackedDirty;

    let scanDir = repoDir;
    let ephemeralDir: string | null = null;
    let archSnap: ArchSnapshot;
    let storiesReport: StoriesReport | null = null;

    try {
      if (!canScanInPlace) {
        ephemeralDir = mkdtempSync(join(tmpdir(), "ut-living-scan-"));
        mustGit(repoDir, ["worktree", "add", "--detach", "--quiet", ephemeralDir, targetSha]);
        scanDir = ephemeralDir;
      }

      archSnap = scanArchitecture(scanDir, livingDir, {
        branch: displayBranch,
        codeDirLabel: repoDir,
      });
      writeFileSync(join(livingDir, "arch-reality.json"), JSON.stringify(archSnap, null, 2) + "\n", "utf8");
      writeFileSync(join(livingDir, "arch.html"), renderArchHtml(archSnap), "utf8");

      if (hasStoriesInput) {
        storiesReport = checkStories(scanDir, livingDir, {
          branch: displayBranch,
          codeDirLabel: repoDir,
        });
        writeFileSync(join(livingDir, "stories-report.json"), JSON.stringify(storiesReport, null, 2) + "\n", "utf8");
        writeFileSync(join(livingDir, "stories.html"), renderStoriesHtml(storiesReport), "utf8");
      }
    } finally {
      if (ephemeralDir) {
        runGit(repoDir, ["worktree", "remove", "--force", ephemeralDir]);
        rmSync(ephemeralDir, { recursive: true, force: true });
      }
    }

    // Collect change delta since previous scanned SHA.
    let newCommits: string[] = [];
    const changedFileSet = new Set<string>();
    const hasPrevCommit =
      /^[0-9a-f]{7,40}$/i.test(prevArchSha) &&
      prevArchSha !== targetSha &&
      runGit(repoDir, ["cat-file", "-t", prevArchSha]).stdout === "commit";
    if (hasPrevCommit) {
      const logOut = runGit(repoDir, ["log", "--max-count=15", "--format=%h %s", `${prevArchSha}..${targetSha}`]);
      if (logOut.ok && logOut.stdout) {
        newCommits = logOut.stdout.split("\n").filter(Boolean);
      }
      const diffOut = runGit(repoDir, ["diff", "--name-only", `${prevArchSha}..${targetSha}`]);
      if (diffOut.ok && diffOut.stdout) {
        for (const f of diffOut.stdout.split("\n")) {
          if (f.trim()) changedFileSet.add(f.trim());
        }
      }
    }

    const touchedNotes = archSnap.notes
      .filter(
        (n) =>
          (n.status === "open" || n.status === "in_progress") &&
          (n.missingFiles.length > 0 || n.files.some((f) => changedFileSet.has(f))),
      )
      .map((n) => `${n.id} (${n.title})`);

    const driftedStories = storiesReport
      ? storiesReport.stories.filter((s) => s.health === "drifted").map((s) => `${s.id} (${s.title})`)
      : [];
    const brokenStories = storiesReport
      ? storiesReport.stories.filter((s) => s.health === "broken").map((s) => `${s.id} (${s.title})`)
      : [];

    // Commit only the generated files to the local ut-living orphan branch.
    let committed = false;
    let commitSha: string | null = null;
    if (!opts.noCommit && isLivingBranchWorktree(livingDir)) {
      const generated = ["arch-reality.json", "arch.html", "stories-report.json", "stories.html"].filter((f) =>
        existsSync(join(livingDir, f)),
      );
      if (generated.length > 0) {
        mustGit(livingDir, ["add", "--", ...generated]);
        const cachedDiff = runGit(livingDir, ["diff", "--cached", "--quiet"]);
        if (!cachedDiff.ok) {
          const suffix = newCommits.length > 0 ? ` (+${newCommits.length} commits)` : "";
          const subject = `refresh(living): ${displayBranch}@${shortSha}${suffix}`;
          const bodyLines: string[] = [];
          if (newCommits.length > 0) {
            bodyLines.push("Commits since last scan:");
            for (const c of newCommits.slice(0, 10)) bodyLines.push(`- ${c}`);
          }
          if (touchedNotes.length > 0) {
            bodyLines.push("", `Touched open arch notes: ${touchedNotes.join("; ")}`);
          }
          if (driftedStories.length > 0 || brokenStories.length > 0) {
            bodyLines.push(
              "",
              `Stories health: drifted=${driftedStories.length}, broken=${brokenStories.length}`,
            );
          }
          const commitArgs = ["commit", "-m", subject];
          if (bodyLines.length > 0) commitArgs.push("-m", bodyLines.join("\n"));
          mustGit(livingDir, commitArgs);
          committed = true;
          commitSha = runGit(livingDir, ["rev-parse", "--short", "HEAD"]).stdout || null;
        }
      }
    }

    const nextState: RefreshState = {
      lastTargetSha: targetSha,
      inputHash,
      updatedAt: new Date().toISOString(),
      touchedNotes,
      driftedStories,
      brokenStories,
      ...(prevState?.restarts ? { restarts: prevState.restarts } : {}),
    };
    writeFileSync(statePath, JSON.stringify(nextState, null, 2) + "\n", "utf8");

    // Best-effort Antigravity Pin notifications (only active inside an Antigravity session).
    const notified: string[] = [];
    if (opts.notify && process.env.ANTIGRAVITY_LS_ADDRESS) {
      const pins = readJsonFile<PinsFile>(join(livingDir, "pins.json"));
      const selfId = process.env.ANTIGRAVITY_CONVERSATION_ID ?? "";
      const archId = pins?.pins?.arch?.id ?? "";
      const productId = pins?.pins?.product?.id ?? "";

      if (archId && archId !== selfId && (touchedNotes.length > 0 || newCommits.length > 0)) {
        const msg = [
          `arch.html 已自动刷新至 ${displayBranch}@${shortSha}（新增 ${newCommits.length} 笔提交）。`,
          touchedNotes.length > 0 ? `以下未结单架构债涉及改动，建议复核 arch-notes.json：${touchedNotes.join("；")}` : "",
        ]
          .filter(Boolean)
          .join("\n");
        if (sendAgentNotification(archId, `Arch Refreshed @ ${shortSha}`, msg)) {
          notified.push("arch");
        }
      }

      if (productId && productId !== selfId && (driftedStories.length > 0 || brokenStories.length > 0)) {
        const msg = [
          `stories.html 已自动刷新至 ${displayBranch}@${shortSha}。`,
          brokenStories.length > 0 ? `断裂映射：${brokenStories.join("；")}` : "",
          driftedStories.length > 0 ? `代码漂移待复核：${driftedStories.join("；")}` : "",
        ]
          .filter(Boolean)
          .join("\n");
        if (sendAgentNotification(productId, `Stories Drift @ ${shortSha}`, msg)) {
          notified.push("product");
        }
      }
    }

    return {
      status: "updated",
      targetRef: resolvedRef,
      targetSha,
      shortSha,
      branch: displayBranch,
      usedEphemeralWorktree: ephemeralDir !== null,
      syncedMain,
      committed,
      commitSha,
      newCommits,
      touchedNotes,
      driftedStories,
      brokenStories,
      fetchWarning,
      notified,
      restarts,
    };
  } finally {
    releaseLock(lockPath);
  }
}

function xmlEscape(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

function shQuote(s: string): string {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

export function renderPostMergeBlock(repoRoot: string, nodeBin: string): string {
  return [
    HOOK_START,
    'if [ -z "${UT_LIVING_REFRESH_RUNNING:-}" ]; then',
    '  _ut_branch=$(git symbolic-ref --short HEAD 2>/dev/null || true)',
    '  if [ "$_ut_branch" = "main" ]; then',
    `    _ut_repo=${shQuote(resolve(repoRoot))}`,
    `    _ut_node=${shQuote(nodeBin)}`,
    '    _ut_gitdir=$(git rev-parse --git-common-dir 2>/dev/null || echo ".git")',
    '    if [ -f "$_ut_repo/scripts/living-refresh.ts" ]; then',
    '      "$_ut_node" "$_ut_repo/scripts/living-refresh.ts" --repo "$_ut_repo" --ref HEAD --no-fetch >>"$_ut_gitdir/ut-living-hook.log" 2>&1 &',
    "    fi",
    "  fi",
    "fi",
    HOOK_END,
  ].join("\n");
}

export function mergeHookScript(existing: string | null, block: string): string {
  const base = existing ? stripHookBlock(existing) : "#!/bin/sh\n";
  const withShebang = base.trim().length === 0 ? "#!/bin/sh\n" : base.endsWith("\n") ? base : `${base}\n`;
  return `${withShebang}\n${block}\n`;
}

export function stripHookBlock(existing: string): string {
  const startIdx = existing.indexOf(HOOK_START);
  if (startIdx < 0) return existing;
  const endIdx = existing.indexOf(HOOK_END, startIdx);
  if (endIdx < 0) return existing;
  const before = existing.slice(0, startIdx).replace(/\n+$/, "\n");
  const after = existing.slice(endIdx + HOOK_END.length).replace(/^\n+/, "");
  return after ? `${before}${after}` : before;
}

export function renderLaunchAgentPlist(opts: {
  label: string;
  nodeBin: string;
  scriptPath: string;
  repoRoot: string;
  intervalSec: number;
  homeDir: string;
}): string {
  const logDir = join(opts.homeDir, "Library", "Logs");
  const outLog = join(logDir, "untread-living-refresh.out.log");
  const errLog = join(logDir, "untread-living-refresh.err.log");
  const envPath = `${join(opts.homeDir, ".local", "bin")}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin`;
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">',
    '<plist version="1.0">',
    "<dict>",
    "  <key>Label</key>",
    `  <string>${xmlEscape(opts.label)}</string>`,
    "  <key>ProgramArguments</key>",
    "  <array>",
    `    <string>${xmlEscape(opts.nodeBin)}</string>`,
    `    <string>${xmlEscape(opts.scriptPath)}</string>`,
    "    <string>--repo</string>",
    `    <string>${xmlEscape(opts.repoRoot)}</string>`,
    "    <string>--sync-main</string>",
    "  </array>",
    "  <key>StartInterval</key>",
    `  <integer>${Math.max(60, Math.floor(opts.intervalSec))}</integer>`,
    "  <key>RunAtLoad</key>",
    "  <true/>",
    "  <key>EnvironmentVariables</key>",
    "  <dict>",
    "    <key>PATH</key>",
    `    <string>${xmlEscape(envPath)}</string>`,
    "    <key>HOME</key>",
    `    <string>${xmlEscape(opts.homeDir)}</string>`,
    "  </dict>",
    "  <key>StandardOutPath</key>",
    `  <string>${xmlEscape(outLog)}</string>`,
    "  <key>StandardErrorPath</key>",
    `  <string>${xmlEscape(errLog)}</string>`,
    "</dict>",
    "</plist>",
    "",
  ].join("\n");
}

export function installLocalTriggers(opts: InstallOptions): InstallResult {
  const repoDir = resolve(opts.repoDir);
  const nodeBin = opts.nodeBin || process.execPath;
  const intervalSec = opts.intervalSec ?? 300;
  const homeDir = opts.homeDir || homedir();
  const gitCommonDir = resolveGitCommonDir(repoDir);
  const hookPath = join(gitCommonDir, "hooks", "post-merge");

  mkdirSync(dirname(hookPath), { recursive: true });
  const existingHook = existsSync(hookPath) ? readFileSync(hookPath, "utf8") : null;
  const merged = mergeHookScript(existingHook, renderPostMergeBlock(repoDir, nodeBin));
  writeFileSync(hookPath, merged, "utf8");
  chmodSync(hookPath, 0o755);

  let plistPath: string | null = null;
  let launchdLoaded = false;
  const shouldLaunchd = opts.installLaunchd ?? process.platform === "darwin";

  if (shouldLaunchd) {
    const agentsDir = join(homeDir, "Library", "LaunchAgents");
    const logDir = join(homeDir, "Library", "Logs");
    mkdirSync(agentsDir, { recursive: true });
    mkdirSync(logDir, { recursive: true });
    plistPath = join(agentsDir, `${LAUNCHD_LABEL}.plist`);
    const plistContent = renderLaunchAgentPlist({
      label: LAUNCHD_LABEL,
      nodeBin,
      scriptPath: join(repoDir, "scripts", "living-refresh.ts"),
      repoRoot: repoDir,
      intervalSec,
      homeDir,
    });
    writeFileSync(plistPath, plistContent, "utf8");

    if (!opts.skipLaunchctl && process.platform === "darwin") {
      const uid = typeof process.getuid === "function" ? process.getuid() : 0;
      const domain = `gui/${uid}`;
      spawnSync("launchctl", ["bootout", domain, plistPath], { stdio: "ignore" });
      const boot = spawnSync("launchctl", ["bootstrap", domain, plistPath], { encoding: "utf8" });
      launchdLoaded = boot.status === 0 && !boot.error;
      if (!launchdLoaded) {
        throw new Error(`launchctl bootstrap failed: ${(boot.stderr || boot.stdout || "").trim()}`);
      }
    }
  }

  return { hookPath, plistPath, launchdLoaded };
}

export function uninstallLocalTriggers(opts: {
  repoDir: string;
  homeDir?: string;
  skipLaunchctl?: boolean;
}): UninstallResult {
  const repoDir = resolve(opts.repoDir);
  const homeDir = opts.homeDir || homedir();
  const gitCommonDir = resolveGitCommonDir(repoDir);
  const hookPath = join(gitCommonDir, "hooks", "post-merge");

  let hookUpdated = false;
  if (existsSync(hookPath)) {
    const existing = readFileSync(hookPath, "utf8");
    const stripped = stripHookBlock(existing);
    if (stripped !== existing) {
      if (stripped.trim() === "#!/bin/sh" || stripped.trim() === "") {
        unlinkSync(hookPath);
      } else {
        writeFileSync(hookPath, stripped, "utf8");
      }
      hookUpdated = true;
    }
  }

  const plistPath = join(homeDir, "Library", "LaunchAgents", `${LAUNCHD_LABEL}.plist`);
  let plistRemoved = false;
  if (existsSync(plistPath)) {
    if (!opts.skipLaunchctl && process.platform === "darwin") {
      const uid = typeof process.getuid === "function" ? process.getuid() : 0;
      spawnSync("launchctl", ["bootout", `gui/${uid}`, plistPath], { stdio: "ignore" });
    }
    unlinkSync(plistPath);
    plistRemoved = true;
  }

  return { hookUpdated, plistRemoved };
}

function defaultRepoRoot(): string {
  const scriptRepo = resolve(import.meta.dirname, "..");
  if (existsSync(join(scriptRepo, ".git"))) return scriptRepo;
  try {
    return execFileSync("git", ["rev-parse", "--show-toplevel"], { encoding: "utf8" }).trim();
  } catch {
    return process.cwd();
  }
}

type CliArgs = {
  repoDir: string;
  livingDir: string;
  ref: string;
  noFetch: boolean;
  syncMain: boolean;
  noCommit: boolean;
  notify: boolean;
  force: boolean;
  noRestart: boolean;
  installLocal: boolean;
  uninstallLocal: boolean;
  noLaunchd: boolean;
  intervalSec: number;
};

function parseCli(argv: string[]): CliArgs {
  let repoDir = "";
  let livingDir = "";
  let ref = "origin/main";
  let noFetch = false;
  let syncMain = false;
  let noCommit = false;
  let notify = false;
  let force = false;
  let noRestart = false;
  let installLocal = false;
  let uninstallLocal = false;
  let noLaunchd = false;
  let intervalSec = 300;

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--repo" && argv[i + 1]) repoDir = argv[++i]!;
    else if (a === "--living-dir" && argv[i + 1]) livingDir = argv[++i]!;
    else if (a === "--ref" && argv[i + 1]) ref = argv[++i]!;
    else if (a === "--no-fetch") noFetch = true;
    else if (a === "--sync-main") syncMain = true;
    else if (a === "--no-commit") noCommit = true;
    else if (a === "--notify") notify = true;
    else if (a === "--force") force = true;
    else if (a === "--no-restart") noRestart = true;
    else if (a === "--install-local") installLocal = true;
    else if (a === "--uninstall-local") uninstallLocal = true;
    else if (a === "--no-launchd") noLaunchd = true;
    else if (a === "--interval" && argv[i + 1]) intervalSec = Number(argv[++i]) || 300;
  }

  const resolvedRepo = resolve(repoDir || defaultRepoRoot());
  const resolvedLiving = resolve(livingDir || join(resolvedRepo, ".ut-work", "living"));
  return {
    repoDir: resolvedRepo,
    livingDir: resolvedLiving,
    ref,
    noFetch,
    syncMain,
    noCommit,
    notify,
    force,
    noRestart,
    installLocal,
    uninstallLocal,
    noLaunchd,
    intervalSec,
  };
}

if (import.meta.main) {
  const cli = parseCli(process.argv.slice(2));
  if (cli.uninstallLocal) {
    const res = uninstallLocalTriggers({ repoDir: cli.repoDir });
    console.log(`living-refresh uninstall: hookUpdated=${res.hookUpdated} plistRemoved=${res.plistRemoved}`);
    process.exit(0);
  }
  if (cli.installLocal) {
    const res = installLocalTriggers({
      repoDir: cli.repoDir,
      intervalSec: cli.intervalSec,
      installLaunchd: !cli.noLaunchd && process.platform === "darwin",
    });
    console.log(
      `living-refresh install: hook=${res.hookPath} plist=${res.plistPath ?? "none"} launchdLoaded=${res.launchdLoaded}`,
    );
    process.exit(0);
  }

  const res = refreshLiving({
    repoDir: cli.repoDir,
    livingDir: cli.livingDir,
    ref: cli.ref,
    noFetch: cli.noFetch,
    syncMain: cli.syncMain,
    noCommit: cli.noCommit,
    notify: cli.notify,
    force: cli.force,
    restartServices: !cli.noRestart,
  });

  if (res.fetchWarning) console.error(`living-refresh warn: ${res.fetchWarning}`);
  console.log(
    `living-refresh: ${res.status} | ${res.branch}@${res.shortSha || "-"} | ` +
      `ephemeral=${res.usedEphemeralWorktree} syncMain=${res.syncedMain} committed=${res.committed}${res.commitSha ? `(${res.commitSha})` : ""} | ` +
      `commits=${res.newCommits.length} touchedNotes=${res.touchedNotes.length} driftedStories=${res.driftedStories.length} brokenStories=${res.brokenStories.length}`,
  );
  if (res.touchedNotes.length > 0) {
    console.log(`  touched arch notes: ${res.touchedNotes.join("; ")}`);
  }
  if (res.driftedStories.length > 0) {
    console.log(`  drifted stories: ${res.driftedStories.join("; ")}`);
  }
  if (res.brokenStories.length > 0) {
    console.log(`  broken stories: ${res.brokenStories.join("; ")}`);
  }
}
