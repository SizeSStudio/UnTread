// Wave 1-A tests: 2-pass 100% lossless .jsonl.gz raw AI session archival (0 [code] loss, 0 480-char truncation,
// >512 KiB JSONL line guard, brainDir Antigravity transcripts, handoff/short -> draft),
// online snapshot archival honoring pre-loaded private_self overrides, incremental-skip Vault backfill + L3 guard,
// >2MB text preview & >maxOriginalBytes metadata-only tiers, WATCH_EXTS & session watch, and sync.mode="edge" lock.
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { gunzipSync } from "node:zlib";
import { normalizeConfig } from "../src/config.ts";
import { openDb } from "../src/db.ts";
import { runIngest } from "../src/ingest.ts";
import { prepareFilePayloads } from "../src/ingest/files.ts";
import { compileRouting, makeAliasResolver, makeSessionRouter } from "../src/ingest/routing.ts";
import type { ExistingArtifactRow } from "../src/ingest/types.ts";
import type { KbConfig } from "../src/types.ts";
import { archiveAndDigestSession } from "../src/vault/archive.ts";
import { UTEV1_FLAG_GZIP, UTEV1_FLAG_RAW, UTEV1_MAGIC } from "../src/vault/envelope.ts";
import { createReadOnlyBlobStore } from "../src/vault/read.ts";
import { sha256Hex } from "../src/vault/sigv4.ts";
import { createBlobStore } from "../src/vault/store.ts";
import { MAX_ORIGINAL_BYTES, type VaultConfig } from "../src/vault/types.ts";
import { isWatchedFilename, WATCH_EXTS } from "../src/watch.ts";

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

async function streamToBuf(s: NodeJS.ReadableStream): Promise<Buffer> {
  const parts: Buffer[] = [];
  for await (const c of s) {
    parts.push(Buffer.isBuffer(c) ? c : typeof c === "string" ? Buffer.from(c) : Buffer.from(c as Uint8Array));
  }
  return Buffer.concat(parts);
}

interface MiniS3 {
  endpoint: string;
  objects: Map<string, Buffer>;
  close: () => Promise<void>;
}

async function startMiniS3(bucket = "untread-kb"): Promise<MiniS3> {
  const objects = new Map<string, Buffer>();
  const readBody = (req: IncomingMessage): Promise<Buffer> =>
    new Promise((resolve, reject) => {
      const c: Buffer[] = [];
      req.on("data", (d: Buffer) => c.push(d));
      req.on("end", () => resolve(Buffer.concat(c)));
      req.on("error", reject);
    });

  const server = createServer(async (req: IncomingMessage, res: ServerResponse) => {
    const body = await readBody(req);
    const urlObj = new URL(req.url ?? "/", `http://${req.headers.host}`);
    const segs = urlObj.pathname.replace(/^\/+/, "").split("/");
    if (decodeURIComponent(segs[0] ?? "") !== bucket) {
      res.writeHead(404);
      res.end();
      return;
    }
    const key = segs.slice(1).map((s) => decodeURIComponent(s)).join("/");
    if (req.method === "GET" && key === "" && urlObj.searchParams.has("uploads")) {
      res.writeHead(200, { "content-type": "application/xml" });
      res.end(`<ListMultipartUploadsResult><Bucket>${bucket}</Bucket><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>`);
      return;
    }
    if (req.method === "PUT") {
      objects.set(key, body);
      res.writeHead(200, { etag: `"${sha256Hex(body).slice(0, 32)}"` });
      res.end();
      return;
    }
    if (req.method === "HEAD") {
      const obj = objects.get(key);
      if (!obj) {
        res.writeHead(404);
        res.end();
        return;
      }
      res.writeHead(200, { "content-length": String(obj.length) });
      res.end();
      return;
    }
    if (req.method === "GET") {
      const obj = objects.get(key);
      if (!obj) {
        res.writeHead(404);
        res.end();
        return;
      }
      const range = req.headers["range"];
      if (typeof range === "string") {
        const m = /^bytes=(\d+)-(\d*)$/.exec(range);
        if (m) {
          const start = Number(m[1]);
          const end = Math.min(m[2] ? Number(m[2]) : obj.length - 1, obj.length - 1);
          const slice = obj.subarray(start, end + 1);
          res.writeHead(206, {
            "content-range": `bytes ${start}-${end}/${obj.length}`,
            "content-length": String(slice.length),
          });
          res.end(slice);
          return;
        }
      }
      res.writeHead(200, { "content-length": String(obj.length) });
      res.end(obj);
      return;
    }
    res.writeHead(405);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as AddressInfo).port;
  return {
    endpoint: `http://127.0.0.1:${port}`,
    objects,
    close: () => new Promise<void>((resolve, reject) => server.close((e) => (e ? reject(e) : resolve()))),
  };
}

function makeBaseConfig(root: string, overrides: Partial<KbConfig> = {}): KbConfig {
  const dataDir = join(root, "data");
  mkdirSync(dataDir, { recursive: true });
  return {
    dbPath: join(dataDir, "kb.sqlite"),
    snapshotHtmlPath: join(dataDir, "snapshot.html"),
    mcpLogPath: join(dataDir, "mcp.jsonl"),
    wikiViewDir: join(dataDir, "wiki-view"),
    sessionLookbackDays: 30,
    maxFileBytes: MAX_ORIGINAL_BYTES,
    excludePatterns: [],
    routingRules: {
      defaultWorkDomain: "work:main",
      defaultWorkEntityId: "ent:org:default-work",
      catchAllEntityIds: ["ent:org:catchall"],
      sessionRules: [
        { pattern: "work-proj", domain: "work:main", entityId: "ent:proj:alpha", matchWorkspace: true },
      ],
    },
    seedEntities: [
      { id: "ent:org:default-work", kind: "org", domain: "work:main", name: "DefaultWork", summary: "Catchall" },
      { id: "ent:proj:alpha", kind: "project", domain: "work:alpha", name: "Alpha", summary: "Project Alpha" },
    ],
    repoRoots: [],
    wikiMounts: [],
    agentLogSources: [],
    onlineSources: [],
    ...overrides,
  };
}

describe("Wave 1-A.7: 2-pass 100% lossless .jsonl.gz session archival, >512KB guard, brainDir & draft handoffs", () => {
  it("archives 500-line session with code blocks, >512KB line, private_self S3 UTEV1, handoff/short drafts, and brainDir", async () => {
    const s3 = await startMiniS3("untread-kb");
    const root = makeTempDir("kb-vault-sessions-");
    const kek = randomBytes(32);
    const kekB64 = kek.toString("base64");
    const secrets = new Map<string, string>([
      ["UT_S3_ACCESS_KEY", "test-ak"],
      ["UT_S3_SECRET_KEY", "test-sk"],
      ["UT_VAULT_PERSONAL_KEY", kekB64],
    ]);

    try {
      const claudeRoot = join(root, "claude-logs");
      const workProjDir = join(claudeRoot, "-home-dev-work-proj");
      const personalDir = join(claudeRoot, "-home-dev-private-notes");
      mkdirSync(workProjDir, { recursive: true });
      mkdirSync(personalDir, { recursive: true });

      // 1. 500-line work session containing fenced TypeScript code blocks & >2000-char responses
      const codeLines: string[] = [];
      for (let i = 0; i < 250; i++) {
        codeLines.push(
          JSON.stringify({
            type: "user",
            message: { role: "user", content: `决定采用第 ${i} 步实现方案，请给出完整 TypeScript 代码块与边界说明` },
          }),
        );
        const bigCode = [
          `这是第 ${i} 轮完整分析，长度超过 480 字限制。` + "架构细节补充说明。".repeat(35),
          "```ts",
          `export function computeWidgetStep_${i}(input: number): number {`,
          `  const token = "LOSSLESS_CODE_MARKER_${i}";`,
          `  return input * ${i + 1} + token.length;`,
          "}",
          "```",
        ].join("\n");
        codeLines.push(
          JSON.stringify({
            type: "assistant",
            message: { role: "assistant", content: [{ type: "text", text: bigCode }] },
          }),
        );
      }
      const bigSessionRaw = `${codeLines.join("\n")}\n`;
      const bigSessionPath = join(workProjDir, "session-500.jsonl");
      writeFileSync(bigSessionPath, bigSessionRaw, "utf8");
      const bigSessionSha = sha256Hex(bigSessionRaw);

      // 2. Session with a >512 KiB single JSONL line (650 KiB) -> digest emits [large_line: ...B], raw .jsonl.gz 100% intact!
      const giantPayload = "G".repeat(650_000);
      const giantLine = `{"type":"assistant","giant":"${giantPayload}"}`;
      const giantSessionRaw = [
        JSON.stringify({ type: "user", message: { role: "user", content: "决定分析这份超长 JSONL 负载并保留原件" } }),
        giantLine,
        JSON.stringify({ type: "user", message: { role: "user", content: "确认超长行没有中断消化流水线" } }),
      ].join("\n") + "\n";
      const giantSessionPath = join(workProjDir, "session-giant.jsonl");
      writeFileSync(giantSessionPath, giantSessionRaw, "utf8");
      const giantSessionSha = sha256Hex(giantSessionRaw);

      // 3. Handoff session -> archived 100% losslessly as lifecycle_status = 'draft', doc_class = 'draft_scratch'
      const handoffRaw = [
        JSON.stringify({
          type: "user",
          message: { role: "user", content: "Context handoff: resume verification of storage boundary" },
        }),
        JSON.stringify({
          type: "assistant",
          message: { role: "assistant", content: [{ type: "text", text: "Acknowledged handoff with raw code ```sh\necho ok\n```" }] },
        }),
      ].join("\n") + "\n";
      const handoffPath = join(workProjDir, "session-handoff.jsonl");
      writeFileSync(handoffPath, handoffRaw, "utf8");
      const handoffSha = sha256Hex(handoffRaw);

      // 4. Short 1-turn session (<2 turns, 0 decisions) -> archived 100% losslessly as draft / draft_scratch
      const shortRaw = `${JSON.stringify({
        type: "user",
        message: { role: "user", content: "quick check on build status please" },
      })}\n`;
      const shortPath = join(workProjDir, "session-short.jsonl");
      writeFileSync(shortPath, shortRaw, "utf8");
      const shortSha = sha256Hex(shortRaw);

      // 5. Private personal session (unattached cwd -> study:personal -> private_self) -> personal/* encrypted UTEV1 (flags=0x02)
      const privRaw = [
        JSON.stringify({ type: "user", message: { role: "user", content: "决定记录个人家庭宽带与私人学习计划" } }),
        JSON.stringify({ type: "assistant", message: { role: "assistant", content: [{ type: "text", text: "PRIVATE_SESSION_SECRET_PAYLOAD_999 " + "详细步骤。".repeat(20) }] } }),
      ].join("\n") + "\n";
      const privPath = join(personalDir, "session-private.jsonl");
      writeFileSync(privPath, privRaw, "utf8");
      const privSha = sha256Hex(privRaw);

      // 6. Antigravity brainDir transcript
      const brainDir = join(root, "agy-brain");
      const cid = "conv-demo-0001";
      const agyTranscriptDir = join(brainDir, cid, ".system_generated", "logs");
      mkdirSync(agyTranscriptDir, { recursive: true });
      const agyRaw = [
        JSON.stringify({ role: "user", cwd: "/home/dev/work-proj", content: "决定在 Antigravity 里验证无损归档" }),
        JSON.stringify({ role: "assistant", content: "```ts\nconst agyLossless = true;\n```\n已完成验证。" }),
      ].join("\n") + "\n";
      writeFileSync(join(agyTranscriptDir, "transcript.jsonl"), agyRaw, "utf8");
      const agySha = sha256Hex(agyRaw);

      const vaultCfg: VaultConfig = {
        driver: "s3",
        spoolDir: join(root, "vault-spool"),
        s3: { endpoint: s3.endpoint, bucket: "untread-kb" },
      };
      const blobStore = createBlobStore(vaultCfg, { getSecret: (k) => secrets.get(k) });
      const roStore = createReadOnlyBlobStore(vaultCfg, { getSecret: (k) => secrets.get(k) });

      const cfg = makeBaseConfig(root, {
        vault: vaultCfg,
        agentLogSources: [
          { kind: "claude", path: claudeRoot },
          { kind: "antigravity", path: "", brainDir },
        ],
      });
      const db = openDb(cfg.dbPath);

      try {
        await runIngest(db, cfg, root, { skipOnline: true, blobStore });

        const byUri = (needle: string) =>
          db
            .prepare(
              "SELECT id, domain, sensitivity, doc_class, lifecycle_status, blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, vault_status, parse_note FROM artifacts WHERE uri LIKE ?",
            )
            .get(`%${needle}%`) as Record<string, unknown> | undefined;

        // 1) 500-line work session: stored as sessions/<sha[0:2]>/<sha>.jsonl.gz, 100% byte-exact round-trip
        const bigRow = byUri("session-500.jsonl");
        assert.ok(bigRow);
        assert.equal(bigRow.vault_status, "stored");
        assert.equal(bigRow.blob_encoding, "gzip");
        assert.equal(bigRow.blob_key, `sessions/${bigSessionSha.slice(0, 2)}/${bigSessionSha}.jsonl.gz`);
        assert.equal(bigRow.blob_sha256, bigSessionSha);
        assert.equal(bigRow.original_bytes, Buffer.byteLength(bigSessionRaw));
        const bigGz = await streamToBuf((await roStore.getStream(String(bigRow.blob_key))).stream);
        const bigRestored = gunzipSync(bigGz).toString("utf8");
        assert.equal(sha256Hex(bigRestored), bigSessionSha);
        assert.ok(bigRestored.includes("LOSSLESS_CODE_MARKER_249"), "0 [code] placeholder loss in archived .jsonl.gz");
        assert.equal(bigRestored, bigSessionRaw, "0 480-char truncation in archived .jsonl.gz");

        // 2) >512KB line session: digest has [large_line: ...] while raw .jsonl.gz is 100% byte-exact
        const giantRow = byUri("session-giant.jsonl");
        assert.ok(giantRow);
        assert.equal(giantRow.vault_status, "stored");
        assert.match(String(giantRow.parse_note), /large_lines=1/);
        const giantChunks = db
          .prepare("SELECT raw_text FROM chunks WHERE artifact_id = ?")
          .all(String(giantRow.id)) as { raw_text: string }[];
        assert.ok(
          giantChunks.some((c) => /\[large_line:\s*\d+B\]/.test(c.raw_text)),
          "digest should emit [large_line: <bytes>B]",
        );
        const giantGz = await streamToBuf((await roStore.getStream(String(giantRow.blob_key))).stream);
        assert.equal(sha256Hex(gunzipSync(giantGz)), giantSessionSha);

        // 3) Handoff & short sessions: archived losslessly with lifecycle_status='draft', doc_class='draft_scratch'
        const handoffRow = byUri("session-handoff.jsonl");
        assert.ok(handoffRow);
        assert.equal(handoffRow.lifecycle_status, "draft");
        assert.equal(handoffRow.doc_class, "draft_scratch");
        assert.equal(handoffRow.vault_status, "stored");
        assert.equal(handoffRow.blob_sha256, handoffSha);

        const shortRow = byUri("session-short.jsonl");
        assert.ok(shortRow);
        assert.equal(shortRow.lifecycle_status, "draft");
        assert.equal(shortRow.doc_class, "draft_scratch");
        assert.equal(shortRow.vault_status, "stored");
        assert.equal(shortRow.blob_sha256, shortSha);

        // 4) Private session on S3: personal/* + UTEV1 header (flags=0x02) + gzip+aes256gcm
        const privRow = byUri("session-private.jsonl");
        assert.ok(privRow);
        assert.equal(privRow.sensitivity, "private_self");
        assert.equal(privRow.vault_status, "stored");
        assert.equal(privRow.blob_encoding, "gzip+aes256gcm");
        assert.equal(privRow.blob_key, `personal/${privSha.slice(0, 2)}/${privSha}`);
        const rawS3Priv = s3.objects.get(String(privRow.blob_key))!;
        assert.ok(rawS3Priv.subarray(0, 6).equals(UTEV1_MAGIC), "personal/* raw S3 bytes must start with UTEV1\\0");
        assert.equal(rawS3Priv[6], UTEV1_FLAG_GZIP);
        assert.equal(rawS3Priv.includes(Buffer.from("PRIVATE_SESSION_SECRET_PAYLOAD_999")), false);
        const decPrivGz = await streamToBuf((await roStore.getStream(String(privRow.blob_key), { decrypt: true })).stream);
        assert.equal(sha256Hex(gunzipSync(decPrivGz)), privSha);

        // 5) Antigravity brainDir transcript archived losslessly
        const agyRow = db
          .prepare("SELECT id, domain, entity_id, sensitivity, title, summary, blob_key, blob_sha256, blob_encoding, vault_status FROM artifacts WHERE id = ?")
          .get(`art:session:antigravity:${cid}`) as Record<string, unknown> | undefined;
        assert.ok(agyRow);
        assert.equal(agyRow.domain, "work:main");
        assert.equal(agyRow.entity_id, "ent:proj:alpha");
        assert.equal(agyRow.sensitivity, "public_work");
        assert.equal(agyRow.vault_status, "stored");
        assert.equal(agyRow.blob_sha256, agySha);
        assert.match(String(agyRow.title), /Antigravity/);
        const agyGz = await streamToBuf((await roStore.getStream(String(agyRow.blob_key))).stream);
        assert.equal(gunzipSync(agyGz).toString("utf8"), agyRaw);

        // P1-1 regression: Run 2 incremental ingest MUST preserve fromBrainOnly domain/entity_id/sensitivity/title/digest/vault_status!
        const agyChunksBefore = db
          .prepare("SELECT raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord")
          .all(`art:session:antigravity:${cid}`) as { raw_text: string }[];
        const stRun2 = await runIngest(db, cfg, root, { skipOnline: true, blobStore });
        assert.ok(stRun2.incrementalSkipped >= 6, "Run 2 should incrementally skip unchanged sessions including fromBrainOnly");
        const agyRowAfter2 = db
          .prepare("SELECT domain, entity_id, sensitivity, title, summary, blob_key, blob_encoding, vault_status FROM artifacts WHERE id = ?")
          .get(`art:session:antigravity:${cid}`) as Record<string, unknown>;
        assert.equal(agyRowAfter2.domain, "work:main");
        assert.equal(agyRowAfter2.entity_id, "ent:proj:alpha");
        assert.equal(agyRowAfter2.sensitivity, "public_work");
        assert.equal(agyRowAfter2.title, agyRow.title);
        assert.equal(agyRowAfter2.summary, agyRow.summary);
        assert.equal(agyRowAfter2.blob_key, agyRow.blob_key);
        assert.equal(agyRowAfter2.vault_status, "stored");
        const agyChunksAfter2 = db
          .prepare("SELECT raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord")
          .all(`art:session:antigravity:${cid}`) as { raw_text: string }[];
        assert.deepEqual(agyChunksAfter2, agyChunksBefore);

        // P1-1b regression: L1 override escalating fromBrainOnly Antigravity session to study:personal MUST re-archive encrypted into personal/*!
        db.prepare(`
          INSERT INTO human_overrides(target_key, target_kind, verdict, reassign_domain, note, updated_at)
          VALUES (?, 'artifact', 'reassigned', 'study:personal', 'escalate agy', '2026-12-07T00:00:00Z')
        `).run(`doc:art:session:antigravity:${cid}`);
        await runIngest(db, cfg, root, { skipOnline: true, blobStore });
        const agyRowAfterEsc = db
          .prepare("SELECT domain, sensitivity, blob_key, blob_encoding, vault_status FROM artifacts WHERE id = ?")
          .get(`art:session:antigravity:${cid}`) as Record<string, unknown>;
        assert.equal(agyRowAfterEsc.sensitivity, "private_self");
        assert.equal(agyRowAfterEsc.vault_status, "stored");
        assert.equal(agyRowAfterEsc.blob_encoding, "gzip+aes256gcm");
        assert.equal(agyRowAfterEsc.blob_key, `personal/${agySha.slice(0, 2)}/${agySha}`);
        const decAgyGz = await streamToBuf((await roStore.getStream(String(agyRowAfterEsc.blob_key), { decrypt: true })).stream);
        assert.equal(gunzipSync(decAgyGz).toString("utf8"), agyRaw);

        // P1-3 regression: abort mid-stream in archiveAndDigestSession settles pipeline and leaves zero orphan spools
        const abortSpoolDir = join(root, "abort-spool");
        mkdirSync(abortSpoolDir, { recursive: true });
        const abortRouting = compileRouting(cfg);
        const abortRouter = makeSessionRouter(abortRouting, new Map(), makeAliasResolver(abortRouting, []));
        await assert.rejects(
          () =>
            archiveAndDigestSession({
              kind: "claude",
              artifactId: "art:session:abort-test",
              filePath: bigSessionPath,
              parentName: "-home-dev-work-proj",
              cfg: { ...cfg, vault: { ...vaultCfg, spoolDir: abortSpoolDir } },
              routing: abortRouting,
              matchSessionRoute: abortRouter,
              blobStore,
              preExisting: new Map(),
              preOverrides: new Map(),
              shouldAbort: () => true,
            }),
          /lease lost/i,
        );
        const { readdirSync } = await import("node:fs");
        assert.deepEqual(readdirSync(abortSpoolDir), [], "aborted session archival must clean up gz spool and close FDs");
      } finally {
        db.close();
        blobStore.close?.();
        roStore.close?.();
      }
    } finally {
      await s3.close();
    }
  });
});

describe("Wave 1-A.8: Online snapshot pre-override privacy, incremental Vault backfill + L3 guard, size tiers, edge lock & watcher", () => {
  it("honors pre-loaded private_self override on online snapshots so plaintext never touches work/* on S3", async () => {
    const s3 = await startMiniS3("untread-kb");
    const root = makeTempDir("kb-vault-online-");
    const kek = randomBytes(32);
    const secrets = new Map<string, string>([
      ["UT_S3_ACCESS_KEY", "test-ak"],
      ["UT_S3_SECRET_KEY", "test-sk"],
      ["UT_VAULT_PERSONAL_KEY", kek.toString("base64")],
    ]);

    try {
      const pluginPath = join(root, "mock-online.mjs");
      const items = [
        {
          id: "feishu:doc:overridden",
          kind: "feishu_doc",
          domain: "work:main",
          title: "Confidential Personal Doc",
          link: "https://example.invalid/doc/1",
          ts: 1700000000000,
          text: "SUPER_PRIVATE_OVERRIDE_BODY",
          extra_space: "spc_1",
        },
        {
          id: "feishu:doc:public",
          kind: "feishu_doc",
          domain: "work:main",
          title: "Normal Work Doc",
          link: "https://example.invalid/doc/2",
          ts: 1700000000000,
          text: "NORMAL_WORK_BODY",
        },
      ];
      writeFileSync(
        pluginPath,
        `for (const it of ${JSON.stringify(items)}) process.stdout.write(JSON.stringify(it) + "\\n");\n`,
        "utf8",
      );

      const vaultCfg: VaultConfig = {
        driver: "s3",
        spoolDir: join(root, "spool"),
        s3: { endpoint: s3.endpoint, bucket: "untread-kb" },
      };
      const blobStore = createBlobStore(vaultCfg, { getSecret: (k) => secrets.get(k) });
      const roStore = createReadOnlyBlobStore(vaultCfg, { getSecret: (k) => secrets.get(k) });

      const cfg = makeBaseConfig(root, {
        vault: vaultCfg,
        onlineSources: [{ id: "feishu", name: "Feishu", script: pluginPath, enabled: true, timeoutMs: 10_000 }],
      });
      const db = openDb(cfg.dbPath);

      try {
        // Pre-seed human_override escalating doc:art:online:feishu:doc:overridden to study:personal BEFORE first fetch!
        db.prepare(`
          INSERT INTO human_overrides(target_key, target_kind, verdict, reassign_domain, note, updated_at)
          VALUES ('doc:art:online:feishu:doc:overridden', 'artifact', 'reassigned', 'study:personal', 'private', '2026-12-07T00:00:00Z')
        `).run();

        await runIngest(db, cfg, root, { blobStore });

        const privRow = db
          .prepare("SELECT sensitivity, blob_key, blob_encoding, vault_status FROM artifacts WHERE id = 'art:online:feishu:doc:overridden'")
          .get() as Record<string, unknown>;
        assert.equal(privRow.sensitivity, "private_self");
        assert.equal(privRow.vault_status, "stored");
        assert.equal(privRow.blob_encoding, "aes256gcm");
        assert.ok(String(privRow.blob_key).startsWith("personal/"), "overridden online item MUST land in personal/*");

        // Confirm ZERO work/* object contains the private body!
        for (const [k, raw] of s3.objects.entries()) {
          if (k.startsWith("work/")) {
            assert.equal(raw.includes(Buffer.from("SUPER_PRIVATE_OVERRIDE_BODY")), false);
          }
        }
        const rawPriv = s3.objects.get(String(privRow.blob_key))!;
        assert.ok(rawPriv.subarray(0, 6).equals(UTEV1_MAGIC));
        assert.equal(rawPriv[6], UTEV1_FLAG_RAW);

        const decBuf = await streamToBuf((await roStore.getStream(String(privRow.blob_key), { decrypt: true })).stream);
        const snap = JSON.parse(decBuf.toString("utf8")) as Record<string, unknown>;
        assert.equal(snap.schema, "ut-online-snapshot/1");
        assert.equal(snap.source, "feishu");
        assert.equal(snap.text, "SUPER_PRIVATE_OVERRIDE_BODY");
        assert.equal((snap.raw_meta as Record<string, unknown>).extra_space, "spc_1");

        // Normal work doc landed in work/* unencrypted
        const workRow = db
          .prepare("SELECT blob_key, blob_encoding, vault_status FROM artifacts WHERE id = 'art:online:feishu:doc:public'")
          .get() as Record<string, unknown>;
        assert.equal(workRow.vault_status, "stored");
        assert.equal(workRow.blob_encoding, "identity");
        assert.ok(String(workRow.blob_key).startsWith("work/"));
      } finally {
        db.close();
        blobStore.close?.();
        roStore.close?.();
      }
    } finally {
      await s3.close();
    }
  });

  it("backfills pre-existing rows into Vault on incremental ingest while preserving L3 classification on catch-all/null docs and handles size tiers", async () => {
    const root = makeTempDir("kb-vault-backfill-");
    const docsDir = join(root, "docs");
    mkdirSync(docsDir, { recursive: true });
    const docPath = join(docsDir, "notes.md");
    writeFileSync(
      docPath,
      "# Architecture Notes\nThis document body is longer than eighty characters so content_sha256 is deterministic for L3 preservation tests.\n",
      "utf8",
    );

    // Large >2 MB text/CSV file -> full original archived in Vault, 64 KB preview indexed with parse_status='partial'
    const bigCsvPath = join(docsDir, "large-ledger.csv");
    const csvHeader = "col_a,col_b,col_c\n";
    const bigCsvContent = csvHeader + "row_val_1234567890,alpha_metric,9999\n".repeat(65_000); // ~2.4 MB
    writeFileSync(bigCsvPath, bigCsvContent, "utf8");

    // Run 1 WITHOUT Vault
    const cfgNoVault = makeBaseConfig(root, {
      folderMounts: [
        {
          id: "docs",
          path: docsDir,
          domain: "work:main",
          defaultEntityId: "ent:org:default-work",
          category: "wiki_note",
          maxDepth: 2,
          extensions: [".md", ".csv", ".txt"],
        },
      ],
    });
    const db = openDb(cfgNoVault.dbPath);

    try {
      await runIngest(db, cfgNoVault, root, { skipOnline: true });
      const before = db
        .prepare("SELECT id, entity_id, vault_status FROM artifacts WHERE uri = ?")
        .get(docPath) as { id: string; entity_id: string; vault_status: string };
      assert.equal(before.vault_status, "none");

      // Simulate an L3 LLM upgrade on the catch-all doc
      db.prepare(`
        UPDATE artifacts
        SET entity_id = 'ent:proj:alpha',
            domain = 'work:alpha',
            doc_class = 'tech_spec',
            classification_source = 'l3_llm',
            classification_reason = 'L3 upgraded to alpha'
        WHERE id = ?
      `).run(before.id);

      const vaultCfg: VaultConfig = {
        driver: "file",
        localDir: join(root, "vault"),
        spoolDir: join(root, "vault-spool"),
        maxOriginalBytes: MAX_ORIGINAL_BYTES,
      };
      const cfgWithVault: KbConfig = { ...cfgNoVault, vault: vaultCfg };

      // P1-4 regression: prepareFilePayloads preloads TEXT_EXTS asynchronously on first-time Vault backfill even when stat is unchanged!
      const prevMap = new Map<string, ExistingArtifactRow>();
      const prevRow = db
        .prepare("SELECT * FROM artifacts WHERE uri = ?")
        .get(docPath) as unknown as ExistingArtifactRow;
      prevMap.set(prevRow.id, { ...prevRow, vault_status: "none" });
      const preparedBackfill = await prepareFilePayloads(
        () => undefined,
        [
          {
            id: prevRow.id,
            uri: docPath,
            category: "wiki_note",
            mtime: prevRow.mtime,
            bytes: prevRow.bytes,
            ext: ".md",
          },
        ],
        prevMap,
        cfgWithVault,
        root,
        { skipOnline: true },
        Date.now(),
      );
      assert.equal(
        preparedBackfill.preloadedText.has(docPath),
        true,
        "prepareFilePayloads must asynchronously preload text files needing first-time Vault backfill",
      );

      // Run 2 WITH FileBlobStore Vault -> MUST backfill vault_status='stored' AND preserve L3!
      await runIngest(db, cfgWithVault, root, { skipOnline: true });

      const afterBackfill = db
        .prepare("SELECT entity_id, domain, doc_class, classification_source, vault_status, blob_key, blob_sha256 FROM artifacts WHERE id = ?")
        .get(before.id) as Record<string, unknown>;
      assert.equal(afterBackfill.vault_status, "stored", "pre-existing row must backfill into Vault");
      assert.equal(afterBackfill.entity_id, "ent:proj:alpha", "Vault backfill must preserve L3 entity_id");
      assert.equal(afterBackfill.domain, "work:alpha");
      assert.equal(afterBackfill.classification_source, "l3_llm");

      // Large CSV (>2 MB): full original archived in Vault, partial 64 KB preview indexed
      const csvRow = db
        .prepare("SELECT parse_status, parse_note, parsed_chars, original_bytes, vault_status, blob_sha256 FROM artifacts WHERE uri = ?")
        .get(bigCsvPath) as Record<string, unknown>;
      assert.equal(csvRow.vault_status, "stored");
      assert.equal(csvRow.parse_status, "partial");
      assert.match(String(csvRow.parse_note), /preview_only_gt_2mb/);
      assert.ok(Number(csvRow.parsed_chars) > 0 && Number(csvRow.parsed_chars) <= 65_536);
      assert.equal(csvRow.original_bytes, Buffer.byteLength(bigCsvContent));
      assert.equal(csvRow.blob_sha256, sha256Hex(bigCsvContent));

      // Run 3 unchanged -> incremental-skips BOTH AND preserves L3 entity_id (not overwritten with default-work!)
      const st3 = await runIngest(db, cfgWithVault, root, { skipOnline: true });
      assert.equal(st3.incrementalSkipped, 2);
      const afterSkip = db
        .prepare("SELECT entity_id, domain, classification_source FROM artifacts WHERE id = ?")
        .get(before.id) as Record<string, unknown>;
      assert.equal(afterSkip.entity_id, "ent:proj:alpha", "incremental skip must pass preserved L3 entity_id to touchSeen");
      assert.equal(afterSkip.domain, "work:alpha");
      assert.equal(afterSkip.classification_source, "l3_llm");

      // File exceeding maxOriginalBytes cap -> metadata-only indexed with vault_status='none', parse_note='exceeds_500mb_vault_cap'
      const oversizedPath = join(docsDir, "over-cap.txt");
      writeFileSync(oversizedPath, "X".repeat(2048), "utf8");
      const cfgLowCap: KbConfig = {
        ...cfgWithVault,
        vault: { ...vaultCfg, maxOriginalBytes: 1024 },
      };
      await runIngest(db, cfgLowCap, root, { skipOnline: true });
      const overRow = db
        .prepare("SELECT vault_status, parse_status, parse_note, original_bytes FROM artifacts WHERE uri = ?")
        .get(oversizedPath) as Record<string, unknown>;
      assert.equal(overRow.vault_status, "none");
      assert.equal(overRow.parse_status, "partial");
      assert.match(String(overRow.parse_note), /exceeds_500mb_vault_cap/);
      assert.equal(overRow.original_bytes, 2048);
    } finally {
      db.close();
    }
  });

  it("enforces sync.mode='edge' unconditional onlineSources=[] lock, raises default maxFileBytes to 500 MiB, and updates WATCH_EXTS", () => {
    const root = makeTempDir("kb-edge-lock-");
    const rawCfg: KbConfig = {
      dbPath: "./data/kb.sqlite",
      snapshotHtmlPath: "./data/snap.html",
      mcpLogPath: "./data/mcp.jsonl",
      sessionLookbackDays: 30,
      maxFileBytes: undefined as unknown as number,
      excludePatterns: [],
      repoRoots: [],
      wikiMounts: [],
      agentLogSources: [],
      sync: { mode: "edge", nodeId: "mac-edge-01" },
      onlineSources: [
        { id: "feishu", name: "Feishu", script: "./plugins/feishu.mjs", enabled: true },
        { id: "github", name: "GitHub", script: "./plugins/github.mjs", enabled: false },
      ],
    };

    const normalized = normalizeConfig(rawCfg, root, root);
    assert.deepEqual(normalized.onlineSources, [], "sync.mode='edge' MUST unconditionally strip onlineSources to []");
    assert.equal(normalized.maxFileBytes, MAX_ORIGINAL_BYTES, "default maxFileBytes must be raised to 500 MiB");

    // WATCH_EXTS includes .csv & .htm; session roots watch .jsonl (including Antigravity .system_generated/logs/transcript.jsonl)
    assert.equal(WATCH_EXTS.has(".csv"), true);
    assert.equal(WATCH_EXTS.has(".htm"), true);
    assert.equal(isWatchedFilename("reports/q1.csv", { allowDocs: true, allowSessions: false }), true);
    assert.equal(isWatchedFilename("export/page.htm", { allowDocs: true, allowSessions: false }), true);
    assert.equal(isWatchedFilename("session.jsonl", { allowDocs: true, allowSessions: false }), false);
    assert.equal(isWatchedFilename("proj/s1.jsonl", { allowDocs: false, allowSessions: true }), true);
    assert.equal(
      isWatchedFilename("conv-123/.system_generated/logs/transcript.jsonl", { allowDocs: false, allowSessions: true }),
      true,
    );
    assert.equal(
      isWatchedFilename("proj/subagents/helper.jsonl", { allowDocs: false, allowSessions: true }),
      false,
    );
  });

  it("preserves existing auto-discovered online collaborator person entities when running in sync.mode='edge'", async () => {
    const root = makeTempDir("kb-edge-people-");
    const docsDir = join(root, "docs");
    mkdirSync(docsDir, { recursive: true });
    writeFileSync(join(docsDir, "local.md"), "# Local Edge Doc\nEdge node local content.\n", "utf8");

    const cfg = normalizeConfig(
      makeBaseConfig(root, {
        sync: { mode: "edge", nodeId: "mac-edge-01" },
        wikiMounts: [{ id: "local-docs", path: docsDir, defaultDomain: "work:main", category: "wiki_note" }],
        onlineSources: [{ id: "feishu", name: "Feishu", script: "./plugins/feishu.mjs", enabled: true }],
      }),
      root,
      root,
    );
    const db = openDb(cfg.dbPath);
    try {
      // Seed an existing online collaborator person entity + edge
      db.prepare(`
        INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at)
        VALUES ('ent:person:online-alice', 'person', 'work:main', 'Alice Chen', '协作者', '["Alice"]', '{"sources":["online:feishu"]}', 'auto', '2026-12-07T00:00:00Z')
      `).run();
      db.prepare(`
        INSERT INTO graph_edges(src, dst, rel, weight)
        VALUES ('ent:person:online-alice', 'art:online:feishu:1', 'collaborates_on', 1.0)
      `).run();

      // Run ingest in edge mode WITHOUT skipOnline: true -> applyOnlineSources must set allOnlineSucceeded=false!
      await runIngest(db, cfg, root, {});

      const person = db
        .prepare("SELECT id, name FROM entities WHERE id = 'ent:person:online-alice'")
        .get() as { id: string; name: string } | undefined;
      assert.ok(person, "edge mode ingest must NOT wipe existing auto-discovered online collaborator people");
      const edge = db
        .prepare("SELECT 1 AS ok FROM graph_edges WHERE src = 'ent:person:online-alice'")
        .get() as { ok: number } | undefined;
      assert.equal(edge?.ok, 1, "edge mode ingest must preserve online collaborator edges");
    } finally {
      db.close();
    }
  });
});
