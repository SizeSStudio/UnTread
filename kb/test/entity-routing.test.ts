// KB refactor Wave 1: nested repo discovery + canonical remotes, project-hub folding (dirBindings / date-prefix
// stripping / entityKind), session rule priority, and online re-routing off the catch-all work entity.
// All names, codes and paths are synthetic.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { openKb, runIngest } from "../src/index.ts";
import { type AliasMatcher, compileRouting, makeAliasResolver, makeSessionRouter } from "../src/ingest/routing.ts";
import { stripDatePrefix } from "../src/ingest/sources/mounts.ts";
import { refineOnlineRoute } from "../src/ingest/sources/online.ts";
import { canonicalizeRemote } from "../src/ingest/sources/repos.ts";
import type { KbConfig } from "../src/types.ts";

const tempRoots: string[] = [];
function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempRoots.push(dir);
  return dir;
}
after(() => {
  for (const dir of tempRoots) rmSync(dir, { recursive: true, force: true });
});

function routingCfg(sessionRules: NonNullable<KbConfig["routingRules"]>["sessionRules"]): KbConfig {
  return {
    excludePatterns: [],
    routingRules: { defaultWorkDomain: "work:main", defaultWorkEntityId: "ent:org:acme", sessionRules },
  } as unknown as KbConfig;
}

// Remote URL with embedded credentials, assembled at runtime so leak-guard doesn't read it as an email.
function credUrl(path: string): string {
  return `https://bot:s3cr3t-token${"@"}github.com/${path}`;
}

function matcher(id: string, domain: string, alias: string): AliasMatcher {
  const asciiRe = /^[a-z0-9_-]+$/i.test(alias) ? new RegExp(`(?:^|[^a-z0-9])${alias}(?:$|[^a-z0-9])`, "i") : null;
  return { id, domain, alias, asciiRe };
}

function gitRepo(dir: string, remote?: string): void {
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "README.md"), `# ${dir.split("/").pop()}\nSynthetic repo for tests.\n`, "utf8");
  execFileSync("git", ["-C", dir, "init", "-q"]);
  execFileSync("git", ["-C", dir, "config", "user.name", "AlexDev"]);
  execFileSync("git", ["-C", dir, "config", "user.email", "ut@localhost"]);
  execFileSync("git", ["-C", dir, "add", "-A"]);
  execFileSync("git", ["-C", dir, "commit", "-q", "-m", "init"]);
  if (remote) execFileSync("git", ["-C", dir, "remote", "add", "origin", remote]);
}

function doc(path: string, body: string): void {
  mkdirSync(join(path, ".."), { recursive: true });
  writeFileSync(path, body, "utf8");
}

describe("canonicalizeRemote & stripDatePrefix", () => {
  it("normalizes ssh/https/scp remotes to host/owner/repo and drops credentials, ports and .git", () => {
    const want = "github.com/acme/widget";
    assert.equal(canonicalizeRemote("git@github.com:Acme/Widget.git"), want);
    assert.equal(canonicalizeRemote("https://github.com/Acme/Widget.git"), want);
    assert.equal(canonicalizeRemote("https://github.com/Acme/Widget/"), want);
    assert.equal(canonicalizeRemote("ssh://git@github.com:22/Acme/Widget.git"), want);
    assert.equal(canonicalizeRemote(credUrl("Acme/Widget.git")), want);
    assert.equal(canonicalizeRemote("https://gitlab.example.test/group/sub/proj.git"), "gitlab.example.test/group/sub/proj");
    assert.equal(canonicalizeRemote(""), "");
    assert.equal(canonicalizeRemote("/srv/git/widget.git"), "");
    assert.equal(canonicalizeRemote("file:///srv/git/widget.git"), "");
    assert.equal(canonicalizeRemote("C:\\repos\\widget"), "");
    assert.ok(!canonicalizeRemote(credUrl("a/b")).includes("s3cr3t"));
  });

  it("strips only a leading YYYY-MM-DD- prefix", () => {
    assert.equal(stripDatePrefix("2026-11-05-harbor-review"), "harbor-review");
    assert.equal(stripDatePrefix("harbor-2026-11-05"), "harbor-2026-11-05");
    assert.equal(stripDatePrefix("2026-11-05-"), "2026-11-05-");
    assert.equal(stripDatePrefix("plain"), "plain");
  });
});

describe("session router priority", () => {
  const repos = new Map([["widget-svc", { entityId: "ent:repo:widget-svc", domain: "work:main" }]]);
  const parentRule = { pattern: "acmecorp", domain: "work:main", entityId: "ent:org:acme", matchWorkspace: true };

  it("a fallback parent-dir rule no longer swallows a specific repo beneath it", () => {
    const r = compileRouting(routingCfg([{ ...parentRule, priority: "fallback" }]));
    const route = makeSessionRouter(r, repos, makeAliasResolver(r, []));
    assert.equal(route("/home/u/acmecorp/widget-svc/src", "fix bug").entityId, "ent:repo:widget-svc");
    assert.equal(route("/home/u/acmecorp/misc-notes", "notes").entityId, "ent:org:acme");
    assert.equal(route("/home/u/elsewhere", "random chat").domain, "study:personal");
  });

  it("rules without priority keep the old high-priority behaviour", () => {
    const r = compileRouting(routingCfg([parentRule]));
    const route = makeSessionRouter(r, repos, makeAliasResolver(r, []));
    assert.equal(route("/home/u/acmecorp/widget-svc/src", "fix bug").entityId, "ent:org:acme");
  });

  it("title rules marked fallback run after repo names found in the title", () => {
    const titleRule = { pattern: "acme", domain: "work:main", entityId: "ent:org:acme" };
    const high = compileRouting(routingCfg([titleRule]));
    const fb = compileRouting(routingCfg([{ ...titleRule, priority: "fallback" }]));
    const title = "acme widget-svc release";
    assert.equal(makeSessionRouter(high, repos, makeAliasResolver(high, []))("", title).entityId, "ent:org:acme");
    assert.equal(makeSessionRouter(fb, repos, makeAliasResolver(fb, []))("", title).entityId, "ent:repo:widget-svc");
    assert.equal(makeSessionRouter(fb, repos, makeAliasResolver(fb, []))("", "acme offsite").entityId, "ent:org:acme");
  });
});

describe("strong-key and alias refinement for online items", () => {
  const r = compileRouting(routingCfg([]));
  const aliases = makeAliasResolver(r, [
    matcher("ent:proj:harbor", "work:main", "harbor terminal"),
    matcher("ent:proj:harbor", "work:main", "prj12345"),
    matcher("ent:proj:quay", "work:main", "bo2600001"),
    matcher("ent:proj:quay", "work:main", "quay"),
    matcher("ent:topic:diary", "study:personal", "diary"),
  ]);

  it("resolveByStrongKey finds a carried PRJ/BO code and ignores unknown or embedded codes", () => {
    assert.equal(aliases.resolveByStrongKey("周报 PRJ12345 进展")?.entityId, "ent:proj:harbor");
    assert.equal(aliases.resolveByStrongKey("re: BO2600001")?.entityId, "ent:proj:quay");
    assert.equal(aliases.resolveByStrongKey("PRJ99999 unknown"), null);
    assert.equal(aliases.resolveByStrongKey("xPRJ12345"), null);
  });

  it("code beats a name alias for a different entity", () => {
    const hit = refineOnlineRoute(aliases, "ent:org:acme", "work:main", "ent:org:acme", "Harbor Terminal sync — BO2600001");
    assert.equal(hit?.entityId, "ent:proj:quay");
    assert.equal(hit?.via, "strong_key");
  });

  it("refines only catch-all/unrouted work items, never specific hints, non-work items or into non-work entities", () => {
    assert.equal(refineOnlineRoute(aliases, "ent:org:acme", "work:main", null, "quay daily")?.entityId, "ent:proj:quay");
    assert.equal(refineOnlineRoute(aliases, "ent:org:acme", "work:main", null, "quay daily")?.via, "alias");
    assert.equal(refineOnlineRoute(aliases, "ent:org:acme", "work:main", "ent:repo:x", "PRJ12345"), null);
    assert.equal(refineOnlineRoute(aliases, "ent:org:acme", "study:personal", null, "PRJ12345"), null);
    assert.equal(refineOnlineRoute(aliases, "ent:org:acme", "work:main", "ent:org:acme", "my diary"), null);
    assert.equal(refineOnlineRoute(aliases, "ent:org:acme", "work:main", "ent:org:acme", "nothing here"), null);
  });
});

describe("Wave 1 end-to-end ingest", () => {
  it("finds nested repos, folds project-hub folders, and re-routes online items off the catch-all entity", async () => {
    const root = makeTempDir("kb-wave1-");
    const reposDir = join(root, "repos");
    const shallowDir = join(root, "shallow");
    const projectsDir = join(root, "projects");
    const capsDir = join(root, "capabilities");
    const dataDir = join(root, "data");
    mkdirSync(dataDir, { recursive: true });

    gitRepo(join(reposDir, "toplevel-app"));
    gitRepo(join(reposDir, "memory")); // clashes with the nested one below
    gitRepo(join(reposDir, "groupa", "nested-one"), credUrl("Acme/Nested-One.git"));
    gitRepo(join(reposDir, "groupa", "memory"));
    gitRepo(join(reposDir, "groupb", "deep", "too-deep")); // depth 3 > maxDepth 2
    mkdirSync(join(reposDir, "groupc"), { recursive: true });
    writeFileSync(join(reposDir, "groupc", "README.md"), "# groupc has docs, so it is a repo-like folder\n", "utf8");
    gitRepo(join(reposDir, "groupc", "hidden-under-docs"));
    gitRepo(join(shallowDir, "grp", "not-scanned")); // default maxDepth 1

    doc(join(projectsDir, "2026-01-05-harbor-rollout", "plan.md"), "# Harbor rollout plan\nSynthetic.\n");
    doc(join(projectsDir, "2026-02-01-harbor", "notes.md"), "# Harbor notes\nSynthetic.\n");
    doc(join(projectsDir, "2026-03-01-launch-event", "agenda.md"), "# Launch event agenda\nSynthetic.\n");
    doc(join(projectsDir, "2026-04-01-launch-event", "recap.md"), "# Launch event recap\nSynthetic.\n");
    doc(join(projectsDir, "plain-proj", "readme.md"), "# Plain project\nSynthetic.\n");
    doc(join(capsDir, "methods-x", "guide.md"), "# Methods X guide\nSynthetic.\n");
    doc(join(capsDir, "product-y", "spec.md"), "# Product Y spec\nSynthetic.\n");

    // Claude Code names its per-cwd log dirs with "/" turned into "-"; a session in groupa/memory must reach that repo.
    const claudeLogs = join(root, "claude-logs");
    const sessLine = (type: string, text: string) =>
      JSON.stringify({ type, message: { role: type, content: type === "user" ? text : [{ type: "text", text }] } });
    doc(
      join(claudeLogs, "-home-u-repos-groupa-memory", "s1.jsonl"),
      `${[sessLine("user", "tidy up the retrieval cache eviction"), sessLine("assistant", "x".repeat(1200))].join("\n")}\n`,
    );

    const pluginPath = join(root, "mock-online.mjs");
    const now = Date.now();
    const items = [
      { id: "m:code", kind: "feishu_mail", domain: "work:main", entity_hint: "ent:org:acme", title: "周报 PRJ12345 进展", summary: "synthetic", ts: now },
      { id: "m:alias", kind: "feishu_chat", domain: "work:main", title: "launch-event 筹备群", summary: "synthetic", ts: now },
      { id: "m:specific", kind: "feishu_doc", domain: "work:main", entity_hint: "ent:repo:toplevel-app", title: "PRJ12345 toplevel notes", ts: now },
      { id: "m:personal", kind: "markdown", domain: "study:personal", title: "PRJ12345 private jotting", ts: now },
      { id: "m:none", kind: "feishu_doc", domain: "work:main", entity_hint: "ent:org:acme", title: "公司通知", ts: now },
    ];
    writeFileSync(
      pluginPath,
      `for (const it of ${JSON.stringify(items)}) process.stdout.write(JSON.stringify(it) + "\\n");\n`,
      "utf8",
    );

    const cfgPath = join(root, "kb.json");
    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snapshot.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: ["/(?:\\.git|node_modules)/"],
      owner: { name: "Alex (Owner)", aliases: ["AlexDev"], defaultWorkDomain: "work:main", entityId: "ent:person:owner" },
      seedEntities: [
        { id: "ent:org:acme", kind: "org", domain: "work:main", name: "Acme Core", summary: "Synthetic org", aliases: ["Acme"] },
        {
          id: "ent:proj:harbor",
          kind: "project",
          domain: "work:main",
          name: "Harbor Terminal",
          summary: "Synthetic project",
          aliases: ["harbor", "PRJ12345"],
        },
      ],
      routingRules: { defaultWorkDomain: "work:main", defaultWorkEntityId: "ent:org:acme" },
      repoRoots: [
        { path: reposDir, domain: "work:main", org: "Acme", parentEntityId: "ent:org:acme", maxDepth: 2 },
        { path: shallowDir, domain: "work:main", org: "Acme" },
      ],
      projectHubMounts: [
        {
          id: "projects",
          path: projectsDir,
          domain: "work:main",
          org: "Acme",
          category: "office_doc",
          parentEntityId: "ent:org:acme",
          dirBindings: { "2026-01-05-harbor-rollout": "ent:proj:harbor" },
        },
        {
          id: "caps",
          path: capsDir,
          domain: "work:main",
          org: "Acme",
          category: "office_doc",
          parentEntityId: "ent:org:acme",
          entityKind: "topic",
          dirBindings: { "product-y": "ent:topic:product-y" },
        },
      ],
      wikiMounts: [],
      agentLogSources: [{ kind: "claude", path: claudeLogs }],
      onlineSources: [{ id: "mock-online", name: "Mock Online", script: pluginPath, enabled: true, timeoutMs: 10_000 }],
    };
    writeFileSync(cfgPath, JSON.stringify(cfg, null, 2), "utf8");

    const opened = openKb(cfgPath);
    try {
      const { db } = opened;
      // A stale auto entity from an "earlier run" must not capture a folder just because its name matches.
      db.prepare(
        `INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at)
         VALUES('ent:proj:stale-plain', 'project', 'work:main', 'plain-proj', '', '["plain-proj"]', '{}', 'auto', '2020-01-01T00:00:00.000Z')`,
      ).run();

      await runIngest(db, opened.cfg, opened.kbRoot, { forceReindex: true });

      const ent = (id: string) =>
        db.prepare("SELECT id, kind, name, meta_json FROM entities WHERE id = ?").get(id) as
          | { id: string; kind: string; name: string; meta_json: string }
          | undefined;
      const artEntity = (likeUri: string) =>
        (db.prepare("SELECT entity_id FROM artifacts WHERE uri LIKE ?").get(`%${likeUri}`) as { entity_id: string } | undefined)
          ?.entity_id;
      const edge = (src: string, dst: string, rel: string) =>
        Boolean(db.prepare("SELECT 1 FROM graph_edges WHERE src = ? AND dst = ? AND rel = ?").get(src, dst, rel));

      // --- repos: maxDepth recursion, clash-safe ids, canonical remote without credentials
      assert.ok(ent("ent:repo:toplevel-app"));
      assert.ok(ent("ent:repo:memory"), "top-level repo keeps its bare-name id");
      assert.ok(ent("ent:repo:groupa-memory"), "clashing nested repo falls back to its path slug");
      const nested = ent("ent:repo:nested-one");
      assert.ok(nested, "nested repo inside a doc-less group folder is discovered");
      const nestedMeta = JSON.parse(nested.meta_json) as { canonicalRemote?: string };
      assert.equal(nestedMeta.canonicalRemote, "github.com/acme/nested-one");
      assert.ok(edge("ent:org:acme", "ent:repo:nested-one", "owns_repo"));
      assert.equal(ent("ent:repo:too-deep"), undefined, "maxDepth bounds the recursion");
      assert.equal(ent("ent:repo:hidden-under-docs"), undefined, "folders with docs are repos, not groups");
      assert.ok(ent("ent:repo:groupc"));
      assert.equal(ent("ent:repo:not-scanned"), undefined, "default maxDepth stays 1");
      assert.equal(ent("ent:repo:groupa"), undefined, "a bare group folder is not itself a repo");
      assert.equal(artEntity("groupa/memory/README.md"), "ent:repo:groupa-memory");
      const sess = db.prepare("SELECT entity_id FROM events WHERE kind = 'agent_session'").all() as { entity_id: string }[];
      assert.deepEqual(sess.map((s) => s.entity_id), ["ent:repo:groupa-memory"], "dashed log-dir cwd routes to the nested repo");

      // --- project hubs: binding > date-stripped match > new undated entity; entityKind
      assert.equal(artEntity("2026-01-05-harbor-rollout/plan.md"), "ent:proj:harbor");
      assert.equal(artEntity("2026-02-01-harbor/notes.md"), "ent:proj:harbor", "stripped name matches a seed alias");
      assert.equal(artEntity("2026-03-01-launch-event/agenda.md"), "ent:proj:launch-event");
      assert.equal(artEntity("2026-04-01-launch-event/recap.md"), "ent:proj:launch-event");
      const launch = ent("ent:proj:launch-event");
      assert.ok(launch);
      assert.equal(launch.name, "launch-event");
      const launchMeta = JSON.parse(launch.meta_json) as { workPackages?: string[]; legacyIds?: string[] };
      assert.deepEqual([...(launchMeta.workPackages ?? [])].sort(), ["2026-03-01-launch-event", "2026-04-01-launch-event"]);
      assert.ok(launchMeta.legacyIds?.includes("ent:proj:2026-03-01-launch-event"));
      const dated = db.prepare("SELECT id FROM entities WHERE id GLOB 'ent:proj:[0-9][0-9][0-9][0-9]-*'").all();
      assert.equal(dated.length, 0, "no entity id keeps a date prefix");
      assert.equal(artEntity("plain-proj/readme.md"), "ent:proj:plain-proj", "stale auto rows are not fold targets");
      assert.ok(edge("ent:org:acme", "ent:proj:launch-event", "owns_project"));
      assert.ok(edge("ent:org:acme", "ent:proj:harbor", "owns_project"));

      assert.equal(ent("ent:topic:methods-x")?.kind, "topic");
      assert.equal(ent("ent:proj:methods-x"), undefined, "capability folders no longer become projects");
      assert.equal(artEntity("methods-x/guide.md"), "ent:topic:methods-x");
      assert.equal(ent("ent:topic:product-y")?.kind, "topic", "missing binding target is created");
      assert.equal(artEntity("product-y/spec.md"), "ent:topic:product-y");
      assert.ok(!edge("ent:org:acme", "ent:topic:methods-x", "owns_project"), "owns_project only points at projects");

      // --- online: catch-all items re-routed; specific / personal / unmatched ones untouched
      const online = (id: string) =>
        db.prepare("SELECT entity_id, domain, parse_note FROM artifacts WHERE id = ?").get(`art:online:${id}`) as
          | { entity_id: string | null; domain: string; parse_note: string }
          | undefined;
      assert.equal(online("m:code")?.entity_id, "ent:proj:harbor");
      assert.match(online("m:code")?.parse_note ?? "", /routed=strong_key/);
      assert.equal(online("m:alias")?.entity_id, "ent:proj:launch-event");
      assert.match(online("m:alias")?.parse_note ?? "", /routed=alias/);
      assert.equal(online("m:specific")?.entity_id, "ent:repo:toplevel-app");
      assert.equal(online("m:personal")?.entity_id ?? null, null);
      assert.equal(online("m:personal")?.domain, "study:personal");
      assert.equal(online("m:none")?.entity_id, "ent:org:acme");
      const ev = db.prepare("SELECT entity_id FROM events WHERE event_key = 'online:m:code'").get() as { entity_id: string } | undefined;
      assert.equal(ev?.entity_id, "ent:proj:harbor", "the event follows the refined route");

      // --- a second (incremental) run lands on the same entities
      const snapshot = () =>
        (db.prepare("SELECT id FROM entities WHERE kind != 'person' ORDER BY id").all() as { id: string }[]).map((r) => r.id);
      const before = snapshot();
      await runIngest(db, opened.cfg, opened.kbRoot);
      assert.deepEqual(snapshot(), before);
      assert.equal(artEntity("2026-04-01-launch-event/recap.md"), "ent:proj:launch-event");
      assert.equal(artEntity("plain-proj/readme.md"), "ent:proj:plain-proj");
    } finally {
      opened.close();
    }
  });

  it("excludes stale auto ghost entities from loadAliasMatchers, cleans empty legacyIds, refreshes dirBindings on Run 2+, prevents cross-domain folds, and gates owns_project on real DB kind", async () => {
    const root = makeTempDir("kb-w0pre-routing-");
    const reposDir = join(root, "repos");
    const workProjectsDir = join(root, "work-projects");
    const personalProjectsDir = join(root, "personal-projects");
    const dataDir = join(root, "data");
    mkdirSync(dataDir, { recursive: true });

    gitRepo(join(reposDir, "core-svc"));

    doc(join(workProjectsDir, "2026-03-01-launch-event", "agenda.md"), "# Launch agenda\nSynthetic.\n");
    doc(join(workProjectsDir, "2026-04-01-launch-event", "recap.md"), "# Launch recap\nSynthetic.\n");
    doc(join(workProjectsDir, "bound-to-repo", "notes.md"), "# Bound repo notes\nSynthetic.\n");
    doc(join(workProjectsDir, "product-y", "spec.md"), "# Product Y spec\nSynthetic.\n");
    doc(join(workProjectsDir, "2026-05-01-private-journal", "work-copy.md"), "# Work copy\nSynthetic.\n");
    doc(join(workProjectsDir, "2026-06-01-redirected-pkg", "plan.md"), "# Redirected pkg\nSynthetic.\n");
    doc(join(personalProjectsDir, "2026-05-01-harbor", "personal-diary.md"), "# Personal diary\nSynthetic.\n");

    const pluginPath = join(root, "mock-online.mjs");
    const now = Date.now();
    const items = [
      { id: "g:stale", kind: "feishu_doc", domain: "work:main", entity_hint: "ent:org:acme", title: "周报 PRJ77777 ghost-alias 进展", ts: now },
      { id: "g:human", kind: "feishu_doc", domain: "work:main", entity_hint: "ent:org:acme", title: "周报 PRJ88888 进展", ts: now },
      { id: "g:bound", kind: "feishu_doc", domain: "work:main", entity_hint: "ent:org:acme", title: "product-y 评审纪要", ts: now },
    ];
    writeFileSync(
      pluginPath,
      `for (const it of ${JSON.stringify(items)}) process.stdout.write(JSON.stringify(it) + "\\n");\n`,
      "utf8",
    );

    const cfgPath = join(root, "kb.json");
    const cfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "snapshot.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: ["/(?:\\.git|node_modules)/"],
      seedEntities: [
        { id: "ent:org:acme", kind: "org", domain: "work:main", name: "Acme Core", summary: "Synthetic org", aliases: ["Acme"] },
        { id: "ent:proj:harbor", kind: "project", domain: "work:main", name: "Harbor", summary: "Work project", aliases: ["harbor"] },
        { id: "ent:proj:private-journal", kind: "project", domain: "study:personal", name: "private-journal", summary: "Personal journal", aliases: ["private-journal"] },
      ],
      routingRules: { defaultWorkDomain: "work:main", defaultWorkEntityId: "ent:org:acme" },
      repoRoots: [{ path: reposDir, domain: "work:main", org: "Acme", parentEntityId: "ent:org:acme" }],
      projectHubMounts: [
        {
          id: "work-hub",
          path: workProjectsDir,
          domain: "work:main",
          org: "Acme",
          category: "office_doc",
          parentEntityId: "ent:org:acme",
          dirBindings: {
            "bound-to-repo": "ent:repo:core-svc",
            "product-y": "ent:topic:product-y",
          },
        },
        {
          id: "personal-hub",
          path: personalProjectsDir,
          domain: "study:personal",
          org: "Personal",
          category: "wiki_note",
        },
      ],
      wikiMounts: [],
      agentLogSources: [],
      onlineSources: [{ id: "mock-online", name: "Mock Online", script: pluginPath, enabled: true, timeoutMs: 10_000 }],
    };
    writeFileSync(cfgPath, JSON.stringify(cfg, null, 2), "utf8");

    const opened = openKb(cfgPath);
    try {
      const { db } = opened;
      // 1. Stale auto ghost entity with strong-key + name alias (must NOT match in loadAliasMatchers)
      db.prepare(
        `INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at)
         VALUES('ent:proj:2025-01-01-ghost', 'project', 'work:main', 'ghost-alias', '', '["ghost-alias","PRJ77777"]', '{}', 'auto', '2020-01-01T00:00:00.000Z')`,
      ).run();
      // 2. Human-authored entity with old updated_at (MUST remain active in loadAliasMatchers)
      db.prepare(
        `INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at)
         VALUES('ent:proj:human-kept', 'project', 'work:main', 'Human Kept', '', '["PRJ88888"]', '{}', 'human', '2020-01-01T00:00:00.000Z')`,
      ).run();
      // 3. Stale auto legacyIds ghost entities: one empty (should be pruned), one with a human_locked claim (must survive)
      db.prepare(
        `INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at)
         VALUES('ent:proj:2026-03-01-launch-event', 'project', 'work:main', '2026-03-01-launch-event', '', '[]', '{}', 'auto', '2020-01-01T00:00:00.000Z'),
               ('ent:proj:2026-04-01-launch-event', 'project', 'work:main', '2026-04-01-launch-event', '', '[]', '{}', 'auto', '2020-01-01T00:00:00.000Z')`,
      ).run();
      db.prepare(
        `INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, human_locked, sensitivity)
         VALUES('locked:legacy', 'work:main', 'ent:proj:2026-04-01-launch-event', 'Lock', 'Pinned claim', 'active', 1, 'public_work')`,
      ).run();
      // 4. Existing auto topic target for dirBindings (simulates Run 2 where ent:topic:product-y is auto with stale updated_at)
      db.prepare(
        `INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at)
         VALUES('ent:topic:product-y', 'topic', 'work:main', 'product-y', '', '["product-y"]', '{}', 'auto', '2020-01-01T00:00:00.000Z')`,
      ).run();
      // 5. Merge redirect for step-3 new entity canonicalization
      db.prepare(
        `INSERT INTO human_overrides(target_key, target_kind, verdict, reassign_entity, updated_at)
         VALUES('merge:ent:proj:redirected-pkg', 'entity', 'merged', 'ent:proj:harbor', '2026-01-01T00:00:00.000Z')`,
      ).run();

      // Run 1
      await runIngest(db, opened.cfg, opened.kbRoot);
      const run1ProductY = db.prepare("SELECT kind, updated_at FROM entities WHERE id = 'ent:topic:product-y'").get() as { kind: string; updated_at: string };
      assert.equal(run1ProductY.kind, "topic");
      assert.notEqual(run1ProductY.updated_at, "2020-01-01T00:00:00.000Z", "auto dirBindings entity updated_at must refresh");

      // Wait briefly so Run 2 gets a distinct timestamp, then run incremental Run 2
      await new Promise((r) => setTimeout(r, 15));
      await runIngest(db, opened.cfg, opened.kbRoot);
      const run2ProductY = db.prepare("SELECT kind, updated_at FROM entities WHERE id = 'ent:topic:product-y'").get() as { kind: string; updated_at: string };
      assert.equal(run2ProductY.kind, "topic");
      assert.notEqual(run2ProductY.updated_at, run1ProductY.updated_at, "Run 2+ must keep refreshing auto dirBindings entity");

      const onlineEnt = (id: string) =>
        (db.prepare("SELECT entity_id FROM artifacts WHERE id = ?").get(`art:online:${id}`) as { entity_id: string | null } | undefined)?.entity_id;
      assert.equal(onlineEnt("g:stale"), "ent:org:acme", "stale auto ghost entity must NOT hijack online routing");
      assert.equal(onlineEnt("g:human"), "ent:proj:human-kept", "source='human' entity stays routable");
      assert.equal(onlineEnt("g:bound"), "ent:topic:product-y", "dirBindings auto entity stays routable on Run 2+");

      // Empty auto legacyIds ghost entity pruned; locked-claim legacy entity preserved
      assert.equal(db.prepare("SELECT id FROM entities WHERE id = 'ent:proj:2026-03-01-launch-event'").get(), undefined);
      assert.ok(db.prepare("SELECT id FROM entities WHERE id = 'ent:proj:2026-04-01-launch-event'").get());

      // owns_project gated on real DB kind (no bogus edge to repo or topic)
      const hasOwnsProj = (dst: string) =>
        Boolean(db.prepare("SELECT 1 FROM graph_edges WHERE src = 'ent:org:acme' AND dst = ? AND rel = 'owns_project'").get(dst));
      assert.equal(hasOwnsProj("ent:repo:core-svc"), false, "binding to repo must not emit owns_project");
      assert.equal(hasOwnsProj("ent:topic:product-y"), false, "binding to topic must not emit owns_project");
      assert.equal(hasOwnsProj("ent:proj:launch-event"), true);

      // Cross-domain fold guard: work folder never folds into study:personal entity, and study:personal never folds into work entity
      const artRow = (likeUri: string) =>
        db.prepare("SELECT domain, entity_id FROM artifacts WHERE uri LIKE ?").get(`%${likeUri}`) as
          | { domain: string; entity_id: string | null }
          | undefined;
      assert.equal(artRow("2026-05-01-private-journal/work-copy.md")?.domain, "work:main");
      assert.notEqual(artRow("2026-05-01-private-journal/work-copy.md")?.entity_id, "ent:proj:private-journal");
      assert.equal(
        (db.prepare("SELECT domain FROM entities WHERE id = 'ent:proj:private-journal'").get() as { domain: string }).domain,
        "study:personal",
        "work folder must not overwrite study:personal entity domain",
      );
      assert.equal(artRow("2026-05-01-harbor/personal-diary.md")?.domain, "study:personal");
      assert.notEqual(artRow("2026-05-01-harbor/personal-diary.md")?.entity_id, "ent:proj:harbor");
      assert.equal(
        (db.prepare("SELECT domain FROM entities WHERE id = 'ent:proj:harbor'").get() as { domain: string }).domain,
        "work:main",
        "personal folder must not overwrite work:main entity domain",
      );

      // Step-3 canonicalization via merge override routes redirected-pkg -> ent:proj:harbor
      assert.equal(artRow("2026-06-01-redirected-pkg/plan.md")?.entity_id, "ent:proj:harbor");
      assert.equal(db.prepare("SELECT id FROM entities WHERE id = 'ent:proj:redirected-pkg'").get(), undefined);
    } finally {
      opened.close();
    }
  });
});
