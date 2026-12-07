import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { after, describe, it } from "node:test";
import {
  dispatchKbTool,
  getDocumentOutline,
  getKbStatus,
  KB_ROOT,
  KB_TOOLS,
  KB_VERSION,
  loadKbConfig,
  mergeEntities,
  openDb,
  openKb,
  queryClaims,
  queryViews,
  readChunk,
  resolveEffectiveScope,
  resolveKbConfigPath,
  runBench,
  runHygieneGate,
  runIngest,
  saveHumanOverride,
  searchKb,
} from "../src/index.ts";
import { extractClaimsAndViewsFromDoc, runTemporalClaimEvolution } from "../src/claims.ts";
import { buildOnlinePluginEnv } from "../src/ingest/sources/online.ts";
import { buildGitWikiView } from "../src/wiki-view.ts";
import type { KbConfig } from "../src/types.ts";

const tempRoots: string[] = [];
function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempRoots.push(dir);
  return dir;
}

after(() => {
  for (const dir of tempRoots) {
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      // ignore cleanup errors
    }
  }
});

describe("kb config discovery & scope narrowing", () => {
  it("resolveKbConfigPath respects explicit > UNTREAD_KB_CONFIG > SBOT_HOME and returns null when unconfigured", () => {
    const dir = makeTempDir("kb-cfg-");
    const explicitCfg = join(dir, "explicit.json");
    const envCfg = join(dir, "env.json");
    const sbotHome = join(dir, "sbot-home");
    mkdirSync(sbotHome, { recursive: true });
    const homeCfg = join(sbotHome, "kb.json");
    writeFileSync(explicitCfg, "{}", "utf8");
    writeFileSync(envCfg, "{}", "utf8");
    writeFileSync(homeCfg, "{}", "utf8");

    const prevEnv = process.env.UNTREAD_KB_CONFIG;
    const prevSbot = process.env.SBOT_HOME;
    try {
      process.env.UNTREAD_KB_CONFIG = envCfg;
      process.env.SBOT_HOME = sbotHome;
      assert.equal(resolveKbConfigPath(explicitCfg), explicitCfg);
      assert.equal(resolveKbConfigPath(), envCfg);

      delete process.env.UNTREAD_KB_CONFIG;
      assert.equal(resolveKbConfigPath(), homeCfg);

      process.env.UNTREAD_KB_CONFIG = join(dir, "does-not-exist.json");
      assert.equal(resolveKbConfigPath(), null);
    } finally {
      if (prevEnv === undefined) delete process.env.UNTREAD_KB_CONFIG;
      else process.env.UNTREAD_KB_CONFIG = prevEnv;
      if (prevSbot === undefined) delete process.env.SBOT_HOME;
      else process.env.SBOT_HOME = prevSbot;
    }
  });

  it("loadKbConfig fallbackExample loads kb/config.example.json cleanly", () => {
    const prevEnv = process.env.UNTREAD_KB_CONFIG;
    try {
      process.env.UNTREAD_KB_CONFIG = "/nonexistent/path/kb.json";
      assert.equal(loadKbConfig(), null);
      const loaded = loadKbConfig(undefined, { fallbackExample: true });
      assert.ok(loaded);
      assert.ok(loaded.configPath.endsWith("config.example.json"));
      assert.equal(loaded.kbRoot, KB_ROOT);
    } finally {
      if (prevEnv === undefined) delete process.env.UNTREAD_KB_CONFIG;
      else process.env.UNTREAD_KB_CONFIG = prevEnv;
    }
  });

  it("resolveEffectiveScope only narrows and never widens", () => {
    assert.equal(resolveEffectiveScope("work_only", "owner"), "work_only");
    assert.equal(resolveEffectiveScope("work_only", "non_sensitive"), "work_only");
    assert.equal(resolveEffectiveScope("non_sensitive", "owner"), "non_sensitive");
    assert.equal(resolveEffectiveScope("non_sensitive", "work_only"), "work_only");
    assert.equal(resolveEffectiveScope("owner", "work_only"), "work_only");
    assert.equal(resolveEffectiveScope("owner", "non_sensitive"), "non_sensitive");
    assert.equal(resolveEffectiveScope("owner"), "owner");
  });
});

describe("kb 5 primitives, anti-laundering, privacy scope, dispatch & wiki-view", () => {
  it("extractClaimsAndViewsFromDoc skips chat/dm/mail/external/archive and quarantines _reference views", () => {
    const sampleDoc = [
      "# Architecture Design",
      "## 核心原则",
      "- **协议兼容**：所有外部协议只做加法演进，不破坏旧版节点握手。",
      "## 已否决",
      "- 同步阻塞写入 → 改用 WAL 模式并在子进程调用前释放事务锁。",
    ].join("\n");

    const okRes = extractClaimsAndViewsFromDoc({
      artifactId: "art:repo:alpha:docs/design/01-core.md",
      domain: "work:main",
      entityId: "ent:repo:alpha",
      title: "Architecture Design",
      uri: "/tmp/alpha/docs/design/01-core.md",
      mtime: Date.now(),
      category: "repo_doc",
      kind: "markdown",
      text: sampleDoc,
    });
    assert.ok(okRes.claims.length >= 2);
    assert.equal(okRes.views.length, 0);

    for (const blockedKind of ["feishu_chat", "feishu_dm", "feishu_mail", "session_digest"]) {
      const r = extractClaimsAndViewsFromDoc({
        artifactId: `art:online:${blockedKind}:1`,
        domain: "work:main",
        entityId: "ent:repo:alpha",
        title: "Chat Stream",
        uri: `feishu://${blockedKind}/1`,
        mtime: Date.now(),
        category: "online_source",
        kind: blockedKind,
        text: sampleDoc,
      });
      assert.equal(r.claims.length, 0, `${blockedKind} must produce 0 auto claims`);
      assert.equal(r.views.length, 0, `${blockedKind} must produce 0 auto views`);
    }

    const refRes = extractClaimsAndViewsFromDoc({
      artifactId: "art:repo:ext:DESIGN.md",
      domain: "ref:external",
      entityId: "ent:repo:ext",
      title: "External Design",
      uri: "/tmp/ext/DESIGN.md",
      mtime: Date.now(),
      category: "repo_doc",
      kind: "markdown",
      text: sampleDoc,
    });
    assert.equal(refRes.claims.length, 0);

    const viewRes = extractClaimsAndViewsFromDoc({
      artifactId: "art:wiki:_reference/other-lens.md",
      domain: "study:ai",
      entityId: "ent:topic:ai",
      title: "Other School Comparison",
      uri: "/tmp/wiki/_reference/other-lens.md",
      mtime: Date.now(),
      category: "wiki_note",
      kind: "markdown",
      text: "This is an external comparative perspective that must stay quarantined from canonical facts.",
    });
    assert.equal(viewRes.claims.length, 0);
    assert.equal(viewRes.views.length, 1);
  });

  it("end-to-end synthetic ingest, search, PageIndex, mergeEntities, scope ceiling, git wiki-view & hygiene gate", async () => {
    const root = makeTempDir("kb-e2e-");
    const reposDir = join(root, "repos");
    const alphaDir = join(reposDir, "alpha-app");
    const extDir = join(reposDir, "thirdparty-ref");
    const wikiDir = join(root, "wiki");
    const refSubDir = join(wikiDir, "_reference");
    const privDir = join(root, "personal");
    const dataDir = join(root, "data");
    const wikiViewDir = join(dataDir, "wiki-view");
    const pluginPath = join(root, "mock-feishu.mjs");

    mkdirSync(join(alphaDir, "docs", "design"), { recursive: true });
    mkdirSync(extDir, { recursive: true });
    mkdirSync(refSubDir, { recursive: true });
    mkdirSync(privDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });

    // Initialize synthetic git repo for alpha-app with owner commit
    writeFileSync(
      join(alphaDir, "docs", "design", "01-arch.md"),
      [
        "# Alpha Gateway Design",
        "Date: 2026-04-01",
        "## 核心原则",
        "- **Noise 握手加密**：节点之间必须强制采用双向 Noise NK 加密握手协议。",
        "- **SQLite 并发存储**：主数据持久化采用本地 SQLite WAL 模式并禁外置数据库。",
        "## 已否决",
        "- 明文 HTTP 隧道 → 在公网中继上暴露负载，一律否决。",
      ].join("\n"),
      "utf8",
    );
    writeFileSync(
      join(alphaDir, "docs", "design", "02-evolution.md"),
      [
        "# Alpha Gateway Addendum",
        "Date: 2026-05-15",
        "## 核心原则",
        "- **SQLite 并发存储**：主数据持久化升级为 SQLite WAL + contentless FTS5 索引以节省磁盘。",
      ].join("\n"),
      "utf8",
    );
    execFileSync("git", ["-C", alphaDir, "init", "-q"]);
    execFileSync("git", ["-C", alphaDir, "config", "user.name", "AlexDev"]);
    execFileSync("git", ["-C", alphaDir, "config", "user.email", "ut@localhost"]);
    execFileSync("git", ["-C", alphaDir, "add", "-A"]);
    execFileSync("git", ["-C", alphaDir, "commit", "-q", "-m", "feat: initial alpha architecture"]);

    // Synthetic external reference repo
    writeFileSync(
      join(extDir, "README.md"),
      "# Thirdparty Ref\n## 核心原则\n- **外部规则**：此段不应进入主线主张库。\n",
      "utf8",
    );

    // Synthetic quarantined reference note & private personal diary
    writeFileSync(
      join(refSubDir, "blind-review.md"),
      "# External Blind Review\nAn independent reviewer perspective noting latency tradeoffs in gateway relays.\n",
      "utf8",
    );
    writeFileSync(
      join(privDir, "private-journal.md"),
      "# Private Meditation Notes\nConfidential personal reflection phrase: ZEBRA_PRIVATE_PHOENIX_99.\n",
      "utf8",
    );

    // Mock online plugin emitting one group chat + one private DM + one mail + one bot author
    writeFileSync(
      pluginPath,
      [
        `const items = [`,
        `  {`,
        `    id: "feishu:chat:grp1", kind: "feishu_chat", domain: "work:main", sensitivity: "public_work",`,
        `    entity_hint: "ent:repo:alpha-app", people: ["Pat Chen", "审批"],`,
        `    title: "[飞书群聊] Alpha Launch Group", summary: "讨论 Alpha 发布计划",`,
        `    text: "# [飞书群聊] Alpha Launch Group\\n## 核心原则\\n- **群聊禁止晋升**：这段群聊文字绝不能变成自动主张。\\n- Pat Chen: 明天上午十点联调 Noise 握手。",`,
        `    link: "feishu://chat/grp1", ts: ${Date.now()}`,
        `  },`,
        `  {`,
        `    id: "feishu:dm:dm1", kind: "feishu_dm", domain: "work:main", sensitivity: "public_work",`,
        `    entity_hint: "ent:repo:alpha-app", people: ["Alex (Owner)", "Pat Chen"],`,
        `    title: "[飞书私聊] Pat Chen", summary: "私密一对一沟通",`,
        `    text: "# [飞书私聊] Pat Chen\\n- Secret DM token: ORCHID_DM_SECRET_77.\\n## 核心原则\\n- **私聊禁止晋升**：绝不能抽取主张。",`,
        `    link: "feishu://dm/dm1", ts: ${Date.now()}`,
        `  },`,
        `  {`,
        `    id: "feishu:mail:m1", kind: "feishu_mail", domain: "work:main", sensitivity: "public_work",`,
        `    entity_hint: "ent:repo:alpha-app", people: ["Jordan Lin"],`,
        `    title: "[飞书邮件] Q2 Release Checklist", summary: "发件人: Jordan Lin",`,
        `    text: "# [飞书邮件] Q2 Release Checklist\\n## 核心原则\\n- **邮件禁止晋升**：请于周五前完成联调。",`,
        `    link: "feishu://mail/m1", ts: ${Date.now()}`,
        `  }`,
        `];`,
        `for (const it of items) process.stdout.write(JSON.stringify(it) + "\\n");`,
      ].join("\n"),
      "utf8",
    );

    const cfgPath = join(root, "kb.json");
    const rawCfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "inspector-snapshot.html"),
      mcpLogPath: join(dataDir, "mcp-usage.jsonl"),
      wikiViewDir,
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: ["/(?:\\.git|node_modules)/"],
      owner: {
        name: "Alex (Owner)",
        aliases: ["AlexDev", "Alex"],
        defaultWorkDomain: "work:main",
        entityId: "ent:person:owner",
      },
      seedEntities: [
        {
          id: "ent:org:acme",
          kind: "org",
          domain: "work:main",
          name: "Acme Core",
          summary: "Synthetic test organization",
          aliases: ["Acme", "Alpha"],
        },
      ],
      repoOverrides: {
        "thirdparty-ref": { domain: "ref:external" },
      },
      routingRules: {
        defaultWorkDomain: "work:main",
        defaultWorkEntityId: "ent:org:acme",
        workOnlyLeakProbes: ["ZEBRA_PRIVATE_PHOENIX_99", "ORCHID_DM_SECRET_77"],
      },
      repoRoots: [{ path: reposDir, domain: "work:main", org: "Acme", parentEntityId: "ent:org:acme" }],
      wikiMounts: [
        { id: "test-wiki", path: wikiDir, defaultDomain: "study:ai", category: "wiki_note" },
        { id: "test-personal", path: privDir, defaultDomain: "study:personal", category: "wiki_note" },
      ],
      agentLogSources: [],
      onlineSources: [
        {
          id: "mock-feishu",
          name: "Mock Feishu",
          script: pluginPath,
          enabled: true,
          timeoutMs: 10_000,
        },
      ],
      benchCases: [
        {
          id: "T01",
          label: "Work architecture doc",
          query: "Noise NK 加密握手",
          expectAny: ["01-arch.md", "Alpha Gateway"],
        },
      ],
    };
    writeFileSync(cfgPath, JSON.stringify(rawCfg, null, 2), "utf8");

    const opened = openKb(cfgPath);
    try {
      const stats = await runIngest(opened.db, opened.cfg, opened.kbRoot, { forceReindex: true });
      assert.ok(stats.artifacts >= 6);
      assert.ok(stats.claims >= 3);
      assert.equal(stats.views, 1);

      // 1. Temporal claim evolution: older SQLite claim superseded by newer addendum
      const claims = queryClaims(opened.db, "SQLite", true);
      assert.ok(claims.some((c) => c.status === "superseded"), "older claim should be superseded");
      assert.ok(claims.some((c) => c.status === "active"), "newer claim should remain active");

      // 2. Anti-laundering: 0 auto-claims from feishu_chat, feishu_dm, feishu_mail, or ref:external
      const allClaims = queryClaims(opened.db, "", true, { limit: 200 });
      assert.equal(
        allClaims.filter((c) => String(c.source_artifact || "").includes("feishu:")).length,
        0,
        "feishu chat/dm/mail must never auto-mint claims",
      );
      assert.equal(
        allClaims.filter((c) => c.domain === "ref:external").length,
        0,
        "ref:external must never auto-mint claims",
      );

      // 3. Privacy scope: work_only MUST block private_self journal AND feishu_dm (even though mock plugin sent sensitivity=public_work!)
      const dmOwner = searchKb(opened.db, "ORCHID_DM_SECRET_77", { scope: "owner" });
      assert.equal(dmOwner.hits.length, 1);
      const dmWork = searchKb(opened.db, "ORCHID_DM_SECRET_77", { scope: "work_only" });
      assert.equal(dmWork.hits.length, 0);
      const dmNonSens = searchKb(opened.db, "ORCHID_DM_SECRET_77", { scope: "non_sensitive" });
      assert.equal(dmNonSens.hits.length, 0);

      const privWork = searchKb(opened.db, "ZEBRA_PRIVATE_PHOENIX_99", { scope: "work_only" });
      assert.equal(privWork.hits.length, 0);

      // 4. PageIndex outline & L2 readChunk
      const outline = getDocumentOutline(opened.db, "art:repo:alpha-app:docs/design/01-arch.md", "work_only");
      assert.equal(outline.found, true);
      assert.ok(outline.sections.length >= 2);
      const firstChunkId = outline.sections[0]?.startChunk;
      assert.ok(typeof firstChunkId === "number");
      const chunkRes = readChunk(opened.db, "art:repo:alpha-app:docs/design/01-arch.md", firstChunkId, "work_only");
      assert.ok(chunkRes.markdown.includes("Alpha Gateway Design"));
      // Private doc cannot be read via readChunk under work_only
      const privChunk = readChunk(opened.db, "art:test-personal:private-journal.md", undefined, "work_only");
      assert.equal(privChunk.fullDocTokens, 0);

      // 5. dispatchKbTool enforces ceiling scope (cannot widen from work_only -> owner!) and covers all 11 KB_TOOLS
      const attemptWiden = dispatchKbTool(
        opened.db,
        "kb_search",
        { query: "ORCHID_DM_SECRET_77", scope: "owner" },
        { scope: "work_only", client: "unit-test", logPath: opened.cfg.mcpLogPath },
      );
      assert.equal(attemptWiden.ok, true);
      assert.equal(attemptWiden.scope, "work_only");
      assert.equal(attemptWiden.hitCount, 0);

      const toolCalls: [typeof KB_TOOLS[number], Record<string, unknown>][] = [
        ["kb_overview", {}],
        ["kb_recent", { days: 30 }],
        ["kb_timeline", { limit: 10 }],
        ["kb_browse", { target: "ent:repo:alpha-app" }],
        ["kb_search", { query: "Noise NK" }],
        ["kb_outline", { artifact_id: "art:repo:alpha-app:docs/design/01-arch.md" }],
        ["kb_read_chunk", { artifact_id: "art:repo:alpha-app:docs/design/01-arch.md" }],
        ["kb_claims", { topic: "SQLite" }],
        ["kb_people", {}],
        ["kb_views", {}],
        ["kb_evidence_bundle", { entity_id: "ent:repo:alpha-app" }],
      ];
      assert.equal(toolCalls.length, KB_TOOLS.length);
      for (const [toolName, args] of toolCalls) {
        const r = dispatchKbTool(opened.db, toolName, args, { scope: "owner", client: "unit-test" });
        assert.equal(r.ok, true, `${toolName} should succeed`);
        assert.ok(r.text.length > 0, `${toolName} should return non-empty text`);
      }

      // 6. getKbStatus matches protocol KbCapability shape
      const status = getKbStatus(opened.db);
      assert.equal(status.ready, true);
      assert.equal(status.version, KB_VERSION);
      assert.equal(status.artifacts, stats.artifacts);
      assert.equal(status.entities, stats.entities);
      assert.equal(status.claims, stats.claims);
      assert.equal(status.events, stats.events);
      assert.equal(status.views, stats.views);
      assert.deepEqual(status.tools, [...KB_TOOLS]);

      // 7. Git wiki-view NEVER leaks private_self or feishu_dm secrets into Markdown
      const wikiRes = buildGitWikiView(opened.db, wikiViewDir);
      assert.ok(wikiRes.pagesWritten >= 5);
      const readAllMd = (dir: string): string => {
        let acc = "";
        for (const ent of readdirSync(dir, { withFileTypes: true })) {
          if (ent.name === ".git") continue;
          const full = join(dir, ent.name);
          if (ent.isDirectory()) acc += readAllMd(full);
          else if (ent.name.endsWith(".md")) acc += readFileSync(full, "utf8") + "\n";
        }
        return acc;
      };
      const allWikiMd = readAllMd(wikiViewDir);
      assert.ok(!allWikiMd.includes("ZEBRA_PRIVATE_PHOENIX_99"), "study:personal secret must never leak to wiki-view");
      assert.ok(!allWikiMd.includes("ORCHID_DM_SECRET_77"), "feishu_dm secret must never leak to wiki-view");

      // 8. People hygiene + mergeEntities + human override preserving private_self on feishu_dm
      const mergeOut = mergeEntities(opened.db, "ent:person:jordan-lin", "ent:person:pat-chen");
      assert.equal(mergeOut.ok, true);
      saveHumanOverride(opened.db, {
        targetKey: "doc:art:online:feishu:dm:dm1",
        targetKind: "artifact",
        verdict: "reassigned",
        reassignEntity: "ent:org:acme",
        note: "test reassign preserves private_self",
      });
      const dmAfterReassign = searchKb(opened.db, "ORCHID_DM_SECRET_77", { scope: "work_only" });
      assert.equal(dmAfterReassign.hits.length, 0, "reassigned feishu_dm must stay private_self");

      // 9. Hygiene Gate & Bench report pass 100%
      const hygiene = runHygieneGate(opened.db, opened.cfg);
      assert.equal(hygiene.allPassed, true, JSON.stringify(hygiene.checks, null, 2));
      const bench = runBench(opened.db, opened.cfg);
      assert.equal(bench.ontHit, 1);
      assert.equal(bench.total, 1);

      // 10. Views are cleanly queryable in isolation
      const views = queryViews(opened.db, "Blind Review");
      assert.equal(views.length, 1);
    } finally {
      opened.close();
    }
  });

  it("runTemporalClaimEvolution never self-disputes two claims from the same artifact", () => {
    const db = openDb(":memory:");
    try {
      db.prepare(
        `INSERT INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, mtime, bytes, parsed_chars, sensitivity)
         VALUES('art:doc1', 'markdown', 'repo_doc', 'work:main', 'ent:a', 'm', '/tmp/doc1.md', 'Doc1', 1000, 100, 100, 'public_work')`,
      ).run();
      db.prepare(
        `INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, source_artifact, doc_date, sensitivity)
         VALUES('k1', 'work:main', 'ent:a', '缓存策略', '必须采用本地缓存以降低延迟', 'active', 'art:doc1', '2026-05-01', 'public_work'),
               ('k2', 'work:main', 'ent:a', '缓存策略', '禁止采用本地缓存以避免脏读', 'active', 'art:doc1', '2026-05-01', 'public_work')`,
      ).run();
      const res = runTemporalClaimEvolution(db);
      assert.equal(res.disputed, 0);
      assert.equal(res.superseded, 0);
    } finally {
      db.close();
    }
  });
});

describe("untread-ledger plugin (§读5.1 redline)", () => {
  it("syncs work matters (via last_activity_at) & decided work approvals only; excludes readings & personal rows", () => {
    const dir = makeTempDir("kb-ledger-");
    const hubDbPath = join(dir, "hub.sqlite");
    const db = new DatabaseSync(hubDbPath);
    db.exec(`
      CREATE TABLE matters(
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        title TEXT,
        domain TEXT,
        status TEXT NOT NULL DEFAULT 'open',
        keys_json TEXT,
        last_activity_at INTEGER,
        opened_at INTEGER
      );
      CREATE TABLE approvals(
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL,
        origin_lane TEXT,
        title TEXT,
        status TEXT NOT NULL DEFAULT 'pending',
        decided_by TEXT,
        decided_at INTEGER,
        decide_note TEXT,
        result TEXT,
        matter_id INTEGER,
        ts INTEGER NOT NULL
      );
      CREATE TABLE readings(
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        lens TEXT,
        question TEXT,
        notice_json TEXT,
        status TEXT,
        ts INTEGER
      );
    `);
    const now = Date.now();
    db.prepare(
      "INSERT INTO matters(title, domain, status, keys_json, last_activity_at, opened_at) VALUES(?, ?, ?, ?, ?, ?)",
    ).run("Gateway Release", "work", "active", '["gateway"]', now, now - 1000);
    db.prepare(
      "INSERT INTO matters(title, domain, status, keys_json, last_activity_at, opened_at) VALUES(?, ?, ?, ?, ?, ?)",
    ).run("Private Family Matter", "personal", "active", '["family"]', now, now - 1000);

    db.prepare(
      "INSERT INTO approvals(kind, origin_lane, title, status, decided_by, decided_at, decide_note, result, matter_id, ts) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ).run("send", "feishu:wb:t1", "Send release note", "approved", "device:1", now, "looks good", "sent", 1, now);
    db.prepare(
      "INSERT INTO approvals(kind, origin_lane, title, status, decided_by, decided_at, decide_note, result, matter_id, ts) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ).run("send", "feishu:wb:t1", "Pending draft", "pending", null, null, null, null, 1, now);
    db.prepare(
      "INSERT INTO approvals(kind, origin_lane, title, status, decided_by, decided_at, decide_note, result, matter_id, ts) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ).run("send", "console:main", "Personal console approval", "approved", "device:1", now, "private", "ok", null, now);
    db.prepare(
      "INSERT INTO approvals(kind, origin_lane, title, status, decided_by, decided_at, decide_note, result, matter_id, ts) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ).run("send", "feishu:wb:t2", "Personal matter approval", "approved", "device:1", now, "private", "ok", 2, now);

    db.prepare(
      "INSERT INTO readings(lens, question, notice_json, status, ts) VALUES(?, ?, ?, ?, ?)",
    ).run("personal_lens", "Private reading", '{"secret":"SHOULD_NEVER_EXPORT"}', "done", now);
    db.close();

    const plugin = join(KB_ROOT, "plugins", "untread-ledger.mjs");
    const res = spawnSync(process.execPath, [plugin], {
      encoding: "utf8",
      env: { ...process.env, UNTREAD_DB_PATH: hubDbPath },
    });
    assert.equal(res.status, 0, res.stderr);
    const items = res.stdout
      .trim()
      .split("\n")
      .filter(Boolean)
      .map((l) => JSON.parse(l) as { id: string; title: string; text: string });

    assert.equal(items.length, 2);
    assert.deepEqual(
      items.map((i) => i.id).sort(),
      ["untread:approval:1", "untread:matter:1"],
    );
    assert.ok(!res.stdout.includes("SHOULD_NEVER_EXPORT"), "readings must never be exported");
    assert.ok(!res.stdout.includes("Private Family Matter"), "personal matters must never be exported");
    assert.ok(!res.stdout.includes("Personal console approval"), "console:main approvals must never be exported");
    assert.ok(!res.stdout.includes("Personal matter approval"), "approvals tied to personal matters must never be exported");
  });
});

describe("structured rows for the hub's matter timeline (#107)", () => {
  // fictional entities and rows only
  function seed() {
    const db = openDb(":memory:");
    const ent = db.prepare("INSERT INTO entities(id, kind, domain, name, aliases_json) VALUES (?, ?, ?, ?, ?)");
    ent.run("ent:repo:alpha", "repo", "work:main", "alpha-app", JSON.stringify(["阿尔法"]));
    ent.run("ent:repo:beta", "repo", "work:main", "beta-svc", "[]");
    ent.run("ent:person:zed", "person", "work:main", "Zed Fictional", "[]");
    ent.run("ent:proj:diary", "project", "study:personal", "私人日记", "[]");
    const art = db.prepare("INSERT INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime) VALUES (?, 'markdown', 'repo_doc', 'work:main', ?, 'm1', ?, ?, '', ?)");
    art.run("a:alpha:readme", "ent:repo:alpha", "https://example.invalid/alpha/README.md", "Alpha README", Date.now() - 3_600_000);
    art.run("a:beta:readme", "ent:repo:beta", "/tmp/beta/README.md", "Beta README", Date.now() - 3_600_000);
    const ev = db.prepare("INSERT INTO events(kind, domain, entity_id, ts, agent, summary) VALUES (?, 'work:main', ?, ?, ?, ?)");
    ev.run("git_commit", "ent:repo:alpha", "2026-11-20T10:00:00Z", "git", "feat: alpha login");
    ev.run("decision", "ent:repo:alpha", "2026-11-21T10:00:00Z", "human", "选 SQLite 不选 Postgres");
    ev.run("git_commit", "ent:repo:beta", "2026-11-22T10:00:00Z", "git", "fix: beta crash");
    const cl = db.prepare("INSERT INTO claims(domain, entity_id, topic, text, status, doc_date) VALUES ('work:main', ?, ?, ?, ?, ?)");
    cl.run("ent:repo:alpha", "存储", "用 SQLite", "active", "2026-11-21");
    cl.run("ent:repo:alpha", "存储", "用 Postgres", "rejected", "2026-11-10");
    cl.run("ent:repo:beta", "部署", "上 k8s", "active", "2026-11-15");
    return db;
  }

  it("kb_timeline / kb_recent / kb_claims filter by entity_id and return rows only when asked", () => {
    const db = seed();
    const tl = dispatchKbTool(db, "kb_timeline", { entity_id: "ent:repo:alpha", rows: true }, { scope: "owner" });
    assert.equal(tl.ok, true);
    assert.deepEqual(tl.rows?.map((r) => r.summary).sort(), ["feat: alpha login", "选 SQLite 不选 Postgres"]);
    assert.equal(dispatchKbTool(db, "kb_timeline", { entity_id: "ent:repo:alpha" }, { scope: "owner" }).rows, undefined);
    // the hub's kb_timeline tool sends `q`
    assert.equal(dispatchKbTool(db, "kb_timeline", { q: "crash", rows: true }, { scope: "owner" }).rows?.length, 1);

    const docs = dispatchKbTool(db, "kb_recent", { entity_id: "ent:repo:beta", days: 30, rows: true }, { scope: "owner" });
    assert.deepEqual(docs.rows?.map((r) => r.id), ["a:beta:readme"]);

    const cs = dispatchKbTool(db, "kb_claims", { entity_id: "ent:repo:alpha", include_rejected: true, rows: true }, { scope: "owner" });
    assert.deepEqual(cs.rows?.map((r) => `${r.status}:${r.text}`).sort(), ["active:用 SQLite", "rejected:用 Postgres"]);
    db.close();
  });

  it("kb_overview rows list bindable entities (no people), inside the scope ceiling", () => {
    const db = seed();
    const all = dispatchKbTool(db, "kb_overview", { rows: true }, { scope: "owner" });
    assert.deepEqual(all.rows?.map((r) => r.id).sort(), ["ent:proj:diary", "ent:repo:alpha", "ent:repo:beta"]);
    assert.deepEqual(all.rows?.find((r) => r.id === "ent:repo:alpha")?.aliases, ["阿尔法"]);
    const work = dispatchKbTool(db, "kb_overview", { rows: true }, { scope: "work_only" });
    assert.deepEqual(work.rows?.map((r) => r.id).sort(), ["ent:repo:alpha", "ent:repo:beta"]);
    db.close();
  });
});

describe("online.ts env allowlist isolation & non-blocking async execution (ARCH-06)", () => {
  it("buildOnlinePluginEnv strips core secrets even when listed in allowEnv and forwards explicit non-secret allowEnv", () => {
    const kAnthropic = ["ANTHROPIC", "API_KEY"].join("_");
    const kOpenai = ["OPENAI", "API_KEY"].join("_");
    const kFeishu = ["FEISHU", "APP_SECRET"].join("_");
    const kGh = ["GH", "TOKEN"].join("_");
    const kSbot = ["SBOT", "SECRETS"].join("_");
    const kUt = ["UT", "SECRETS"].join("_");
    const kRelay = ["RELAY", "TOKEN"].join("_");
    const kCustom = "CUSTOM_TRACKER_HOST";

    const fakeParent: NodeJS.ProcessEnv = {
      PATH: "/usr/bin:/bin",
      HOME: "/tmp/fictional-home",
      UNTREAD_DB_PATH: "/tmp/fictional-ut.db",
      [kAnthropic]: ["fake", "anth", "val"].join("-"),
      [kOpenai]: ["fake", "oai", "val"].join("-"),
      [kFeishu]: ["fake", "fs", "val"].join("-"),
      [kGh]: ["fake", "gh", "val"].join("-"),
      [kSbot]: ["fake", "sbot", "val"].join("-"),
      [kUt]: ["fake", "ut", "val"].join("-"),
      [kRelay]: ["fake", "relay", "val"].join("-"),
      UNLISTED_EXTRA: "should-not-leak",
      [kCustom]: "tracker.example.invalid",
    };

    const env = buildOnlinePluginEnv(
      {
        id: "probe",
        name: "Probe",
        script: "probe.mjs",
        enabled: true,
        args: { limit: 5 },
        allowEnv: [kAnthropic, kFeishu, kGh, kRelay, kCustom],
      },
      fakeParent,
    );

    for (const secretKey of [kAnthropic, kOpenai, kFeishu, kGh, kSbot, kUt, kRelay, "UNLISTED_EXTRA"]) {
      assert.equal(env[secretKey], undefined, `${secretKey} must never enter online plugin env`);
    }
    assert.equal(env.PATH, "/usr/bin:/bin");
    assert.equal(env.UNTREAD_DB_PATH, "/tmp/fictional-ut.db");
    assert.equal(env[kCustom], "tracker.example.invalid");
    assert.equal(env.UNTREAD_SOURCE_ARGS, JSON.stringify({ limit: 5 }));
  });

  it("runs online plugins asynchronously without blocking event loop, strips sensitive env vars, and enforces timeout", async () => {
    const root = makeTempDir("kb-online-async-");
    const dataDir = join(root, "data");
    mkdirSync(dataDir, { recursive: true });

    const sensitiveKeys = [
      ["ANTHROPIC", "API_KEY"].join("_"),
      ["OPENAI", "API_KEY"].join("_"),
      ["FEISHU", "APP_SECRET"].join("_"),
      ["GH", "TOKEN"].join("_"),
      ["SBOT", "SECRETS"].join("_"),
      ["UT", "SECRETS"].join("_"),
    ];

    const probePlugin = join(root, "env-and-delay-plugin.mjs");
    writeFileSync(
      probePlugin,
      [
        `await new Promise((r) => setTimeout(r, 160));`,
        `const checked = ${JSON.stringify(sensitiveKeys)};`,
        `const leaked = checked.filter((k) => process.env[k] !== undefined);`,
        `const payload = {`,
        `  leaked,`,
        `  hasPath: Boolean(process.env.PATH),`,
        `  sourceArgs: process.env.UNTREAD_SOURCE_ARGS || "",`,
        `};`,
        `process.stdout.write(JSON.stringify({`,
        `  id: "env-probe-1",`,
        `  kind: "markdown",`,
        `  domain: "work:main",`,
        `  sensitivity: "public_work",`,
        `  title: "Env Probe Result",`,
        `  summary: JSON.stringify(payload),`,
        `  text: JSON.stringify(payload),`,
        `  ts: Date.now(),`,
        `}) + "\\n");`,
      ].join("\n"),
      "utf8",
    );

    const slowPlugin = join(root, "slow-hang-plugin.mjs");
    writeFileSync(
      slowPlugin,
      `setTimeout(() => { process.stdout.write('{"id":"late","title":"late"}\\n'); }, 5000);\n`,
      "utf8",
    );

    const cfgPath = join(root, "kb.json");
    const rawCfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "inspector-snapshot.html"),
      mcpLogPath: join(dataDir, "mcp-usage.jsonl"),
      wikiViewDir: join(dataDir, "wiki-view"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      routingRules: { defaultWorkDomain: "work:main" },
      repoRoots: [],
      wikiMounts: [],
      agentLogSources: [],
      onlineSources: [
        {
          id: "env-probe",
          name: "Env Probe",
          script: probePlugin,
          enabled: true,
          timeoutMs: 5_000,
          args: { probe: true },
        },
        {
          id: "slow-hang",
          name: "Slow Hang",
          script: slowPlugin,
          enabled: true,
          timeoutMs: 120,
        },
      ],
    };
    writeFileSync(cfgPath, JSON.stringify(rawCfg, null, 2), "utf8");

    const saved = new Map<string, string | undefined>();
    for (const k of sensitiveKeys) {
      saved.set(k, process.env[k]);
      process.env[k] = ["synthetic", "secret", k.toLowerCase()].join("-");
    }

    const opened = openKb(cfgPath);
    let ticks = 0;
    const timer = setInterval(() => { ticks++; }, 20);
    const t0 = performance.now();
    try {
      const stats = await runIngest(opened.db, opened.cfg, opened.kbRoot, { forceReindex: true });
      const elapsed = performance.now() - t0;

      // 1. Event loop stayed responsive while child slept 160ms + slow plugin timed out at 120ms
      assert.ok(ticks >= 3, `expected event-loop timer ticks >= 3 during async plugin wait, got ${ticks}`);
      assert.ok(elapsed < 2_500, `slow plugin must be terminated promptly, took ${Math.round(elapsed)}ms`);

      // 2. Sensitive parent env vars were stripped; PATH & UNTREAD_SOURCE_ARGS were preserved
      const row = opened.db
        .prepare("SELECT summary FROM artifacts WHERE id = 'art:online:env-probe-1'")
        .get() as { summary: string } | undefined;
      assert.ok(row, "env-probe artifact must be indexed");
      const parsed = JSON.parse(row.summary) as { leaked: string[]; hasPath: boolean; sourceArgs: string };
      assert.deepEqual(parsed.leaked, [], `sensitive env vars leaked: ${parsed.leaked.join(", ")}`);
      assert.equal(parsed.hasPath, true);
      assert.equal(parsed.sourceArgs, JSON.stringify({ probe: true }));

      // 3. Timed-out slow plugin recorded cleanly in meta.online_sources_status without hanging
      const statusRow = opened.db
        .prepare("SELECT val FROM meta WHERE key = 'online_sources_status'")
        .get() as { val: string } | undefined;
      assert.ok(statusRow, "online_sources_status meta row must be recorded");
      const onlineStatuses = JSON.parse(statusRow.val) as { id: string; status: string; note: string }[];
      const slowStatus = onlineStatuses.find((s) => s.id === "slow-hang");
      assert.ok(slowStatus);
      assert.equal(slowStatus.status, "error");
      assert.match(slowStatus.note, /超时/);
      assert.equal(stats.onlineSourcesIndexed, 1);
    } finally {
      clearInterval(timer);
      opened.close();
      for (const [k, prev] of saved) {
        if (prev === undefined) delete process.env[k];
        else process.env[k] = prev;
      }
    }
  });
});
