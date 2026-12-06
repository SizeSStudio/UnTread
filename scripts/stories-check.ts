// Mechanical story-to-code traceability checker & HTML workbench generator for UnTread.
// Verifies every story's codeRefs (file existence + symbol resolution + line number), testRefs,
// and git commit drift since verifiedSha. Emits stories-report.json + stories.html.
// Usage: node scripts/stories-check.ts [--code-dir <repo>] [--living-dir <dir>] [--strict]

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { renderStoriesHtml } from "./living/stories-html.ts";
import { buildStoriesModel } from "./living/stories-model.ts";
import type { VerifiedStoriesModel } from "./living/stories-model.ts";

export type VisionAnchor = { id: string; title: string; rule: string };

export type LivedStatus = "lived" | "untested" | "friction";

export type CodeRef = { file: string; symbol?: string; note: string };
export type TestRef = { file: string; note: string };

export type StoryEntry = {
  id: string;
  surface: "对话" | "办事" | "回看" | "自己" | "系统与渠道";
  ring: "办" | "读" | "参" | "觉" | "改" | "分寸" | "底座";
  title: string;
  scenario: string;
  expectedResponse: string;
  toneAndMeasure: string;
  status: "verified" | "partial" | "gap" | "idea";
  livedStatus?: LivedStatus;
  livedNote?: string;
  platforms: string[];
  verifiedSha: string;
  codeRefs: CodeRef[];
  testRefs: TestRef[];
  feedback: string;
  issue: string;
};

export type CheckedRef = {
  file: string;
  symbol?: string;
  note: string;
  exists: boolean;
  symbolFound: boolean | null;
  line: number | null;
  commitsSinceVerified: number;
  lastCommitSubject: string;
};

export type CheckedStory = StoryEntry & {
  livedStatus: LivedStatus;
  livedNote: string;
  health: "fresh" | "drifted" | "broken" | "unmapped";
  checkedCodeRefs: CheckedRef[];
  checkedTestRefs: CheckedRef[];
  driftSummary: string;
};

export type StoriesReport = {
  generatedAt: string;
  codeDir: string;
  git: { branch: string; sha: string; shortSha: string; commitDate: string };
  visionAnchors: VisionAnchor[];
  summary: {
    total: number;
    verified: number;
    partial: number;
    gap: number;
    idea: number;
    lived: number;
    untested: number;
    friction: number;
    fresh: number;
    drifted: number;
    broken: number;
    unmapped: number;
    brokenRefs: number;
  };
  stories: CheckedStory[];
  model: VerifiedStoriesModel;
};

export function normalizeLivedStatus(value: unknown): LivedStatus {
  if (value === "lived" || value === "untested" || value === "friction") return value;
  return "untested";
}

function runGit(cwd: string, args: string[]): string {
  try {
    return execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
  } catch {
    return "";
  }
}

function escapeRegex(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function findSymbolLine(src: string, symbol: string): number | null {
  const esc = escapeRegex(symbol);
  // Prefer declaration match first, then fallback to whole-word occurrence
  const declRe = new RegExp(
    `\\b(?:export\\s+(?:default\\s+)?(?:async\\s+)?)?(?:function|class|const|let|var|type|interface)\\s+${esc}\\b|\\b${esc}\\s*[:(]`,
  );
  const lines = src.split("\n");
  for (let i = 0; i < lines.length; i++) {
    if (declRe.test(lines[i]!)) return i + 1;
  }
  const wordRe = new RegExp(`\\b${esc}\\b`);
  for (let i = 0; i < lines.length; i++) {
    if (wordRe.test(lines[i]!)) return i + 1;
  }
  return null;
}

function shaIsValid(cwd: string, sha: string): boolean {
  if (!sha || !/^[0-9a-f]{7,40}$/i.test(sha)) return false;
  return runGit(cwd, ["cat-file", "-t", sha]) === "commit";
}

function checkRef(codeDir: string, ref: CodeRef, verifiedSha: string, validSha: boolean): CheckedRef {
  const abs = join(codeDir, ref.file);
  const exists = existsSync(abs);
  let symbolFound: boolean | null = ref.symbol ? false : null;
  let line: number | null = null;
  if (exists && ref.symbol) {
    const src = readFileSync(abs, "utf8");
    line = findSymbolLine(src, ref.symbol);
    symbolFound = line !== null;
  }
  let commitsSinceVerified = 0;
  let lastCommitSubject = "";
  if (exists && validSha) {
    const cnt = runGit(codeDir, ["rev-list", "--count", `${verifiedSha}..HEAD`, "--", ref.file]);
    if (cnt && /^\d+$/.test(cnt)) commitsSinceVerified = Number(cnt);
    if (commitsSinceVerified > 0) {
      lastCommitSubject = runGit(codeDir, ["log", "-1", "--format=%h %s", "--", ref.file]);
    }
  }
  return {
    file: ref.file,
    symbol: ref.symbol,
    note: ref.note,
    exists,
    symbolFound,
    line,
    commitsSinceVerified,
    lastCommitSubject,
  };
}

export type CheckStoriesOptions = {
  branch?: string;
  codeDirLabel?: string;
};

export function checkStories(codeDir: string, livingDir: string, opts?: CheckStoriesOptions): StoriesReport {
  const root = resolve(codeDir);
  const codeDirLabel = opts?.codeDirLabel ? resolve(opts.codeDirLabel) : root;
  const storiesPath = join(livingDir, "stories.json");
  const raw = JSON.parse(readFileSync(storiesPath, "utf8")) as {
    visionAnchors?: VisionAnchor[];
    stories?: StoryEntry[];
  };
  const visionAnchors = Array.isArray(raw.visionAnchors) ? raw.visionAnchors : [];
  const entries = Array.isArray(raw.stories) ? raw.stories : [];

  const branch = opts?.branch || runGit(root, ["rev-parse", "--abbrev-ref", "HEAD"]) || "unknown";
  const sha = runGit(root, ["rev-parse", "HEAD"]) || "unknown";
  const shortSha = sha.slice(0, 7);
  const commitDate = runGit(root, ["show", "-s", "--format=%ci", "HEAD"]) || "";

  let brokenRefs = 0;
  const checked: CheckedStory[] = entries.map((s) => {
    const validSha = shaIsValid(root, s.verifiedSha);
    const checkedCodeRefs = (s.codeRefs ?? []).map((r) => checkRef(root, r, s.verifiedSha, validSha));
    const checkedTestRefs = (s.testRefs ?? []).map((r) => checkRef(root, r, s.verifiedSha, validSha));
    const allRefs = [...checkedCodeRefs, ...checkedTestRefs];

    const brokenList = allRefs.filter((r) => !r.exists || r.symbolFound === false);
    brokenRefs += brokenList.length;
    const driftedList = allRefs.filter((r) => r.exists && r.commitsSinceVerified > 0);

    let health: CheckedStory["health"];
    let driftSummary = "";
    if (brokenList.length > 0) {
      health = "broken";
      driftSummary = brokenList
        .map((r) => (!r.exists ? `缺失文件 ${r.file}` : `缺失符号 ${r.file}#${r.symbol}`))
        .join("；");
    } else if (checkedCodeRefs.length === 0) {
      health = "unmapped";
      driftSummary = "尚未绑定实现代码（待立项）";
    } else if (!validSha) {
      health = "drifted";
      driftSummary = s.verifiedSha
        ? `verifiedSha（${s.verifiedSha}）在 git 中无效或无法解析，无法确认代码未漂移，请复核并更新基线`
        : "缺少 verifiedSha 基线提交，无法确认代码未漂移，请复核并补充基线";
    } else if (driftedList.length > 0) {
      health = "drifted";
      const totalC = driftedList.reduce((acc, r) => acc + r.commitsSinceVerified, 0);
      driftSummary = `自 ${s.verifiedSha} 后有 ${driftedList.length} 个关联文件变动（共 ${totalC} 次提交），请复核体验是否一致`;
    } else {
      health = "fresh";
      driftSummary = `与 ${s.verifiedSha} 代码一致`;
    }

    return {
      ...s,
      livedStatus: normalizeLivedStatus(s.livedStatus),
      livedNote: typeof s.livedNote === "string" ? s.livedNote : "",
      health,
      checkedCodeRefs,
      checkedTestRefs,
      driftSummary,
    };
  });

  const count = (fn: (s: CheckedStory) => boolean) => checked.filter(fn).length;
  return {
    generatedAt: new Date().toISOString(),
    codeDir: codeDirLabel,
    git: { branch, sha, shortSha, commitDate },
    visionAnchors,
    summary: {
      total: checked.length,
      verified: count((s) => s.status === "verified"),
      partial: count((s) => s.status === "partial"),
      gap: count((s) => s.status === "gap"),
      idea: count((s) => s.status === "idea"),
      lived: count((s) => s.livedStatus === "lived"),
      untested: count((s) => s.livedStatus === "untested"),
      friction: count((s) => s.livedStatus === "friction"),
      fresh: count((s) => s.health === "fresh"),
      drifted: count((s) => s.health === "drifted"),
      broken: count((s) => s.health === "broken"),
      unmapped: count((s) => s.health === "unmapped"),
      brokenRefs,
    },
    stories: checked,
    model: buildStoriesModel(checked, livingDir),
  };
}

function parseArgs(argv: string[]): { codeDir: string; livingDir: string; strict: boolean } {
  let codeDir = ".";
  let livingDir = ".ut-work/living";
  let strict = false;
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--code-dir" && argv[i + 1]) codeDir = argv[++i]!;
    else if (argv[i] === "--living-dir" && argv[i + 1]) livingDir = argv[++i]!;
    else if (argv[i] === "--strict") strict = true;
  }
  return { codeDir: resolve(codeDir), livingDir: resolve(livingDir), strict };
}

if (import.meta.main) {
  const { codeDir, livingDir, strict } = parseArgs(process.argv.slice(2));
  mkdirSync(livingDir, { recursive: true });
  const report = checkStories(codeDir, livingDir);
  writeFileSync(join(livingDir, "stories-report.json"), JSON.stringify(report, null, 2) + "\n", "utf8");
  const html = renderStoriesHtml(report);
  writeFileSync(join(livingDir, "stories.html"), html, "utf8");
  console.log(
    `stories-check: ${report.git.branch}@${report.git.shortSha} | stories ${report.summary.total} | ` +
    `code(verified ${report.summary.verified}, partial ${report.summary.partial}, gap ${report.summary.gap}) | ` +
    `lived(lived ${report.summary.lived}, untested ${report.summary.untested}, friction ${report.summary.friction}) | ` +
    `health(fresh ${report.summary.fresh}, drifted ${report.summary.drifted}, broken ${report.summary.broken}) -> ${join(livingDir, "stories.html")}`,
  );
  if (report.summary.broken > 0) {
    for (const s of report.stories.filter((x) => x.health === "broken")) {
      console.log(`  [BROKEN] ${s.id} (${s.title}): ${s.driftSummary}`);
    }
    if (strict) process.exit(1);
  }
}
