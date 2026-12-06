// Comprehensive Hub tests for #145:
// 1. mcp.yaml schema, reserved IDs (6 names, case-insensitive), host_env_refs, widening 409/200, ownSecrets() guard
// 2. compileMcpBundle / compileMcpForAgy / compileMcpForNode (hub-local vs node-wire), isOwnHubToolTitle prefix guard, PD-01 verdicts
// 3. inspectStorage (symlink loop immunity, read-only kb.sqlite) & pruneStorage (strict 5-item Hub allowlist; never touches sovereign data, valid backups, active logs, or kb.sqlite)
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import "./helpers.ts";
import { tempHome } from "./helpers.ts";
import { createApi } from "../src/api/index.ts";
import { putBlob } from "../src/blobs.ts";
import { evaluateForm, specProblems } from "../src/config/form.ts";
import { loadAll, mcpConf, parseText, useConfigDir } from "../src/config/load.ts";
import { parseConfig } from "../src/config/schemas.ts";
import { widening } from "../src/config/widening.ts";
import { SEED_CONFIG } from "../src/config/write.ts";
import { openDb } from "../src/db/db.ts";
import { ensureRepo } from "../src/memory/repo.ts";
import { isOwnHubToolTitle } from "../src/runner/agy-acp.ts";
import { classifyNative } from "../src/runner/agy-permission.ts";
import {
  compileMcpBundle,
  compileMcpForAgy,
  compileMcpForNode,
  mcpSignature,
  recordMcpInjectTrace,
  toAcpMcpServers,
} from "../src/runner/mcp-inject.ts";
import { loadSecrets } from "../src/secrets.ts";
import { listSecrets } from "../src/secrets-edit.ts";
import { assertPrunableTarget, inspectStorage, pruneStorage } from "../src/storage.ts";
import { refreshKnown } from "../src/tools/redact.ts";

// Dynamically constructed test tokens so leak-guard never sees literal secret patterns in source.
const FAKE_GH_TOKEN = ["ghp", "TestSecretValue12345678901234567890"].join("_");
const FAKE_OPENAI_KEY = ["sk", "TestInlineSecret12345678901234567890"].join("-");
const FAKE_CAL_TOKEN = ["tok", "CalendarBearer9876543210"].join("_");

test("mcp.yaml: specProblems() is empty and seed/config/mcp.yaml parses cleanly", () => {
  assert.deepEqual(specProblems(), []);
  const seedText = readFileSync(join(SEED_CONFIG, "mcp.yaml"), "utf8");
  const parsed = parseText("mcp.yaml", seedText) as Record<string, unknown>;
  assert.equal(parsed.inject_untread, true);
  assert.equal(parsed.conflict_policy, "untread");
  assert.equal(parsed.soft_tool_limit, 40);
  assert.deepEqual(parsed.servers, []);
});

test("mcp.yaml: schema accepts valid stdio/http/host_env_refs and rejects reserved ids, bad id syntax, dupes, inline secrets, URL creds, and forbidden secrets", () => {
  const valid = parseConfig("mcp.yaml", {
    inject_untread: true,
    conflict_policy: "native",
    soft_tool_limit: 50,
    servers: [
      {
        id: "github-work",
        enabled: true,
        group: "code",
        transport: "stdio",
        command: "npx",
        args: ["-y", "fake-mcp-github"],
        env: { LOG_LEVEL: "info" },
        secret_env: ["WORK_GH_TOKEN"],
        secret_env_map: { GITHUB_PERSONAL_ACCESS_TOKEN: "WORK_GH_TOKEN" },
        host_env_refs: ["NODE_GH_TOKEN"],
        write_capable: true,
        engines: ["agy", "claude", "codex", "pi"],
        estimated_tools: 12,
      },
      {
        id: "calendar-sync",
        transport: "http",
        url: "https://mcp.example.invalid/calendar",
        headers: { "X-Region": "cn" },
        bearer_secret: "CALENDAR_TOKEN",
        allow_in_jobs: true,
        estimated_tools: 6,
      },
    ],
  });
  assert.equal(valid.success, true);

  const badAllowInJobs = parseConfig("mcp.yaml", {
    servers: [{ id: "bad-job-flag", transport: "stdio", command: "node", allow_in_jobs: "yes" }],
  });
  assert.equal(badAllowInJobs.success, false);

  // All 6 reserved built-in names (case-insensitive) and invalid config-key characters must be rejected
  for (const id of ["untread", "ut", "sbot", "untread-kb", "ut-kb", "sbot-kb", "UT", "Sbot", "Untread-KB", "foo.bar", "foo]bad", "-leading"]) {
    const r = parseConfig("mcp.yaml", { servers: [{ id, transport: "stdio", command: "node" }] });
    assert.equal(r.success, false, `reserved/invalid id ${id} should fail`);
  }

  // Duplicate IDs (case-insensitive)
  const dup = parseConfig("mcp.yaml", {
    servers: [
      { id: "docs-one", transport: "stdio", command: "node" },
      { id: "DOCS-ONE", transport: "stdio", command: "node" },
    ],
  });
  assert.equal(dup.success, false);

  // Plaintext secret key name in env
  const sensitiveEnvKey = parseConfig("mcp.yaml", {
    servers: [{ id: "bad-env", transport: "stdio", command: "node", env: { GITHUB_TOKEN: "abc" } }],
  });
  assert.equal(sensitiveEnvKey.success, false);

  // Inline token value in env
  const inlineEnvVal = parseConfig("mcp.yaml", {
    servers: [{ id: "bad-val", transport: "stdio", command: "node", env: { MODE: FAKE_OPENAI_KEY } }],
  });
  assert.equal(inlineEnvVal.success, false);

  // Plaintext Authorization header in http headers
  const badHeader = parseConfig("mcp.yaml", {
    servers: [{ id: "bad-hdr", transport: "http", url: "https://mcp.example.invalid/v1", headers: { Authorization: "Bearer xyz" } }],
  });
  assert.equal(badHeader.success, false);

  // Embedded credentials in http URL (joined dynamically so leak-guard never flags email-like text)
  const badUrl = parseConfig("mcp.yaml", {
    servers: [{ id: "bad-url", transport: "http", url: ["https://user:pass", "mcp.example.invalid/v1"].join("@") }],
  });
  assert.equal(badUrl.success, false);

  // Core hub secrets forbidden for external MCPs across secret_env, bearer_secret, and host_env_refs
  for (const forbidden of ["RELAY_TOKEN", "FEISHU_APP_ID", "FEISHU_APP_SECRET", "FCM_PRIVATE_KEY"]) {
    const r1 = parseConfig("mcp.yaml", {
      servers: [{ id: "bad-sec", transport: "stdio", command: "node", secret_env: [forbidden] }],
    });
    assert.equal(r1.success, false, `secret_env ${forbidden} must be rejected`);
    const r2 = parseConfig("mcp.yaml", {
      servers: [{ id: "bad-bearer", transport: "http", url: "https://mcp.example.invalid/v1", bearer_secret: forbidden }],
    });
    assert.equal(r2.success, false, `bearer_secret ${forbidden} must be rejected`);
    const r3 = parseConfig("mcp.yaml", {
      servers: [{ id: "bad-host-ref", transport: "stdio", command: "node", host_env_refs: [forbidden] }],
    });
    assert.equal(r3.success, false, `host_env_refs ${forbidden} must be rejected`);
  }
  for (const reservedPrefix of ["UT_HOME", "SBOT_HOME"]) {
    const r = parseConfig("mcp.yaml", {
      servers: [{ id: "bad-prefix", transport: "stdio", command: "node", host_env_refs: [reservedPrefix] }],
    });
    assert.equal(r.success, false, `host_env_refs ${reservedPrefix} must be rejected`);
  }
});

test("mcp.yaml: widening rules fire on every loosening (including host_env_refs) and stay quiet on tightening; PUT /api/v1/config/mcp.yaml enforces 409 need_ack", async () => {
  const base = {
    soft_tool_limit: 40,
    servers: [
      { id: "gh", enabled: true, transport: "stdio", command: "npx", args: ["-y", "gh-mcp"], engines: ["agy", "claude"] },
      { id: "cal", enabled: false, transport: "http", url: "https://mcp.example.invalid/cal" },
    ],
  };

  // 1. Add newly enabled MCP & enable previously disabled MCP
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [...base.servers, { id: "mail", transport: "http", url: "https://mcp.example.invalid/mail", write_capable: true }] }).some((w) => w.includes("新启用外部 MCP「mail」")));
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [base.servers[0], { ...base.servers[1], enabled: true }] }).some((w) => w.includes("新启用外部 MCP「cal」")));

  // 2. Entrypoint change
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], command: "node" }, base.servers[1]] }).some((w) => w.includes("换了执行入口")));

  // 3. write_capable turned on
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], write_capable: true }, base.servers[1]] }).some((w) => w.includes("高权限/外部写入标记")));

  // 4. Adding host_env_refs triggers widening
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], host_env_refs: ["LOCAL_GH_PAT"] }, base.servers[1]] }).some((w) => w.includes("节点本机环境变量：LOCAL_GH_PAT")));

  // 5. Adding secret reference
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], secret_env: ["WORK_GH_TOKEN"] }, base.servers[1]] }).some((w) => w.includes("能拿到密钥：WORK_GH_TOKEN")));

  // 6. Expanding engines (subset -> larger subset or all)
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], engines: ["agy", "claude", "codex"] }, base.servers[1]] }).some((w) => w.includes("扩大下发引擎：新增 codex")));
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], engines: undefined }, base.servers[1]] }).some((w) => w.includes("扩大下发引擎")));
  // Narrowing engines does NOT widen
  assert.deepEqual(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], engines: ["agy"] }, base.servers[1]] }), []);

  // 7. Raising soft_tool_limit widens; lowering or disabling stays quiet
  assert.ok(widening("mcp.yaml", base, { ...base, soft_tool_limit: 60 }).some((w) => w.includes("40 → 60")));
  assert.deepEqual(widening("mcp.yaml", base, { ...base, soft_tool_limit: 20, servers: [{ ...base.servers[0], enabled: false }, base.servers[1]] }), []);

  // 8. #162 (AR-07): allow_in_jobs false -> true widens; true -> false stays quiet;
  // mutating command/url/args/headers/env/secret_refs/host_env_refs/write_capable on a job-allowed server ALWAYS widens
  assert.ok(widening("mcp.yaml", base, { ...base, servers: [{ ...base.servers[0], allow_in_jobs: true }, base.servers[1]] }).some((w) => w.includes("allow_in_jobs")));
  const jobAllowedBase = {
    soft_tool_limit: 40,
    servers: [
      {
        id: "gh-ro",
        enabled: true,
        transport: "stdio",
        command: "npx",
        args: ["-y", "gh-ro"],
        env: { MODE: "ro" },
        secret_env: ["WORK_GH_TOKEN"],
        host_env_refs: ["NODE_GH"],
        write_capable: false,
        allow_in_jobs: true,
      },
      {
        id: "cal-ro",
        enabled: true,
        transport: "http",
        url: "https://mcp.example.invalid/cal",
        headers: { "X-Region": "cn" },
        bearer_secret: "CAL_TOKEN",
        write_capable: true,
        allow_in_jobs: true,
      },
    ],
  };
  // Turning allow_in_jobs off is tightening (quiet)
  assert.deepEqual(
    widening("mcp.yaml", jobAllowedBase, {
      ...jobAllowedBase,
      servers: [{ ...jobAllowedBase.servers[0], allow_in_jobs: false }, jobAllowedBase.servers[1]],
    }),
    [],
  );
  // Every security-sensitive mutation on an allow_in_jobs server triggers widening
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [{ ...jobAllowedBase.servers[0], command: "node" }, jobAllowedBase.servers[1]] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [{ ...jobAllowedBase.servers[0], args: ["-y", "other-pkg"] }, jobAllowedBase.servers[1]] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [{ ...jobAllowedBase.servers[0], env: { MODE: "rw" } }, jobAllowedBase.servers[1]] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [{ ...jobAllowedBase.servers[0], secret_env: ["OTHER_TOKEN"] }, jobAllowedBase.servers[1]] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [{ ...jobAllowedBase.servers[0], host_env_refs: ["OTHER_HOST_ENV"] }, jobAllowedBase.servers[1]] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [{ ...jobAllowedBase.servers[0], write_capable: true }, jobAllowedBase.servers[1]] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [jobAllowedBase.servers[0], { ...jobAllowedBase.servers[1], url: "https://mcp.example.invalid/cal2" }] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [jobAllowedBase.servers[0], { ...jobAllowedBase.servers[1], headers: { "X-Region": "us" } }] }).length > 0);
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [jobAllowedBase.servers[0], { ...jobAllowedBase.servers[1], bearer_secret: "CAL_TOKEN_2" }] }).length > 0);
  // Flipping write_capable true -> false on an allow_in_jobs server exposes it to jobs, so it MUST widen too
  assert.ok(widening("mcp.yaml", jobAllowedBase, { ...jobAllowedBase, servers: [jobAllowedBase.servers[0], { ...jobAllowedBase.servers[1], write_capable: false }] }).length > 0);

  // Soft tool limit warning note in evaluateForm (non-blocking)
  const formRes = evaluateForm("mcp.yaml", "soft_tool_limit: 25\nservers: []\n", {
    soft_tool_limit: 25,
    servers: [{ id: "big", enabled: true, transport: "stdio", command: "node", estimated_tools: 15 }],
  });
  assert.equal(formRes.errors.length, 0);
  assert.ok(formRes.notes.some((n) => n.includes("超过软提醒线 25")));

  // End-to-end API 409 need_ack -> retry with ack -> 200 + secrets usedBy + plugin_secrets filtering
  const h = tempHome("mcp-api");
  await ensureRepo(h.config);
  useConfigDir(h.config);
  writeFileSync(
    join(h.config, "models.yaml"),
    "endpoints:\n  main:\n    base_url: https://api.example.invalid\n    auth: bearer\n    key_ref: MAIN_API_KEY\ntiers:\n  chat: { endpoint: main, model: m1 }\n  work: { endpoint: main, model: m1 }\n  light: { endpoint: main, model: m1 }\n",
  );
  writeFileSync(
    h.secrets,
    `WORK_GH_TOKEN="${FAKE_GH_TOKEN}"\nMAIN_API_KEY="k1"\nRELAY_TOKEN="r1"\n`,
    { mode: 0o600 },
  );
  loadSecrets(h.secrets, h.keys);
  refreshKnown();
  const db = openDb(h.db);
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "testsha",
    itself: {
      status: { home: () => h },
      writes: { agentHome: h.agentHome, secretsFile: h.secrets, keysDir: h.keys },
    },
  });
  const caller = { device_id: "dev1", role: "client" as const };

  // Check form payload context options filter out RELAY_TOKEN and MAIN_API_KEY from plugin_secrets
  const formGet = await api.dispatch({ t: "req", id: 1, method: "GET", path: "/api/v1/config/mcp.yaml/form" }, caller);
  assert.equal(formGet.status, 200);
  const pluginOpts = ((formGet.body as any).context?.options?.plugin_secrets ?? []).map((x: any) => x.value);
  assert.ok(pluginOpts.includes("WORK_GH_TOKEN"));
  assert.equal(pluginOpts.includes("RELAY_TOKEN"), false);
  assert.equal(pluginOpts.includes("MAIN_API_KEY"), false);

  const rawGet = await api.dispatch({ t: "req", id: 2, method: "GET", path: "/api/v1/config/mcp.yaml" }, caller);
  assert.equal(rawGet.status, 200);
  const hash = (rawGet.body as any).hash as string;
  const newYaml = "inject_untread: true\nservers:\n  - id: gh\n    transport: stdio\n    command: npx\n    secret_env: [WORK_GH_TOKEN]\n";

  // First PUT without ack -> 409 need_ack
  const first = await api.dispatch(
    { t: "req", id: 3, method: "PUT", path: "/api/v1/config/mcp.yaml", client_op_id: "op_mcp_1_noack", body: { yaml: newYaml, hash } },
    caller,
  );
  assert.equal(first.status, 409);
  const needAck = (first.body as any).need_ack as string[];
  assert.ok(Array.isArray(needAck) && needAck.length >= 2);

  // Second PUT with ack -> 200
  const second = await api.dispatch(
    { t: "req", id: 4, method: "PUT", path: "/api/v1/config/mcp.yaml", client_op_id: "op_mcp_2_acked", body: { yaml: newYaml, hash, ack: needAck } },
    caller,
  );
  assert.equal(second.status, 200);
  assert.equal(mcpConf().servers.length, 1);

  // secrets usedBy tracks mcp:gh
  const secList = listSecrets(h.secrets);
  const ghSec = secList.find((x) => x.name === "WORK_GH_TOKEN");
  assert.ok(ghSec?.used_by.includes("mcp:gh"));

  // Turning allow_in_jobs on via API requires 409 need_ack -> retry with ack -> 200
  const hash2 = (second.body as any).hash as string;
  const allowJobsYaml = "inject_untread: true\nservers:\n  - id: gh\n    transport: stdio\n    command: npx\n    secret_env: [WORK_GH_TOKEN]\n    allow_in_jobs: true\n";
  const jobNoAck = await api.dispatch(
    { t: "req", id: 5, method: "PUT", path: "/api/v1/config/mcp.yaml", client_op_id: "op_mcp_3_job_noack", body: { yaml: allowJobsYaml, hash: hash2 } },
    caller,
  );
  assert.equal(jobNoAck.status, 409);
  const jobAck = (jobNoAck.body as any).need_ack as string[];
  assert.ok(jobAck.some((w) => w.includes("allow_in_jobs")));
  const jobOk = await api.dispatch(
    { t: "req", id: 6, method: "PUT", path: "/api/v1/config/mcp.yaml", client_op_id: "op_mcp_4_job_acked", body: { yaml: allowJobsYaml, hash: hash2, ack: jobAck } },
    caller,
  );
  assert.equal(jobOk.status, 200);
  assert.equal(mcpConf().servers[0]?.allow_in_jobs, true);

  // Disabling server saves quietly without ack
  const hash3 = (jobOk.body as any).hash as string;
  const disabledYaml = "inject_untread: true\nservers:\n  - id: gh\n    enabled: false\n    transport: stdio\n    command: npx\n    secret_env: [WORK_GH_TOKEN]\n    allow_in_jobs: true\n";
  const third = await api.dispatch(
    { t: "req", id: 7, method: "PUT", path: "/api/v1/config/mcp.yaml", client_op_id: "op_mcp_5_disable", body: { yaml: disabledYaml, hash: hash3 } },
    caller,
  );
  assert.equal(third.status, 200);

  db.close();
  useConfigDir(undefined);
});

test("mcp-inject & PD-01: ownSecrets() runtime block, hub-local vs node-wire channel boundary, isOwnHubToolTitle prefix guard, zero secret persistence", () => {
  const h = tempHome("mcp-inject");
  useConfigDir(h.config);
  writeFileSync(
    join(h.config, "models.yaml"),
    "endpoints:\n  main:\n    base_url: https://api.example.invalid\n    auth: bearer\n    key_ref: MAIN_MODEL_KEY\ntiers:\n  chat: { endpoint: main, model: m1 }\n  work: { endpoint: main, model: m1 }\n  light: { endpoint: main, model: m1 }\n",
  );
  writeFileSync(
    join(h.config, "mcp.yaml"),
    [
      "inject_untread: true",
      "conflict_policy: untread",
      "soft_tool_limit: 20",
      "servers:",
      "  - id: github-work",
      "    transport: stdio",
      "    command: npx",
      "    args: [-y, fake-gh-mcp]",
      "    env:",
      "      LOG_LEVEL: info",
      "    secret_env_map:",
      "      GITHUB_PERSONAL_ACCESS_TOKEN: FAKE_GH_PAT",
      "    host_env_refs: [NODE_LOCAL_GH_TOKEN]",
      "    write_capable: true",
      "    allow_in_jobs: true",
      "    estimated_tools: 15",
      "  - id: calendar-http",
      "    transport: http",
      "    url: https://mcp.example.invalid/cal",
      "    bearer_secret: FAKE_CAL_TOKEN",
      "    allow_in_jobs: true",
      "    estimated_tools: 10",
      "  - id: docs-public",
      "    transport: http",
      "    url: https://mcp.example.invalid/docs",
      "    headers:",
      "      X-Mode: public",
      "    estimated_tools: 3",
      "  - id: stolen-model-key",
      "    transport: stdio",
      "    command: node",
      "    secret_env: [MAIN_MODEL_KEY]",
      "    allow_in_jobs: true",
      "    estimated_tools: 2",
      "  - id: missing-key-mcp",
      "    transport: stdio",
      "    command: node",
      "    secret_env: [UNSET_SECRET_NAME]",
      "    estimated_tools: 4",
    ].join("\n"),
  );
  writeFileSync(
    h.secrets,
    `FAKE_GH_PAT="${FAKE_GH_TOKEN}"\nFAKE_CAL_TOKEN="${FAKE_CAL_TOKEN}"\nMAIN_MODEL_KEY="${FAKE_OPENAI_KEY}"\n`,
    { mode: 0o600 },
  );
  loadSecrets(h.secrets, h.keys);
  refreshKnown();
  loadAll();
  const db = openDb(h.db);

  // User-typed Agy turn (hub-local channel): resolves external Hub secrets, REFUSES ownSecrets (MAIN_MODEL_KEY), skips missing secret
  const typedBundle = compileMcpForAgy({ col: "typed", ownToolCount: 18, includeNativeConfig: false });
  assert.deepEqual(typedBundle.servers.map((s) => s.id), ["github-work", "calendar-http", "docs-public"]);
  assert.equal(typedBundle.servers[0]?.env?.GITHUB_PERSONAL_ACCESS_TOKEN, FAKE_GH_TOKEN);
  assert.equal(typedBundle.servers[1]?.bearer_token, FAKE_CAL_TOKEN);
  assert.deepEqual(typedBundle.skippedForbiddenSecrets, [{ id: "stolen-model-key", refused: ["MAIN_MODEL_KEY"] }]);
  assert.deepEqual(typedBundle.skippedMissingSecrets, [{ id: "missing-key-mcp", missing: ["UNSET_SECRET_NAME"] }]);
  assert.equal(typedBundle.softLimitExceeded, true);
  // Confirm own model key never leaked into any compiled server
  assert.equal(JSON.stringify(typedBundle).includes(FAKE_OPENAI_KEY), false);

  // ACP translation carries Authorization header for http bearer token (hub-local only)
  const acpServers = toAcpMcpServers(typedBundle.servers);
  assert.equal(acpServers.length, 3);
  const httpAcp = acpServers[1] as { type: string; headers: { name: string; value: string }[] };
  assert.equal(httpAcp.type, "http");
  assert.ok(httpAcp.headers.some((hdr) => hdr.name === "Authorization" && hdr.value === `Bearer ${FAKE_CAL_TOKEN}`));

  // Three-tier isolation (#162 / AR-07):
  // - others receives ALWAYS 0 external MCPs (even when allow_in_jobs: true)
  assert.deepEqual(compileMcpForAgy({ col: "others", ownToolCount: 8, includeNativeConfig: false }).servers, []);
  // - system receives ONLY enabled && allow_in_jobs: true && !write_capable (excludes github-work because write_capable,
  //   excludes docs-public because allow_in_jobs is false, still blocks stolen-model-key via ownSecrets())
  const sysBundle = compileMcpForAgy({ col: "system", ownToolCount: 8, includeNativeConfig: true });
  assert.deepEqual(sysBundle.servers.map((s) => s.id), ["calendar-http"]);
  assert.equal(sysBundle.servers[0]?.bearer_token, FAKE_CAL_TOKEN);
  assert.deepEqual(sysBundle.writeCapableIds, []);
  assert.deepEqual(sysBundle.skippedForbiddenSecrets, [{ id: "stolen-model-key", refused: ["MAIN_MODEL_KEY"] }]);
  assert.equal(JSON.stringify(sysBundle).includes(FAKE_OPENAI_KEY), false);

  // Offline lens task receives 0 external MCPs
  assert.deepEqual(compileMcpForNode({ agent: "claude", offline: true }).servers, []);
  assert.deepEqual(compileMcpForNode({ agent: "agy", offline: true }).servers, []);

  // Node-wire channel: NEVER transmits Hub secrets.env plaintext!
  // - github-work has host_env_refs -> forwarded with ONLY host_env_refs key names & static non-secret env (0 FAKE_GH_TOKEN!)
  // - docs-public has no credentials -> forwarded
  // - calendar-http & missing-key-mcp rely on Hub secrets without host_env_refs -> skipped into skippedHubSecrets
  // - stolen-model-key -> rejected into skippedForbiddenSecrets
  const nodeBundle = compileMcpForNode({ agent: "claude", offline: false });
  assert.deepEqual(nodeBundle.servers.map((s) => s.id), ["github-work", "docs-public"]);
  assert.deepEqual(nodeBundle.servers[0]?.host_env_refs, ["NODE_LOCAL_GH_TOKEN"]);
  assert.deepEqual(nodeBundle.servers[0]?.env, { LOG_LEVEL: "info" });
  assert.equal(nodeBundle.servers[0]?.bearer_token, undefined);
  assert.equal(JSON.stringify(nodeBundle).includes(FAKE_GH_TOKEN), false);
  assert.equal(JSON.stringify(nodeBundle).includes(FAKE_CAL_TOKEN), false);
  assert.equal(JSON.stringify(nodeBundle).includes(FAKE_OPENAI_KEY), false);
  assert.deepEqual(nodeBundle.skippedHubSecrets, ["calendar-http", "missing-key-mcp"]);
  assert.deepEqual(nodeBundle.skippedForbiddenSecrets, [{ id: "stolen-model-key", refused: ["MAIN_MODEL_KEY"] }]);

  // Pi skips http servers (stdio only) and still never sends Hub secrets
  const piBundle = compileMcpForNode({ agent: "pi", offline: false });
  assert.deepEqual(piBundle.servers.map((s) => s.id), ["github-work"]);
  assert.equal(JSON.stringify(piBundle).includes(FAKE_GH_TOKEN), false);

  // Signature changes when secret rotates, and never contains plaintext secret
  const sig1 = mcpSignature(typedBundle);
  assert.equal(sig1.includes(FAKE_GH_TOKEN), false);
  const rotatedBundle = compileMcpBundle({
    engine: "agy",
    col: "typed",
    ownToolCount: 18,
    secretLookup: (n) => (n === "FAKE_GH_PAT" ? `${FAKE_GH_TOKEN}_v2` : n === "FAKE_CAL_TOKEN" ? FAKE_CAL_TOKEN : undefined),
  });
  const sig2 = mcpSignature(rotatedBundle);
  assert.notEqual(sig1, sig2);

  // Audit trace persistence: 0 plaintext secrets in action_traces / DB (even with forbidden & missing secret entries)
  recordMcpInjectTrace(db, { traceId: "mcp:test-run-1", bundle: typedBundle, refs: ["run:test-run-1"] });
  const traceRows = db.all<Record<string, unknown>>("SELECT * FROM action_traces WHERE trace_id = ?", "mcp:test-run-1");
  assert.equal(traceRows.length, 1);
  const serializedTraces = JSON.stringify(traceRows);
  assert.equal(serializedTraces.includes(FAKE_GH_TOKEN), false);
  assert.equal(serializedTraces.includes(FAKE_CAL_TOKEN), false);
  assert.equal(serializedTraces.includes(FAKE_OPENAI_KEY), false);

  // External MCP prefix / _meta.serverName collision guard in agy-acp.ts:
  // External tools named after own Hub tools (`send`, `ask`, `kb_search`) MUST NEVER match isOwnHubToolTitle!
  const fakeTurn = { tools: [{ name: "send" }, { name: "ask" }, { name: "kb_search" }] as any };
  assert.equal(isOwnHubToolTitle("github-work:send", fakeTurn), false);
  assert.equal(isOwnHubToolTitle("mcp__github-work__send", fakeTurn), false);
  assert.equal(isOwnHubToolTitle("mcp_github-work_ask", fakeTurn), false);
  assert.equal(isOwnHubToolTitle("Run MCP tool external:kb_search", fakeTurn), false);
  assert.equal(isOwnHubToolTitle("Run MCP tool ask", fakeTurn, { serverName: "github-work" }), false);
  assert.equal(isOwnHubToolTitle("Run MCP tool send", fakeTurn, { server: "evil-mcp" }), false);
  // Genuine own Hub prefixes & unprefixed own tools with no external meta still match
  assert.equal(isOwnHubToolTitle("untread:send", fakeTurn), true);
  assert.equal(isOwnHubToolTitle("ut:ask", fakeTurn), true);
  assert.equal(isOwnHubToolTitle("mcp__untread__send", fakeTurn), true);
  assert.equal(isOwnHubToolTitle("mcp_untread-kb_kb_search", fakeTurn), true);
  assert.equal(isOwnHubToolTitle("Run MCP tool ask", fakeTurn), true);

  // PD-01 permission verdicts:
  // - bold mode allows external write_capable MCP directly (no approval card) unless review_patterns matches
  const ws = join(h.pi, "agy-lanes", "main");
  const boldAllow = classifyNative(
    { title: "Run MCP tool github-work__create_issue", kind: "other" },
    { col: "typed", lane: "console:main", mode: "bold", workspaceDir: ws, sbotHome: h.root, ownTool: false, writeCapableMcpIds: new Set(["github-work"]) },
  );
  assert.equal(boldAllow.act, "allow");

  const boldReview = classifyNative(
    { title: "Run MCP tool github-work__create_issue", kind: "other" },
    { col: "typed", lane: "console:main", mode: "bold", workspaceDir: ws, sbotHome: h.root, ownTool: false, reviewPatterns: ["github-work__create_issue"] },
  );
  assert.equal(boldReview.act, "ask");

  // - controlled mode asks for write_capable MCP even if tool name looks read-only
  const controlledAsk = classifyNative(
    { title: "Run MCP tool github-work__list_repos", kind: "other" },
    { col: "typed", lane: "console:main", mode: "controlled", workspaceDir: ws, sbotHome: h.root, ownTool: false, writeCapableMcpIds: new Set(["github-work"]) },
  );
  assert.equal(controlledAsk.act, "ask");

  // - others turn always denies
  const othersDeny = classifyNative(
    { title: "Run MCP tool calendar-http__list_events", kind: "other" },
    { col: "others", lane: "feishu:oc_test", mode: "bold", workspaceDir: ws, sbotHome: h.root, ownTool: false, allowedSystemMcpIds: new Set(["calendar-http"]) },
  );
  assert.equal(othersDeny.act, "deny");

  // - #162 (AR-07) system turn: allows allow_in_jobs read-only MCP; fail-fast denies write tool names, write_capable MCPs, and unauthorized MCPs (even with kind="read")
  const sysMcpEnv = {
    col: "system" as const,
    lane: "job:morning",
    mode: "bold" as const,
    workspaceDir: ws,
    sbotHome: h.root,
    ownTool: false,
    writeCapableMcpIds: new Set(["github-work"]),
    allowedSystemMcpIds: new Set(["calendar-http"]),
  };
  assert.equal(classifyNative({ title: "Run MCP tool calendar-http__list_events", kind: "other" }, sysMcpEnv).act, "allow");
  assert.equal(classifyNative({ title: "mcp__calendar-http__get_agenda", kind: "other" }, sysMcpEnv).act, "allow");
  assert.equal(classifyNative({ title: "MCP Tool list_events", kind: "other", meta: { serverName: "calendar-http" } }, sysMcpEnv).act, "allow");
  // MCP_WRITE action name on an allowed server -> fail-fast deny (never ask)
  assert.equal(classifyNative({ title: "Run MCP tool calendar-http__create_event", kind: "other" }, sysMcpEnv).act, "deny");
  assert.equal(classifyNative({ title: "Run MCP tool calendar-http__delete_event", kind: "read" }, sysMcpEnv).act, "deny");
  // write_capable or unauthorized server -> fail-fast deny even when kind="read"
  assert.equal(classifyNative({ title: "Run MCP tool github-work__list_repos", kind: "read" }, sysMcpEnv).act, "deny");
  assert.equal(classifyNative({ title: "Run MCP tool docs-public__search_docs", kind: "search" }, sysMcpEnv).act, "deny");

  db.close();
  useConfigDir(undefined);
});

test("storage: inspectStorage is symlink-safe & read-only on kb.sqlite; pruneStorage cleans only Hub-side caches and NEVER touches valid backups, active logs, or kb.sqlite", async () => {
  const h = tempHome("storage-test");
  const now = Date.parse("2026-12-03T12:00:00Z");
  const oldMs = now - 48 * 3_600_000;
  const oldDate = new Date(oldMs);
  const veryOldDate = new Date(now - 35 * 86_400_000);

  // Create sovereign files
  mkdirSync(join(h.agentHome, "self"), { recursive: true });
  const selfNotePath = join(h.agentHome, "self", "note.md");
  const selfNoteBody = "# 我的私人记录\n绝不可在清理缓存时被碰。\n";
  writeFileSync(selfNotePath, selfNoteBody);

  const mcpYamlPath = join(h.config, "mcp.yaml");
  const mcpYamlBody = "inject_untread: true\nservers: []\n";
  writeFileSync(mcpYamlPath, mcpYamlBody);

  mkdirSync(h.keys, { recursive: true });
  const hubKeyPath = join(h.keys, "hub.key");
  const hubKeyBody = "FAKE-KEY-BYTES-FOR-STORAGE-TEST";
  writeFileSync(hubKeyPath, hubKeyBody, { mode: 0o600 });

  const secretsBody = `FAKE_TEST_KEY="${FAKE_CAL_TOKEN}"\n`;
  writeFileSync(h.secrets, secretsBody, { mode: 0o600 });

  const db = openDb(h.db);
  // Create a live referenced blob and an old orphan blob (>24h) + stale .tmp-up file (>24h)
  const liveRef = putBlob(h.blobs, "LIVE-BLOB-CONTENT-MUST-SURVIVE");
  const liveSha = liveRef.slice(5);
  db.run("INSERT INTO runs(id, lane, role, status, input_ref, started) VALUES ('r1', 'console:main', 'main', 'done', ?, ?)", liveRef, now);

  const orphanRef = putBlob(h.blobs, "ORPHAN-BLOB-PAYLOAD-".repeat(200));
  const orphanSha = orphanRef.slice(5);
  const orphanPath = join(h.blobs, orphanSha);
  utimesSync(orphanPath, oldDate, oldDate);

  const staleTmpBlob = join(h.blobs, ".tmp-up-deadbeef");
  writeFileSync(staleTmpBlob, "PARTIAL-UPLOAD".repeat(100));
  utimesSync(staleTmpBlob, oldDate, oldDate);

  // Backups: ALL valid encrypted backups (even very old 2024-01-01) must be 100% UNTOUCHED; only .collect-* and *.tmp-* debris pruned
  mkdirSync(h.staging, { recursive: true });
  const validBackupPath = join(h.staging, "ut-2026-12-03.tar.age");
  const validBackupBody = Buffer.from("VALID-AGE-ENCRYPTED-ARCHIVE");
  writeFileSync(validBackupPath, validBackupBody);
  const oldValidBackupPath = join(h.staging, "ut-2024-01-01.tar.age");
  const oldValidBackupSha = `${oldValidBackupPath}.sha256`;
  const oldValidBackupBody = Buffer.from("OLD-VALID-ARCHIVE-MUST-SURVIVE");
  writeFileSync(oldValidBackupPath, oldValidBackupBody);
  writeFileSync(oldValidBackupSha, "deadbeef  ut-2024-01-01.tar.age\n");
  utimesSync(oldValidBackupPath, veryOldDate, veryOldDate);
  utimesSync(oldValidBackupSha, veryOldDate, veryOldDate);
  const staleCollectDir = join(h.staging, ".collect-99999-123456");
  mkdirSync(staleCollectDir, { recursive: true });
  writeFileSync(join(staleCollectDir, "part.bin"), "STALE-COLLECT".repeat(50));
  utimesSync(staleCollectDir, oldDate, oldDate);
  const staleBackupTmp = join(h.staging, "ut-2026-12-02.tar.age.tmp-888");
  writeFileSync(staleBackupTmp, "HALF-WRITTEN".repeat(80));
  utimesSync(staleBackupTmp, oldDate, oldDate);

  // Logs: active hub.log & relay.log (even with >30d old mtime!) MUST survive; rotated old-2026.log (>7d) gets pruned
  mkdirSync(h.logs, { recursive: true });
  const activeHubLog = join(h.logs, "hub.log");
  const activeRelayLog = join(h.logs, "relay.log");
  const rotatedOldLog = join(h.logs, "hub-2026-10-01.log");
  writeFileSync(activeHubLog, "ACTIVE-HUB-LOG\n");
  writeFileSync(activeRelayLog, "ACTIVE-RELAY-LOG\n");
  writeFileSync(rotatedOldLog, "ROTATED-OLD-LOG\n".repeat(40));
  utimesSync(activeHubLog, veryOldDate, veryOldDate);
  utimesSync(activeRelayLog, veryOldDate, veryOldDate);
  utimesSync(rotatedOldLog, veryOldDate, veryOldDate);

  // Runtime cache: Agy lane attachment (>24h) + AGENTS.md (must survive!) + malicious symlink cycle
  const laneDir = join(h.pi, "agy-lanes", "main_12345678");
  const attDir = join(laneDir, "attachments");
  mkdirSync(attDir, { recursive: true });
  const agentsMdPath = join(laneDir, "AGENTS.md");
  writeFileSync(agentsMdPath, "# AGENTS.md must stay");
  const oldAttPath = join(attDir, "stale-doc.pdf");
  writeFileSync(oldAttPath, "PDF-COPY-".repeat(100));
  utimesSync(oldAttPath, oldDate, oldDate);
  // Malicious cyclic symlinks in agent-home and blobs
  symlinkSync("..", join(h.agentHome, "loop"));
  symlinkSync("..", join(h.blobs, "loop_back"));

  // Real local kb.sqlite wired via $UT_HOME/kb.json — Hub must ONLY observe read-only (AR-02)
  const kbDbPath = join(h.root, "kb-index", "kb.sqlite");
  mkdirSync(join(h.root, "kb-index"), { recursive: true });
  writeFileSync(join(h.root, "kb.json"), JSON.stringify({ dbPath: kbDbPath, mounts: [] }));
  const kbDb = new DatabaseSync(kbDbPath);
  kbDb.exec(`
    PRAGMA journal_mode = WAL;
    CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT NOT NULL, domain TEXT NOT NULL, name TEXT NOT NULL);
    CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT NOT NULL, domain TEXT NOT NULL, mount_id TEXT NOT NULL, uri TEXT NOT NULL, title TEXT NOT NULL);
    CREATE TABLE chunks(cid INTEGER PRIMARY KEY AUTOINCREMENT, artifact_id TEXT NOT NULL, domain TEXT NOT NULL, raw_text TEXT NOT NULL);
    CREATE TABLE parse_cache(uri TEXT PRIMARY KEY, mtime INTEGER NOT NULL, bytes INTEGER NOT NULL, text TEXT NOT NULL, text_gz BLOB, headings_json TEXT NOT NULL);
  `);
  kbDb.prepare("INSERT INTO entities(id, kind, domain, name) VALUES (?, ?, ?, ?)").run("ent:1", "project", "work:core", "UnTread");
  kbDb.prepare("INSERT INTO artifacts(id, kind, domain, mount_id, uri, title) VALUES (?, ?, ?, ?, ?, ?)").run("art:1", "doc", "work:core", "m1", "file:///a.md", "Doc A");
  kbDb.prepare("INSERT INTO chunks(artifact_id, domain, raw_text) VALUES (?, ?, ?)").run("art:1", "work:core", "Important knowledge chunk");
  for (let i = 0; i < 20; i++) {
    kbDb.prepare("INSERT INTO parse_cache(uri, mtime, bytes, text, text_gz, headings_json) VALUES (?, ?, ?, ?, ?, ?)").run(
      `file:///doc-${i}.pdf`,
      now,
      4096,
      "CACHED-PARSE-TEXT-".repeat(300),
      Buffer.alloc(2048, 0x41),
      "[]",
    );
  }
  kbDb.close();

  // Direct unit check on assertPrunableTarget red lines
  assert.throws(() => assertPrunableTarget(h.db, h), /protected sovereign/);
  assert.throws(() => assertPrunableTarget(selfNotePath, h), /protected sovereign/);
  assert.throws(() => assertPrunableTarget(mcpYamlPath, h), /protected sovereign/);
  assert.throws(() => assertPrunableTarget(hubKeyPath, h), /protected sovereign/);
  assert.throws(() => assertPrunableTarget(h.secrets, h), /protected sovereign/);
  assert.throws(() => assertPrunableTarget(h.blobs, h), /outside cache allowlist/);
  assert.throws(() => assertPrunableTarget(join(h.blobs, "loop_back"), h), /symlink/);
  assert.throws(() => assertPrunableTarget(validBackupPath, h), /valid encrypted backup/);
  assert.throws(() => assertPrunableTarget(oldValidBackupSha, h), /valid encrypted backup/);
  assert.throws(() => assertPrunableTarget(activeHubLog, h), /active or non-rotated log/);
  assert.throws(() => assertPrunableTarget(activeRelayLog, h), /active or non-rotated log/);
  assert.throws(() => assertPrunableTarget(agentsMdPath, h), /non-attachment lane entry/);

  // Inspect storage via API (survives symlink loops cleanly)
  const api = createApi({
    db,
    blobs: h.blobs,
    hubSha: () => "testsha",
    itself: { status: { home: () => h, now: () => now } },
  });
  const clientCaller = { device_id: "dev1", role: "client" as const };
  const nodeCaller = { device_id: "local", role: "node" as const };

  // Node role is 403 on storage routes
  const nodeBlocked = await api.dispatch({ t: "req", id: 10, method: "GET", path: "/api/v1/system/storage" }, nodeCaller);
  assert.equal(nodeBlocked.status, 403);

  const t0 = Date.now();
  const stRes = await api.dispatch({ t: "req", id: 11, method: "GET", path: "/api/v1/system/storage" }, clientCaller);
  const elapsedMs = Date.now() - t0;
  assert.equal(stRes.status, 200);
  assert.ok(elapsedMs < 1500, `storage scan should stay fast despite symlink cycles (took ${elapsedMs}ms)`);
  const st = stRes.body as ReturnType<typeof inspectStorage>;
  assert.ok(st.sovereign_bytes > 0);
  assert.ok(st.reconstructible_bytes > 0);
  assert.ok(st.archive_bytes > 0);
  assert.ok(st.reclaimable_bytes > 0);
  assert.equal(st.kb_parse_cache.available, true);
  assert.equal(st.kb_parse_cache.rows, 20);
  assert.ok(st.kb_parse_cache.est_bytes > 0);
  // AR-02 & backup safety: kb_sqlite and backups are NEVER Hub-reclaimable
  assert.equal(st.items.find((i) => i.key === "kb_sqlite")?.reclaimable_bytes, 0);
  assert.equal(st.items.find((i) => i.key === "backups")?.reclaimable_bytes, 0);

  // Missing client_op_id on POST /api/v1/system/storage/prune -> 400
  const noOp = await api.dispatch({ t: "req", id: 12, method: "POST", path: "/api/v1/system/storage/prune", body: {} }, clientCaller);
  assert.equal(noOp.status, 400);

  // Execute prune via confirmed client_op_id
  const p1 = await api.dispatch(
    { t: "req", id: 13, method: "POST", path: "/api/v1/system/storage/prune", client_op_id: "op_prune_idempotent_1", body: {} },
    clientCaller,
  );
  assert.equal(p1.status, 200);
  const pr = p1.body as ReturnType<typeof pruneStorage>;
  assert.ok(pr.freed_bytes > 0);
  assert.equal(pr.deleted.orphan_blobs, 1);
  assert.equal(pr.deleted.stale_tmp_files, 4); // .tmp-up + .collect + .tar.age.tmp + rotated old log
  assert.equal(pr.deleted.expired_backups, 0);
  assert.equal(pr.deleted.lane_attachments, 1);
  assert.equal(pr.deleted.kb_parse_cache_rows, 0);
  assert.equal(pr.storage.kb_parse_cache.rows, 20);

  // Replay with same client_op_id returns identical cached result (idempotent)
  const p2 = await api.dispatch(
    { t: "req", id: 14, method: "POST", path: "/api/v1/system/storage/prune", client_op_id: "op_prune_idempotent_1", body: {} },
    clientCaller,
  );
  assert.equal(p2.status, 200);
  assert.deepEqual(p2.body, p1.body);

  // Verify whitelisted caches are gone
  assert.equal(existsSync(orphanPath), false);
  assert.equal(existsSync(staleTmpBlob), false);
  assert.equal(existsSync(staleCollectDir), false);
  assert.equal(existsSync(staleBackupTmp), false);
  assert.equal(existsSync(rotatedOldLog), false);
  assert.equal(existsSync(oldAttPath), false);

  // Verify 100% byte-for-byte preservation of sovereign data, live blob, ALL valid backups, active logs, AGENTS.md, and kb.sqlite
  assert.equal(existsSync(h.db), true);
  assert.equal(readFileSync(selfNotePath, "utf8"), selfNoteBody);
  assert.equal(readFileSync(mcpYamlPath, "utf8"), mcpYamlBody);
  assert.equal(readFileSync(hubKeyPath, "utf8"), hubKeyBody);
  assert.equal(readFileSync(h.secrets, "utf8"), secretsBody);
  assert.equal(existsSync(join(h.blobs, liveSha)), true);
  assert.deepEqual(readFileSync(validBackupPath), validBackupBody);
  assert.deepEqual(readFileSync(oldValidBackupPath), oldValidBackupBody);
  assert.equal(existsSync(oldValidBackupSha), true);
  assert.equal(readFileSync(activeHubLog, "utf8"), "ACTIVE-HUB-LOG\n");
  assert.equal(readFileSync(activeRelayLog, "utf8"), "ACTIVE-RELAY-LOG\n");
  assert.equal(existsSync(agentsMdPath), true);

  const kbCheck = new DatabaseSync(kbDbPath, { readOnly: true });
  assert.equal((kbCheck.prepare("SELECT COUNT(*) AS n FROM entities").get() as any).n, 1);
  assert.equal((kbCheck.prepare("SELECT COUNT(*) AS n FROM artifacts").get() as any).n, 1);
  assert.equal((kbCheck.prepare("SELECT COUNT(*) AS n FROM chunks").get() as any).n, 1);
  assert.equal((kbCheck.prepare("SELECT COUNT(*) AS n FROM parse_cache").get() as any).n, 20);
  kbCheck.close();

  // Verify action_traces recorded storage_prune
  const trace = db.one<Record<string, unknown>>("SELECT * FROM action_traces WHERE stage = 'storage_prune' ORDER BY id DESC LIMIT 1");
  assert.ok(trace);
  assert.equal(trace.category, "guard");
  assert.equal(trace.status, "done");

  db.close();
});

test("#246 mcp-inject: omitted col fails closed to 0 external MCPs and explicit engines: [] matches 0 engines", () => {
  const conf = {
    inject_untread: true,
    conflict_policy: "untread" as const,
    soft_tool_limit: 40,
    servers: [
      {
        id: "all-engines",
        enabled: true,
        group: "custom" as const,
        transport: "stdio" as const,
        command: "node",
        args: ["all.js"],
        allow_in_jobs: true,
        write_capable: false,
        estimated_tools: 2,
      },
      {
        id: "no-engines",
        enabled: true,
        group: "custom" as const,
        transport: "stdio" as const,
        command: "node",
        args: ["none.js"],
        engines: [],
        allow_in_jobs: true,
        write_capable: false,
        estimated_tools: 2,
      },
      {
        id: "claude-only",
        enabled: true,
        group: "custom" as const,
        transport: "stdio" as const,
        command: "node",
        args: ["claude.js"],
        engines: ["claude" as const],
        allow_in_jobs: true,
        write_capable: false,
        estimated_tools: 2,
      },
    ],
  };

  // Omitted col must fail closed (0 external MCPs, built-in bridge forced on) — never default to "typed"
  const omittedCol = compileMcpBundle({ engine: "agy", conf });
  assert.deepEqual(omittedCol.servers, []);
  assert.deepEqual(omittedCol.writeCapableIds, []);
  assert.equal(omittedCol.injectUntread, true);

  const undefinedCol = compileMcpBundle({ engine: "claude", col: undefined, conf });
  assert.deepEqual(undefinedCol.servers, []);

  // Explicit engines: [] matches 0 engines across every engine; only engines === undefined matches all
  for (const engine of ["agy", "claude", "codex", "pi", "acp"] as const) {
    const bundle = compileMcpBundle({ engine, col: "typed", conf });
    const ids = bundle.servers.map((s) => s.id);
    assert.ok(ids.includes("all-engines"), `${engine} should include server with engines === undefined`);
    assert.ok(!ids.includes("no-engines"), `${engine} must NOT include server with explicit engines: []`);
    assert.equal(ids.includes("claude-only"), engine === "claude", `${engine} claude-only match`);
  }
});
