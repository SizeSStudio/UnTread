import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { scanArchitecture } from "../arch-scan.ts";
import { renderArchHtml } from "../living/arch-html.ts";
import { renderStoriesHtml } from "../living/stories-html.ts";
import {
  installLocalTriggers,
  mergeHookScript,
  refreshLiving,
  renderLaunchAgentPlist,
  renderPostMergeBlock,
  stripHookBlock,
  uninstallLocalTriggers,
} from "../living-refresh.ts";
import {
  headAt,
  hubDbIdle,
  MAX_DEFER_MS,
  parseEtime,
  parseLaunchctlList,
  serviceFiles,
  syncServices,
  type RestartState,
  type ServiceHost,
} from "../living/service-restart.ts";
import { checkStories } from "../stories-check.ts";

const REPO = resolve(import.meta.dirname, "../..");

test("arch-scan produces real codebase metrics and clean self-contained HTML", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-arch-test-"));
  try {
    writeFileSync(
      join(tmp, "arch-notes.json"),
      JSON.stringify({
        version: 1,
        notes: [
          {
            id: "T-01",
            severity: "P1",
            category: "测试",
            status: "open",
            title: "存在与缺失路径校验",
            summary: "验证缺失路径标记",
            files: ["package.json", "does/not/exist.ts"],
            direction: "保留真实路径",
            issue: "",
          },
        ],
      }),
    );
    const snap = scanArchitecture(REPO, tmp);
    assert.ok(snap.totals.activeSrcFiles > 50, "expected active source files");
    assert.ok(snap.totals.apiRoutes > 50, "expected real API routes");
    assert.equal(snap.totals.sqlTables, 87, "expected 87 regular SQLite tables (v1 57 + v2 1 + v3 1 + v6 6 + v8 1 + v9 2 + kb 19)");
    assert.equal(snap.totals.ftsTables, 3, "expected 3 FTS5 virtual tables (messages_fts, pages_fts, chunks_fts)");
    assert.equal(snap.totals.importViolations, 0, "expected clean import-check");

    const matterKb = snap.tables.find((t) => t.name === "matter_kb");
    assert.ok(matterKb, "expected hub/src/db/v2.sql table matter_kb");
    assert.equal(matterKb.file, "hub/src/db/v2.sql");
    assert.equal(matterKb.kind, "table");
    assert.equal(matterKb.domain, "阅读、事项与图谱");

    const actionTraces = snap.tables.find((t) => t.name === "action_traces");
    assert.ok(actionTraces, "expected hub/src/db/v3.sql table action_traces");
    assert.equal(actionTraces.file, "hub/src/db/v3.sql");
    assert.equal(actionTraces.kind, "table");
    assert.equal(actionTraces.domain, "运行、会话与配置");

    const projectsTbl = snap.tables.find((t) => t.name === "projects");
    assert.ok(projectsTbl, "expected hub/src/db/v8.sql table projects");
    assert.equal(projectsTbl.file, "hub/src/db/v8.sql");
    assert.equal(projectsTbl.kind, "table");
    assert.equal(projectsTbl.domain, "运行、会话与配置");

    const ftsNames = snap.tables.filter((t) => t.kind === "fts5").map((t) => t.name).sort();
    assert.deepEqual(ftsNames, ["chunks_fts", "messages_fts", "pages_fts"]);

    const hubSub = snap.architecture.subsystems.find((s) => s.id === "hub");
    const kbSub = snap.architecture.subsystems.find((s) => s.id === "kb");
    assert.equal(hubSub?.sqlTables, 68, "expected 68 regular hub tables");
    assert.equal(kbSub?.sqlTables, 19, "expected 19 regular kb tables");

    assert.deepEqual(snap.notes[0]?.missingFiles, ["does/not/exist.ts"]);
    assert.equal(snap.architecture.subsystems.length, 7, "expected 7 active subsystems (including executors)");
    assert.equal(snap.architecture.dataFlows.length, 6, "expected 6 core dataflows");
    assert.deepEqual(
      snap.architecture.verification.missingAnchors,
      [],
      "all architecture model file anchors must exist in the real codebase",
    );

    const archJson = JSON.stringify(snap.architecture);
    assert.ok(!archJson.includes("Noise IK"), "architecture model must not mention Noise IK");
    assert.ok(archJson.includes("Noise NK"), "architecture model must reference Noise NK");
    assert.ok(archJson.includes("Noise_NK_25519_ChaChaPoly_SHA256"), "architecture model must include exact Noise NK suite");
    for (const needle of [
      "executors/acp-wire.ts",
      "isOwnAcpToolTitle",
      "buildAgyChildEnv",
      "clients/shared/",
      "hub/src/kb/local-transport.ts",
      "hub/src/runner/mcp-inject.ts",
      "own-secrets.ts",
      "hub/src/storage.ts",
      "AR-07",
      "allow_in_jobs",
      "work_only",
    ]) {
      assert.ok(archJson.includes(needle), `architecture model must include ${needle}`);
    }

    const html = renderArchHtml(snap);
    assert.ok(html.includes("UnTread 现实架构工作台"));
    assert.ok(html.includes("系统整体架构与信任边界"));
    assert.ok(html.includes("核心数据流转"));
    assert.ok(html.includes("Noise NK"));
    assert.ok(!html.includes("Noise IK"), "rendered arch HTML must not mention Noise IK");
    assert.ok(!/<br\b/i.test(html), "rendered arch HTML must not contain <br> tags");
    const PD02_FORBIDDEN = "\u4e3b\u4eba";
    assert.ok(!html.includes(PD02_FORBIDDEN), "PD-02: rendered arch HTML must never contain forbidden term");
    for (const needle of ["executors/", "clients/shared/", "local-transport", "mcp-inject", "storage.ts", "AR-07"]) {
      assert.ok(html.includes(needle), `rendered arch HTML must include ${needle}`);
    }
    assert.ok(html.includes("storage-banner"));
    assert.ok(html.includes('closedby="any"'));
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("stories-check resolves real symbols, flags broken references, and rejects missing/invalid verifiedSha as drifted", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-stories-test-"));
  const headSha = execFileSync("git", ["rev-parse", "HEAD"], { cwd: REPO, encoding: "utf8" }).trim();
  try {
    writeFileSync(
      join(tmp, "stories.json"),
      JSON.stringify({
        version: 1,
        visionAnchors: [{ id: "V1", title: "锚点", rule: "测试红线" }],
        stories: [
          {
            id: "US-OK",
            surface: "系统与渠道",
            ring: "底座",
            title: "存在符号校验",
            scenario: "场景",
            expectedResponse: "期望",
            toneAndMeasure: "分寸",
            status: "verified",
            platforms: ["desktop"],
            verifiedSha: headSha,
            codeRefs: [{ file: "scripts/import-check.ts", symbol: "checkTree", note: "依赖检查" }],
            testRefs: [],
            feedback: "",
            issue: "",
          },
          {
            id: "US-NO-SHA",
            surface: "系统与渠道",
            ring: "底座",
            title: "缺失基线校验",
            scenario: "场景",
            expectedResponse: "期望",
            toneAndMeasure: "分寸",
            status: "verified",
            platforms: ["desktop"],
            verifiedSha: "",
            codeRefs: [{ file: "scripts/import-check.ts", symbol: "checkTree", note: "依赖检查" }],
            testRefs: [],
            feedback: "",
            issue: "",
          },
          {
            id: "US-BAD-SHA",
            surface: "系统与渠道",
            ring: "底座",
            title: "无效基线校验",
            scenario: "场景",
            expectedResponse: "期望",
            toneAndMeasure: "分寸",
            status: "verified",
            platforms: ["desktop"],
            verifiedSha: "deadbeef1234",
            codeRefs: [{ file: "scripts/import-check.ts", symbol: "checkTree", note: "依赖检查" }],
            testRefs: [],
            feedback: "",
            issue: "",
          },
          {
            id: "US-BAD",
            surface: "对话",
            ring: "办",
            title: "断裂符号检测",
            scenario: "场景",
            expectedResponse: "期望",
            toneAndMeasure: "分寸",
            status: "verified",
            platforms: ["desktop"],
            verifiedSha: headSha,
            codeRefs: [{ file: "scripts/import-check.ts", symbol: "nonExistentSymbol999", note: "故意断裂" }],
            testRefs: [],
            feedback: "",
            issue: "",
          },
        ],
      }),
    );
    writeFileSync(
      join(tmp, "decisions.md"),
      [
        "# 决策测试",
        "## 一、迭代工作流已拍板决定",
        "| 编号 | 拍板日期 | 决定内容 | 解决的根问题 |",
        "|---|---|---|---|",
        "| **WF-01** | 2026-12-01 | 测试工作流 | 防止失真 |",
        "## 一点五、产品与执行策略拍板清单",
        "| 编号 | 拍板日期 | 决定内容 | 解决的根问题与边界 |",
        "|---|---|---|---|",
        "| **PD-01** | 2026-12-02 | 测试产品策略 | 放手干活 |",
        "## 二、产品愿景与不可突破红线",
        "1. **第一性原理**：办事是基本功。",
      ].join("\n"),
    );
    const report = checkStories(REPO, tmp);
    assert.equal(report.summary.total, 4);
    assert.equal(report.summary.verified, 4);
    assert.equal(report.summary.lived, 0, "missing livedStatus must default to untested");
    assert.equal(report.summary.untested, 4);
    assert.equal(report.summary.friction, 0);
    assert.equal(report.summary.fresh, 1);
    assert.equal(report.summary.drifted, 2);
    assert.equal(report.summary.broken, 1);
    assert.equal(report.model.surfaces.length, 5, "expected 5 product surfaces");
    assert.equal(report.model.rings.length, 7, "expected 7 ring/crosscut dimensions");
    assert.equal(report.model.understandingSources.length, 5, "expected 5 §0.3 understanding sources");
    assert.equal(report.model.driftChecks.length, 4, "expected 4 anti-drift self-check questions");
    assert.equal(report.model.matrix.length, 35, "expected 5x7 surface-by-ring matrix");
    assert.equal(report.model.journeys.length, 5, "expected 5 core user journeys");
    assert.equal(report.model.journeys[0]?.id, "self-cultivation-mainline", "first journey must be self-cultivation mainline");
    assert.equal(report.model.decisions.sourceExists, true);
    assert.equal(report.model.decisions.productDecisions[0]?.id, "PD-01");
    assert.equal(report.model.decisions.workflowDecisions[0]?.id, "WF-01");
    assert.equal(report.model.decisions.redLines.length, 1);
    const okStory = report.stories.find((s) => s.id === "US-OK")!;
    assert.equal(okStory.health, "fresh");
    assert.equal(okStory.livedStatus, "untested");
    assert.equal(okStory.livedNote, "");
    assert.equal(okStory.checkedCodeRefs[0]?.symbolFound, true);
    assert.ok((okStory.checkedCodeRefs[0]?.line ?? 0) > 1);
    const noShaStory = report.stories.find((s) => s.id === "US-NO-SHA")!;
    assert.equal(noShaStory.health, "drifted");
    assert.match(noShaStory.driftSummary, /verifiedSha/);
    const badShaStory = report.stories.find((s) => s.id === "US-BAD-SHA")!;
    assert.equal(badShaStory.health, "drifted");
    assert.match(badShaStory.driftSummary, /deadbeef1234/);
    const badStory = report.stories.find((s) => s.id === "US-BAD")!;
    assert.equal(badStory.health, "broken");

    const html = renderStoriesHtml(report);
    assert.ok(html.includes("UnTread 用户故事与调性工作台"));
    assert.ok(html.includes("00-why 愿景对照台"));
    assert.ok(html.includes("离苦得乐，红尘里修 · 谁先看见"));
    assert.ok(html.includes("五环双轨全景"));
    assert.ok(html.includes("00-why.md §0.3 五类「读懂我」来源通断盘"));
    assert.ok(html.includes("防走偏 4 问自检"));
    assert.ok(html.includes("分区 × 五环矩阵"));
    assert.ok(html.includes("核心用户旅程"));
    assert.ok(html.includes("愿景、红线与拍板决策"));
    assert.ok(html.includes('id="f-lived"'));
    assert.ok(html.includes("lived-select"));
    assert.ok(html.includes("US-OK"));
    assert.ok(html.includes("PD-01"));
    assert.ok(html.includes("storage-banner"));
    assert.ok(html.includes('closedby="any"'));
    const PD02_FORBIDDEN = "\u4e3b\u4eba";
    assert.ok(!html.includes(PD02_FORBIDDEN), "PD-02: rendered stories HTML must never contain forbidden term");
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("stories-check dual-track livedStatus, §0.3 sources, gravity balance, XSS escaping, and full US-01..US-27 mapping", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-stories-dual-"));
  try {
    const ringMap: Record<number, "办" | "读" | "参" | "觉" | "改" | "分寸" | "底座"> = {
      1: "办", 2: "分寸", 3: "觉", 4: "读", 5: "办", 6: "办", 7: "读", 8: "参", 9: "读",
      10: "觉", 11: "改", 12: "读", 13: "底座", 14: "底座", 15: "办", 16: "分寸", 17: "参",
      18: "分寸", 19: "读", 20: "办", 21: "办", 22: "办", 23: "读", 24: "分寸", 25: "底座",
      26: "参", 27: "办",
    };
    const surfaceMap: Record<number, "对话" | "办事" | "回看" | "自己" | "系统与渠道"> = {
      1: "对话", 2: "对话", 3: "对话", 4: "办事", 5: "办事", 6: "办事", 7: "回看", 8: "回看", 9: "回看",
      10: "回看", 11: "自己", 12: "自己", 13: "系统与渠道", 14: "系统与渠道", 15: "系统与渠道", 16: "对话", 17: "回看",
      18: "自己", 19: "回看", 20: "对话", 21: "办事", 22: "对话", 23: "系统与渠道", 24: "办事", 25: "系统与渠道",
      26: "回看", 27: "办事",
    };

    const makeStories = (allLived: boolean) =>
      Array.from({ length: 27 }, (_, idx) => {
        const n = idx + 1;
        const id = `US-${String(n).padStart(2, "0")}`;
        return {
          id,
          surface: surfaceMap[n]!,
          ring: ringMap[n]!,
          title: `故事 ${id}`,
          scenario: "真实日常场景",
          expectedResponse: "克制可靠响应",
          toneAndMeasure: "对齐 00-why.md",
          status: n === 27 ? "gap" : "verified",
          ...(allLived
            ? { livedStatus: "lived" as const, livedNote: "真实日常已跑顺" }
            : n === 1
              ? { livedStatus: "lived" as const, livedNote: "主对话已跑通" }
              : n === 8
                ? { livedStatus: "friction" as const, livedNote: '读盘卡住 <script>alert("xss")</script>' }
                : {}),
          platforms: ["desktop"],
          verifiedSha: "",
          codeRefs: [{ file: "scripts/import-check.ts", symbol: "checkTree", note: "校验锚点" }],
          testRefs: [],
          feedback: "",
          issue: "",
        };
      });

    // Case 1: Skewed reality (high work+base share, low inner-ring lived, plus XSS payload in livedNote)
    writeFileSync(
      join(tmp, "stories.json"),
      JSON.stringify({ version: 1, visionAnchors: [{ id: "V1", title: "北极星", rule: "离苦得乐" }], stories: makeStories(false) }),
    );
    const skewed = checkStories(REPO, tmp);
    assert.equal(skewed.summary.total, 27);
    assert.equal(skewed.summary.verified, 26);
    assert.equal(skewed.summary.gap, 1);
    assert.equal(skewed.summary.lived, 1);
    assert.equal(skewed.summary.friction, 1);
    assert.equal(skewed.summary.untested, 25);
    assert.equal(skewed.summary.broken, 0);

    // 100% journey and §0.3 source coverage for US-01..US-27
    assert.equal(skewed.model.journeys[0]?.id, "self-cultivation-mainline");
    assert.equal(skewed.model.journeys[0]?.category, "self-cultivation");
    assert.ok(skewed.model.journeys.some((j) => j.category === "relieve-burden" && j.title.includes("减苦基本功")));
    assert.deepEqual(skewed.model.verification.missingStoryIds, [], "all journey steps must link real stories");
    assert.deepEqual(skewed.model.verification.uncoveredStoryIds, [], "all US-01..US-27 must be covered by journeys");
    assert.deepEqual(skewed.model.verification.missingSourceStoryIds, [], "all §0.3 source stories must exist");
    assert.equal(skewed.model.verification.coveredStoryIds.length, 27);

    // Gravity balance must flag skewed when work+base >= 40% and inner rings lived == 0
    assert.equal(skewed.model.gravity.level, "skewed");
    assert.equal(skewed.model.gravity.workBaseCount, 11);
    assert.equal(skewed.model.gravity.innerRingsCount, 12);
    assert.equal(skewed.model.gravity.innerRingsLived, 0);
    assert.equal(skewed.model.gravity.innerRingsFriction, 1);

    // §0.3 sources must accurately report code vs lived states
    const lensSrc = skewed.model.understandingSources.find((x) => x.id === "offline-lens")!;
    assert.equal(lensSrc.codeState, "ready");
    assert.equal(lensSrc.livedState, "friction");
    const workSrc = skewed.model.understandingSources.find((x) => x.id === "work-traces")!;
    assert.equal(workSrc.codeState, "partial");
    assert.equal(workSrc.livedState, "untested");

    const html = renderStoriesHtml(skewed);
    assert.ok(!html.includes('<script>alert("xss")</script>'), "XSS payload in livedNote must be escaped");
    const PD02_FORBIDDEN = "\u4e3b\u4eba";
    assert.ok(!html.includes(PD02_FORBIDDEN), "PD-02: must not contain forbidden term");
    assert.ok(!/<(?:script|link|img)[^>]+https?:\/\//i.test(html), "HTML must not reference external CDN resources");

    // Case 2: Balanced/watch state when all stories are lived
    writeFileSync(
      join(tmp, "stories.json"),
      JSON.stringify({ version: 1, visionAnchors: [{ id: "V1", title: "北极星", rule: "离苦得乐" }], stories: makeStories(true) }),
    );
    const livedAll = checkStories(REPO, tmp);
    assert.equal(livedAll.summary.lived, 27);
    assert.equal(livedAll.model.gravity.innerRingsLived, 12);
    assert.equal(livedAll.model.gravity.innerRingsLivedRate, 1);
    assert.notEqual(livedAll.model.gravity.level, "skewed");
    const lensReady = livedAll.model.understandingSources.find((x) => x.id === "offline-lens")!;
    assert.equal(lensReady.livedState, "flowing");
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("living-refresh hook merge/strip and plist rendering are idempotent", () => {
  const block = renderPostMergeBlock("/tmp/demo-repo", "/usr/local/bin/node");
  const initial = "#!/bin/sh\necho custom\n";
  const once = mergeHookScript(initial, block);
  const twice = mergeHookScript(once, block);
  assert.equal(once, twice, "merging hook block twice must be idempotent");
  assert.ok(once.includes("echo custom"));
  assert.ok(once.includes("scripts/living-refresh.ts"));

  const stripped = stripHookBlock(once);
  assert.ok(stripped.includes("echo custom"));
  assert.ok(!stripped.includes("ut-living-refresh"));

  const plist = renderLaunchAgentPlist({
    label: "com.untread.living-refresh",
    nodeBin: "/opt/node/bin/node",
    scriptPath: "/tmp/demo-repo/scripts/living-refresh.ts",
    repoRoot: "/tmp/demo-repo",
    intervalSec: 300,
    homeDir: "/tmp/demo-home",
  });
  assert.ok(plist.includes("<string>com.untread.living-refresh</string>"));
  assert.ok(plist.includes("<integer>300</integer>"));
  assert.ok(plist.includes("--sync-main"));
});

test("living-refresh scans main via ephemeral worktree when repo is on another branch and skips up-to-date runs", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-living-refresh-test-"));
  const git = (cwd: string, args: string[]) =>
    execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();

  try {
    const repoDir = join(tmp, "repo");
    const livingDir = join(repoDir, ".ut-work", "living");
    mkdirSync(join(repoDir, "hub", "src"), { recursive: true });
    mkdirSync(join(repoDir, "protocol"), { recursive: true });

    git(repoDir, ["init", "-b", "main"]);
    git(repoDir, ["config", "user.name", "UT Test"]);
    git(repoDir, ["config", "user.email", "ut@localhost"]);

    writeFileSync(join(repoDir, "protocol", "index.ts"), "export const PROTO_V = 1;\n");
    writeFileSync(
      join(repoDir, "hub", "src", "server.ts"),
      'import { PROTO_V } from "../../protocol/index.ts";\nexport function startServer() { return PROTO_V; }\n',
    );
    git(repoDir, ["add", "."]);
    git(repoDir, ["commit", "-m", "init main"]);
    const sha1 = git(repoDir, ["rev-parse", "HEAD"]);

    // Create orphan ut-living branch mounted at .ut-work/living
    git(repoDir, ["worktree", "add", "--orphan", "-b", "ut-living", livingDir]);
    writeFileSync(
      join(livingDir, "arch-notes.json"),
      JSON.stringify({
        version: 1,
        notes: [
          {
            id: "ARCH-T1",
            severity: "P1",
            category: "测试",
            status: "open",
            title: "追踪 server.ts",
            summary: "测试变更感知",
            files: ["hub/src/server.ts"],
            direction: "保持清晰",
            issue: "",
          },
        ],
      }),
    );
    writeFileSync(
      join(livingDir, "stories.json"),
      JSON.stringify({
        version: 1,
        visionAnchors: [{ id: "V1", title: "锚点", rule: "测试" }],
        stories: [
          {
            id: "US-T1",
            surface: "系统与渠道",
            ring: "底座",
            title: "服务启动",
            scenario: "启动服务",
            expectedResponse: "正常返回",
            toneAndMeasure: "克制",
            status: "verified",
            platforms: ["desktop"],
            verifiedSha: sha1,
            codeRefs: [{ file: "hub/src/server.ts", symbol: "startServer", note: "入口" }],
            testRefs: [],
            feedback: "",
            issue: "",
          },
        ],
      }),
    );
    git(livingDir, ["add", "arch-notes.json", "stories.json"]);
    git(livingDir, ["commit", "-m", "init living"]);

    // First refresh on main
    const first = refreshLiving({ repoDir, livingDir, ref: "main", noFetch: true });
    assert.equal(first.status, "updated");
    assert.equal(first.committed, true);
    assert.equal(first.usedEphemeralWorktree, false);
    assert.equal(first.targetSha, sha1);
    assert.ok(existsSync(join(livingDir, "arch.html")));
    assert.ok(existsSync(join(livingDir, "stories.html")));

    // Second refresh without changes must be a no-op
    const second = refreshLiving({ repoDir, livingDir, ref: "main", noFetch: true });
    assert.equal(second.status, "up_to_date");
    assert.equal(second.committed, false);

    // Advance main with a commit touching hub/src/server.ts, then switch repo to a dirty feature branch
    writeFileSync(
      join(repoDir, "hub", "src", "server.ts"),
      'import { PROTO_V } from "../../protocol/index.ts";\nexport function startServer() { return PROTO_V + 1; }\n',
    );
    git(repoDir, ["add", "hub/src/server.ts"]);
    git(repoDir, ["commit", "-m", "feat: update server"]);
    const sha2 = git(repoDir, ["rev-parse", "HEAD"]);

    git(repoDir, ["checkout", "-b", "feat/wip", sha1]);
    writeFileSync(join(repoDir, "hub", "src", "server.ts"), "// dirty uncommitted edit on feature branch\n");

    // Refresh against main while working tree is on dirty feat/wip
    const third = refreshLiving({ repoDir, livingDir, ref: "main", noFetch: true });
    assert.equal(third.status, "updated");
    assert.equal(third.usedEphemeralWorktree, true);
    assert.equal(third.targetSha, sha2);
    assert.equal(third.branch, "main");
    assert.equal(third.committed, true);
    assert.equal(third.touchedNotes.length, 1);
    assert.equal(third.driftedStories.length, 1);

    // Verify dirty feature branch was completely untouched and temp worktree cleaned up
    assert.equal(git(repoDir, ["rev-parse", "--abbrev-ref", "HEAD"]), "feat/wip");
    assert.ok(readFileSync(join(repoDir, "hub", "src", "server.ts"), "utf8").includes("dirty uncommitted edit"));
    const wtList = git(repoDir, ["worktree", "list"]);
    assert.ok(!wtList.includes("ut-living-scan-"), "ephemeral worktree must be removed");

    // Verify recorded arch-reality.json points to real repoDir and branch main
    const archJson = JSON.parse(readFileSync(join(livingDir, "arch-reality.json"), "utf8")) as {
      codeDir: string;
      git: { branch: string; sha: string };
    };
    assert.equal(archJson.codeDir, resolve(repoDir));
    assert.equal(archJson.git.branch, "main");
    assert.equal(archJson.git.sha, sha2);

    // Verify install/uninstall local triggers in isolated temp home (skip launchctl)
    const fakeHome = join(tmp, "home");
    const installed = installLocalTriggers({
      repoDir,
      homeDir: fakeHome,
      installLaunchd: true,
      skipLaunchctl: true,
    });
    assert.ok(existsSync(installed.hookPath));
    assert.ok(installed.plistPath && existsSync(installed.plistPath));

    const uninstalled = uninstallLocalTriggers({ repoDir, homeDir: fakeHome, skipLaunchctl: true });
    assert.equal(uninstalled.hookUpdated, true);
    assert.equal(uninstalled.plistRemoved, true);
    assert.ok(!existsSync(installed.plistPath));
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

// ── launchd daemon restarts after --sync-main (scripts/living/service-restart.ts); launchctl is always a fake here ──

type FakeJob = { pid: number | null; programArgs: string[] };
function fakeHost(jobs: Record<string, FakeJob>, startedAt: (pid: number) => number | null = () => null) {
  const kicks: string[] = [];
  let nextPid = 9000;
  const host: ServiceHost = {
    job: (label) => jobs[label] ?? null,
    startedAt,
    kickstart: (label) => {
      kicks.push(label);
      const j = jobs[label];
      if (j) j.pid = nextPid++;
      return { ok: true };
    },
  };
  return { host, kicks };
}

function serviceRepo(tmp: string) {
  const git = (args: string[], cwd = join(tmp, "repo")) =>
    execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
  const repoDir = join(tmp, "repo");
  const put = (rel: string, body: string) => {
    mkdirSync(join(repoDir, rel, ".."), { recursive: true });
    writeFileSync(join(repoDir, rel), body);
  };
  mkdirSync(repoDir, { recursive: true });
  git(["init", "-b", "main"]);
  git(["config", "user.name", "UT Test"]);
  git(["config", "user.email", "ut@localhost"]);
  put("protocol/frames.ts", "export const F = 1;\n");
  put("protocol/envelope.ts", "export const E = 1;\n");
  put("hub/src/main.ts", 'import { F } from "../../protocol/frames.ts";\nimport { K } from "../../kb/src/config.ts";\nexport const H = F + K;\n');
  put("kb/src/config.ts", "export const K = 1;\n");
  put("kb/src/cli.ts", "export const CLI = 1;\n");
  put("relay/src/main.ts", 'import { E } from "../../protocol/envelope.ts";\nexport const R = E;\n');
  put("node/src/main.ts", "export const N = 1;\n");
  git(["add", "."]);
  git(["commit", "-m", "init"]);
  const commit = (rel: string, body: string) => {
    put(rel, body);
    git(["add", rel]);
    git(["commit", "-m", `touch ${rel}`]);
    return git(["rev-parse", "HEAD"]);
  };
  const jobs = (): Record<string, FakeJob> => ({
    "com.untread.hub": { pid: 101, programArgs: ["/usr/bin/node", join(repoDir, "hub/src/main.ts")] },
    "com.untread.relay": { pid: 102, programArgs: ["/usr/bin/node", join(repoDir, "relay/src/main.ts")] },
    "com.untread.node": { pid: 103, programArgs: ["/usr/bin/node", join(repoDir, "node/src/main.ts")] },
  });
  return { repoDir, git, put, commit, jobs, sha: () => git(["rev-parse", "HEAD"]) };
}

test("service-restart: per-service file sets follow the real import graph", () => {
  const hub = serviceFiles(REPO, "hub");
  assert.ok(hub.closure.has("hub/src/main.ts"));
  assert.ok([...hub.closure].some((f) => f.startsWith("protocol/")), "hub loads protocol/");
  assert.ok([...hub.closure].some((f) => f.startsWith("executors/")), "hub loads executors/");
  assert.ok(hub.closure.has("kb/src/config.ts"), "hub loads kb/src/config.ts");
  assert.ok(![...hub.closure].some((f) => f.startsWith("relay/") || f.startsWith("node/") || f.startsWith("clients/")));
  assert.ok(hub.owns("hub/src/db/v1.sql") && hub.owns("hub/import/PROMPT.md") && hub.owns("package.json"));
  assert.ok(!hub.owns("hub/test/db.test.ts") && !hub.owns("docs/DESIGN.md") && !hub.owns("kb/src/cli.ts"));

  const relay = serviceFiles(REPO, "relay");
  const relayOutside = [...relay.closure].filter((f) => !f.startsWith("relay/"));
  assert.deepEqual(relayOutside, ["protocol/envelope.ts"], "relay only reaches protocol/envelope.ts");

  const node = serviceFiles(REPO, "node");
  assert.ok([...node.closure].some((f) => f.startsWith("executors/")));
  assert.ok(![...node.closure].some((f) => f.startsWith("hub/")));
});

test("service-restart: defers while the hub is busy, forces after the cap, restarts idle, ignores unrelated changes", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-svc-restart-"));
  try {
    const r = serviceRepo(tmp);
    const c1 = r.sha();
    const jobs = r.jobs();
    const { host, kicks } = fakeHost(jobs);
    const lines: string[] = [];
    const log = (l: string) => lines.push(l);
    let state: RestartState = {
      "com.untread.hub": { pid: 101, sha: c1 },
      "com.untread.relay": { pid: 102, sha: c1 },
      "com.untread.node": { pid: 103, sha: c1 },
    };
    const busy = () => ({ idle: false, reason: "1 run(s) running, 0 input(s) processing" });
    const idle = () => ({ idle: true, reason: "hub idle" });
    const t0 = 1_800_000_000_000;

    // protocol/frames.ts is in hub's closure only
    const c2 = r.commit("protocol/frames.ts", "export const F = 2;\n");
    let out = syncServices({ repoDir: r.repoDir, state, host, idle: busy, now: t0, log });
    assert.deepEqual(kicks, []);
    assert.deepEqual(out.events.map((e) => [e.service, e.action]), [["hub", "deferred"]]);
    assert.deepEqual(out.events[0]!.files, ["protocol/frames.ts"]);
    assert.deepEqual(out.state["com.untread.hub"], { pid: 101, sha: c1, pendingSince: t0 });
    assert.deepEqual(out.state["com.untread.relay"], { pid: 102, sha: c2 }, "relay unaffected, marked current");
    assert.match(lines.at(-1)!, /com\.untread\.hub deferred \(1 run\(s\) running.*\| protocol\/frames\.ts$/);
    state = out.state;

    // still busy an hour later: the deferral keeps its original start
    out = syncServices({ repoDir: r.repoDir, state, host, idle: busy, now: t0 + 60 * 60_000, log });
    assert.deepEqual(kicks, []);
    assert.equal(out.state["com.untread.hub"]?.pendingSince, t0);
    state = out.state;

    // past the 2h cap: restart anyway, logged before and after
    lines.length = 0;
    out = syncServices({ repoDir: r.repoDir, state, host, idle: busy, now: t0 + MAX_DEFER_MS + 1, log });
    assert.deepEqual(kicks, ["com.untread.hub"]);
    assert.equal(out.events[0]?.action, "restarted");
    assert.equal(out.events[0]?.forced, true);
    assert.deepEqual(out.state["com.untread.hub"], { pid: 9000, sha: c2 });
    assert.equal(lines.length, 2);
    assert.match(lines[0]!, /com\.untread\.hub restarting pid=101 \(still busy after 2h00m .*restarting anyway\)/);
    assert.match(lines[1]!, /com\.untread\.hub restarted pid=9000 on [0-9a-f]{7}$/);
    state = out.state;

    // tests and docs are not loaded by anything: no restart
    r.commit("hub/test/x.test.ts", "// test\n");
    r.commit("docs/notes.md", "notes\n");
    r.commit("kb/src/cli.ts", "export const CLI = 2;\n");
    out = syncServices({ repoDir: r.repoDir, state, host, idle, now: t0 + MAX_DEFER_MS + 2, log });
    assert.equal(kicks.length, 1);
    assert.deepEqual(out.events, []);
    state = out.state;

    // a file hub reads by path at runtime (its own dir) while idle: restarted right away
    const c4 = r.commit("hub/src/db/v9.sql", "-- new\n");
    out = syncServices({ repoDir: r.repoDir, state, host, idle, now: t0 + MAX_DEFER_MS + 3, log });
    assert.deepEqual(kicks, ["com.untread.hub", "com.untread.hub"]);
    assert.equal(out.events[0]?.forced, false);
    assert.deepEqual(out.state["com.untread.hub"], { pid: 9001, sha: c4 });
    state = out.state;

    // protocol/envelope.ts: relay and nothing else (hub doesn't import it in this fixture)
    r.commit("protocol/envelope.ts", "export const E = 2;\n");
    out = syncServices({ repoDir: r.repoDir, state, host, idle, now: t0 + MAX_DEFER_MS + 4, log });
    assert.deepEqual(out.events.map((e) => e.service), ["relay"]);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("service-restart: base comes from the HEAD reflog by process start; leaves foreign, missing and off-main jobs alone", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-svc-restart-"));
  try {
    const r = serviceRepo(tmp);
    const c1 = r.sha();
    assert.equal(headAt(r.repoDir, Date.now() + 60_000), c1);
    assert.equal(headAt(r.repoDir, 0), null, "started before any reflog entry: unknown");

    // started before the fast-forward → base is the old HEAD; no record needed
    const startedEarly = Date.now() + 1000;
    const later = Date.now() + 5000;
    const { host, kicks } = fakeHost(r.jobs(), () => startedEarly);
    // reflog entries are in whole seconds; put the new commit's entry after the process start
    execFileSync("git", ["commit", "--allow-empty", "-m", "noop"], { cwd: r.repoDir, stdio: "ignore", env: { ...process.env, GIT_COMMITTER_DATE: `${Math.floor(later / 1000)} +0000` } });
    r.put("hub/src/main.ts", 'import { F } from "../../protocol/frames.ts";\nexport const H = F + 2;\n');
    execFileSync("git", ["commit", "-am", "hub change"], { cwd: r.repoDir, stdio: "ignore", env: { ...process.env, GIT_COMMITTER_DATE: `${Math.floor(later / 1000)} +0000` } });
    const reflogBase = headAt(r.repoDir, startedEarly);
    // git writes the reflog with the committer date when GIT_COMMITTER_DATE is set
    assert.equal(reflogBase, c1);
    const out = syncServices({ repoDir: r.repoDir, state: {}, host, idle: () => ({ idle: true, reason: "hub idle" }), log: () => {} });
    assert.deepEqual(kicks, ["com.untread.hub"]);
    assert.deepEqual(out.events.map((e) => e.service), ["hub"]);

    // entry outside this checkout, job missing, not running: untouched
    const foreign = fakeHost({
      "com.untread.hub": { pid: 5, programArgs: ["/usr/bin/node", "/elsewhere/hub/src/main.ts"] },
      "com.untread.relay": { pid: null, programArgs: ["/usr/bin/node", join(r.repoDir, "relay/src/main.ts")] },
    });
    const none = syncServices({ repoDir: r.repoDir, state: {}, host: foreign.host, idle: () => ({ idle: true, reason: "" }), fallbackBaseSha: c1, log: () => {} });
    assert.deepEqual(foreign.kicks, []);
    assert.deepEqual(none.events, []);

    // feature branch or dirty tracked files: never restart into them
    const st = { "com.untread.hub": { pid: 101, sha: c1 } };
    r.git(["checkout", "-q", "-b", "feat/x"]);
    const feat = fakeHost(r.jobs());
    syncServices({ repoDir: r.repoDir, state: st, host: feat.host, idle: () => ({ idle: true, reason: "" }), log: () => {} });
    r.git(["checkout", "-q", "main"]);
    r.put("hub/src/main.ts", "// dirty\n");
    syncServices({ repoDir: r.repoDir, state: st, host: feat.host, idle: () => ({ idle: true, reason: "" }), log: () => {} });
    assert.deepEqual(feat.kicks, []);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("service-restart: refreshLiving --sync-main restarts after a fast-forward, keeps state, honours the off switch", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-svc-refresh-"));
  try {
    const up = serviceRepo(join(tmp, "up"));
    const checkout = join(tmp, "checkout");
    execFileSync("git", ["clone", "-q", up.repoDir, checkout], { stdio: "ignore" });
    const before = up.sha();
    up.commit("hub/src/extra.ts", "export const X = 1;\n");
    const after = up.commit("hub/src/main.ts", 'import { X } from "./extra.ts";\nexport const H = X;\n');
    execFileSync("git", ["fetch", "-q", "origin"], { cwd: checkout, stdio: "ignore" });

    const jobs: Record<string, FakeJob> = {
      "com.untread.hub": { pid: 101, programArgs: ["/usr/bin/node", join(checkout, "hub/src/main.ts")] },
    };
    const lines: string[] = [];
    const livingDir = join(checkout, ".ut-work", "living");

    // switched off: fast-forwards but never kicks
    const off = fakeHost(jobs);
    const r0 = refreshLiving({ repoDir: checkout, livingDir, ref: "origin/main", noFetch: true, syncMain: true, noCommit: true,
      restartServices: false, serviceHost: off.host, idleProbe: () => ({ idle: true, reason: "hub idle" }), log: (l) => lines.push(l) });
    assert.equal(r0.syncedMain, true);
    assert.deepEqual(off.kicks, []);
    assert.deepEqual(r0.restarts, []);

    // back to the old HEAD and run again with restarts on: no reflog-placeable start → base is the pre-ff HEAD
    execFileSync("git", ["reset", "-q", "--hard", before], { cwd: checkout, stdio: "ignore" });
    const on = fakeHost(jobs);
    const r1 = refreshLiving({ repoDir: checkout, livingDir, ref: "origin/main", noFetch: true, syncMain: true, noCommit: true,
      serviceHost: on.host, idleProbe: () => ({ idle: true, reason: "hub idle" }), log: (l) => lines.push(l) });
    assert.equal(r1.syncedMain, true);
    assert.equal(r1.targetSha, after);
    assert.deepEqual(on.kicks, ["com.untread.hub"]);
    assert.deepEqual(r1.restarts.map((e) => [e.service, e.action]), [["hub", "restarted"]]);
    assert.ok(lines.some((l) => l.includes("com.untread.hub restarting pid=101")));
    assert.ok(lines.some((l) => l.includes("com.untread.hub restarted pid=9000")));

    // the state survives the refresh's own state write, and the next round is a no-op
    const statePath = join(checkout, ".git", "ut-living-refresh-state.json");
    const saved = JSON.parse(readFileSync(statePath, "utf8")) as { restarts?: RestartState; lastTargetSha?: string };
    assert.equal(saved.lastTargetSha, after);
    assert.deepEqual(saved.restarts?.["com.untread.hub"], { pid: 9000, sha: after });
    const r2 = refreshLiving({ repoDir: checkout, livingDir, ref: "origin/main", noFetch: true, syncMain: true, noCommit: true,
      serviceHost: on.host, idleProbe: () => ({ idle: true, reason: "hub idle" }), log: (l) => lines.push(l) });
    assert.equal(r2.status, "up_to_date");
    assert.deepEqual(r2.restarts, []);
    assert.equal(on.kicks.length, 1);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("service-restart: idle probe reads runs/inbox read-only; launchctl and ps output parsing", () => {
  const tmp = mkdtempSync(join(tmpdir(), "ut-svc-idle-"));
  try {
    const dbPath = join(tmp, "ut.db");
    const db = new DatabaseSync(dbPath);
    db.exec("CREATE TABLE runs(id TEXT PRIMARY KEY, status TEXT NOT NULL); CREATE TABLE inbox(id INTEGER PRIMARY KEY, status TEXT NOT NULL);");
    db.exec("INSERT INTO runs VALUES ('r1', 'done'); INSERT INTO inbox(status) VALUES ('done');");
    assert.deepEqual(hubDbIdle(dbPath), { idle: true, reason: "hub idle" });
    db.exec("INSERT INTO runs VALUES ('r2', 'running');");
    assert.equal(hubDbIdle(dbPath).idle, false);
    db.exec("UPDATE runs SET status = 'done'; INSERT INTO inbox(status) VALUES ('processing');");
    assert.deepEqual(hubDbIdle(dbPath), { idle: false, reason: "0 run(s) running, 1 input(s) processing" });
    db.close();
    assert.equal(hubDbIdle(join(tmp, "missing.db")).idle, false, "unknown counts as busy (until the cap)");
    assert.equal(hubDbIdle(null).idle, false);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }

  const listed = parseLaunchctlList([
    "{",
    '\t"LimitLoadToSessionType" = "Aqua";',
    '\t"Label" = "com.untread.hub";',
    '\t"PID" = 20758;',
    '\t"ProgramArguments" = (',
    '\t\t"/opt/homebrew/bin/node";',
    '\t\t"/Users/demo/repo/hub/src/main.ts";',
    "\t);",
    "};",
  ].join("\n"));
  assert.deepEqual(listed, { pid: 20758, programArgs: ["/opt/homebrew/bin/node", "/Users/demo/repo/hub/src/main.ts"] });
  assert.equal(parseLaunchctlList('{\n\t"Label" = "x";\n};').pid, null);
  assert.equal(parseEtime("04:02"), 242);
  assert.equal(parseEtime("01:00:00"), 3600);
  assert.equal(parseEtime("2-03:04:05"), 2 * 86400 + 3 * 3600 + 4 * 60 + 5);
  assert.equal(parseEtime("bogus"), null);
});
