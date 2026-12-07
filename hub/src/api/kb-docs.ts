// Knowledge Base 1.0 HTTP/Noise routes on /api/v1/kb/{docs,doc,doc-meta,original} (Wave 1-C).
// - All reads use short-lived SQLITE_OPEN_READONLY handles via LocalKbTransport.withLocalDb.
// - All writes delegate strictly to the live local `ut-node` socket via callLocalNode (never touching kb.sqlite writable).
// - Original streaming drives `decrypt` strictly from authoritative `blob_encoding` (never magic-byte sniffing) and enforces
//   the 4 MiB server-side `decompress=1` cap (413 use_compressed_stream) + 50x zip-bomb guard (422 zip_bomb_rejected).
import { basename, dirname, extname, join } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { Transform } from "node:stream";
import { createGunzip } from "node:zlib";
import type { z } from "zod";
import {
  KbDocMetaReq,
  KbDocQuery,
  KbDocsQuery,
  KbOriginalQuery,
  type KbDocEvent,
  type KbDocMetaRes,
  type KbDocRes,
  type KbDocsRes,
  type KbDocSummary,
  type KbMatterRef,
  type KbOriginalRes,
  type KbWikiRef,
  type WikiEntityEvent,
} from "../../../protocol/api/kb.ts";
import { BLOB_CHUNK } from "../../../protocol/api/read.ts";
import type { Req } from "../../../protocol/frames.ts";
import { KbApplyMetaRes, KbRenderPreviewRes } from "../../../protocol/node/kb.ts";
import {
  getKbDocDetail,
  queryKbDocs,
  resolveArtifactBlob,
  type KbDocDetailResult,
  type QueryKbDocsOpts,
  type QueryKbDocsResult,
  type ResolvedArtifactBlob,
} from "../../../kb/src/query.ts";
import type { LoadedKbConfig } from "../../../kb/src/types.ts";
import {
  computePreviewVaultKey,
  createReadOnlyBlobStore,
  derivePreviewPdfFilename,
  PREVIEW_MAX_SOURCE_BYTES,
  resolvePreviewOfficeExt,
  VaultDecryptRequiredError,
  VaultInvalidKeyError,
  VaultKeyMissingError,
  type BlobStoreFactoryOpts,
  type ReadOnlyBlobStore,
  type VaultConfig,
} from "../../../kb/src/vault/read.ts";
import type { Db, Row } from "../db/db.ts";
import {
  LocalKbRecoveryNeeded,
  type LocalKbTransport,
  type LocalNodeCaller,
} from "../kb/local-transport.ts";
import { syncPages } from "../memory/wiki.ts";
import { secret } from "../secrets.ts";
import type { KbNodeTransport } from "../tools/registry.ts";
import type { Caller } from "./authz.ts";
import { withOpAsync, type Out } from "./ops.ts";
import { headSeq } from "./views.ts";

export const MAX_SERVER_DECOMPRESS_END = 4 * 1024 * 1024; // 4 MiB
export const MAX_ZIP_BOMB_RATIO = 50;

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface KbDocsRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

/** Optional injectable overrides for unit tests (production uses kb/src/query.ts + kb/src/vault/read.ts). */
export interface KbDocsOps {
  queryKbDocs?: (db: DatabaseSync, opts: QueryKbDocsOpts) => QueryKbDocsResult;
  getKbDocDetail?: (db: DatabaseSync, artifactId: string, scope: "owner" | "non_sensitive" | "work_only") => KbDocDetailResult | null;
  resolveArtifactBlob?: (
    db: DatabaseSync,
    artifactId: string,
    opts?: { sha?: string; scope?: "owner" | "non_sensitive" | "work_only"; isOwnerClient?: boolean },
  ) => ResolvedArtifactBlob | null;
  openBlobStore?: (cfg: VaultConfig, opts?: BlobStoreFactoryOpts) => ReadOnlyBlobStore;
  /** Optional override for owner-client check on private_self / personal/* originals (defaults to caller.role === "client"). */
  isOwnerClient?: (caller: Caller) => boolean;
}

export interface KbDocsRouteDeps {
  db: Db;
  kbNodes?: KbNodeTransport;
  callLocalNode?: LocalNodeCaller;
  agentHome?: () => string | undefined;
  kbOps?: KbDocsOps;
}

const errOut = (status: number, error: string, code: string): Out => ({ status, body: { error, code } });

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

function parseQBool(v: string | undefined): boolean | undefined {
  if (v === undefined) return undefined;
  return v === "1" || v === "true";
}

function escapeLike(s: string): string {
  return s.replace(/[\\%_]/g, (c) => `\\${c}`);
}

function asLocalKbTransport(kbNodes?: KbNodeTransport): LocalKbTransport | undefined {
  if (!kbNodes) return undefined;
  const cand = kbNodes as Partial<LocalKbTransport>;
  if (typeof cand.withLocalDb === "function" && typeof cand.loadedConfig === "function") {
    return cand as LocalKbTransport;
  }
  return undefined;
}

/** Convert a KbDocSummary into a real-time KbDocEvent signal row. */
export function docSummaryToEvent(doc: KbDocSummary, ts = Date.now()): KbDocEvent {
  return {
    id: doc.id,
    entity_id: doc.entity_id,
    domain: doc.domain,
    title: doc.title,
    doc_class: doc.doc_class,
    lifecycle_status: doc.lifecycle_status,
    doc_family_id: doc.doc_family_id,
    inbox_state: doc.inbox_state,
    vault_status: doc.vault_status,
    version_label: doc.version_label,
    version_count: Math.max(1, doc.version_count),
    mtime: doc.mtime,
    ts,
  };
}

/**
 * Synchronously upsert rows into ut.db:kb_doc_signals and emit explicit `kb_doc` change_log events.
 * Safe to call inside an existing db.tx() or standalone.
 */
export function upsertKbDocSignals(db: Db, docs: readonly KbDocEvent[]): number {
  if (docs.length === 0) return 0;
  return db.tx(() => {
    const seen = new Set<string>();
    let count = 0;
    for (const d of docs) {
      if (seen.has(d.id)) continue;
      seen.add(d.id);
      db.run(
        `INSERT INTO kb_doc_signals(
           id, entity_id, domain, title, doc_class, lifecycle_status,
           doc_family_id, inbox_state, vault_status, version_label, version_count, mtime, ts
         ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(id) DO UPDATE SET
           entity_id = excluded.entity_id,
           domain = excluded.domain,
           title = excluded.title,
           doc_class = excluded.doc_class,
           lifecycle_status = excluded.lifecycle_status,
           doc_family_id = excluded.doc_family_id,
           inbox_state = excluded.inbox_state,
           vault_status = excluded.vault_status,
           version_label = excluded.version_label,
           version_count = excluded.version_count,
           mtime = excluded.mtime,
           ts = excluded.ts`,
        d.id,
        d.entity_id,
        d.domain,
        d.title,
        d.doc_class,
        d.lifecycle_status,
        d.doc_family_id,
        d.inbox_state,
        d.vault_status,
        d.version_label,
        Math.max(1, d.version_count),
        d.mtime,
        d.ts,
      );
      db.emit("kb_doc", d.id);
      count++;
    }
    return count;
  });
}

/**
 * Synchronously upsert rows into ut.db:wiki_entity_signals and emit explicit `wiki_entity` change_log events.
 */
export function upsertWikiEntitySignals(db: Db, entities: readonly WikiEntityEvent[]): number {
  if (entities.length === 0) return 0;
  return db.tx(() => {
    const seen = new Set<string>();
    let count = 0;
    for (const e of entities) {
      if (seen.has(e.id)) continue;
      seen.add(e.id);
      db.run(
        `INSERT INTO wiki_entity_signals(id, path, title, visibility, compiled_at, dirty, commit_sha, ts)
         VALUES (?,?,?,?,?,?,?,?)
         ON CONFLICT(id) DO UPDATE SET
           path = excluded.path,
           title = excluded.title,
           visibility = excluded.visibility,
           compiled_at = excluded.compiled_at,
           dirty = excluded.dirty,
           commit_sha = excluded.commit_sha,
           ts = excluded.ts`,
        e.id,
        e.path,
        e.title,
        e.visibility,
        e.compiled_at,
        e.dirty ? 1 : 0,
        e.commit_sha,
        e.ts,
      );
      db.emit("wiki_entity", e.id);
      count++;
    }
    return count;
  });
}

function resolveHubRelations(db: Db, artifactId: string, entityId: string | null, agentHome?: string): {
  wiki_refs: KbWikiRef[];
  matters: KbMatterRef[];
} {
  if (agentHome) {
    try {
      syncPages({ db, agentHome });
    } catch {
      // best effort
    }
  }
  const wikiRefs: KbWikiRef[] = [];
  const seenWiki = new Set<string>();
  const addWiki = (r: Row) => {
    const path = String(r.path);
    if (seenWiki.has(path)) return;
    seenWiki.add(path);
    wikiRefs.push({
      path,
      title: r.title == null ? null : String(r.title),
      visibility: r.visibility == null ? null : String(r.visibility),
      rel_type: "cites_wiki",
    });
  };
  try {
    // Real kb.sqlite artifact IDs already start with "art:" (compiled Wiki pages cite `[art:...]`).
    // Match `[<artifactId>]` directly when prefixed, or both `[art:<id>]` and `[<id>]` otherwise.
    const artTags = artifactId.startsWith("art:")
      ? [`%[${escapeLike(artifactId)}]%`]
      : [`%[art:${escapeLike(artifactId)}]%`, `%[${escapeLike(artifactId)}]%`];
    for (const artTag of artTags) {
      for (const r of db.all<Row>(
        `SELECT p.path, p.title, p.visibility
           FROM pages_fts f
           JOIN pages p ON p.path = f.path
          WHERE f.body LIKE ? ESCAPE '\\'
          LIMIT 20`,
        artTag,
      )) {
        addWiki(r);
      }
    }
    if (entityId) {
      const entTag = `%entity_id: ${escapeLike(entityId)}%`;
      for (const r of db.all<Row>(
        `SELECT p.path, p.title, p.visibility
           FROM pages_fts f
           JOIN pages p ON p.path = f.path
          WHERE f.body LIKE ? ESCAPE '\\'
          LIMIT 10`,
        entTag,
      )) {
        addWiki(r);
      }
      const slug = entityId.split(":").pop()?.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, "-");
      if (slug) {
        for (const r of db.all<Row>(
          `SELECT path, title, visibility
             FROM pages
            WHERE path IN (?, ?, ?)`,
          `projects/${slug}.md`,
          `topics/${slug}.md`,
          `studies/${slug}.md`,
        )) {
          addWiki(r);
        }
      }
    }
  } catch {
    // pages_fts optional in minimal DBs
  }

  const matters: KbMatterRef[] = [];
  if (entityId) {
    try {
      const rows = db.all<Row>(
        `SELECT m.id, m.title, m.status, m.domain
           FROM matter_kb mk
           JOIN matters m ON m.id = mk.matter_id
          WHERE mk.entity_id = ? AND m.status != 'merged'
          ORDER BY COALESCE(m.last_activity_at, m.opened_at, 0) DESC, m.id DESC
          LIMIT 50`,
        entityId,
      );
      for (const r of rows) {
        matters.push({
          id: String(r.id),
          title: r.title == null ? null : String(r.title),
          status: String(r.status),
          domain: r.domain == null ? null : String(r.domain),
          rel_type: "supports_matter",
        });
      }
    } catch {
      // matter_kb optional
    }
  }
  return { wiki_refs: wikiRefs, matters };
}

const MIME_BY_EXT: Record<string, string> = {
  ".md": "text/markdown; charset=utf-8",
  ".txt": "text/plain; charset=utf-8",
  ".csv": "text/csv; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".jsonl": "application/x-ndjson; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".htm": "text/html; charset=utf-8",
  ".pdf": "application/pdf",
  ".doc": "application/msword",
  ".docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  ".ppt": "application/vnd.ms-powerpoint",
  ".pptx": "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  ".xls": "application/vnd.ms-excel",
  ".xlsx": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
};

function sanitizeFilename(raw: string, fallback = "original"): string {
  const clean = raw
    .replace(/[\r\n\0/\\:*?"<>|]/g, "_")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 180);
  return clean || fallback;
}

function deriveFilename(resolved: ResolvedArtifactBlob): string {
  const uri = resolved.uri.trim();
  if (uri && !/^https?:\/\//i.test(uri) && !uri.startsWith("feishu:") && !uri.startsWith("conversation:")) {
    const cleanUri = uri.replace(/^file:\/\//i, "").split(/[?#]/, 1)[0] ?? "";
    const base = basename(cleanUri);
    if (base && base !== "." && base !== "/") return sanitizeFilename(base);
  }
  const title = sanitizeFilename(resolved.title || resolved.artifact_id);
  if (resolved.kind === "session_digest" && !title.endsWith(".jsonl")) return `${title}.jsonl`;
  if (resolved.kind.startsWith("feishu_") || resolved.kind.startsWith("git_") || resolved.kind === "sdlc_item" || resolved.kind === "jira_issue") {
    return title.endsWith(".json") ? title : `${title}.json`;
  }
  return title;
}

function deriveMime(resolved: ResolvedArtifactBlob, filename: string): string {
  if (resolved.blob_mime && resolved.blob_mime.trim()) return resolved.blob_mime.trim();
  const ext = extname(filename).toLowerCase();
  if (ext && MIME_BY_EXT[ext]) return MIME_BY_EXT[ext]!;
  if (resolved.kind === "markdown") return "text/markdown; charset=utf-8";
  if (resolved.kind === "pdf") return "application/pdf";
  if (resolved.kind === "html") return "text/html; charset=utf-8";
  if (resolved.kind === "session_digest") return "application/x-ndjson; charset=utf-8";
  return "application/octet-stream";
}

function defaultVaultConfig(loaded: LoadedKbConfig): VaultConfig {
  if (loaded.cfg.vault) return loaded.cfg.vault;
  return {
    driver: "file",
    localDir: join(dirname(loaded.cfg.dbPath), "vault"),
    spoolDir: join(dirname(loaded.cfg.dbPath), "vault-spool"),
  };
}

class ZipBombError extends Error {
  readonly code = "zip_bomb_rejected";
  constructor() {
    super("压缩比异常，已拒绝解压");
    this.name = "ZipBombError";
  }
}

class CorruptGzipError extends Error {
  readonly code = "zip_bomb_rejected";
  constructor(msg: string) {
    super(msg);
    this.name = "CorruptGzipError";
  }
}

/**
 * Stream-decompress a bounded byte slice `[offset, offset + chunkLen)` from a gzipped readable stream.
 * Enforces the zip-bomb ratio ceiling (`outBytes / Math.max(inBytes, 1024) > 50`) on every output chunk
 * and destroys upstream immediately once enough bytes are collected (O(1) peak RAM).
 */
async function readBoundedDecompressedSlice(
  source: NodeJS.ReadableStream,
  offset: number,
  chunkLen: number,
): Promise<{ data: Buffer; hasMore: boolean }> {
  const targetEnd = offset + chunkLen;
  // Probe 1 extra byte past targetEnd so we know accurately whether more data exists when original_bytes === 0.
  const probeEnd = targetEnd + 1;

  return new Promise<{ data: Buffer; hasMore: boolean }>((resolve, reject) => {
    let inBytes = 0;
    let outBytes = 0;
    let hasMore = false;
    let settled = false;
    const collected: Buffer[] = [];

    const counter = new Transform({
      transform(chunk: Buffer, _enc, cb) {
        inBytes += chunk.length;
        cb(null, chunk);
      },
    });
    const gunzip = createGunzip();

    const destroyAll = () => {
      try { (source as { destroy?: () => void }).destroy?.(); } catch { /* ignore */ }
      try { counter.destroy(); } catch { /* ignore */ }
      try { gunzip.destroy(); } catch { /* ignore */ }
    };

    const finish = (err?: Error) => {
      if (settled) return;
      settled = true;
      destroyAll();
      if (err) reject(err);
      else resolve({ data: Buffer.concat(collected), hasMore });
    };

    gunzip.on("data", (chunk: Buffer) => {
      if (settled) return;
      const chunkStart = outBytes;
      outBytes += chunk.length;

      if (outBytes / Math.max(inBytes, 1024) > MAX_ZIP_BOMB_RATIO) {
        finish(new ZipBombError());
        return;
      }

      if (chunkLen > 0 && outBytes > offset && chunkStart < targetEnd) {
        const sliceStart = Math.max(0, offset - chunkStart);
        const sliceEnd = Math.min(chunk.length, targetEnd - chunkStart);
        if (sliceEnd > sliceStart) {
          collected.push(Buffer.from(chunk.subarray(sliceStart, sliceEnd)));
        }
      }

      if (outBytes >= probeEnd) {
        hasMore = true;
        finish();
      }
    });

    gunzip.on("end", () => {
      finish();
    });

    gunzip.on("error", (err) => {
      if (settled) return;
      const msg = String((err as Error)?.message ?? err);
      finish(new CorruptGzipError(`压缩流损坏：${msg.slice(0, 120)}`));
    });

    source.on("error", (err) => {
      if (settled) return;
      finish(err instanceof Error ? err : new Error(String(err)));
    });

    counter.on("error", (err) => {
      if (settled) return;
      finish(err instanceof Error ? err : new Error(String(err)));
    });

    source.pipe(counter).pipe(gunzip);
  });
}

function mapVaultError(err: unknown): Out {
  if (err instanceof ZipBombError || err instanceof CorruptGzipError) {
    return errOut(422, err.message, "zip_bomb_rejected");
  }
  if (err instanceof VaultDecryptRequiredError) {
    return errOut(403, "无权读取未解密的私密原件", "forbidden_scope");
  }
  if (err instanceof VaultInvalidKeyError) {
    return errOut(404, "无效的原件标识", "not_found");
  }
  if (err instanceof VaultKeyMissingError) {
    return errOut(503, "私密 Vault 密钥未配置", "vault_unavailable");
  }
  const code = (err as NodeJS.ErrnoException | undefined)?.code;
  if (code === "ENOENT") {
    return errOut(409, "Vault 中暂未找到该原件", "vault_not_ready");
  }
  return errOut(503, `Vault 存储暂不可用：${String((err as Error)?.message ?? err).slice(0, 160)}`, "vault_unavailable");
}

function extractNodeErrorCode(status: number, body: unknown): string {
  const b = body as { code?: unknown } | undefined;
  if (typeof b?.code === "string" && b.code) return b.code;
  if (status === 400) return "invalid_request";
  if (status === 403) return "forbidden_scope";
  if (status === 404) return "not_found";
  if (status === 409) return "conflicting_meta";
  if (status === 413) return "preview_source_too_large";
  if (status === 503) return "kb_busy";
  return "internal_error";
}

export function kbDocsRoutes(d: KbDocsRouteDeps): KbDocsRoute[] {
  const { db } = d;
  const queryDocsFn = d.kbOps?.queryKbDocs ?? queryKbDocs;
  const getDocDetailFn = d.kbOps?.getKbDocDetail ?? getKbDocDetail;
  const resolveBlobFn = d.kbOps?.resolveArtifactBlob ?? resolveArtifactBlob;
  const openStoreFn = d.kbOps?.openBlobStore ?? createReadOnlyBlobStore;
  const isOwnerClientFn = d.kbOps?.isOwnerClient ?? ((c: Caller) => c.role === "client");

  return [
    {
      method: "GET",
      path: "/api/v1/kb/docs",
      fn: (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        const q = parse(KbDocsQuery, req.query);
        if (!q) return errOut(400, "invalid kb docs query parameters", "invalid_request");

        const localKb = asLocalKbTransport(d.kbNodes);
        const emptyRes = (): KbDocsRes => ({
          seq: headSeq(db),
          connected: false,
          items: [],
          total: 0,
          next_cursor: null,
          counts: { canonical: 0, draft: 0, superseded: 0, legacy: 0, inbox_pending: 0 },
        });
        if (!localKb) return { status: 200, body: emptyRes() };

        const opts: QueryKbDocsOpts = {
          entityId: q.entity_id?.trim() || undefined,
          domain: q.domain?.trim() || undefined,
          docClass: q.doc_class,
          lifecycle: q.lifecycle ?? "canonical",
          kind: q.kind?.trim() || undefined,
          inbox: parseQBool(q.inbox),
          q: q.q?.trim() || undefined,
          grouped: q.grouped !== undefined ? parseQBool(q.grouped) : true,
          sort: q.sort ?? "mtime",
          limit: q.limit ?? 50,
          cursor: q.cursor,
          scope: "owner",
        };
        try {
          const result = localKb.withLocalDb((kbDb) => queryDocsFn(kbDb, opts));
          if (!result) return { status: 200, body: emptyRes() };
          const body: KbDocsRes = {
            seq: headSeq(db),
            connected: true,
            items: result.items,
            total: result.total,
            next_cursor: result.next_cursor,
            counts: result.counts,
          };
          return { status: 200, body };
        } catch (err) {
          if (err instanceof LocalKbRecoveryNeeded) {
            return errOut(503, err.message, "kb_busy");
          }
          throw err;
        }
      },
    },

    {
      method: "GET",
      path: "/api/v1/kb/doc",
      fn: (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        const q = parse(KbDocQuery, req.query);
        if (!q) return errOut(400, "artifact_id is required (1..500 chars)", "invalid_request");

        const localKb = asLocalKbTransport(d.kbNodes);
        if (!localKb) return errOut(404, "本机知识库未连接或未就绪", "not_found");

        let detail: KbDocDetailResult | null | undefined;
        try {
          detail = localKb.withLocalDb((kbDb) => getDocDetailFn(kbDb, q.artifact_id, "owner"));
        } catch (err) {
          if (err instanceof LocalKbRecoveryNeeded) return errOut(503, err.message, "kb_busy");
          throw err;
        }
        if (!detail) return errOut(404, "文档不存在", "not_found");

        const hubRels = resolveHubRelations(db, detail.doc.id, detail.doc.entity_id, d.agentHome?.());
        const body: KbDocRes = {
          seq: headSeq(db),
          doc: detail.doc,
          outline: detail.outline,
          preview_text: detail.preview_text,
          preview_truncated: detail.preview_truncated,
          versions: detail.versions,
          relations: {
            wiki_refs: hubRels.wiki_refs,
            matters: hubRels.matters,
            family_and_exports: detail.relations.family_and_exports,
            people_and_repos: detail.relations.people_and_repos,
          },
          classification: detail.classification,
          vault: detail.vault,
        };
        return { status: 200, body };
      },
    },

    {
      method: "POST",
      path: "/api/v1/kb/doc-meta",
      fn: (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        return withOpAsync(db, c, req, "kb.doc_meta", async () => {
          const parsed = parse(KbDocMetaReq, req.body);
          if (!parsed) return errOut(400, "invalid kb doc-meta payload", "invalid_request");
          if (!d.callLocalNode) {
            return errOut(503, "本机知识库写入节点未连接", "local_node_offline");
          }

          const nodeRes = await d.callLocalNode("/node/v1/kb/apply-meta", parsed, 12_000);
          if (nodeRes.status !== 200) {
            const msg = String((nodeRes.body as { error?: unknown } | undefined)?.error ?? `节点返回 ${nodeRes.status}`);
            const code = extractNodeErrorCode(nodeRes.status, nodeRes.body);
            return errOut(nodeRes.status, msg, code);
          }

          const applied = KbApplyMetaRes.safeParse(nodeRes.body);
          if (!applied.success) {
            return errOut(503, "本机知识库写入节点返回格式异常", "kb_busy");
          }

          // Synchronously upsert kb_doc_signals + db.emit INSIDE withOpAsync before seq is captured (zero seq race).
          const now = Date.now();
          const allDocs: KbDocSummary[] = [applied.data.doc, ...applied.data.affected_docs];
          const seq = db.tx(() => {
            upsertKbDocSignals(db, allDocs.map((doc) => docSummaryToEvent(doc, now)));
            return headSeq(db);
          });

          const body: KbDocMetaRes = {
            ok: true,
            seq,
            doc: applied.data.doc,
            affected_ids: applied.data.affected_docs.map((doc) => doc.id),
            rule_applied_count: applied.data.rule_applied_count,
            wiki_queued: applied.data.wiki_queued,
          };
          return { status: 200, body };
        });
      },
    },

    {
      method: "GET",
      path: "/api/v1/kb/original",
      fn: async (req, c) => {
        if (c.role !== "client") return errOut(403, "only a client device", "forbidden_scope");
        const q = parse(KbOriginalQuery, req.query);
        if (!q) return errOut(400, "invalid kb original query parameters", "invalid_request");

        const localKb = asLocalKbTransport(d.kbNodes);
        if (!localKb) return errOut(404, "本机知识库未连接或未就绪", "not_found");

        const isOwner = isOwnerClientFn(c);
        let lookup: { resolved: ResolvedArtifactBlob | null; loaded: LoadedKbConfig } | undefined;
        try {
          lookup = localKb.withLocalDb((kbDb, loaded) => ({
            resolved: resolveBlobFn(kbDb, q.artifact_id, {
              sha: q.sha,
              scope: isOwner ? "owner" : "work_only",
              isOwnerClient: isOwner,
            }),
            loaded,
          }));
        } catch (err) {
          if (err instanceof LocalKbRecoveryNeeded) return errOut(503, err.message, "kb_busy");
          throw err;
        }
        if (!lookup || !lookup.resolved) {
          return errOut(404, "文档或指定版本不存在", "not_found");
        }
        const resolved = lookup.resolved;

        if ((resolved.sensitivity === "private_self" || resolved.blob_key.startsWith("personal/")) && !isOwner) {
          return errOut(403, "无权访问私密原件", "forbidden_scope");
        }
        if (resolved.vault_status !== "stored" || !resolved.blob_key) {
          return errOut(409, "原件尚未归档到 Vault", "vault_not_ready");
        }

        const offset = q.offset ?? 0;
        const chunkLen = Math.min(q.len ?? BLOB_CHUNK, BLOB_CHUNK);
        const filename = deriveFilename(resolved);
        const mime = deriveMime(resolved, filename);
        const vaultCfg = defaultVaultConfig(lookup.loaded);

        if (q.preview === "pdf") {
          const officeExt = resolvePreviewOfficeExt({
            uri: resolved.uri,
            filename,
            kind: resolved.kind,
            mime,
          });
          if (!officeExt) {
            return errOut(400, "该文件格式不支持 PDF 预览转换", "unsupported_preview_format");
          }
          if (!/^[0-9a-f]{64}$/i.test(resolved.blob_sha256)) {
            return errOut(409, "原件尚未归档到 Vault", "vault_not_ready");
          }
          const normalizedSha = resolved.blob_sha256.trim().toLowerCase();
          if (resolved.original_bytes > PREVIEW_MAX_SOURCE_BYTES) {
            return errOut(413, "原件超过 50 MiB 预览上限，请直接下载查看", "preview_source_too_large");
          }

          const isPrivate =
            resolved.sensitivity === "private_self" || resolved.blob_key.startsWith("personal/");
          const previewKey = computePreviewVaultKey(normalizedSha, isPrivate);
          const previewDecrypt = isPrivate;
          const previewFilename = derivePreviewPdfFilename(filename);
          const previewEtag = `"${normalizedSha}:preview-pdf"`;

          let store: ReadOnlyBlobStore | undefined;
          try {
            store = openStoreFn(vaultCfg, { getSecret: secret });
            const head = await store.head(previewKey);
            if (!head.exists) {
              if (!d.callLocalNode) {
                return errOut(503, "本机预览转换服务未连接", "preview_unavailable");
              }
              let nodeRes: { status: number; body?: unknown };
              try {
                nodeRes = await d.callLocalNode(
                  "/node/v1/kb/render-preview",
                  {
                    artifact_id: q.artifact_id,
                    sha: normalizedSha,
                    scope: isOwner ? "owner" : "work_only",
                  },
                  45_000,
                );
              } catch {
                return errOut(503, "本机预览转换服务不可用", "preview_unavailable");
              }
              if (nodeRes.status !== 200) {
                const msg = String(
                  (nodeRes.body as { error?: unknown } | undefined)?.error ?? `预览节点返回 ${nodeRes.status}`,
                );
                const rawCode = extractNodeErrorCode(nodeRes.status, nodeRes.body);
                if (nodeRes.status === 503 && rawCode === "local_node_offline") {
                  return errOut(503, "本机预览转换节点离线", "preview_unavailable");
                }
                return errOut(nodeRes.status, msg, rawCode);
              }
              const rendered = KbRenderPreviewRes.safeParse(nodeRes.body);
              if (!rendered.success || rendered.data.preview_key !== previewKey) {
                return errOut(503, "本机预览转换节点返回格式异常", "preview_unavailable");
              }
              if (isPrivate && rendered.data.blob_encoding !== "aes256gcm") {
                return errOut(503, "私密预览未加密，已拒绝返回", "vault_unavailable");
              }
            }

            const { data, total } = await store.getRange(previewKey, offset, chunkLen, {
              decrypt: previewDecrypt,
            });
            const endOffset = offset + data.length;
            const nextOffset = data.length > 0 && endOffset < total ? endOffset : null;
            const body: KbOriginalRes = {
              data_b64: data.toString("base64"),
              total,
              next_offset: nextOffset,
              mime: "application/pdf",
              filename: previewFilename,
              content_encoding: "identity",
              sha256: normalizedSha,
              lifecycle_status: resolved.lifecycle_status,
              etag: previewEtag,
            };
            return { status: 200, body };
          } catch (err) {
            return mapVaultError(err);
          } finally {
            try { store?.close?.(); } catch { /* ignore */ }
          }
        }

        // Authoritative decrypt & compression flags derived strictly from DB `blob_encoding` (never magic-byte sniffing).
        const decrypt = resolved.blob_encoding === "aes256gcm" || resolved.blob_encoding === "gzip+aes256gcm";
        const isGzip = resolved.blob_encoding === "gzip" || resolved.blob_encoding === "gzip+aes256gcm";
        const wantDecompress = parseQBool(q.decompress) === true && isGzip;

        if (wantDecompress && offset + chunkLen > MAX_SERVER_DECOMPRESS_END) {
          return errOut(413, "请改用 decompress=0 客户端流式解压或下载原件", "use_compressed_stream");
        }

        const etag = `"${resolved.blob_sha256}:${wantDecompress ? "plain" : isGzip ? "gzip" : "raw"}"`;
        let store: ReadOnlyBlobStore | undefined;
        try {
          store = openStoreFn(vaultCfg, { getSecret: secret });
          if (wantDecompress) {
            const { stream } = await store.getStream(resolved.blob_key, { decrypt });
            const { data, hasMore } = await readBoundedDecompressedSlice(stream, offset, chunkLen);
            const total = resolved.original_bytes > 0 ? resolved.original_bytes : null;
            const endOffset = offset + data.length;
            const nextOffset =
              total !== null
                ? (data.length > 0 && endOffset < total ? endOffset : null)
                : (hasMore && data.length > 0 ? endOffset : null);
            const body: KbOriginalRes = {
              data_b64: data.toString("base64"),
              total,
              next_offset: nextOffset,
              mime,
              filename,
              content_encoding: "identity",
              sha256: resolved.blob_sha256,
              lifecycle_status: resolved.lifecycle_status,
              etag,
            };
            return { status: 200, body };
          }

          const { data, total } = await store.getRange(resolved.blob_key, offset, chunkLen, { decrypt });
          const endOffset = offset + data.length;
          const nextOffset = data.length > 0 && endOffset < total ? endOffset : null;
          const body: KbOriginalRes = {
            data_b64: data.toString("base64"),
            total,
            next_offset: nextOffset,
            mime,
            filename,
            content_encoding: isGzip ? "gzip" : "identity",
            sha256: resolved.blob_sha256,
            lifecycle_status: resolved.lifecycle_status,
            etag,
          };
          return { status: 200, body };
        } catch (err) {
          return mapVaultError(err);
        } finally {
          try { store?.close?.(); } catch { /* ignore */ }
        }
      },
    },
  ];
}
