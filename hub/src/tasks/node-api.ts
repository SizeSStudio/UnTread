// /node/v1, node → hub (02 「/node/v1」, 05). api/index.ts calls this only after authorize() said the caller is a
// `node` (a client gets 403 for all of /node/v1, a node 403 for all of /api/v1: link/roles.ts). The caller's device id
// is the identity; every route below checks the task is on that very node (engine.ts).
// Routes the hub sends *down* (sessions, turns, permissions/:id, git/checks, worktrees/cleanup, exec, fs) are not
// served here: a node asking the hub for them gets 404, so a node can't make the hub act on another node.
import { createHash } from "node:crypto";
import {
  appendFileSync,
  chmodSync,
  chownSync,
  createReadStream,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  renameSync,
  statSync,
  unlinkSync,
} from "node:fs";
import { dirname, join } from "node:path";
import type { Req } from "../../../protocol/frames.ts";
import {
  KbCommitBlobRes,
  KbMissingBlobsReq,
  KbNotifyReq,
  KbPushDeltaReq,
  VAULT_KEY_RE,
  type KbMissingBlobsRes,
  type KbNotifyRes,
} from "../../../protocol/node/kb.ts";
import { BlobPut, type BlobPutRes as BlobPutResS } from "../../../protocol/node/v1.ts";
import type { z } from "zod";
type BlobPutRes = z.infer<typeof BlobPutResS>;
import {
  createReadOnlyBlobStore,
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  type BlobStoreFactoryOpts,
  type ReadOnlyBlobStore,
  type VaultConfig,
} from "../../../kb/src/vault/read.ts";
import type { DispatchCaller, Out } from "../api/index.ts";
import { upsertKbDocSignals, upsertWikiEntitySignals } from "../api/kb-docs.ts";
import { consoleConf } from "../config/load.ts";
import type { Db } from "../db/db.ts";
import type { LocalKbTransport, LocalNodeCaller } from "../kb/local-transport.ts";
import { ensureNodeDir } from "../node-link.ts";
import { secret } from "../secrets.ts";
import type { KbNodeTransport } from "../tools/registry.ts";
import type { NodeRegistry } from "./nodes.ts";
import type { TaskEngine } from "./engine.ts";

/** One upload's ceiling ※: a finished diff or a long output, not a disk filler. */
export const BLOB_PUT_MAX = 64 * 1024 * 1024;
/** Vault original upload ceiling (500 MiB, Rev 3 §4.2). */
export const VAULT_BLOB_PUT_MAX = MAX_ORIGINAL_BYTES;
export const MISSING_BLOBS_CONCURRENCY = 16;

/** Online-only artifact kinds owned exclusively by the 24x7 VPS authority node (KB-03). */
export const ONLINE_KINDS = new Set<string>([
  "feishu_doc",
  "feishu_wiki",
  "feishu_chat",
  "feishu_dm",
  "feishu_mail",
  "git_pr",
  "git_mr",
  "git_issue",
  "sdlc_item",
  "jira_issue",
]);

export interface NodeApiDeps {
  db?: Db;
  blobs: string;
  /** Wave 3: $UT_HOME/kb-incoming (0750 ut:ut-h) for staged vault uploads before local node commit-blob. */
  kbIncoming?: string;
  /** Wave 3: Local KB transport (provides loadedConfig() vault settings for /node/v1/kb/missing-blobs). */
  kbNodes?: KbNodeTransport;
  /** Wave 3: Optional explicit vault config override (used in unit tests). */
  vaultConfig?: VaultConfig;
  /** Wave 3: Optional factory override for ReadOnlyBlobStore (used in unit tests). */
  openReadOnlyBlobStore?: (cfg: VaultConfig, opts?: BlobStoreFactoryOpts) => ReadOnlyBlobStore;
  /** Wave 3: Optional secret resolver override (defaults to hub/src/secrets.ts `secret`). */
  getSecret?: (name: string) => string | undefined;
  /** Wave 3: Optional node group override for kb-incoming staging permissions (defaults to UT_NODE_GROUP). */
  nodeGroup?: string;
  nodes: NodeRegistry;
  engine: TaskEngine;
  callLocalNode?: LocalNodeCaller;
}

const bad = (error: string, status = 400, code?: string): Out => ({
  status,
  body: code ? { error, code } : { error },
});

function asLocalKbTransport(kbNodes?: KbNodeTransport): LocalKbTransport | undefined {
  if (!kbNodes) return undefined;
  const cand = kbNodes as Partial<LocalKbTransport>;
  if (typeof cand.loadedConfig === "function") return cand as LocalKbTransport;
  return undefined;
}

function resolveVaultConfigForNodeApi(d: NodeApiDeps): VaultConfig | null {
  if (d.vaultConfig) return d.vaultConfig;
  const localKb = asLocalKbTransport(d.kbNodes);
  const loaded = localKb?.loadedConfig();
  if (!loaded) return null;
  if (loaded.cfg.vault) return loaded.cfg.vault;
  return {
    driver: "file",
    localDir: join(dirname(loaded.cfg.dbPath), "vault"),
    spoolDir: join(dirname(loaded.cfg.dbPath), "vault-spool"),
  };
}

/** Verify that a Vault key's embedded 64-hex hash matches the declared original_sha256. */
export function vaultKeyMatchesOriginalSha(vaultKey: string, originalSha256: string): boolean {
  const sha = originalSha256.toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(sha)) return false;
  const p2 = sha.slice(0, 2);
  return (
    vaultKey === `work/${p2}/${sha}` ||
    vaultKey === `personal/${p2}/${sha}` ||
    vaultKey === `sessions/${p2}/${sha}.jsonl.gz` ||
    vaultKey === `preview/${sha}.pdf`
  );
}

/** Streaming SHA-256 verification (O(1) RAM for uploads up to 500 MiB). */
async function streamSha256(filePath: string): Promise<string> {
  const hash = createHash("sha256");
  const rs = createReadStream(filePath, { highWaterMark: 64 * 1024 });
  try {
    for await (const chunk of rs) {
      hash.update(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk as Uint8Array));
    }
    return hash.digest("hex");
  } finally {
    rs.destroy();
  }
}

/** Run async mapper over items with bounded concurrency, preserving input order. */
async function mapBounded<T, R>(items: readonly T[], concurrency: number, fn: (item: T, idx: number) => Promise<R>): Promise<R[]> {
  const results = new Array<R>(items.length);
  let cursor = 0;
  const workerCount = Math.min(Math.max(1, concurrency), items.length);
  await Promise.all(
    Array.from({ length: workerCount }, async () => {
      while (true) {
        const i = cursor++;
        if (i >= items.length) break;
        results[i] = await fn(items[i]!, i);
      }
    }),
  );
  return results;
}

function createKeyedMutex() {
  const tails = new Map<string, Promise<void>>();
  return async <T>(key: string, fn: () => Promise<T>): Promise<T> => {
    const prev = tails.get(key) ?? Promise.resolve();
    let release!: () => void;
    const gate = new Promise<void>((res) => { release = res; });
    const tail = prev.then(() => gate, () => gate);
    tails.set(key, tail);
    try {
      await prev;
      return await fn();
    } finally {
      release();
      if (tails.get(key) === tail) tails.delete(key);
    }
  };
}

export function nodeRoutes(d: NodeApiDeps) {
  const withUploadLock = createKeyedMutex();

  return async (req: Req, caller: DispatchCaller): Promise<Out> => {
    if (caller.role !== "node") return bad("not a node", 403);   // authorize() already said so; a second lock
    const device = caller.device_id;
    const [path] = req.path.split("?", 1) as [string];
    const post = req.method === "POST";
    if (post && path === "/node/v1/hello") return d.nodes.hello(device, req.body, caller.peer);
    if (post && path === "/node/v1/status") return d.nodes.status(device, req.body);
    const ev = /^\/node\/v1\/tasks\/(t\d{1,15})\/events$/.exec(path);
    if (post && ev) return d.engine.events(device, ev[1]!, req.body);
    if (post && path === "/node/v1/permissions") return d.engine.permission(device, req.body);
    if (post && path === "/node/v1/tool-calls") {
      // #94: mcp_local opens ad hoc calls to the node on the hub's own machine only; mcp_open to every node
      const c = consoleConf();
      return d.engine.toolCall(device, req.body, c.mcp_open === true || (c.mcp_local === true && device === "local"));
    }
    if (post && path === "/node/v1/blobs") {
      const hasVaultKey =
        req.body !== null &&
        typeof req.body === "object" &&
        "vault_key" in req.body &&
        (req.body as { vault_key?: unknown }).vault_key !== undefined;
      if (hasVaultKey) {
        return vaultBlobPut(d, device, req.body, withUploadLock);
      }
      return blobPut(d.blobs, device, req.body);
    }
    if (post && path === "/node/v1/kb/missing-blobs") {
      return handleKbMissingBlobs(d, req.body);
    }
    if (post && path === "/node/v1/kb/push-delta") {
      return handleKbPushDelta(d, device, req.body);
    }
    if (post && path === "/node/v1/kb/notify") {
      if (device !== "local") return bad("仅允许本机节点推送知识库变更通知", 403, "local_node_only");
      const parsed = KbNotifyReq.safeParse(req.body);
      if (!parsed.success) return bad("bad kb notify payload (max 200 docs/entities per call)", 400, "invalid_request");
      if (!d.db) return bad("hub db not wired for kb notify", 503, "kb_busy");
      const docs = parsed.data.docs ?? [];
      const entities = parsed.data.entities ?? [];
      const counts = d.db.tx(() => ({
        docs: upsertKbDocSignals(d.db!, docs),
        entities: upsertWikiEntitySignals(d.db!, entities),
      }));
      const res: KbNotifyRes = { ok: true, docs: counts.docs, entities: counts.entities };
      return { status: 200, body: res };
    }
    return bad(`no route ${req.method} ${path}`, 404);
  };
}

/**
 * POST /node/v1/kb/missing-blobs (Wave 3 §4.2):
 * Checks ReadOnlyBlobStore.head() with concurrency <= 16; compares personal/* against expectedUtev1Size(payload_bytes)
 * so encrypted personal blobs never trigger infinite re-uploads.
 */
async function handleKbMissingBlobs(d: NodeApiDeps, body: unknown): Promise<Out> {
  const parsed = KbMissingBlobsReq.safeParse(body);
  if (!parsed.success) {
    return bad("bad missing-blobs request", 400, "invalid_request");
  }
  const vaultCfg = resolveVaultConfigForNodeApi(d);
  const openStore = d.openReadOnlyBlobStore ?? createReadOnlyBlobStore;
  if (!vaultCfg && !d.openReadOnlyBlobStore) {
    return bad("本机知识库 Vault 未配置", 503, "vault_unavailable");
  }
  let store: ReadOnlyBlobStore | undefined;
  try {
    store = openStore(
      vaultCfg ?? { driver: "file", localDir: join(dirname(d.blobs), "kb-vault") },
      { getSecret: d.getSecret ?? secret },
    );
    const activeStore = store;
    const checks = await mapBounded(parsed.data.items, MISSING_BLOBS_CONCURRENCY, async (item) => {
      const head = await activeStore.head(item.blob_key);
      const expectedBytes = item.blob_key.startsWith("personal/")
        ? expectedUtev1Size(item.payload_bytes)
        : item.payload_bytes;
      return !head.exists || head.bytes !== expectedBytes ? item.blob_key : null;
    });
    const seen = new Set<string>();
    const missing: string[] = [];
    for (const k of checks) {
      if (k && !seen.has(k)) {
        seen.add(k);
        missing.push(k);
      }
    }
    const res: KbMissingBlobsRes = { missing };
    return { status: 200, body: res };
  } catch (err) {
    return bad(`Vault 校验失败：${String((err as Error)?.message ?? err).slice(0, 160)}`, 503, "vault_unavailable");
  } finally {
    try { store?.close?.(); } catch { /* ignore */ }
  }
}

/**
 * POST /node/v1/blobs with vault_key (Wave 3 §4.2):
 * Serializes per (device_id, sha) via async mutex, writes chunks into $UT_HOME/kb-incoming/.tmp-<deviceHash12>-<sha>
 * (0640 ut:ut-h), stream-verifies transfer_sha256 on final chunk (422 + unlink on mismatch), delegates encryption &
 * S3 commit to VPS local node via validated staging_id ONLY (never a path), and unlinks staging file in finally.
 */
async function vaultBlobPut(
  d: NodeApiDeps,
  device: string,
  body: unknown,
  withUploadLock: <T>(key: string, fn: () => Promise<T>) => Promise<T>,
): Promise<Out> {
  const b = BlobPut.safeParse(body);
  if (!b.success) return bad("bad vault blob piece", 400, "invalid_request");
  const { sha, offset, data_b64, total, vault_key, original_sha256, payload_encoding } = b.data;
  if (!vault_key || !original_sha256 || !payload_encoding) {
    return bad("vault_key upload requires original_sha256 and payload_encoding", 400, "invalid_request");
  }
  if (!vaultKeyMatchesOriginalSha(vault_key, original_sha256)) {
    return bad("vault_key does not match original_sha256", 400, "invalid_request");
  }
  if (payload_encoding === "identity" && sha !== original_sha256) {
    return bad("identity payload transfer sha must match original_sha256", 400, "invalid_request");
  }
  if (total > VAULT_BLOB_PUT_MAX) {
    return bad(`vault blob 太大（上限 ${VAULT_BLOB_PUT_MAX} 字节）`, 413, "payload_too_large");
  }

  const stagingDir = d.kbIncoming ?? join(dirname(d.blobs), "kb-incoming");
  let nodeGid: number | undefined;
  try {
    nodeGid = ensureNodeDir(stagingDir, d.nodeGroup);
  } catch (err) {
    return bad(`kb-incoming 目录不可用：${String((err as Error)?.message ?? err).slice(0, 160)}`, 503, "vault_unavailable");
  }

  const deviceHash12 = createHash("sha256").update(device).digest("hex").slice(0, 12);
  const stagingId = `${deviceHash12}-${sha}`;
  const tmp = join(stagingDir, `.tmp-${stagingId}`);

  return withUploadLock(`${stagingDir}:${device}:${sha}`, async (): Promise<Out> => {
    let have = 0;
    if (existsSync(tmp)) {
      const st = lstatSync(tmp);
      if (st.isSymbolicLink() || !st.isFile()) {
        return bad("invalid staging entry", 400, "invalid_request");
      }
      have = st.size;
      if (have > total) {
        try { unlinkSync(tmp); } catch { /* ignore */ }
        have = 0;
      }
    }
    if (offset !== have) {
      return { status: 200, body: { done: false, next_offset: have } satisfies BlobPutRes };
    }

    const data = Buffer.from(data_b64, "base64");
    if (have + data.length > total) {
      try { if (existsSync(tmp)) unlinkSync(tmp); } catch { /* ignore */ }
      return bad("比 total 长", 400, "invalid_request");
    }

    appendFileSync(tmp, data, { mode: 0o640 });
    if (process.platform !== "win32") {
      if (nodeGid !== undefined) chownSync(tmp, -1, nodeGid);
      chmodSync(tmp, 0o640);
    }

    const size = have + data.length;
    if (size < total) {
      return { status: 200, body: { done: false, next_offset: size } satisfies BlobPutRes };
    }

    // Final chunk reached: stream-verify SHA, hand off validated staging_id to local node, ALWAYS unlink in finally.
    try {
      const got = await streamSha256(tmp);
      if (got !== sha) {
        return bad("sha 对不上，重传", 422, "sha_mismatch");
      }
      if (!d.callLocalNode) {
        return bad("本机知识库写入节点未连接", 503, "local_node_offline");
      }
      const commitRes = await d.callLocalNode(
        "/node/v1/kb/commit-blob",
        {
          staging_id: stagingId,
          vault_key,
          transfer_sha256: sha,
          original_sha256,
          payload_bytes: total,
          payload_encoding,
        },
        60_000,
      );
      if (commitRes.status !== 200) {
        const bodyObj = commitRes.body as { error?: unknown; code?: unknown } | undefined;
        const msg = String(bodyObj?.error ?? `commit-blob 返回 ${commitRes.status}`);
        const code = typeof bodyObj?.code === "string" && bodyObj.code ? bodyObj.code : "vault_unavailable";
        return bad(msg, commitRes.status, code);
      }
      const checked = KbCommitBlobRes.safeParse(commitRes.body);
      if (!checked.success) {
        return bad("本机节点 commit-blob 返回格式异常", 503, "vault_unavailable");
      }
      return { status: 200, body: { done: true, next_offset: total } satisfies BlobPutRes };
    } finally {
      try {
        if (existsSync(tmp)) unlinkSync(tmp);
      } catch {
        // best-effort unlink; >24h orphan prune in storage.ts acts as safety net
      }
    }
  });
}

/**
 * POST /node/v1/kb/push-delta (Wave 3 §4.1–4.2):
 * Enforces KB-03 hard online-source rejection (403 online_source_forbidden), stamps authoritative
 * `origin_node = caller.device_id`, and forwards atomically to VPS local node `/node/v1/kb/apply-delta`.
 */
async function handleKbPushDelta(d: NodeApiDeps, device: string, body: unknown): Promise<Out> {
  const parsed = KbPushDeltaReq.safeParse(body);
  if (!parsed.success) {
    return bad("bad push-delta payload", 400, "invalid_request");
  }
  const { batch_id, upserts, deletes } = parsed.data;

  for (const item of upserts) {
    if (
      item.mount_id.startsWith("online:") ||
      item.category === "online_source" ||
      item.artifact_id.startsWith("art:online:") ||
      ONLINE_KINDS.has(item.kind)
    ) {
      return bad("边缘节点禁止推送线上数据源（由 VPS 权威节点独占采集）", 403, "online_source_forbidden");
    }
    if (item.blob_key !== "") {
      if (!VAULT_KEY_RE.test(item.blob_key)) {
        return bad(`invalid blob_key in delta upsert: ${item.artifact_id}`, 400, "invalid_request");
      }
      if (!vaultKeyMatchesOriginalSha(item.blob_key, item.blob_sha256)) {
        return bad(`blob_key does not match blob_sha256 in delta upsert: ${item.artifact_id}`, 400, "invalid_request");
      }
    }
  }
  for (const del of deletes) {
    if (del.mount_id.startsWith("online:") || del.artifact_id.startsWith("art:online:")) {
      return bad("边缘节点禁止删除线上数据源（由 VPS 权威节点独占采集）", 403, "online_source_forbidden");
    }
  }

  if (!d.callLocalNode) {
    return bad("本机知识库写入节点未连接", 503, "local_node_offline");
  }

  const res = await d.callLocalNode(
    "/node/v1/kb/apply-delta",
    {
      batch_id,
      origin_node: device,
      upserts,
      deletes,
    },
    30_000,
  );
  return { status: res.status, body: res.body };
}

/**
 * POST /node/v1/blobs (02 大载荷): pieces in order into a temp file of this node's; the piece that reaches `total`
 * is checked against the sha and only then becomes blobs/<sha>. A wrong offset gets the offset the hub wants.
 */
export function blobPut(dir: string, device: string, body: unknown): Out {
  const b = BlobPut.safeParse(body);
  if (!b.success) return bad("bad blob piece");
  const { sha, offset, data_b64, total } = b.data;
  if (total > BLOB_PUT_MAX) return bad(`blob 太大（上限 ${BLOB_PUT_MAX} 字节）`, 413);
  const final = join(dir, sha);
  if (existsSync(final)) return { status: 200, body: { done: true, next_offset: total } satisfies BlobPutRes };
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  // the device id is part of the name, so two nodes uploading the same sha don't write into one file
  const tmp = join(dir, `.tmp-up-${createHash("sha256").update(device).digest("hex").slice(0, 12)}-${sha}`);
  const have = existsSync(tmp) ? statSync(tmp).size : 0;
  if (offset !== have) return { status: 200, body: { done: false, next_offset: have } satisfies BlobPutRes };
  const data = Buffer.from(data_b64, "base64");
  if (have + data.length > total) { if (existsSync(tmp)) unlinkSync(tmp); return bad("比 total 长"); }
  appendFileSync(tmp, data, { mode: 0o600 });
  const size = have + data.length;
  if (size < total) return { status: 200, body: { done: false, next_offset: size } satisfies BlobPutRes };
  const got = createHash("sha256").update(readFileSync(tmp)).digest("hex");
  if (got !== sha) { unlinkSync(tmp); return bad("sha 对不上，重传", 422); }
  renameSync(tmp, final);
  return { status: 200, body: { done: true, next_offset: total } satisfies BlobPutRes };
}
