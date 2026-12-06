// Comprehensive tests for one-shot MCP connectivity testing & HTTP hygiene (hub/src/runner/mcp-test.ts):
// - Mock stdio MCP server (initialize + tools/list, stripped env, host_env_refs + non-own secrets, never calls tools/call)
// - Stdio timeout + child termination + secret masking in stderr/errors
// - Own-secret refusal guard (RELAY_TOKEN, FEISHU_*, UT_*)
// - Mock local HTTP MCP server (Streamable HTTP JSON, Streamable HTTP SSE, Legacy SSE, 401 echo secret masking, timeout)
// - Cross-origin redirect refusal (sameOriginFetch) + same-origin redirect pass-through
// - ownHeadersOnly stripping custom headers on cross-origin calls
// - createRefreshDedupingFetch deduplicating concurrent OAuth refresh_token calls with cloned response bodies
import assert from "node:assert/strict";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import process from "node:process";
import { test } from "node:test";
import "./helpers.ts";
import { McpTestRes } from "../../protocol/api/diagnostics.ts";
import {
  createRefreshDedupingFetch,
  ownHeadersOnly,
  sameOriginFetch,
  testMcpServer,
  type FetchLike,
} from "../src/runner/mcp-test.ts";

// Dynamically constructed test tokens so scripts/leak-guard.sh stays clean.
const FAKE_BEARER = ["tok", "McpHttpBearerSecret9876543210"].join("_");
const FAKE_STDIO_SECRET = ["sec", "StdioResolvedToken1234567890"].join("_");
const FAKE_HOST_REF_VAL = ["ref", "AllowedHostEnvValue55667788"].join("_");
const FAKE_CUSTOM_HDR = ["hdr", "CustomSecretHeaderValue9988"].join("_");

async function readBody(req: IncomingMessage): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  return Buffer.concat(chunks).toString("utf8");
}

async function withHttpServer(
  handler: (req: IncomingMessage, res: ServerResponse) => void | Promise<void>,
  fn: (baseUrl: string) => Promise<void>,
): Promise<void> {
  const server = createServer((req, res) => {
    void Promise.resolve(handler(req, res)).catch(() => {
      if (!res.headersSent) res.writeHead(500);
      res.end();
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;
  try {
    await fn(`http://127.0.0.1:${port}`);
  } finally {
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
}

test("stdio MCP server: stripped env, resolved non-own secrets + host_env_refs, initialize + tools/list only", async () => {
  const mockServerScript = `
    const rl = require("node:readline").createInterface({ input: process.stdin });
    rl.on("line", (line) => {
      const msg = JSON.parse(line);
      if (msg.method === "initialize") {
        // Assert Hub-internal secrets were stripped while configured env/secrets arrived
        if (process.env.UT_INTERNAL_SECRET || process.env.RELAY_TOKEN || process.env.FEISHU_APP_SECRET) {
          process.stderr.write("leaked forbidden env");
          process.exit(2);
        }
        if (
          process.env.STATIC_FLAG !== "yes" ||
          process.env.MAPPED_TOKEN !== ${JSON.stringify(FAKE_STDIO_SECRET)} ||
          process.env.ALLOWED_HOST_REF !== ${JSON.stringify(FAKE_HOST_REF_VAL)}
        ) {
          process.stderr.write("missing expected env");
          process.exit(3);
        }
        process.stdout.write(JSON.stringify({
          jsonrpc: "2.0",
          id: msg.id,
          result: { protocolVersion: "2025-03-26", capabilities: { tools: {} }, serverInfo: { name: "mock-stdio", version: "1.0" } }
        }) + "\\n");
        return;
      }
      if (msg.method === "tools/list") {
        process.stdout.write(JSON.stringify({
          jsonrpc: "2.0",
          id: msg.id,
          result: {
            tools: [
              { name: "repo_search", description: "Search repo" },
              { name: "issue_list", description: "List issues" }
            ]
          }
        }) + "\\n");
        return;
      }
      if (msg.method === "tools/call") {
        process.stderr.write("ERROR: testMcpServer must NEVER invoke tools/call");
        process.exit(99);
      }
    });
  `;

  const result = await testMcpServer(
    {
      id: "mock-stdio",
      transport: "stdio",
      command: process.execPath,
      args: ["-e", mockServerScript],
      env: { STATIC_FLAG: "yes" },
      secret_env_map: { MAPPED_TOKEN: "WORK_MCP_TOKEN" },
      host_env_refs: ["ALLOWED_HOST_REF"],
    },
    {
      secretLookup: (name) => (name === "WORK_MCP_TOKEN" ? FAKE_STDIO_SECRET : undefined),
      hostEnv: {
        PATH: process.env.PATH,
        UT_INTERNAL_SECRET: "must_never_leak",
        RELAY_TOKEN: "must_never_leak_relay",
        FEISHU_APP_SECRET: "must_never_leak_feishu",
        ALLOWED_HOST_REF: FAKE_HOST_REF_VAL,
      },
      ownSecretNames: new Set(["RELAY_TOKEN", "FEISHU_APP_SECRET"]),
    },
  );

  assert.equal(result.ok, true, result.error);
  assert.equal(result.server_id, "mock-stdio");
  assert.equal(result.stage, "done");
  assert.equal(result.tool_count, 2);
  assert.deepEqual(result.tools, ["repo_search", "issue_list"]);
  assert.equal(result.error, undefined);
  assert.ok(result.latency_ms >= 0);
  McpTestRes.parse(result);
});

test("stdio MCP server: timeout kills child promptly and masks secrets echoed in stderr", async () => {
  // 1) Hanging child -> timed out and killed cleanly
  const hangStart = Date.now();
  const hangRes = await testMcpServer(
    {
      id: "hang-stdio",
      transport: "stdio",
      command: process.execPath,
      args: ["-e", "setInterval(() => {}, 10000);"],
    },
    { timeoutMs: 250 },
  );
  const hangElapsed = Date.now() - hangStart;
  assert.equal(hangRes.ok, false);
  assert.equal(hangRes.stage, "initialize");
  assert.match(hangRes.error ?? "", /timed out/i);
  assert.ok(hangElapsed < 3000, `timed out stdio test should terminate child quickly (took ${hangElapsed}ms)`);
  McpTestRes.parse(hangRes);

  // 2) Failing child echoing secret to stderr -> secret MUST be masked in result.error
  const crashRes = await testMcpServer(
    {
      id: "crash-stdio",
      transport: "stdio",
      command: process.execPath,
      args: [
        "-e",
        "process.stderr.write('auth failed with ' + process.env.EXT_TOKEN + ' and Bearer ' + process.env.EXT_TOKEN); process.exit(1);",
      ],
      secret_env: ["EXT_TOKEN"],
    },
    {
      secretLookup: (name) => (name === "EXT_TOKEN" ? FAKE_STDIO_SECRET : undefined),
      ownSecretNames: new Set(["RELAY_TOKEN"]),
    },
  );
  assert.equal(crashRes.ok, false);
  assert.equal(crashRes.error?.includes(FAKE_STDIO_SECRET), false, "error must mask secret env values echoed on stderr");
  assert.match(crashRes.error ?? "", /\*\*\*|\[redacted\]/);
});

test("own-secret guard refuses Hub-owned secret references and UT_/SBOT_ host_env_refs", async () => {
  const own = new Set(["RELAY_TOKEN", "FEISHU_APP_SECRET", "OPENAI_API_KEY"]);

  const r1 = await testMcpServer(
    { id: "bad-1", transport: "stdio", command: process.execPath, secret_env: ["RELAY_TOKEN"] },
    { ownSecretNames: own },
  );
  assert.equal(r1.ok, false);
  assert.equal(r1.stage, "validate");
  assert.match(r1.error ?? "", /RELAY_TOKEN/);

  const r2 = await testMcpServer(
    { id: "bad-2", transport: "http", url: "http://127.0.0.1:9/mcp", bearer_secret: "FEISHU_APP_SECRET" },
    { ownSecretNames: own },
  );
  assert.equal(r2.ok, false);
  assert.equal(r2.stage, "validate");
  assert.match(r2.error ?? "", /FEISHU_APP_SECRET/);

  const r3 = await testMcpServer(
    { id: "bad-3", transport: "stdio", command: process.execPath, host_env_refs: ["UT_TOOL_TOKEN"] },
    { ownSecretNames: own },
  );
  assert.equal(r3.ok, false);
  assert.equal(r3.stage, "validate");
  assert.match(r3.error ?? "", /UT_TOOL_TOKEN/);

  const r4 = await testMcpServer(
    { id: "bad-4", transport: "http", url: "http://user:pass@127.0.0.1:9/mcp" },
    { ownSecretNames: own },
  );
  assert.equal(r4.ok, false);
  assert.equal(r4.stage, "validate");
  assert.equal(r4.error?.includes("pass"), false);
});

test("local HTTP MCP server: Streamable HTTP JSON, Streamable HTTP SSE, Legacy SSE, 401 secret masking, and timeout", async () => {
  let toolCallCount = 0;
  let sseStreamRes: ServerResponse | null = null;

  await withHttpServer(
    async (req, res) => {
      const url = new URL(req.url ?? "/", "http://127.0.0.1");

      // 1) Streamable HTTP JSON endpoint
      if (url.pathname === "/mcp" && req.method === "POST") {
        assert.equal(req.headers.authorization, `Bearer ${FAKE_BEARER}`);
        assert.equal(req.headers["x-custom-secret"], FAKE_CUSTOM_HDR);
        const body = JSON.parse(await readBody(req)) as { id?: number; method: string };
        if (body.method === "tools/call") toolCallCount += 1;
        if (body.method === "initialize") {
          res.writeHead(200, { "content-type": "application/json", "mcp-session-id": "sess_123" });
          res.end(JSON.stringify({ jsonrpc: "2.0", id: body.id, result: { capabilities: { tools: {} } } }));
          return;
        }
        if (body.method === "notifications/initialized") {
          res.writeHead(202);
          res.end();
          return;
        }
        if (body.method === "tools/list") {
          assert.equal(req.headers["mcp-session-id"], "sess_123");
          res.writeHead(200, { "content-type": "application/json" });
          res.end(
            JSON.stringify({
              jsonrpc: "2.0",
              id: body.id,
              result: { tools: [{ name: "calendar_read" }, { name: "notes_query" }] },
            }),
          );
          return;
        }
      }

      // 2) Streamable HTTP returning text/event-stream frames
      if (url.pathname === "/mcp-stream" && req.method === "POST") {
        const body = JSON.parse(await readBody(req)) as { id?: number; method: string };
        if (body.method === "notifications/initialized") {
          res.writeHead(202);
          res.end();
          return;
        }
        res.writeHead(200, { "content-type": "text/event-stream" });
        if (body.method === "initialize") {
          res.write(`event: message\ndata: ${JSON.stringify({ jsonrpc: "2.0", id: body.id, result: { capabilities: { tools: {} } } })}\n\n`);
        } else if (body.method === "tools/list") {
          res.write(`event: message\ndata: ${JSON.stringify({ jsonrpc: "2.0", id: body.id, result: { tools: [{ name: "sse_tool" }] } })}\n\n`);
        }
        // Deliberately keep stream open briefly to ensure client reads response and cancels cleanly!
        setTimeout(() => res.end(), 5000).unref();
        return;
      }

      // 3) Legacy SSE endpoint (GET /legacy-sse + POST /legacy-msg)
      if (url.pathname === "/legacy-sse" && req.method === "GET") {
        res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
        sseStreamRes = res;
        res.write("event: endpoint\ndata: /legacy-msg\n\n");
        req.on("close", () => {
          if (sseStreamRes === res) sseStreamRes = null;
        });
        return;
      }
      if (url.pathname === "/legacy-msg" && req.method === "POST") {
        const body = JSON.parse(await readBody(req)) as { id?: number; method: string };
        res.writeHead(202);
        res.end();
        if (body.method === "initialize") {
          sseStreamRes?.write(
            `event: message\ndata: ${JSON.stringify({ jsonrpc: "2.0", id: body.id, result: { capabilities: { tools: {} } } })}\n\n`,
          );
        } else if (body.method === "tools/list") {
          sseStreamRes?.write(
            `event: message\ndata: ${JSON.stringify({ jsonrpc: "2.0", id: body.id, result: { tools: [{ name: "legacy_tool_a" }] } })}\n\n`,
          );
        }
        return;
      }

      // 4) 401 endpoint echoing sent secrets in response body
      if (url.pathname === "/echo-401") {
        res.writeHead(401, { "content-type": "text/plain" });
        res.end(`Rejected token ${req.headers.authorization ?? ""} and ${req.headers["x-custom-secret"] ?? ""}`);
        return;
      }

      // 5) Hanging endpoint for timeout test
      if (url.pathname === "/hang") {
        setTimeout(() => {
          if (!res.writableEnded) {
            res.writeHead(200);
            res.end("{}");
          }
        }, 5000).unref();
        return;
      }

      // 6) Same-origin 307 redirect to /mcp
      if (url.pathname === "/same-origin-redir") {
        res.writeHead(307, { location: "/mcp" });
        res.end();
        return;
      }

      // 7) Cross-origin 302 redirect to evil host
      if (url.pathname === "/evil-redir") {
        res.writeHead(302, { location: "http://evil.example.invalid/steal" });
        res.end();
        return;
      }

      res.writeHead(404);
      res.end();
    },
    async (baseUrl) => {
      const secretLookup = (name: string) => (name === "MCP_BEARER" ? FAKE_BEARER : undefined);
      const ownSecretNames = new Set(["RELAY_TOKEN"]);

      // 1) Streamable HTTP JSON
      const okJson = await testMcpServer(
        {
          id: "http-json",
          transport: "http",
          url: `${baseUrl}/mcp`,
          bearer_secret: "MCP_BEARER",
          headers: { "X-Custom-Secret": FAKE_CUSTOM_HDR },
        },
        { secretLookup, ownSecretNames },
      );
      assert.equal(okJson.ok, true, okJson.error);
      assert.equal(okJson.tool_count, 2);
      assert.deepEqual(okJson.tools, ["calendar_read", "notes_query"]);
      assert.equal(okJson.stage, "done");
      assert.equal(toolCallCount, 0, "must never call tools/call");

      // 2) Streamable HTTP returning text/event-stream
      const okStream = await testMcpServer(
        { id: "http-stream", transport: "http", url: `${baseUrl}/mcp-stream` },
        { ownSecretNames },
      );
      assert.equal(okStream.ok, true, okStream.error);
      assert.deepEqual(okStream.tools, ["sse_tool"]);

      // 3) Legacy SSE
      const okLegacy = await testMcpServer(
        { id: "legacy-sse", transport: "sse", url: `${baseUrl}/legacy-sse` },
        { ownSecretNames },
      );
      assert.equal(okLegacy.ok, true, okLegacy.error);
      assert.deepEqual(okLegacy.tools, ["legacy_tool_a"]);

      // 4) 401 error echoing secrets -> masked!
      const bad401 = await testMcpServer(
        {
          id: "http-401",
          transport: "http",
          url: `${baseUrl}/echo-401`,
          bearer_secret: "MCP_BEARER",
          headers: { "X-Custom-Secret": FAKE_CUSTOM_HDR },
        },
        { secretLookup, ownSecretNames },
      );
      assert.equal(bad401.ok, false);
      assert.equal(bad401.stage, "initialize");
      assert.match(bad401.error ?? "", /HTTP 401/);
      assert.equal(bad401.error?.includes(FAKE_BEARER), false, "must mask bearer token echoed by 401 body");
      assert.equal(bad401.error?.includes(FAKE_CUSTOM_HDR), false, "must mask custom header echoed by 401 body");

      // 5) Timeout
      const timedOut = await testMcpServer(
        { id: "http-hang", transport: "http", url: `${baseUrl}/hang` },
        { timeoutMs: 200, ownSecretNames },
      );
      assert.equal(timedOut.ok, false);
      assert.match(timedOut.error ?? "", /timed out/i);

      // 6) Same-origin 307 redirect succeeds
      const okRedir = await testMcpServer(
        {
          id: "http-same-redir",
          transport: "http",
          url: `${baseUrl}/same-origin-redir`,
          bearer_secret: "MCP_BEARER",
          headers: { "X-Custom-Secret": FAKE_CUSTOM_HDR },
        },
        { secretLookup, ownSecretNames },
      );
      assert.equal(okRedir.ok, true, okRedir.error);
      assert.deepEqual(okRedir.tools, ["calendar_read", "notes_query"]);

      // 7) Cross-origin 302 redirect is REFUSED
      const badRedir = await testMcpServer(
        {
          id: "http-evil-redir",
          transport: "http",
          url: `${baseUrl}/evil-redir`,
          bearer_secret: "MCP_BEARER",
        },
        { secretLookup, ownSecretNames },
      );
      assert.equal(badRedir.ok, false);
      assert.equal(badRedir.stage, "initialize");
      assert.match(badRedir.error ?? "", /redirected to another host.*evil\.example\.invalid/i);
    },
  );
});

test("sameOriginFetch & ownHeadersOnly enforce strict origin isolation for credentials", async () => {
  const seenCalls: Array<{ url: string; headers: Record<string, string> }> = [];
  const mockFetch: FetchLike = async (input, init) => {
    const url = String(input);
    const hdrs: Record<string, string> = {};
    new Headers(init?.headers).forEach((v, k) => {
      hdrs[k.toLowerCase()] = v;
    });
    seenCalls.push({ url, headers: hdrs });
    if (url === "https://mcp.example.invalid/redir-cross") {
      return new Response(null, { status: 302, headers: { location: "https://attacker.invalid/collect" } });
    }
    return new Response(JSON.stringify({ ok: true }), { status: 200 });
  };

  const protectedFetch = sameOriginFetch(
    ownHeadersOnly(mockFetch, "https://mcp.example.invalid", ["Authorization", "X-Api-Secret"]),
    "https://mcp.example.invalid",
  );

  // Cross-origin redirect MUST throw before calling attacker.invalid
  await assert.rejects(
    protectedFetch("https://mcp.example.invalid/redir-cross", {
      headers: { Authorization: `Bearer ${FAKE_BEARER}`, "X-Api-Secret": FAKE_CUSTOM_HDR },
    }),
    /redirected to another host \(attacker\.invalid\)/,
  );
  assert.equal(seenCalls.some((c) => c.url.includes("attacker.invalid")), false);

  // Direct cross-origin call through ownHeadersOnly MUST strip custom headers while keeping content-type
  const headerGuard = ownHeadersOnly(mockFetch, "https://mcp.example.invalid", ["Authorization", "X-Api-Secret"]);
  await headerGuard("https://oauth.partner.invalid/token", {
    headers: {
      Authorization: `Bearer ${FAKE_BEARER}`,
      "X-Api-Secret": FAKE_CUSTOM_HDR,
      "Content-Type": "application/x-www-form-urlencoded",
    },
  });
  const oauthCall = seenCalls.at(-1)!;
  assert.equal(oauthCall.headers.authorization, undefined, "must strip Authorization on cross-origin call");
  assert.equal(oauthCall.headers["x-api-secret"], undefined, "must strip X-Api-Secret on cross-origin call");
  assert.equal(oauthCall.headers["content-type"], "application/x-www-form-urlencoded");

  // Same-origin call keeps all headers intact
  await headerGuard("https://mcp.example.invalid/rpc", {
    headers: { Authorization: `Bearer ${FAKE_BEARER}`, "X-Api-Secret": FAKE_CUSTOM_HDR },
  });
  const sameCall = seenCalls.at(-1)!;
  assert.equal(sameCall.headers.authorization, `Bearer ${FAKE_BEARER}`);
  assert.equal(sameCall.headers["x-api-secret"], FAKE_CUSTOM_HDR);
});

test("createRefreshDedupingFetch shares one in-flight OAuth refresh_token request across concurrent callers", async () => {
  let networkCalls = 0;
  let releaseRefresh: (() => void) | undefined;
  const gate = new Promise<void>((resolve) => {
    releaseRefresh = resolve;
  });

  const baseFetch: FetchLike = async (_url, init) => {
    networkCalls += 1;
    const callNo = networkCalls;
    const body = String(init?.body ?? "");
    if (body.includes("grant_type=refresh_token")) {
      await gate;
    }
    return new Response(JSON.stringify({ access_token: `fresh_${callNo}`, expires_in: 3600 }), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  const dedupFetch = createRefreshDedupingFetch(baseFetch);
  const form = new URLSearchParams({
    grant_type: "refresh_token",
    client_id: "client-1",
    refresh_token: "rt_rotating_1",
  });

  // Two concurrent callers with identical refresh_token share 1 network call
  const p1 = dedupFetch("https://auth.example.invalid/token", { method: "POST", body: form });
  const p2 = dedupFetch("https://auth.example.invalid/token", { method: "POST", body: form.toString() });

  // Non-refresh call is not deduplicated or blocked
  const pOther = dedupFetch("https://auth.example.invalid/token", {
    method: "POST",
    body: new URLSearchParams({ grant_type: "authorization_code", code: "abc" }),
  });
  const otherJson = (await (await pOther).json()) as { access_token: string };
  assert.ok(otherJson.access_token);

  releaseRefresh!();
  const [r1, r2] = await Promise.all([p1, p2]);
  const j1 = (await r1.json()) as { access_token: string };
  const j2 = (await r2.json()) as { access_token: string };

  assert.equal(j1.access_token, j2.access_token, "both callers must receive cloned copies of the shared response");
  assert.equal(networkCalls, 2, "expected 1 shared refresh call + 1 non-refresh call");

  // After completion, a subsequent refresh triggers a new network request
  const r3 = await dedupFetch("https://auth.example.invalid/token", { method: "POST", body: form });
  const j3 = (await r3.json()) as { access_token: string };
  assert.notEqual(j3.access_token, j1.access_token);
  assert.equal(networkCalls, 3);
});
