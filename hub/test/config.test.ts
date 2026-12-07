import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import "./helpers.ts";
import { tempHome } from "./helpers.ts";
import { CONFIG_FILES, DEFAULTS, parseConfig } from "../src/config/schemas.ts";
import { ConfigInvalid, alertLines, cached, channelsConf, consoleConf, dreamConf, executorsConf, gateConf, harnessConf, loadAll, mcpConf, measureConf, parseText, sourcesConf, useConfigDir } from "../src/config/load.ts";
import { widening } from "../src/config/widening.ts";
import { isOwnSecret, ownSecrets } from "../src/config/own-secrets.ts";
import { attachDiagnosticsSink } from "../src/log.ts";
import { specProblems } from "../src/config/form.ts";
import { SEED_CONFIG } from "../src/config/write.ts";

test("every seed config file parses", () => {
  for (const f of ["jobs.yaml", "models.yaml", "people.yaml", "sources.yaml"]) parseText(f, readFileSync(join(SEED_CONFIG, f), "utf8"));
});

test("old keys still parse and fold into the new ones (Y11)", () => {
  const h = tempHome("cfg");
  useConfigDir(h.config);
  writeFileSync(join(h.config, "gate.yaml"), "improve_budget_usd: 7\nexpert_daily_limit: 9\ndaily_budget_usd: 3\n");
  const tier = (m: string) => `  ${m}: { endpoint: main, model: M_${m} }\n`;
  writeFileSync(join(h.config, "models.yaml"), "endpoints:\n  main: { base_url: https://example.com, auth: bearer, key_ref: FAKE }\ntiers:\n" + ["chat", "work", "light"].map(tier).join("") + "budgets: { daily_cost: 5 }\n");
  writeFileSync(join(h.config, "self.yaml"), "fade_days: 40\nmeasure: { see_off_after: 4 }\n");
  writeFileSync(join(h.config, "jobs.yaml"), "improve: { every: week, weekday: 1, at: \"10:00\", do: improve, min_days: 3 }\n");
  assert.deepEqual(loadAll().sort(), ["gate.yaml", "jobs.yaml", "models.yaml", "self.yaml"]);
  assert.equal(gateConf().improve_alert_usd, 7);
  const a = alertLines();
  assert.equal(a.daily_cost, 3, "the smaller of daily_cost and daily_budget_usd");
  assert.equal(a.tier_daily.expert, 9);
  assert.equal(measureConf().fade_days, 40);
  assert.equal(measureConf().see_off_after, 4);
  useConfigDir(undefined);
});

test("a bad file is refused at startup with the line; after startup the last good value stays", () => {
  const h = tempHome("cfg");
  useConfigDir(h.config);
  const f = join(h.config, "gate.yaml");
  writeFileSync(f, "proactive_daily_cap: 2\n");
  loadAll();
  assert.equal(gateConf().proactive_daily_cap, 2);
  writeFileSync(f, "proactive_daily_cap: lots\n# padding so size changes\n");
  assert.equal(gateConf().proactive_daily_cap, 2, "keeps last good");
  assert.throws(() => loadAll(), /gate\.yaml.*第 1 行/s);
  assert.throws(() => parseText("gate.yaml", "a: [1,"), ConfigInvalid);
  useConfigDir(undefined);
});

test("hot reload: an edit is seen on the next read", () => {
  const h = tempHome("cfg");
  useConfigDir(h.config);
  const f = join(h.config, "console.yaml");
  writeFileSync(f, "mcp_open: false\n");
  assert.equal(consoleConf().mcp_open, false);
  writeFileSync(f, "mcp_open: true   # changed\n");
  assert.equal(consoleConf().mcp_open, true);
  assert.equal(cached("nope.yaml"), undefined);
  useConfigDir(undefined);
});

test("defaults: every entry and permission is off; nothing wider than before", () => {
  const h = tempHome("cfg");
  useConfigDir(h.config);
  const c = consoleConf();
  assert.equal(c.relay.enabled, false);
  assert.equal(c.mcp_open, false);
  assert.equal(c.fcm.enabled, false);
  assert.equal(sourcesConf().feishu.dm, false);
  assert.deepEqual(sourcesConf().feishu.draft, { group: true, dm: true });
  assert.deepEqual(sourcesConf().feishu.reaction_ack, {
    enabled: true,
    emojis: [...DEFAULTS.sources.feishu.reaction_ack.emojis],
    levels: ["reply"],
  });
  assert.deepEqual(sourcesConf().sources, []);
  assert.deepEqual(dreamConf(), DEFAULTS.dream);
  assert.equal(alertLines().tier_daily.expert, 20);
  assert.deepEqual(channelsConf().outlets.main, ["client", "feishu:dm"]);
  // #94: new entries stay off — the local MCP entry and the private workbench
  assert.equal(c.mcp_local, false);
  assert.equal(channelsConf().feishu.workbench_private, false);
  // #94 / PD-01: agy runs bold & unsandboxed by default with customizations on and review_patterns empty (DESIGN §底3.8)
  const hc = harnessConf();
  assert.equal(hc.permission_mode, "bold");
  assert.equal(hc.sandbox, false);
  assert.equal(hc.include_default_customizations, true);
  assert.deepEqual(hc.review_patterns, []);
  useConfigDir(undefined);
});

test("#94 new keys parse, reject junk, and read back", () => {
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp", permission_mode: "bold", review_patterns: ["rm -rf", "git push"] } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp", permission_mode: "controlled" } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp", permission_mode: "strict" } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp", permission_mode: "yolo" } }).success, false);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp", review_patterns: [""] } }).success, false);
  assert.equal(parseConfig("console.yaml", { mcp_local: "yes" }).success, false);
  assert.equal(parseConfig("channels.yaml", { feishu: { workbench_private: 1 } }).success, false);
  const h = tempHome("cfg94");
  useConfigDir(h.config);
  writeFileSync(join(h.config, "models.yaml"), "harness:\n  kind: agy-acp\n  permission_mode: strict\n  sandbox: true\n  include_default_customizations: false\n  review_patterns:\n    - rm -rf\n    - git push\n");
  writeFileSync(join(h.config, "console.yaml"), "mcp_local: true\n");
  writeFileSync(join(h.config, "channels.yaml"), "feishu:\n  workbench_private: true\n");
  loadAll();
  assert.equal(harnessConf().permission_mode, "strict");
  assert.equal(harnessConf().sandbox, true);
  assert.equal(harnessConf().include_default_customizations, false);
  assert.deepEqual(harnessConf().review_patterns, ["rm -rf", "git push"]);
  assert.equal(consoleConf().mcp_local, true);
  assert.equal(consoleConf().mcp_open, false);
  assert.equal(channelsConf().feishu.workbench_private, true);
  useConfigDir(undefined);
});

test("unknown file and non-object roots", () => {
  assert.equal(parseConfig("jobs.yaml", null).success, true);
  assert.equal(parseConfig("gate.yaml", [1]).success, false);
  assert.ok(CONFIG_FILES.includes("backup.yaml") && CONFIG_FILES.includes("channels.yaml") && CONFIG_FILES.includes("console.yaml"));
});

test("widening: the checks fire on loosening and stay quiet otherwise", () => {
  const w = (file: string, b: unknown, a: unknown) => widening(file, b, a);
  assert.ok(w("gate.yaml", {}, { proactive_daily_cap: 99 }).length);
  assert.equal(w("gate.yaml", {}, { proactive_daily_cap: DEFAULTS.gate.proactive_daily_cap }).length, 0, "adding the default is not a widening");
  assert.ok(w("gate.yaml", {}, { sensitive_words: [] }).length);
  assert.ok(w("sources.yaml", { feishu: { dm: false } }, { feishu: { dm: true } }).length);
  assert.ok(w("sources.yaml", {}, { sources: [{ id: "x", kind: "fetch", url: "https://example.com" }] }).length);
  assert.ok(w("sources.yaml", { exclude: { chats: ["a"] } }, { exclude: { chats: [] } }).length);
  assert.ok(w("console.yaml", {}, { relay: { enabled: true } }).length);
  assert.ok(w("console.yaml", {}, { mcp_open: true }).length);
  assert.equal(w("console.yaml", { mcp_open: true }, { mcp_open: false }).length, 0, "tightening is quiet");
  assert.ok(w("jobs.yaml", {}, { d: { every: "day", at: "03:00", do: "dream", max_delete: 0.5 } }).length);
  assert.ok(w("jobs.yaml", {}, { d: { every: "day", at: "03:00", do: "dream", archive_days: 10 } }).length);
  assert.ok(w("channels.yaml", { feishu: { mode: "shadow" } }, { feishu: { mode: "live" } }).length);
  assert.ok(w("backup.yaml", {}, { recipient: "age1" + "q".repeat(58) }).length);
  assert.ok(w("backup.yaml", {}, { to_nodes: ["mac"] }).length);
  assert.ok(w("gate.yaml", {}, { push: { night_allow: ["chat"] } }).length);
  assert.ok(w("models.yaml", { tiers: { expert: { daily_alert: 20 } } }, { tiers: { expert: { daily_alert: 50 } } }).length);
  assert.equal(w("models.yaml", { tiers: { expert: { daily_alert: 20 } } }, { tiers: { expert: { daily_alert: 10 } } }).length, 0);
  // #94 / PD-01
  assert.ok(w("models.yaml", { harness: { permission_mode: "strict" } }, { harness: { permission_mode: "controlled" } }).length);
  assert.ok(w("models.yaml", { harness: { permission_mode: "controlled" } }, { harness: { permission_mode: "bold" } }).length);
  assert.ok(w("models.yaml", { harness: { permission_mode: "strict" } }, { harness: {} }).length, "dropping strict falls back to bold");
  assert.equal(w("models.yaml", { harness: {} }, { harness: { permission_mode: "controlled" } }).length, 0, "tightening to controlled is quiet");
  assert.equal(w("models.yaml", { harness: {} }, { harness: { permission_mode: "strict" } }).length, 0, "tightening to strict is quiet");
  assert.ok(w("models.yaml", { harness: { review_patterns: ["rm -rf", "git push"] } }, { harness: { review_patterns: ["git push"] } }).length);
  assert.equal(w("models.yaml", { harness: { review_patterns: [] } }, { harness: { review_patterns: ["rm -rf"] } }).length, 0, "adding review pattern is tightening");
  assert.ok(w("console.yaml", {}, { mcp_local: true }).length);
  assert.equal(w("console.yaml", { mcp_open: true }, { mcp_open: true, mcp_local: true }).length, 0, "already open to all");
  assert.ok(w("channels.yaml", {}, { feishu: { workbench_private: true } }).length);
  assert.equal(w("channels.yaml", { feishu: { workbench_private: true } }, { feishu: { workbench_private: false } }).length, 0);
});

test("#118 sources.yaml feishu.reaction_ack parses, rejects invalid values, and preserves explicit empty lists", () => {
  assert.equal(parseConfig("sources.yaml", { feishu: { reaction_ack: { enabled: true, emojis: ["OK", "Get", "LGTM"], levels: ["reply", "decide"] } } }).success, true);
  assert.equal(parseConfig("sources.yaml", { feishu: { reaction_ack: { enabled: false, emojis: [], levels: [] } } }).success, true);
  assert.equal(parseConfig("sources.yaml", { feishu: { reaction_ack: { enabled: "yes" } } }).success, false);
  assert.equal(parseConfig("sources.yaml", { feishu: { reaction_ack: { emojis: [""] } } }).success, false);
  assert.equal(parseConfig("sources.yaml", { feishu: { reaction_ack: { levels: ["fyi"] } } }).success, false);
  assert.equal(parseConfig("sources.yaml", { feishu: { draft: { group: true, dm: false } } }).success, true);
  assert.equal(parseConfig("sources.yaml", { feishu: { draft: { dm: "yes" } } }).success, false);
  const h = tempHome("cfg118");
  useConfigDir(h.config);
  writeFileSync(join(h.config, "sources.yaml"), "feishu:\n  reaction_ack:\n    enabled: false\n    emojis:\n      - LGTM\n    levels:\n      - reply\n      - decide\n");
  loadAll();
  assert.deepEqual(sourcesConf().feishu.reaction_ack, { enabled: false, emojis: ["LGTM"], levels: ["reply", "decide"] });
  writeFileSync(join(h.config, "sources.yaml"), "feishu:\n  reaction_ack:\n    emojis: []\n    levels: []\n# padding\n");
  assert.deepEqual(sourcesConf().feishu.reaction_ack, { enabled: true, emojis: [], levels: [] });
  useConfigDir(undefined);
});

test("#116 models.yaml executors parses, defaults to auto, rejects unknown values, and does not trigger widening", () => {
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, executors: { worker: "agy", lens: "agy" } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, executors: { worker: "codex", lens: "auto" } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, executors: { worker: "unknown" } }).success, false);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, executors: { lens: "shell" } }).success, false);
  assert.deepEqual(widening("models.yaml", { harness: { kind: "agy-acp" } }, { harness: { kind: "agy-acp" }, executors: { worker: "agy", lens: "agy" } }), []);
  const h = tempHome("cfg116");
  useConfigDir(h.config);
  assert.deepEqual(executorsConf(), { worker: "auto", lens: "auto", worker_permission: "workspace-auto" });
  writeFileSync(join(h.config, "models.yaml"), "harness:\n  kind: agy-acp\nexecutors:\n  worker: codex\n  lens: agy\n");
  loadAll();
  assert.deepEqual(executorsConf(), { worker: "codex", lens: "agy", worker_permission: "workspace-auto" });
  useConfigDir(undefined);
});

test("#295 executors.worker_permission: workspace-auto by default, strict selectable, unknown refused; strict → auto is a widening", () => {
  assert.equal(DEFAULTS.models.executors.worker_permission, "workspace-auto");
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, executors: { worker_permission: "strict" } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, executors: { worker_permission: "workspace-auto" } }).success, true);
  assert.equal(parseConfig("models.yaml", { harness: { kind: "agy-acp" }, executors: { worker_permission: "turbo" } }).success, false);
  const w = (b: unknown, a: unknown) => widening("models.yaml", b, a);
  assert.equal(w({ executors: { worker_permission: "strict" } }, { executors: { worker_permission: "workspace-auto" } }).length, 1);
  assert.equal(w({ executors: { worker_permission: "strict" } }, {}).length, 1, "dropping strict falls back to the default, which is wider");
  assert.equal(w({}, { executors: { worker_permission: "strict" } }).length, 0, "tightening is never a widening");
  assert.equal(w({}, { executors: { worker_permission: "workspace-auto" } }).length, 0, "writing the default down is not a widening");
  const h = tempHome("cfg295");
  useConfigDir(h.config);
  writeFileSync(join(h.config, "models.yaml"), "harness:\n  kind: agy-acp\nexecutors:\n  worker_permission: strict\n");
  loadAll();
  assert.equal(executorsConf().worker_permission, "strict");
  useConfigDir(undefined);
});

test("form specs and schemas are in step, both directions", () => {
  assert.deepEqual(specProblems(), []);
});

test("#162 mcp.yaml allow_in_jobs defaults to false and parses boolean cleanly", () => {
  const h = tempHome("cfg162");
  useConfigDir(h.config);
  writeFileSync(
    join(h.config, "mcp.yaml"),
    [
      "servers:",
      "  - id: default-off",
      "    transport: http",
      "    url: https://mcp.example.invalid/a",
      "  - id: job-on",
      "    transport: http",
      "    url: https://mcp.example.invalid/b",
      "    allow_in_jobs: true",
    ].join("\n"),
  );
  loadAll();
  const cfg = mcpConf();
  assert.equal(cfg.servers.find((s) => s.id === "default-off")?.allow_in_jobs, false);
  assert.equal(cfg.servers.find((s) => s.id === "job-on")?.allow_in_jobs, true);
  useConfigDir(undefined);
});

test("S7-M2 relay.remote: same URL rules as relay.url, off by default, turning it on or moving it is a widening", () => {
  const ok = (v: unknown) => parseConfig("console.yaml", { relay: { remote: v } }).success;
  assert.equal(ok({ enabled: true, url: "wss://relay.example.com/v1/hub" }), true);
  assert.equal(ok({ enabled: false, url: "ws://127.0.0.1:7841/v1/hub" }), true, "loopback ws:// for tests and smoke");
  assert.equal(ok({ url: "ws://relay.example.com/v1/hub" }), false, "plain ws:// only to loopback");
  assert.equal(ok({ url: "wss://relay.example.com/v1/peer" }), false, "must end in /hub");
  assert.equal(ok({ enabled: "yes" }), false);
  const dir = tempHome("console-remote").config;
  useConfigDir(dir);
  assert.deepEqual(consoleConf().relay.remote, { enabled: false, url: undefined }, "nothing written: off");
  writeFileSync(join(dir, "console.yaml"), "relay:\n  remote:\n    url: wss://relay.example.com/v1/hub\n");
  useConfigDir(dir);
  assert.deepEqual(consoleConf().relay.remote, { enabled: false, url: "wss://relay.example.com/v1/hub" }, "a url alone doesn't turn it on");
  const w = (b: unknown, a: unknown) => widening("console.yaml", b, a);
  assert.match(w({}, { relay: { remote: { enabled: true, url: "wss://relay.example.com/v1/hub" } } }).join("\n"), /远端中继/);
  assert.match(w({ relay: { remote: { enabled: true, url: "wss://a.example.com/v1/hub" } } }, { relay: { remote: { enabled: true, url: "wss://b.example.com/v1/hub" } } }).join("\n"), /远端中继换了地址/);
  assert.equal(w({}, { relay: { remote: { url: "wss://relay.example.com/v1/hub" } } }).length, 0, "filling the address while off is not a widening");
  assert.equal(w({ relay: { remote: { enabled: true } } }, { relay: { remote: { enabled: false } } }).length, 0, "turning it off is quiet");
  // the main relay's checks don't fire for the remote one, and vice versa
  assert.equal(w({ relay: { enabled: true, url: "ws://127.0.0.1:7840/v1/hub" } }, { relay: { enabled: true, url: "ws://127.0.0.1:7840/v1/hub", remote: { enabled: false } } }).length, 0);
});

test("#246 widening(groups.yaml): catches adding a group broader than default and removing a restrictive per-group entry", () => {
  const w = (b: unknown, a: unknown) => widening("groups.yaml", b, a);

  // (a) Adding a new per-group entry with activation broader than b.default
  const addedAlways = w(
    { default: "disabled" },
    { default: "disabled", groups: { oc_demo1: { name: "项目群", activation: "always" } } },
  );
  assert.ok(addedAlways.some((s) => s.includes("项目群") && s.includes("disabled → always")), JSON.stringify(addedAlways));

  const addedMention = w(
    { default: "digest" },
    { default: "digest", groups: { oc_demo2: { activation: "when_mentioned" } } },
  );
  assert.ok(addedMention.some((s) => s.includes("oc_demo2") && s.includes("digest → when_mentioned")), JSON.stringify(addedMention));

  // (b) Removing an existing restrictive per-group entry when a.default is broader
  const removedDisabled = w(
    { default: "always", groups: { oc_fin: { name: "财务群", activation: "disabled" } } },
    { default: "always", groups: {} },
  );
  assert.ok(removedDisabled.some((s) => s.includes("财务群") && s.includes("disabled → always")), JSON.stringify(removedDisabled));

  const removedImplicitDefault = w(
    { groups: { oc_fin: { name: "财务群", activation: "disabled" } } },
    {},
  );
  assert.ok(removedImplicitDefault.some((s) => s.includes("财务群") && s.includes("disabled → always")), JSON.stringify(removedImplicitDefault));

  const removedActKeyOnly = w(
    { default: "when_mentioned", groups: { oc_hr: { name: "人事群", activation: "disabled" } } },
    { default: "when_mentioned", groups: { oc_hr: { name: "人事群" } } },
  );
  assert.ok(removedActKeyOnly.some((s) => s.includes("人事群") && s.includes("disabled → when_mentioned")), JSON.stringify(removedActKeyOnly));

  // Tightening or matching default stays quiet
  assert.deepEqual(w({ default: "always" }, { default: "always", groups: { oc_1: { activation: "disabled" } } }), []);
  assert.deepEqual(w({ default: "always" }, { default: "always", groups: { oc_1: { activation: "always" } } }), []);
  assert.deepEqual(w({ default: "disabled", groups: { oc_1: { activation: "always" } } }, { default: "disabled" }), []);
  assert.deepEqual(w({ default: "disabled", groups: { oc_1: { activation: "disabled" } } }, { default: "disabled" }), []);
});

test("#246 ownSecrets: includes secret:-prefixed base_url refs and retains last-known set with warn log on models.yaml error", () => {
  const h = tempHome("own-sec-246");
  const other = tempHome("own-sec-246-other");
  const entries: { level: string; source: string; message: string }[] = [];
  const detach = attachDiagnosticsSink((e) => { entries.push({ level: e.level, source: e.source, message: e.message }); });
  try {
    useConfigDir(h.config);
    const validYaml = [
      "endpoints:",
      "  bulk:",
      "    base_url: secret:BULK_PRIVATE_URL",
      "    auth: bearer",
      "    key_ref: BULK_API_KEY",
      "tiers:",
      "  chat: { endpoint: bulk, model: m1 }",
      "  work: { endpoint: bulk, model: m1 }",
      "  light: { endpoint: bulk, model: m1 }",
    ].join("\n") + "\n";
    writeFileSync(join(h.config, "models.yaml"), validYaml);
    loadAll();

    const first = ownSecrets();
    assert.equal(first.has("BULK_API_KEY"), true);
    assert.equal(first.has("BULK_PRIVATE_URL"), true);
    assert.equal(isOwnSecret("BULK_PRIVATE_URL"), true);

    // Corrupt models.yaml and clear load.ts cache so modelsConf() throws on reload
    writeFileSync(join(h.config, "models.yaml"), "endpoints: [broken\n");
    useConfigDir(h.config);
    entries.length = 0;

    const retained = ownSecrets();
    assert.equal(retained.has("BULK_API_KEY"), true, "must retain last-known key_ref on parse error");
    assert.equal(retained.has("BULK_PRIVATE_URL"), true, "must retain last-known secret: base_url on parse error");
    assert.ok(
      entries.some((e) => e.level === "warn" && e.source === "config" && e.message.includes("models.yaml")),
      `expected warn log on models.yaml load error, got ${JSON.stringify(entries)}`,
    );

    // Different config dir stays isolated (does not inherit h.config's secrets)
    useConfigDir(other.config);
    writeFileSync(
      join(other.config, "models.yaml"),
      "endpoints:\n  main: { base_url: https://api.example.invalid, auth: bearer, key_ref: OTHER_MODEL_KEY }\ntiers:\n  chat: { endpoint: main, model: m }\n  work: { endpoint: main, model: m }\n  light: { endpoint: main, model: m }\n",
    );
    const otherOwn = ownSecrets();
    assert.equal(otherOwn.has("OTHER_MODEL_KEY"), true);
    assert.equal(otherOwn.has("BULK_PRIVATE_URL"), false);

    // Repair original models.yaml -> last-known updates cleanly
    useConfigDir(h.config);
    writeFileSync(
      join(h.config, "models.yaml"),
      validYaml.replace("BULK_API_KEY", "BULK_API_KEY_V2").replace("BULK_PRIVATE_URL", "BULK_PRIVATE_URL_V2"),
    );
    const refreshed = ownSecrets();
    assert.equal(refreshed.has("BULK_API_KEY_V2"), true);
    assert.equal(refreshed.has("BULK_PRIVATE_URL_V2"), true);
    assert.equal(refreshed.has("BULK_API_KEY"), false);
  } finally {
    detach();
    useConfigDir(undefined);
  }
});
