// Lossless Vault archival pipelines (Phase 1A online snapshots, Phase 1B local files & 2-pass .jsonl.gz sessions).
// Runs completely outside SQLite write locks / transactions.
import { createHash, randomBytes } from "node:crypto";
import { createReadStream, createWriteStream, mkdirSync } from "node:fs";
import { stat, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pipeline } from "node:stream/promises";
import { createGzip } from "node:zlib";
import { domainDefaultSensitivity } from "../db.ts";
import {
  BoundedJsonlLineFeeder,
  createSessionParseState,
  finalizeSessionParseState,
  parseSessionJsonlFile,
  parseSessionJsonlLine,
  type SessionTurns,
} from "../ingest/parse-session.ts";
import { makeAliasResolver, makeSessionRouter, type Routing, type SessionRouter } from "../ingest/routing.ts";
import type { DiscoveredMountsResult } from "../ingest/sources/mounts.ts";
import { parseOnlinePluginItems, serializeOnlineSnapshot } from "../ingest/sources/online.ts";
import type { DiscoveredReposResult } from "../ingest/sources/repos.ts";
import type { ExistingArtifactRow, OverrideRow, PendingVaultUpload, VaultPhase1Result } from "../ingest/types.ts";
import { GENERIC_ALIAS_STOP, parsePluginSensitivity } from "../ingest/util.ts";
import type { ArtifactKind, KbConfig, SensitivityLevel } from "../types.ts";
import {
  encryptBufferUtev1,
  encryptFileToUtev1,
  requirePersonalKek,
  UTEV1_FLAG_GZIP,
  UTEV1_FLAG_RAW,
} from "./envelope.ts";
import { isPermanentVaultError, streamSha256File } from "./queue.ts";
import { expandHomeLocal } from "./read.ts";
import { sha256Hex } from "./sigv4.ts";
import { getBlobStoreRuntimeMeta } from "./store.ts";
import {
  expectedUtev1Size,
  MAX_ORIGINAL_BYTES,
  type ArchivedBlobMeta,
  type BlobEncoding,
  type BlobStore,
} from "./types.ts";
import type { ArchiveOnlineSnapshotsParams, ArchivePendingFilesAndSessionsParams } from "./ingest-hook.ts";

const ARCHIVE_CONCURRENCY = 4;

export function mimeForExt(ext: string): string {
  switch (ext.toLowerCase()) {
    case ".md":
      return "text/markdown; charset=utf-8";
    case ".txt":
      return "text/plain; charset=utf-8";
    case ".csv":
      return "text/csv; charset=utf-8";
    case ".html":
    case ".htm":
      return "text/html; charset=utf-8";
    case ".pdf":
      return "application/pdf";
    case ".docx":
      return "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    case ".xlsx":
      return "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
    case ".pptx":
      return "application/vnd.openxmlformats-officedocument.presentationml.presentation";
    case ".jsonl":
      return "application/x-ndjson";
    case ".json":
      return "application/json; charset=utf-8";
    default:
      return "application/octet-stream";
  }
}

export function resolveVaultSpoolDir(cfg: KbConfig, blobStore?: BlobStore | null): string {
  const runtimeCfg = blobStore ? getBlobStoreRuntimeMeta(blobStore)?.cfg : undefined;
  const raw =
    runtimeCfg?.spoolDir ||
    cfg.vault?.spoolDir ||
    (cfg.dbPath && cfg.dbPath !== ":memory:" ? join(dirname(cfg.dbPath), "vault-spool") : join(tmpdir(), "ut-vault-spool"));
  const dir = expandHomeLocal(raw);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  return dir;
}

/**
 * Determine authoritative Phase 1 sensitivity BEFORE any bytes touch Vault/S3, honoring:
 * - feishu_dm & study:personal redlines
 * - pre-loaded existing artifact sensitivity/domain
 * - pre-loaded human_overrides (`doc:<id>` / `artifact:<id>`)
 */
export function resolvePrePhase1Sensitivity(params: {
  artifactId: string;
  baseDomain: string;
  kind?: ArtifactKind;
  explicitSensitivity?: SensitivityLevel;
  preExisting: Map<string, ExistingArtifactRow>;
  preOverrides: Map<string, OverrideRow>;
  cfg: KbConfig;
}): SensitivityLevel {
  const { artifactId, baseDomain, kind, explicitSensitivity, preExisting, preOverrides, cfg } = params;
  if (kind === "feishu_dm" || explicitSensitivity === "private_self" || baseDomain === "study:personal") {
    return "private_self";
  }
  const prev = preExisting.get(artifactId);
  if (prev?.sensitivity === "private_self" || prev?.domain === "study:personal") {
    return "private_self";
  }
  const ov = preOverrides.get(`doc:${artifactId}`) || preOverrides.get(`artifact:${artifactId}`);
  if (ov?.reassign_domain === "study:personal") {
    return "private_self";
  }
  if (ov?.reassign_entity) {
    const seed = (cfg.seedEntities ?? []).find((e) => e.id === ov.reassign_entity);
    if (seed?.domain === "study:personal") return "private_self";
  }
  const effDomain = ov?.reassign_domain || baseDomain;
  return explicitSensitivity ?? domainDefaultSensitivity(effDomain);
}

/** Phase 1A: serialize online source items into canonical UTF-8 JSON snapshots and archive into Vault. */
export async function archiveOnlineSnapshotsImpl(
  params: ArchiveOnlineSnapshotsParams,
): Promise<VaultPhase1Result> {
  const { cfg, opts, blobStore, fetchedOnline, preExisting, preOverrides, shouldAbort } = params;
  const byArtifactId = new Map<string, ArchivedBlobMeta>();
  const pendingUploads: PendingVaultUpload[] = [];
  if (!blobStore || opts.skipOnline || cfg.sync?.mode === "edge") {
    return { byArtifactId, pendingUploads };
  }

  const defaultWorkDomain = cfg.routingRules?.defaultWorkDomain || cfg.owner?.defaultWorkDomain || "work:main";
  const runtimeMeta = getBlobStoreRuntimeMeta(blobStore);
  const vaultCfg = runtimeMeta?.cfg ?? cfg.vault;
  const maxOriginalBytes = vaultCfg?.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;

  for (const entry of fetchedOnline) {
    if (shouldAbort?.()) break;
    const { src, statusOverride, res } = entry;
    if (statusOverride || !res || (!res.timedOut && res.code === 2)) continue;

    const items = parseOnlinePluginItems(res.stdout || "");
    for (const it of items) {
      if (shouldAbort?.()) break;
      if (it.is_view) continue;

      const aid = `art:online:${String(it.id)}`;
      const dom = String(it.domain || defaultWorkDomain);
      const kind = String(it.kind || "markdown") as ArtifactKind;
      const baseSens = parsePluginSensitivity(it.sensitivity, kind, dom);
      const sensitivity = resolvePrePhase1Sensitivity({
        artifactId: aid,
        baseDomain: dom,
        kind,
        explicitSensitivity: baseSens,
        preExisting,
        preOverrides,
        cfg,
      });

      const canonicalJson = serializeOnlineSnapshot(src.id, it, kind);
      const plainBuf = Buffer.from(canonicalJson, "utf8");
      const originalBytes = plainBuf.length;
      const originalSha = sha256Hex(plainBuf);
      const blobKey =
        sensitivity === "private_self"
          ? `personal/${originalSha.slice(0, 2)}/${originalSha}`
          : `work/${originalSha.slice(0, 2)}/${originalSha}`;
      const needsUtev1 = blobStore.driver === "s3" && sensitivity === "private_self";
      const blobEncoding: BlobEncoding = needsUtev1 ? "aes256gcm" : "identity";
      const blobMime = "application/json; charset=utf-8";

      if (originalBytes > maxOriginalBytes) {
        byArtifactId.set(aid, {
          blobKey: "",
          blobSha256: originalSha,
          blobEncoding: "identity",
          blobBytes: 0,
          originalBytes,
          blobMime,
          vaultStatus: "none",
        });
        continue;
      }

      const prev = preExisting.get(aid);
      if (
        !opts.forceReindex &&
        prev &&
        prev.vault_status === "stored" &&
        prev.blob_key === blobKey &&
        prev.blob_sha256 === originalSha &&
        prev.blob_encoding === blobEncoding
      ) {
        byArtifactId.set(aid, {
          blobKey,
          blobSha256: originalSha,
          blobEncoding,
          blobBytes: prev.blob_bytes,
          originalBytes: prev.original_bytes || originalBytes,
          blobMime: prev.blob_mime || blobMime,
          vaultStatus: "stored",
        });
        continue;
      }

      try {
        let uploadBuf: Buffer = plainBuf;
        let expectedBytes = originalBytes;
        if (needsUtev1) {
          const kek = requirePersonalKek(vaultCfg, runtimeMeta?.opts);
          uploadBuf = encryptBufferUtev1(plainBuf, {
            blobKey,
            kek,
            flags: UTEV1_FLAG_RAW,
          });
          expectedBytes = expectedUtev1Size(originalBytes);
        }
        const putRes = await blobStore.putBuffer(blobKey, uploadBuf, {
          contentType: needsUtev1 ? "application/octet-stream" : blobMime,
          expectedBytes,
        });
        byArtifactId.set(aid, {
          blobKey,
          blobSha256: originalSha,
          blobEncoding,
          blobBytes: putRes.storedBytes,
          originalBytes,
          blobMime,
          vaultStatus: "stored",
        });
      } catch (err) {
        const errMsg = (err instanceof Error ? err.message : String(err)).slice(0, 240);
        if (isPermanentVaultError(err)) {
          byArtifactId.set(aid, {
            blobKey: "",
            blobSha256: originalSha,
            blobEncoding: "identity",
            blobBytes: 0,
            originalBytes,
            blobMime,
            vaultStatus: "failed",
          });
        } else {
          const spoolDir = resolveVaultSpoolDir(cfg, blobStore);
          const spoolPath = join(spoolDir, `online-${originalSha.slice(0, 16)}-${randomBytes(6).toString("hex")}.json`);
          await writeFile(spoolPath, plainBuf, { mode: 0o600 });
          pendingUploads.push({
            blobKey,
            artifactId: aid,
            sourcePath: spoolPath,
            isSpool: 1,
            originalSha256: originalSha,
            encoding: "identity",
            sensitivity,
            lastError: errMsg,
          });
          byArtifactId.set(aid, {
            blobKey,
            blobSha256: originalSha,
            blobEncoding,
            blobBytes: 0,
            originalBytes,
            blobMime,
            vaultStatus: "pending",
          });
        }
      }
    }
  }

  return { byArtifactId, pendingUploads };
}

/** Build a Phase 1 domain map for all discovered file candidates so personal/* routing is accurate before upload. */
function buildCandidateDomainMap(
  cfg: KbConfig,
  routing: Routing,
  discoveredRepos: DiscoveredReposResult,
  discoveredMounts: DiscoveredMountsResult,
): Map<string, string> {
  const domainById = new Map<string, string>();
  const repoOverrides = cfg.repoOverrides ?? {};
  const { isOwnerIdentity, ownedRemoteRes, wikiSubdirRules, isPersonalTooling } = routing;

  for (const r of discoveredRepos.repos) {
    const override = repoOverrides[r.relPath] ?? repoOverrides[r.key];
    const rawCommitLines = r.isGit ? r.rawLog.split("\n").filter(Boolean) : [];
    const hasOwnerCommit = rawCommitLines.some((line) => {
      const parts = line.split("\t");
      return isOwnerIdentity(parts[2] ?? "", parts[3] ?? "");
    });
    const remoteOwned = ownedRemoteRes.length === 0 || ownedRemoteRes.some((re) => re.test(r.remote));
    const autoExternal =
      r.isGit && ((Boolean(r.remote) && !remoteOwned) || (Boolean(r.upstreamRemote) && !hasOwnerCommit));
    const domain = override?.domain ?? (autoExternal ? "ref:external" : r.rootSpec.domain);
    for (const f of r.files) domainById.set(f.id, domain);
  }

  for (const h of discoveredMounts.projectHubs) {
    for (const f of h.flatFiles) domainById.set(f.id, h.ph.domain);
    for (const s of h.subdirs) {
      for (const f of s.files) domainById.set(f.id, h.ph.domain);
    }
  }

  for (const e of discoveredMounts.extraRootFiles) {
    for (const f of e.files) domainById.set(f.id, e.erf.domain);
  }

  for (const w of discoveredMounts.wikiMounts) {
    for (const f of w.files) {
      let domain = w.wm.defaultDomain;
      for (const rule of wikiSubdirRules) {
        if (rule.mountIds && !rule.mountIds.has(w.wm.id)) continue;
        if (rule.re.test(f.rel)) {
          domain = rule.domain;
          break;
        }
      }
      domainById.set(f.id, domain);
    }
  }

  for (const a of discoveredMounts.aiArtifacts) {
    for (const f of a.files) {
      const defDom = a.am.defaultDomain ?? "study:ai";
      const domain = isPersonalTooling(f.sample ?? f.rel) ? "study:personal" : defDom;
      domainById.set(f.id, domain);
    }
  }

  for (const fm of discoveredMounts.folderMounts) {
    for (const f of fm.files) {
      const locked = fm.fm.domain === "archive:legacy" || fm.fm.domain === "study:tradition" || fm.fm.domain === "study:personal";
      const domain = !locked && isPersonalTooling(f.rel) ? "study:personal" : fm.fm.domain;
      domainById.set(f.id, domain);
    }
  }

  return domainById;
}

/** Build a Phase 1 session router from discovered repos & seed entities (without touching SQLite). */
function buildPhase1SessionRouter(
  cfg: KbConfig,
  routing: Routing,
  discoveredRepos: DiscoveredReposResult,
): SessionRouter {
  const repoCanonicalByName = new Map<string, { entityId: string; domain: string }>();
  const repoOverrides = cfg.repoOverrides ?? {};
  const { isOwnerIdentity, ownedRemoteRes } = routing;

  for (const r of discoveredRepos.repos) {
    const override = repoOverrides[r.relPath] ?? repoOverrides[r.key];
    const rawCommitLines = r.isGit ? r.rawLog.split("\n").filter(Boolean) : [];
    const hasOwnerCommit = rawCommitLines.some((line) => {
      const parts = line.split("\t");
      return isOwnerIdentity(parts[2] ?? "", parts[3] ?? "");
    });
    const remoteOwned = ownedRemoteRes.length === 0 || ownedRemoteRes.some((re) => re.test(r.remote));
    const autoExternal =
      r.isGit && ((Boolean(r.remote) && !remoteOwned) || (Boolean(r.upstreamRemote) && !hasOwnerCommit));
    const domain = override?.domain ?? (autoExternal ? "ref:external" : r.rootSpec.domain);
    const entityId = override?.entityId ?? `ent:repo:${r.key.toLowerCase().replace(/[^a-z0-9_-]+/g, "-")}`;
    if (r.depth === 1) {
      repoCanonicalByName.set(r.name.toLowerCase(), { entityId, domain });
    } else {
      repoCanonicalByName.set(r.relPath.toLowerCase(), { entityId, domain });
      repoCanonicalByName.set(r.relPath.toLowerCase().replace(/\//g, "-"), { entityId, domain });
      if (r.key === r.name && !GENERIC_ALIAS_STOP.has(r.name.toLowerCase())) {
        repoCanonicalByName.set(r.name.toLowerCase(), { entityId, domain });
      }
    }
    for (const al of override?.aliases ?? []) {
      if (al.length >= 4) repoCanonicalByName.set(al.toLowerCase(), { entityId, domain });
    }
  }

  const seedAliases = (cfg.seedEntities ?? []).flatMap((se) =>
    [se.name, ...(se.aliases ?? [])]
      .map((a) => a.trim().toLowerCase())
      .filter((a) => a.length >= 2 && !GENERIC_ALIAS_STOP.has(a))
      .map((alias) => ({
        id: se.id,
        domain: se.domain,
        alias,
        asciiRe: /^[a-z0-9_-]+$/i.test(alias)
          ? new RegExp(`(?:^|[^a-z0-9])${alias.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?:$|[^a-z0-9])`, "i")
          : null,
      })),
  );
  seedAliases.sort((a, b) => b.alias.length - a.alias.length);
  const aliases = makeAliasResolver(routing, seedAliases);
  return makeSessionRouter(routing, repoCanonicalByName, aliases);
}

function waitForWritableDrain(
  stream: NodeJS.WritableStream & { destroyed?: boolean },
  pipePromise: Promise<void>,
): Promise<void> {
  if (stream.destroyed) return Promise.resolve();
  return new Promise<void>((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      stream.removeListener("drain", finish);
      stream.removeListener("close", finish);
      stream.removeListener("error", finish);
      resolve();
    };
    stream.once("drain", finish);
    stream.once("close", finish);
    stream.once("error", finish);
    void pipePromise.then(finish, finish);
  });
}

export interface ArchiveAndDigestSessionParams {
  kind: "claude" | "codex" | "pi" | "antigravity";
  artifactId: string;
  filePath: string;
  parentName: string;
  workspaceHint?: string;
  titleHint?: string;
  cfg: KbConfig;
  routing: Routing;
  matchSessionRoute: SessionRouter;
  blobStore: BlobStore;
  preExisting: Map<string, ExistingArtifactRow>;
  preOverrides: Map<string, OverrideRow>;
  forceReindex?: boolean;
  shouldAbort?: () => boolean;
}

export interface ArchiveAndDigestSessionResult {
  turns: SessionTurns;
  blob?: ArchivedBlobMeta;
  pendingUpload?: PendingVaultUpload;
}

/**
 * Explicit 2-Pass 100% Lossless Raw AI Session Archiver & Digester:
 *   Pass 1: Single ReadStream(filePath) simultaneously computes original_sha256 + original_bytes,
 *           gzips raw bytes (level 6) into `<spoolDir>/<rand>.gz.tmp`, and digests lines via
 *           BoundedJsonlLineFeeder -> parseSessionJsonlLine() (>512 KiB line guard).
 *   Route:  Runs matchSessionRoute + preOverrides + prev.sensitivity to choose personal/* vs sessions/*.jsonl.gz.
 *   Pass 2: If private_self on S3, encrypts .gz.tmp into UTEV1 (flags=0x02) .enc.tmp -> putFile;
 *           otherwise putFile(.gz.tmp). Cleans up all temp spools in finally (retaining .gz.tmp only when queued).
 */
export async function archiveAndDigestSession(
  params: ArchiveAndDigestSessionParams,
): Promise<ArchiveAndDigestSessionResult> {
  const {
    kind,
    artifactId,
    filePath,
    parentName,
    workspaceHint,
    titleHint,
    cfg,
    routing,
    matchSessionRoute,
    blobStore,
    preExisting,
    preOverrides,
    forceReindex,
    shouldAbort,
  } = params;

  const spoolDir = resolveVaultSpoolDir(cfg, blobStore);
  const runtimeMeta = getBlobStoreRuntimeMeta(blobStore);
  const vaultCfg = runtimeMeta?.cfg ?? cfg.vault;
  const maxOriginalBytes = vaultCfg?.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;
  const rand = randomBytes(8).toString("hex");
  const gzPath = join(spoolDir, `sess-${rand}.gz.tmp`);
  const encPath = join(spoolDir, `sess-${rand}.enc.tmp`);

  let keepGzSpool = false;
  let createdEnc = false;

  try {
    // --- Pass 1: single stream -> sha256 + gzip level 6 spool + bounded JSONL line digestion ---
    const state = createSessionParseState(parentName);
    const feeder = new BoundedJsonlLineFeeder((line, oversizedBytes) => {
      parseSessionJsonlLine(kind, line, state, routing.isExcluded, oversizedBytes);
    });
    const hash = createHash("sha256");
    let originalBytes = 0;

    const rs = createReadStream(filePath, { highWaterMark: 64 * 1024 });
    const gz = createGzip({ level: 6 });
    const ws = createWriteStream(gzPath, { mode: 0o600 });

    let pipeErr: unknown = null;
    let pipeSettled = false;
    const pipePromise = pipeline(gz, ws).catch((err) => {
      pipeErr = err;
    });

    try {
      for await (const rawChunk of rs) {
        if (shouldAbort?.()) throw new Error("Ingest lease lost during session archival");
        if (pipeErr) throw pipeErr;
        const chunk = Buffer.isBuffer(rawChunk) ? rawChunk : Buffer.from(rawChunk as Uint8Array);
        hash.update(chunk);
        originalBytes += chunk.length;
        feeder.push(chunk);
        if (state.abortedExcluded) {
          gz.destroy();
          ws.destroy();
          break;
        }
        if (!gz.write(chunk)) {
          await waitForWritableDrain(gz, pipePromise);
          if (pipeErr) throw pipeErr;
        }
      }
      if (!state.abortedExcluded) {
        feeder.end();
        gz.end();
        await pipePromise;
        pipeSettled = true;
        if (pipeErr) throw pipeErr;
      } else {
        await pipePromise;
        pipeSettled = true;
      }
    } finally {
      rs.destroy();
      if (!pipeSettled) {
        gz.destroy();
        ws.destroy();
        await pipePromise;
        pipeSettled = true;
      }
    }

    const turns = finalizeSessionParseState(state);
    if (turns.abortedExcluded) {
      return { turns };
    }

    const originalSha = hash.digest("hex");
    const blobMime = "application/x-ndjson";
    if (originalBytes > maxOriginalBytes) {
      return {
        turns,
        blob: {
          blobKey: "",
          blobSha256: originalSha,
          blobEncoding: "identity",
          blobBytes: 0,
          originalBytes,
          blobMime,
          vaultStatus: "none",
        },
      };
    }

    // Route after Pass 1 EOF so sensitivity & blobKey are authoritative before Pass 2 upload.
    const routeWs = workspaceHint || turns.projHint;
    const routeIntent = titleHint || turns.userTurns[0] || turns.asstTurns[0] || parentName;
    const routed = matchSessionRoute(routeWs, routeIntent);
    const sensitivity = resolvePrePhase1Sensitivity({
      artifactId,
      baseDomain: routed.domain,
      kind: "session_digest",
      preExisting,
      preOverrides,
      cfg,
    });

    const blobKey =
      sensitivity === "private_self"
        ? `personal/${originalSha.slice(0, 2)}/${originalSha}`
        : `sessions/${originalSha.slice(0, 2)}/${originalSha}.jsonl.gz`;
    const needsUtev1 = blobStore.driver === "s3" && sensitivity === "private_self";
    const blobEncoding: BlobEncoding = needsUtev1 ? "gzip+aes256gcm" : "gzip";

    const prev = preExisting.get(artifactId);
    if (
      !forceReindex &&
      prev &&
      prev.vault_status === "stored" &&
      prev.blob_key === blobKey &&
      prev.blob_sha256 === originalSha &&
      prev.blob_encoding === blobEncoding
    ) {
      return {
        turns,
        blob: {
          blobKey,
          blobSha256: originalSha,
          blobEncoding,
          blobBytes: prev.blob_bytes,
          originalBytes: prev.original_bytes || originalBytes,
          blobMime: prev.blob_mime || blobMime,
          vaultStatus: "stored",
        },
      };
    }

    // --- Pass 2: optional UTEV1 encryption (flags = 0x02) & Vault upload ---
    try {
      const gzStat = await stat(gzPath);
      const gzBytes = gzStat.size;
      let uploadPath = gzPath;
      let expectedBytes: number | undefined = undefined;
      let contentType = "application/gzip";

      if (needsUtev1) {
        const kek = requirePersonalKek(vaultCfg, runtimeMeta?.opts);
        createdEnc = true;
        await encryptFileToUtev1(gzPath, encPath, {
          blobKey,
          kek,
          flags: UTEV1_FLAG_GZIP,
          payloadBytes: gzBytes,
        });
        uploadPath = encPath;
        expectedBytes = expectedUtev1Size(gzBytes);
        contentType = "application/octet-stream";
      }

      const putRes = await blobStore.putFile(blobKey, uploadPath, {
        contentType,
        expectedBytes,
      });

      return {
        turns,
        blob: {
          blobKey,
          blobSha256: originalSha,
          blobEncoding,
          blobBytes: putRes.storedBytes,
          originalBytes,
          blobMime,
          vaultStatus: "stored",
        },
      };
    } catch (err) {
      const errMsg = (err instanceof Error ? err.message : String(err)).slice(0, 240);
      if (isPermanentVaultError(err)) {
        return {
          turns,
          blob: {
            blobKey: "",
            blobSha256: originalSha,
            blobEncoding: "identity",
            blobBytes: 0,
            originalBytes,
            blobMime,
            vaultStatus: "failed",
          },
        };
      }
      // Retain gz spool for transient retry (is_spool = 1) so active sessions still upload this exact snapshot.
      keepGzSpool = true;
      return {
        turns,
        blob: {
          blobKey,
          blobSha256: originalSha,
          blobEncoding,
          blobBytes: 0,
          originalBytes,
          blobMime,
          vaultStatus: "pending",
        },
        pendingUpload: {
          blobKey,
          artifactId,
          sourcePath: gzPath,
          isSpool: 1,
          originalSha256: originalSha,
          encoding: "gzip",
          sensitivity,
          lastError: errMsg,
        },
      };
    }
  } finally {
    if (createdEnc) {
      try { await unlink(encPath); } catch { /* ignore */ }
    }
    if (!keepGzSpool) {
      try { await unlink(gzPath); } catch { /* ignore */ }
    }
  }
}

async function runBoundedPool<T>(
  items: T[],
  concurrency: number,
  worker: (item: T) => Promise<void>,
  shouldAbort?: () => boolean,
): Promise<void> {
  let idx = 0;
  const runners = Array.from({ length: Math.min(concurrency, items.length) }, async () => {
    while (idx < items.length) {
      if (shouldAbort?.()) return;
      const item = items[idx++]!;
      await worker(item);
    }
  });
  await Promise.all(runners);
}

/** Phase 1B: archive changed/unbacked local files & run 2-pass lossless .jsonl.gz archival on sessions. */
export async function archivePendingFilesAndSessionsImpl(
  params: ArchivePendingFilesAndSessionsParams,
): Promise<VaultPhase1Result> {
  const {
    cfg,
    opts,
    routing,
    blobStore,
    discoveredRepos,
    discoveredMounts,
    allFileCandidates,
    discoveredSessions,
    preExisting,
    preOverrides,
    shouldAbort,
  } = params;

  const byArtifactId = new Map<string, ArchivedBlobMeta>();
  const pendingUploads: PendingVaultUpload[] = [];

  if (!blobStore) {
    // Defensive fallback if sessions were deferred without a blobStore.
    for (const src of discoveredSessions) {
      for (const s of src.jsonlSessions ?? []) {
        if (!s.unchanged && !s.turns) {
          s.turns = await parseSessionJsonlFile(src.kind, s.fp, s.parentName, routing.isExcluded);
        }
      }
    }
    return { byArtifactId, pendingUploads };
  }

  const runtimeMeta = getBlobStoreRuntimeMeta(blobStore);
  const vaultCfg = runtimeMeta?.cfg ?? cfg.vault;
  const maxOriginalBytes = vaultCfg?.maxOriginalBytes ?? MAX_ORIGINAL_BYTES;
  const domainById = buildCandidateDomainMap(cfg, routing, discoveredRepos, discoveredMounts);

  // 1. Local file candidates (deduped by uri, bounded concurrency, 2-pass UTEV1 for private_self on S3)
  const seenUris = new Set<string>();
  const fileWork: Array<{
    id: string;
    uri: string;
    mtime: number;
    bytes: number;
    ext: string;
    sensitivity: SensitivityLevel;
  }> = [];

  for (const c of allFileCandidates) {
    if (seenUris.has(c.uri) || c.bytes <= 0) continue;
    seenUris.add(c.uri);
    if (c.bytes > maxOriginalBytes) continue;

    const baseDomain = domainById.get(c.id) ?? cfg.routingRules?.defaultWorkDomain ?? "work:main";
    const sensitivity = resolvePrePhase1Sensitivity({
      artifactId: c.id,
      baseDomain,
      preExisting,
      preOverrides,
      cfg,
    });
    const expectedPrefix = sensitivity === "private_self" ? "personal/" : "work/";
    const expectedEncoding: BlobEncoding =
      blobStore.driver === "s3" && sensitivity === "private_self" ? "aes256gcm" : "identity";
    const prev = preExisting.get(c.id);

    if (
      !opts.forceReindex &&
      prev &&
      prev.mtime === c.mtime &&
      prev.bytes === c.bytes &&
      prev.uri === c.uri &&
      prev.vault_status === "stored" &&
      prev.blob_key.startsWith(expectedPrefix) &&
      prev.blob_encoding === expectedEncoding &&
      prev.blob_sha256 !== ""
    ) {
      continue;
    }

    fileWork.push({ id: c.id, uri: c.uri, mtime: c.mtime, bytes: c.bytes, ext: c.ext, sensitivity });
  }

  await runBoundedPool(
    fileWork,
    ARCHIVE_CONCURRENCY,
    async (item) => {
      const blobMime = mimeForExt(item.ext);
      let hashed: { sha256: string; bytes: number };
      try {
        hashed = await streamSha256File(item.uri);
      } catch {
        // Vanished or unreadable before upload; Phase 2 will handle or skip cleanly.
        return;
      }
      if (hashed.bytes <= 0 || hashed.bytes > maxOriginalBytes) {
        if (hashed.bytes > maxOriginalBytes) {
          byArtifactId.set(item.id, {
            blobKey: "",
            blobSha256: hashed.sha256,
            blobEncoding: "identity",
            blobBytes: 0,
            originalBytes: hashed.bytes,
            blobMime,
            vaultStatus: "none",
          });
        }
        return;
      }

      const blobKey =
        item.sensitivity === "private_self"
          ? `personal/${hashed.sha256.slice(0, 2)}/${hashed.sha256}`
          : `work/${hashed.sha256.slice(0, 2)}/${hashed.sha256}`;
      const needsUtev1 = blobStore.driver === "s3" && item.sensitivity === "private_self";
      const blobEncoding: BlobEncoding = needsUtev1 ? "aes256gcm" : "identity";

      let encPath: string | null = null;
      try {
        let uploadPath = item.uri;
        let expectedBytes = hashed.bytes;
        let contentType = blobMime;

        if (needsUtev1) {
          const kek = requirePersonalKek(vaultCfg, runtimeMeta?.opts);
          const spoolDir = resolveVaultSpoolDir(cfg, blobStore);
          encPath = join(spoolDir, `file-${hashed.sha256.slice(0, 16)}-${randomBytes(6).toString("hex")}.enc.tmp`);
          await encryptFileToUtev1(item.uri, encPath, {
            blobKey,
            kek,
            flags: UTEV1_FLAG_RAW,
            payloadBytes: hashed.bytes,
          });
          uploadPath = encPath;
          expectedBytes = expectedUtev1Size(hashed.bytes);
          contentType = "application/octet-stream";
        }

        const putRes = await blobStore.putFile(blobKey, uploadPath, {
          contentType,
          expectedBytes,
        });
        byArtifactId.set(item.id, {
          blobKey,
          blobSha256: hashed.sha256,
          blobEncoding,
          blobBytes: putRes.storedBytes,
          originalBytes: hashed.bytes,
          blobMime,
          vaultStatus: "stored",
        });
      } catch (err) {
        const errMsg = (err instanceof Error ? err.message : String(err)).slice(0, 240);
        if (isPermanentVaultError(err)) {
          byArtifactId.set(item.id, {
            blobKey: "",
            blobSha256: hashed.sha256,
            blobEncoding: "identity",
            blobBytes: 0,
            originalBytes: hashed.bytes,
            blobMime,
            vaultStatus: "failed",
          });
        } else {
          pendingUploads.push({
            blobKey,
            artifactId: item.id,
            sourcePath: item.uri,
            isSpool: 0,
            originalSha256: hashed.sha256,
            encoding: "identity",
            sensitivity: item.sensitivity,
            lastError: errMsg,
          });
          byArtifactId.set(item.id, {
            blobKey,
            blobSha256: hashed.sha256,
            blobEncoding,
            blobBytes: 0,
            originalBytes: hashed.bytes,
            blobMime,
            vaultStatus: "pending",
          });
        }
      } finally {
        if (encPath) {
          try { await unlink(encPath); } catch { /* ignore */ }
        }
      }
    },
    shouldAbort,
  );

  // 2. 100% lossless raw AI sessions (.jsonl.gz, including Antigravity brainDir transcripts)
  const matchSessionRoute = buildPhase1SessionRouter(cfg, routing, discoveredRepos);

  for (const src of discoveredSessions) {
    if (shouldAbort?.()) break;
    if (!src.healthy) continue;

    if (src.kind === "antigravity") {
      for (const r of src.antigravityRows ?? []) {
        if (shouldAbort?.()) break;
        if (!r.transcriptPath) continue;
        const aid = `art:session:antigravity:${String(r.conversation_id)}`;
        const prev = preExisting.get(aid);
        const expectedMtime = Math.max(Date.parse(String(r.last_modified_time || "")) || 0, r.transcriptMtime ?? 0);
        const baseDomain = r.fromBrainOnly
          ? (prev?.domain || "study:personal")
          : matchSessionRoute(String(r.workspace_uris || ""), String(r.title || "")).domain;
        const expectedSens = resolvePrePhase1Sensitivity({
          artifactId: aid,
          baseDomain,
          kind: "session_digest",
          preExisting,
          preOverrides,
          cfg,
        });
        const expectedPrefix = expectedSens === "private_self" ? "personal/" : "sessions/";
        const expectedEncoding: BlobEncoding =
          blobStore.driver === "s3" && expectedSens === "private_self" ? "gzip+aes256gcm" : "gzip";
        if (
          !opts.forceReindex &&
          prev &&
          prev.vault_status === "stored" &&
          prev.mtime === expectedMtime &&
          prev.blob_key.startsWith(expectedPrefix) &&
          prev.blob_encoding === expectedEncoding &&
          prev.blob_sha256 !== ""
        ) {
          if (r.fromBrainOnly) r.unchanged = true;
          continue;
        }
        if (r.fromBrainOnly) r.unchanged = false;
        const res = await archiveAndDigestSession({
          kind: "antigravity",
          artifactId: aid,
          filePath: r.transcriptPath,
          parentName: String(r.conversation_id),
          workspaceHint: String(r.workspace_uris || ""),
          titleHint: r.fromBrainOnly ? undefined : String(r.title || ""),
          cfg,
          routing,
          matchSessionRoute,
          blobStore,
          preExisting,
          preOverrides,
          forceReindex: opts.forceReindex,
          shouldAbort,
        });
        r.turns = res.turns;
        if (res.blob) byArtifactId.set(aid, res.blob);
        if (res.pendingUpload) pendingUploads.push(res.pendingUpload);
      }
      continue;
    }

    for (const s of src.jsonlSessions ?? []) {
      if (shouldAbort?.()) break;
      if (s.unchanged) continue;
      const res = await archiveAndDigestSession({
        kind: src.kind,
        artifactId: s.aid,
        filePath: s.fp,
        parentName: s.parentName,
        cfg,
        routing,
        matchSessionRoute,
        blobStore,
        preExisting,
        preOverrides,
        forceReindex: opts.forceReindex,
        shouldAbort,
      });
      s.turns = res.turns;
      if (res.blob) byArtifactId.set(s.aid, res.blob);
      if (res.pendingUpload) pendingUploads.push(res.pendingUpload);
    }
  }

  return { byArtifactId, pendingUploads };
}
