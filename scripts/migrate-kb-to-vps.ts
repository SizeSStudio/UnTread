#!/usr/bin/env node
// Wave 3 VPS Migration Runbook Script (KB-01, KB-02, KB-03; Rev 3 §4.3).
// Zero hardcoded hostnames, domains, IPs, personal paths, or credentials — all target parameters come from CLI flags
// and secrets come strictly from environment (UT_S3_ACCESS_KEY / UT_S3_SECRET_KEY) or --personal-key-stdin.
//
// Usage:
//   node scripts/migrate-kb-to-vps.ts \
//     --ssh <user>@<host> \
//     --vps-home /srv/data/ut-hub \
//     --s3-bucket untread-kb \
//     --mac-device-id <64-hex> \
//     [--mac-kb-config <path>] \
//     [--mac-hub-home <path>] \
//     [--personal-key-stdin] \
//     [--checkpoint <path>] \
//     [--local-tunnel-port 19000] \
//     [--remote-s3-port 9000] \
//     [--s3-region us-east-1] \
//     [--min-free-gib 10] \
//     [--dry-run]
import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, readSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { unlink } from "node:fs/promises";
import { createConnection } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { loadKbConfig, openDb, withReadOnlyDb } from "../kb/src/index.ts";
import {
  encryptFileToUtev1,
  parsePersonalKek,
  parseUtev1Header,
  UTEV1_FLAG_GZIP,
  UTEV1_FLAG_RAW,
  UTEV1_MAGIC,
} from "../kb/src/vault/envelope.ts";
import { buildS3Url, vaultKeyToLocalPath } from "../kb/src/vault/read.ts";
import { EMPTY_SHA256, signS3Request } from "../kb/src/vault/sigv4.ts";
import { createBlobStore } from "../kb/src/vault/store.ts";
import {
  expectedUtev1Size,
  UTEV1_HEADER_BYTES,
  VAULT_KEY_RE,
  type BlobEncoding,
  type BlobStore,
  type PayloadEncoding,
  type VaultConfig,
} from "../kb/src/vault/types.ts";

export const SSH_TARGET_RE = /^[A-Za-z0-9._-]+(?:@[A-Za-z0-9._-]+)?$/;
export const S3_BUCKET_RE = /^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$/;
export const DEVICE_ID_HEX_RE = /^[0-9a-f]{64}$/;
export const VPS_ABS_PATH_RE = /^\/[A-Za-z0-9._/-]+$/;

export interface MigrateArgs {
  ssh: string;
  vpsHome: string;
  s3Bucket: string;
  macDeviceId: string;
  macKbConfig?: string;
  macHubHome?: string;
  checkpointPath?: string;
  localTunnelPort: number;
  remoteS3Port: number;
  s3Region: string;
  minFreeGib: number;
  personalKeyStdin: boolean;
  dryRun: boolean;
}

export interface MigrationManifestEntry {
  blob_key: string;
  blob_encoding: BlobEncoding;
  stored_bytes: number;
  original_bytes: number;
  original_sha256: string;
  migrated_at: string;
}

export interface MigrationManifest {
  version: 1;
  s3_bucket: string;
  entries: Record<string, MigrationManifestEntry>;
}

export interface BackfillResult {
  totalBlobs: number;
  uploaded: number;
  resumed: number;
  skippedMissingLocal: number;
  manifest: MigrationManifest;
}

export interface ReconcileResult {
  artifactsUpdated: number;
  versionsUpdated: number;
  onlineAssignedVps: number;
  localAssignedMac: number;
  quickCheck: string;
}

export function parseMigrateArgs(argv: readonly string[]): MigrateArgs {
  let ssh = "";
  let vpsHome = "/srv/data/ut-hub";
  let s3Bucket = "untread-kb";
  let macDeviceId = "";
  let macKbConfig: string | undefined;
  let macHubHome: string | undefined;
  let checkpointPath: string | undefined;
  let localTunnelPort = 19000;
  let remoteS3Port = 9000;
  let s3Region = "us-east-1";
  let minFreeGib = 10;
  let personalKeyStdin = false;
  let dryRun = false;

  const needVal = (flag: string, i: number): string => {
    const v = argv[i + 1];
    if (!v || v.startsWith("--")) throw new Error(`Missing value for ${flag}`);
    return v;
  };

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (a === "--ssh") { ssh = needVal(a, i++); continue; }
    if (a === "--vps-home") { vpsHome = needVal(a, i++); continue; }
    if (a === "--s3-bucket") { s3Bucket = needVal(a, i++); continue; }
    if (a === "--mac-device-id") { macDeviceId = needVal(a, i++).toLowerCase(); continue; }
    if (a === "--mac-kb-config") { macKbConfig = needVal(a, i++); continue; }
    if (a === "--mac-hub-home") { macHubHome = needVal(a, i++); continue; }
    if (a === "--checkpoint") { checkpointPath = needVal(a, i++); continue; }
    if (a === "--local-tunnel-port") { localTunnelPort = Number(needVal(a, i++)); continue; }
    if (a === "--remote-s3-port") { remoteS3Port = Number(needVal(a, i++)); continue; }
    if (a === "--s3-region") { s3Region = needVal(a, i++); continue; }
    if (a === "--min-free-gib") { minFreeGib = Number(needVal(a, i++)); continue; }
    if (a === "--personal-key-stdin") { personalKeyStdin = true; continue; }
    if (a === "--dry-run") { dryRun = true; continue; }
    throw new Error(`Unknown option: ${a}`);
  }

  if (!ssh || !SSH_TARGET_RE.test(ssh)) {
    throw new Error("Required --ssh <user>@<host> (alphanumeric/._- only, no shell metacharacters)");
  }
  if (!VPS_ABS_PATH_RE.test(vpsHome) || vpsHome.includes("..")) {
    throw new Error(`Invalid --vps-home path: ${vpsHome}`);
  }
  if (!S3_BUCKET_RE.test(s3Bucket)) {
    throw new Error(`Invalid --s3-bucket name: ${s3Bucket}`);
  }
  if (!DEVICE_ID_HEX_RE.test(macDeviceId)) {
    throw new Error("Required --mac-device-id <64-hex>");
  }
  if (!Number.isInteger(localTunnelPort) || localTunnelPort < 1024 || localTunnelPort > 65535) {
    throw new Error(`Invalid --local-tunnel-port: ${localTunnelPort}`);
  }
  if (!Number.isInteger(remoteS3Port) || remoteS3Port < 1 || remoteS3Port > 65535) {
    throw new Error(`Invalid --remote-s3-port: ${remoteS3Port}`);
  }
  if (!Number.isFinite(minFreeGib) || minFreeGib < 0) {
    throw new Error(`Invalid --min-free-gib: ${minFreeGib}`);
  }

  return {
    ssh,
    vpsHome: vpsHome.replace(/\/+$/, ""),
    s3Bucket,
    macDeviceId,
    ...(macKbConfig ? { macKbConfig } : {}),
    ...(macHubHome ? { macHubHome } : {}),
    ...(checkpointPath ? { checkpointPath } : {}),
    localTunnelPort,
    remoteS3Port,
    s3Region,
    minFreeGib,
    personalKeyStdin,
    dryRun,
  };
}

export function loadMigrationManifest(filePath: string, s3Bucket: string): MigrationManifest {
  if (!existsSync(filePath)) {
    return { version: 1, s3_bucket: s3Bucket, entries: {} };
  }
  const raw = JSON.parse(readFileSync(filePath, "utf8")) as Partial<MigrationManifest>;
  if (raw.version !== 1 || !raw.entries || typeof raw.entries !== "object") {
    return { version: 1, s3_bucket: s3Bucket, entries: {} };
  }
  return { version: 1, s3_bucket: raw.s3_bucket || s3Bucket, entries: { ...raw.entries } };
}

export function saveMigrationManifest(filePath: string, manifest: MigrationManifest): void {
  mkdirSync(dirname(filePath), { recursive: true, mode: 0o700 });
  const tmp = `${filePath}.tmp-${process.pid}-${randomBytes(4).toString("hex")}`;
  writeFileSync(tmp, JSON.stringify(manifest, null, 2) + "\n", { mode: 0o600 });
  renameSync(tmp, filePath);
}

interface MigBlobCandidate {
  blob_key: string;
  blob_sha256: string;
  blob_encoding: string;
  original_bytes: number;
  kind: string;
  uri: string;
}

/**
 * Step 2: Resumable Vault backfill from Mac local FileBlobStore -> target VPS S3BlobStore.
 * Encrypts `personal/*` using target VPS `UT_VAULT_PERSONAL_KEY` (`UTEV1`, flags 0x01 raw / 0x02 gzip)
 * and persists authoritative `(blob_key, blob_encoding, stored_bytes)` in the local checkpoint manifest.
 */
export async function backfillVaultToS3(params: {
  macDbPath: string;
  macVaultLocalDir: string;
  s3Store: BlobStore;
  s3Bucket: string;
  personalKek: Buffer;
  checkpointPath: string;
  spoolDir: string;
  log?: (msg: string) => void;
}): Promise<BackfillResult> {
  const log = params.log ?? ((m: string) => console.log(m));
  const manifest = loadMigrationManifest(params.checkpointPath, params.s3Bucket);
  mkdirSync(params.spoolDir, { recursive: true, mode: 0o700 });

  const candidates = withReadOnlyDb(params.macDbPath, (db) => {
    const byKey = new Map<string, MigBlobCandidate>();
    const artRows = db
      .prepare(`
        SELECT blob_key, blob_sha256, blob_encoding, original_bytes, kind, uri
        FROM artifacts
        WHERE blob_key != '' AND blob_sha256 != '' AND vault_status = 'stored'
      `)
      .all() as unknown as MigBlobCandidate[];
    for (const r of artRows) {
      if (VAULT_KEY_RE.test(r.blob_key) && !byKey.has(r.blob_key)) {
        byKey.set(r.blob_key, r);
      }
    }
    const verRows = db
      .prepare(`
        SELECT v.blob_key, v.blob_sha256, v.blob_encoding, v.original_bytes,
               COALESCE(a.kind, 'markdown') AS kind, COALESCE(a.uri, '') AS uri
        FROM artifact_versions v
        LEFT JOIN artifacts a ON a.id = v.artifact_id
        WHERE v.blob_key != '' AND v.blob_sha256 != ''
      `)
      .all() as unknown as MigBlobCandidate[];
    for (const r of verRows) {
      if (VAULT_KEY_RE.test(r.blob_key) && !byKey.has(r.blob_key)) {
        byKey.set(r.blob_key, r);
      }
    }
    return [...byKey.values()];
  });

  let uploaded = 0;
  let resumed = 0;
  let skippedMissingLocal = 0;

  for (const item of candidates) {
    const existingEntry = manifest.entries[item.blob_key];
    if (existingEntry && existingEntry.original_sha256 === item.blob_sha256) {
      const head = await params.s3Store.head(item.blob_key);
      if (head.exists && head.bytes === existingEntry.stored_bytes) {
        resumed++;
        continue;
      }
    }

    const isGzipPayload: PayloadEncoding =
      item.blob_encoding === "gzip" ||
      item.blob_encoding === "gzip+aes256gcm" ||
      item.blob_key.endsWith(".jsonl.gz") ||
      item.kind === "session_digest"
        ? "gzip"
        : "identity";

    let srcPath: string | null = null;
    let srcFromVault = false;
    try {
      const vaultFile = vaultKeyToLocalPath(params.macVaultLocalDir, item.blob_key);
      if (existsSync(vaultFile) && statSync(vaultFile).isFile()) {
        srcPath = vaultFile;
        srcFromVault = true;
      }
    } catch {
      // fallback below
    }
    if (!srcPath && isGzipPayload === "identity" && item.uri && !/^(?:https?|feishu|conversation|git|mailto):/i.test(item.uri)) {
      const cleanUri = item.uri.replace(/^file:\/\//i, "");
      if (existsSync(cleanUri) && statSync(cleanUri).isFile()) {
        srcPath = cleanUri;
      }
    }
    if (!srcPath) {
      skippedMissingLocal++;
      log(`[step2] skipped missing local source for ${item.blob_key}`);
      continue;
    }

    const srcStat = statSync(srcPath);
    const hasUtev1Magic = fileHasUtev1Magic(srcPath);
    const encodingIsEncrypted =
      item.blob_encoding === "aes256gcm" || item.blob_encoding === "gzip+aes256gcm";
    let storedBytes = 0;
    let finalEncoding: BlobEncoding;

    if (item.blob_key.startsWith("personal/")) {
      if (hasUtev1Magic) {
        // Already UTEV1-encrypted on Mac: verify envelope header + size against personalKek and upload as-is (NEVER double-encrypt).
        const hdr = readLeadingBytesSync(srcPath, UTEV1_HEADER_BYTES);
        if (hdr.length < UTEV1_HEADER_BYTES) {
          throw new Error(
            `Already-UTEV1 local blob ${item.blob_key} is truncated (${hdr.length} < ${UTEV1_HEADER_BYTES} bytes); refusing to double-encrypt`,
          );
        }
        const parsedHdr = parseUtev1Header(hdr, item.blob_key, params.personalKek);
        const expectedExistingBytes = expectedUtev1Size(parsedHdr.payloadBytes);
        if (srcStat.size !== expectedExistingBytes) {
          throw new Error(
            `Already-UTEV1 local blob ${item.blob_key} size mismatch (got ${srcStat.size}, expected ${expectedExistingBytes}); refusing to upload corrupt ciphertext`,
          );
        }
        finalEncoding = parsedHdr.flags === UTEV1_FLAG_GZIP ? "gzip+aes256gcm" : "aes256gcm";
        const putRes = await params.s3Store.putFile(item.blob_key, srcPath, {
          contentType: "application/octet-stream",
          expectedBytes: srcStat.size,
        });
        storedBytes = putRes.storedBytes;
      } else if (encodingIsEncrypted && srcFromVault) {
        throw new Error(
          `Local vault blob ${item.blob_key} declares encrypted blob_encoding=${item.blob_encoding} but lacks UTEV1 magic header; refusing to re-encrypt`,
        );
      } else {
        const flags = isGzipPayload === "gzip" ? UTEV1_FLAG_GZIP : UTEV1_FLAG_RAW;
        finalEncoding = isGzipPayload === "gzip" ? "gzip+aes256gcm" : "aes256gcm";
        const expectedBytes = expectedUtev1Size(srcStat.size);
        const encTmp = join(params.spoolDir, `mig-${randomBytes(8).toString("hex")}.enc.tmp`);
        try {
          await encryptFileToUtev1(srcPath, encTmp, {
            blobKey: item.blob_key,
            kek: params.personalKek,
            flags,
            payloadBytes: srcStat.size,
          });
          const putRes = await params.s3Store.putFile(item.blob_key, encTmp, {
            contentType: "application/octet-stream",
            expectedBytes,
          });
          storedBytes = putRes.storedBytes;
        } finally {
          try { await unlink(encTmp); } catch { /* ignore */ }
        }
      }
    } else {
      if (hasUtev1Magic || encodingIsEncrypted) {
        throw new Error(
          `Non-personal local blob ${item.blob_key} has encrypted encoding or UTEV1 magic header; refusing to upload`,
        );
      }
      finalEncoding = isGzipPayload === "gzip" ? "gzip" : "identity";
      const putRes = await params.s3Store.putFile(item.blob_key, srcPath, {
        contentType: isGzipPayload === "gzip" ? "application/gzip" : "application/octet-stream",
        expectedBytes: srcStat.size,
      });
      storedBytes = putRes.storedBytes;
    }

    manifest.entries[item.blob_key] = {
      blob_key: item.blob_key,
      blob_encoding: finalEncoding,
      stored_bytes: storedBytes,
      original_bytes: Number(item.original_bytes) || srcStat.size,
      original_sha256: item.blob_sha256,
      migrated_at: new Date().toISOString(),
    };
    saveMigrationManifest(params.checkpointPath, manifest);
    uploaded++;
  }

  return {
    totalBlobs: candidates.length,
    uploaded,
    resumed,
    skippedMissingLocal,
    manifest,
  };
}

/**
 * Step 3 SQLite reconciliation (Rev 3 §4.3):
 * 1. Updates `artifacts` & `artifact_versions` with authoritative `(blob_encoding, blob_bytes, vault_status='stored')` from manifest.
 * 2. Sets `origin_node = 'vps'` for all online sources (`mount_id LIKE 'online:%'`, `category = 'online_source'`, `id LIKE 'art:online:%'`).
 * 3. Sets `origin_node = macDeviceId` for remaining `origin_node = 'local'` rows.
 * 4. Verifies `PRAGMA quick_check = ok`.
 */
export function reconcileMigratedKbDb(
  db: DatabaseSync,
  manifest: MigrationManifest,
  macDeviceId: string,
): ReconcileResult {
  if (!DEVICE_ID_HEX_RE.test(macDeviceId)) {
    throw new Error(`Invalid macDeviceId: ${macDeviceId}`);
  }
  const ownTx = !db.isTransaction;
  if (ownTx) db.exec("BEGIN IMMEDIATE;");
  let artifactsUpdated = 0;
  let versionsUpdated = 0;
  let onlineAssignedVps = 0;
  let localAssignedMac = 0;
  try {
    const updArt = db.prepare(`
      UPDATE artifacts
      SET blob_encoding = ?, blob_bytes = ?, vault_status = 'stored'
      WHERE blob_key = ?
    `);
    const updVer = db.prepare(`
      UPDATE artifact_versions
      SET blob_encoding = ?, blob_bytes = ?
      WHERE blob_key = ?
    `);
    for (const entry of Object.values(manifest.entries)) {
      artifactsUpdated += Number(updArt.run(entry.blob_encoding, entry.stored_bytes, entry.blob_key).changes ?? 0);
      versionsUpdated += Number(updVer.run(entry.blob_encoding, entry.stored_bytes, entry.blob_key).changes ?? 0);
    }

    onlineAssignedVps = Number(
      db
        .prepare(`
          UPDATE artifacts
          SET origin_node = 'vps'
          WHERE mount_id LIKE 'online:%'
             OR category = 'online_source'
             OR id LIKE 'art:online:%'
        `)
        .run().changes ?? 0,
    );
    localAssignedMac = Number(
      db.prepare("UPDATE artifacts SET origin_node = ? WHERE origin_node = 'local'").run(macDeviceId).changes ?? 0,
    );

    if (ownTx && db.isTransaction) db.exec("COMMIT;");
  } catch (err) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw err;
  }

  const qc = db.prepare("PRAGMA quick_check;").get() as { quick_check?: string } | undefined;
  const quickCheck = String(qc?.quick_check ?? "unknown");
  if (quickCheck !== "ok") {
    throw new Error(`PRAGMA quick_check failed on migrated kb.sqlite: ${quickCheck}`);
  }

  return {
    artifactsUpdated,
    versionsUpdated,
    onlineAssignedVps,
    localAssignedMac,
    quickCheck,
  };
}

/** Build post-cutover Mac edge `kb.json`: `sync.mode = "edge"`, `onlineSources = []` (KB-03). */
export function buildEdgeMacKbConfig(raw: Record<string, unknown>, macDeviceId: string): Record<string, unknown> {
  return {
    ...raw,
    onlineSources: [],
    sync: {
      ...(raw.sync && typeof raw.sync === "object" ? (raw.sync as Record<string, unknown>) : {}),
      mode: "edge",
      nodeId: macDeviceId,
    },
  };
}

/** Build post-cutover VPS authority `kb.json`: `sync.mode = "authority"`, `nodeId = "vps"`, `vault.driver = "s3"` (KB-02/KB-03). */
export function buildAuthorityVpsKbConfig(
  raw: Record<string, unknown>,
  opts: { vpsHome: string; s3Bucket: string; s3Region?: string },
): Record<string, unknown> {
  const kbDir = `${opts.vpsHome.replace(/\/+$/, "")}/kb`;
  return {
    ...raw,
    dbPath: `${kbDir}/kb.sqlite`,
    snapshotHtmlPath: `${kbDir}/inspector-snapshot.html`,
    mcpLogPath: `${kbDir}/mcp-usage.jsonl`,
    wikiViewDir: `${kbDir}/wiki-view`,
    // Local Mac filesystem roots & agent logs do not exist on VPS; onlineSources stay enabled on VPS 24x7 authority.
    repoRoots: [],
    projectHubMounts: [],
    wikiMounts: [],
    aiArtifactMounts: [],
    folderMounts: [],
    watchDirs: [],
    agentLogSources: [],
    vault: {
      driver: "s3",
      spoolDir: `${kbDir}/vault-spool`,
      s3: {
        endpoint: "http://127.0.0.1:9000",
        bucket: opts.s3Bucket,
        region: opts.s3Region || "us-east-1",
        forcePathStyle: true,
        accessKeyEnv: "UT_S3_ACCESS_KEY",
        secretKeyEnv: "UT_S3_SECRET_KEY",
      },
    },
    sync: {
      mode: "authority",
      nodeId: "vps",
    },
  };
}

function readLeadingBytesSync(filePath: string, count: number): Buffer {
  const fd = openSync(filePath, "r");
  try {
    const buf = Buffer.allocUnsafe(count);
    let offset = 0;
    while (offset < count) {
      const n = readSync(fd, buf, offset, count - offset, offset);
      if (n === 0) break;
      offset += n;
    }
    return offset === count ? buf : buf.subarray(0, offset);
  } finally {
    closeSync(fd);
  }
}

function fileHasUtev1Magic(filePath: string): boolean {
  try {
    const lead = readLeadingBytesSync(filePath, UTEV1_MAGIC.length);
    return lead.length === UTEV1_MAGIC.length && lead.equals(UTEV1_MAGIC);
  } catch {
    return false;
  }
}

/** Parse `lsof -F pfca` output and return deduplicated external PIDs holding any target open writable (`aw`/`au`). */
export function parseLsofWritablePids(output: string, selfPid = process.pid): string[] {
  const lines = output.split(/\r?\n/);
  const selfStr = String(selfPid);
  let curPid = "";
  const writers = new Set<string>();
  for (const line of lines) {
    if (line.startsWith("p")) {
      curPid = line.slice(1).trim();
    } else if (line.startsWith("a") && curPid && curPid !== selfStr) {
      const mode = line.slice(1);
      if (mode.includes("w") || mode.includes("u")) {
        writers.add(curPid);
      }
    }
  }
  return [...writers];
}

function readStdinTrimmed(): string {
  return readFileSync(0, "utf8").trim();
}

function assertNoStrayMacWriters(dbPath: string): void {
  // Check ingest_lease first
  const activeHolder = withReadOnlyDb(dbPath, (db) => {
    try {
      const row = db
        .prepare("SELECT owner_run_id, owner_pid, lease_until FROM ingest_lease WHERE id = 1")
        .get() as { owner_run_id?: string; owner_pid?: number; lease_until?: number } | undefined;
      if (row?.owner_run_id && Number(row.lease_until ?? 0) > Date.now()) {
        return row;
      }
    } catch {
      // ignore minimal DB
    }
    return null;
  });
  if (activeHolder) {
    throw new Error(
      `Active Mac KB writer holds ingest_lease (run=${activeHolder.owner_run_id}, pid=${activeHolder.owner_pid}); stop it before migration`,
    );
  }
  // Check lsof (-F pfca includes access mode ar/aw/au) for any process holding kb.sqlite* open for writing
  const targets = [dbPath, `${dbPath}-wal`, `${dbPath}-shm`].filter((p) => existsSync(p));
  if (targets.length === 0) return;
  let lsofOut = "";
  try {
    lsofOut = execFileSync("lsof", ["-F", "pfca", "--", ...targets], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
  } catch (err) {
    // lsof exits 1 when 0 files open, or non-zero with partial stdout if a file vanished mid-scan.
    const partial = (err as { stdout?: unknown } | undefined)?.stdout;
    if (typeof partial === "string") lsofOut = partial;
  }
  const writers = parseLsofWritablePids(lsofOut, process.pid);
  if (writers.length > 0) {
    throw new Error(`Stray Mac writer PID(s) hold kb.sqlite* open writable: ${writers.join(", ")}`);
  }
}

async function waitForLocalPort(port: number, timeoutMs = 15_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ok = await new Promise<boolean>((resolvePort) => {
      const sock = createConnection({ host: "127.0.0.1", port }, () => {
        sock.destroy();
        resolvePort(true);
      });
      sock.on("error", () => {
        sock.destroy();
        resolvePort(false);
      });
    });
    if (ok) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error(`SSH tunnel on 127.0.0.1:${port} did not become ready within ${timeoutMs}ms`);
}

async function verifyRustFsBucket(s3Cfg: NonNullable<VaultConfig["s3"]>, accessKey: string, secretKey: string): Promise<void> {
  const url = buildS3Url(s3Cfg, "");
  const signed = signS3Request({
    method: "HEAD",
    url,
    region: s3Cfg.region || "us-east-1",
    accessKey,
    secretKey,
    payloadSha256: EMPTY_SHA256,
  });
  const res = await fetch(url, {
    method: "HEAD",
    headers: signed.headers,
    signal: AbortSignal.timeout(10_000),
    redirect: "error",
  });
  try { await res.body?.cancel(); } catch { /* ignore */ }
  if (!res.ok) {
    throw new Error(`RustFS HEAD /${s3Cfg.bucket} failed with HTTP ${res.status}`);
  }
}

function checkVpsDiskFreeGib(sshTarget: string, vpsHome: string, minFreeGib: number): number {
  const out = execFileSync(
    "ssh",
    [sshTarget, "df", "-Pk", "--", dirname(vpsHome)],
    { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
  );
  const lines = out.trim().split(/\r?\n/);
  const dataLine = lines[lines.length - 1] ?? "";
  const cols = dataLine.trim().split(/\s+/);
  const availKiB = Number(cols[3]);
  if (!Number.isFinite(availKiB)) {
    throw new Error(`Unable to parse VPS df output: ${dataLine}`);
  }
  const availGib = availKiB / (1024 * 1024);
  if (availGib < minFreeGib) {
    throw new Error(`Insufficient VPS free disk space: ${availGib.toFixed(2)} GiB < required ${minFreeGib} GiB`);
  }
  return availGib;
}

function vacuumIntoSnapshot(srcDbPath: string, dstDbPath: string): void {
  if (existsSync(dstDbPath)) rmSync(dstDbPath, { force: true });
  const escaped = dstDbPath.replace(/'/g, "''");
  const db = new DatabaseSync(srcDbPath, { readOnly: true });
  try {
    db.exec(`PRAGMA busy_timeout = 5000; VACUUM INTO '${escaped}';`);
  } finally {
    db.close();
  }
}

export async function runMigration(args: MigrateArgs): Promise<void> {
  const loadedKb = loadKbConfig(args.macKbConfig);
  if (!loadedKb) {
    throw new Error("Could not locate Mac kb.json (pass --mac-kb-config <path>)");
  }
  const macDbPath = loadedKb.cfg.dbPath;
  const macVaultLocalDir = loadedKb.cfg.vault?.localDir ?? join(dirname(macDbPath), "vault");
  const checkpointPath = args.checkpointPath ?? join(dirname(macDbPath), "migrate-vps-manifest.json");
  const macHubHome = args.macHubHome ?? process.env.UT_HOME ?? process.env.SBOT_HOME ?? "";

  if (args.dryRun) {
    const rawCfg = JSON.parse(readFileSync(loadedKb.configPath, "utf8")) as Record<string, unknown>;
    const edgePreview = buildEdgeMacKbConfig(rawCfg, args.macDeviceId);
    const vpsPreview = buildAuthorityVpsKbConfig(rawCfg, {
      vpsHome: args.vpsHome,
      s3Bucket: args.s3Bucket,
      s3Region: args.s3Region,
    });
    console.log(
      JSON.stringify(
        {
          dry_run: true,
          ssh: args.ssh,
          vps_home: args.vpsHome,
          s3_bucket: args.s3Bucket,
          mac_device_id: args.macDeviceId,
          mac_db: macDbPath,
          mac_vault_dir: macVaultLocalDir,
          checkpoint: checkpointPath,
          steps: [
            `Step 1 (Pre-flight): check 0 stray writers on ${macDbPath}; open SSH tunnel 127.0.0.1:${args.localTunnelPort} -> 127.0.0.1:${args.remoteS3Port}; HEAD /${args.s3Bucket}; verify >= ${args.minFreeGib} GiB free on VPS`,
            `Step 2 (Vault Backfill): stream originals & .jsonl.gz into S3 bucket ${args.s3Bucket} (UTEV1 encrypt personal/* using target VPS KEK) with resumable checkpoint ${checkpointPath}`,
            `Step 3 (Snapshot & Reconcile): VACUUM INTO ut.db + kb.sqlite; reconcile blob_encoding/blob_bytes & origin_node (online->vps, local->${args.macDeviceId}); PRAGMA quick_check; rsync to ${args.vpsHome} (ut:ut 0700/0600, kb/ ut-h:ut-h 2770/0660, kb-incoming/ ut:ut-h 0750)`,
            `Step 4 (Cutover): install ut-node.service (UMask=0007) & ut-hub.service (SupplementaryGroups=ut-h); write edge kb.json (onlineSources=[]) & VPS authority kb.json (vault.driver=s3); start VPS services & run live smoke probe`,
          ],
          mac_edge_sync: edgePreview.sync,
          mac_edge_online_sources: edgePreview.onlineSources,
          vps_authority_sync: vpsPreview.sync,
          vps_authority_vault: vpsPreview.vault,
        },
        null,
        2,
      ),
    );
    return;
  }

  // Validate required credentials from env / stdin (never CLI flags, never logged)
  const s3AccessKey = process.env.UT_S3_ACCESS_KEY?.trim() ?? "";
  const s3SecretKey = process.env.UT_S3_SECRET_KEY?.trim() ?? "";
  if (!s3AccessKey || !s3SecretKey) {
    throw new Error("Missing UT_S3_ACCESS_KEY / UT_S3_SECRET_KEY in environment");
  }
  const rawKek = args.personalKeyStdin ? readStdinTrimmed() : (process.env.UT_VAULT_PERSONAL_KEY?.trim() ?? "");
  if (!rawKek) {
    throw new Error("Missing target VPS KEK (pass --personal-key-stdin or set UT_VAULT_PERSONAL_KEY)");
  }
  const personalKek = parsePersonalKek(rawKek);

  // Step 1: Pre-flight
  console.log("[step1] Checking for stray Mac kb.sqlite writers...");
  assertNoStrayMacWriters(macDbPath);
  console.log(`[step1] Checking VPS free disk (>= ${args.minFreeGib} GiB)...`);
  const freeGib = checkVpsDiskFreeGib(args.ssh, args.vpsHome, args.minFreeGib);
  console.log(`[step1] VPS free disk: ${freeGib.toFixed(2)} GiB`);

  const tunnelProc: ChildProcess = spawn(
    "ssh",
    [
      "-N",
      "-o",
      "ExitOnForwardFailure=yes",
      "-L",
      `127.0.0.1:${args.localTunnelPort}:127.0.0.1:${args.remoteS3Port}`,
      args.ssh,
    ],
    { stdio: "inherit" },
  );

  const stageDir = mkdtempSync(join(tmpdir(), "ut-migrate-vps-"));
  try {
    await waitForLocalPort(args.localTunnelPort);
    const s3Cfg: NonNullable<VaultConfig["s3"]> = {
      endpoint: `http://127.0.0.1:${args.localTunnelPort}`,
      bucket: args.s3Bucket,
      region: args.s3Region,
      forcePathStyle: true,
      accessKeyEnv: "UT_S3_ACCESS_KEY",
      secretKeyEnv: "UT_S3_SECRET_KEY",
    };
    await verifyRustFsBucket(s3Cfg, s3AccessKey, s3SecretKey);
    console.log(`[step1] RustFS HEAD /${args.s3Bucket} verified over loopback SSH tunnel.`);

    // Step 2: Resumable Vault backfill
    const s3Store = createBlobStore(
      { driver: "s3", s3: s3Cfg, spoolDir: join(stageDir, "spool") },
      {
        getSecret: (name) => {
          if (name === "UT_S3_ACCESS_KEY") return s3AccessKey;
          if (name === "UT_S3_SECRET_KEY") return s3SecretKey;
          if (name === "UT_VAULT_PERSONAL_KEY") return rawKek;
          return undefined;
        },
      },
    );
    let backfill: BackfillResult;
    try {
      backfill = await backfillVaultToS3({
        macDbPath,
        macVaultLocalDir,
        s3Store,
        s3Bucket: args.s3Bucket,
        personalKek,
        checkpointPath,
        spoolDir: join(stageDir, "spool"),
      });
    } finally {
      s3Store.close?.();
    }
    console.log(
      `[step2] Vault backfill complete: total=${backfill.totalBlobs}, uploaded=${backfill.uploaded}, resumed=${backfill.resumed}, missing_local=${backfill.skippedMissingLocal}`,
    );

    // Step 3: DB snapshots + reconciliation + rsync to VPS
    const snapKbPath = join(stageDir, "kb.sqlite");
    vacuumIntoSnapshot(macDbPath, snapKbPath);
    const reconDb = openDb(snapKbPath);
    let recon: ReconcileResult;
    try {
      recon = reconcileMigratedKbDb(reconDb, backfill.manifest, args.macDeviceId);
    } finally {
      reconDb.close();
    }
    console.log(
      `[step3] Reconciled kb.sqlite snapshot: artifacts=${recon.artifactsUpdated}, versions=${recon.versionsUpdated}, online->vps=${recon.onlineAssignedVps}, local->mac=${recon.localAssignedMac}, quick_check=${recon.quickCheck}`,
    );

    // Ensure VPS directory permissions matrix (Rev 3 §1.1)
    execFileSync(
      "ssh",
      [
        args.ssh,
        `install -d -o ut -g ut-h -m 0710 ${args.vpsHome} && ` +
          `install -d -o ut -g ut-h -m 0750 ${args.vpsHome}/kb-incoming && ` +
          `install -d -o ut-h -g ut-h -m 2770 ${args.vpsHome}/kb && ` +
          `install -d -o ut -g ut -m 0700 ${args.vpsHome}/db`,
      ],
      { stdio: "inherit" },
    );

    execFileSync(
      "rsync",
      ["-a", "--chmod=F0660", "--chown=ut-h:ut-h", snapKbPath, `${args.ssh}:${args.vpsHome}/kb/kb.sqlite`],
      { stdio: "inherit" },
    );

    if (macHubHome && existsSync(join(macHubHome, "db", "ut.db"))) {
      const snapUtDb = join(stageDir, "ut.db");
      vacuumIntoSnapshot(join(macHubHome, "db", "ut.db"), snapUtDb);
      execFileSync(
        "rsync",
        ["-a", "--chmod=F0600", "--chown=ut:ut", snapUtDb, `${args.ssh}:${args.vpsHome}/db/ut.db`],
        { stdio: "inherit" },
      );
      for (const sub of ["agent-home", "config", "keys", "blobs"]) {
        const localSub = join(macHubHome, sub);
        if (existsSync(localSub)) {
          execFileSync(
            "rsync",
            ["-a", "--chmod=D0700,F0600", "--chown=ut:ut", `${localSub}/`, `${args.ssh}:${args.vpsHome}/${sub}/`],
            { stdio: "inherit" },
          );
        }
      }
      const secretsFile = join(macHubHome, "secrets.env");
      if (existsSync(secretsFile)) {
        execFileSync(
          "rsync",
          ["-a", "--chmod=F0600", "--chown=ut:ut", secretsFile, `${args.ssh}:${args.vpsHome}/secrets.env`],
          { stdio: "inherit" },
        );
      }
    }

    // Step 4: Generate VPS authority kb.json & Mac edge kb.json configs
    const rawCfg = JSON.parse(readFileSync(loadedKb.configPath, "utf8")) as Record<string, unknown>;
    const vpsKbCfg = buildAuthorityVpsKbConfig(rawCfg, {
      vpsHome: args.vpsHome,
      s3Bucket: args.s3Bucket,
      s3Region: args.s3Region,
    });
    const vpsKbJsonTmp = join(stageDir, "vps-kb.json");
    writeFileSync(vpsKbJsonTmp, JSON.stringify(vpsKbCfg, null, 2) + "\n", { mode: 0o640 });
    execFileSync(
      "rsync",
      ["-a", "--chmod=F0640", "--chown=ut:ut-h", vpsKbJsonTmp, `${args.ssh}:${args.vpsHome}/kb.json`],
      { stdio: "inherit" },
    );

    const edgeMacCfg = buildEdgeMacKbConfig(rawCfg, args.macDeviceId);
    const macBackup = `${loadedKb.configPath}.pre-vps-backup`;
    if (!existsSync(macBackup)) {
      writeFileSync(macBackup, readFileSync(loadedKb.configPath, "utf8"), { mode: 0o600 });
    }
    writeFileSync(loadedKb.configPath, JSON.stringify(edgeMacCfg, null, 2) + "\n", { mode: 0o600 });

    console.log(
      "[step4] Configs updated. Finish cutover on VPS:\n" +
        "  1) Install deploy/hub/ut-hub.service (SupplementaryGroups=ut-h) and deploy/node/ut-node.service (UMask=0007)\n" +
        "  2) Place UT_S3_ACCESS_KEY, UT_S3_SECRET_KEY, UT_VAULT_PERSONAL_KEY in 0600 secrets.env for ut-hub & ut-node\n" +
        "  3) systemctl daemon-reload && systemctl enable --now ut-hub.service ut-node.service\n" +
        "  4) Verify direct Hub RO mmap & GET /api/v1/kb/docs + GET /api/v1/kb/original",
    );
  } finally {
    personalKek.fill(0);
    tunnelProc.kill("SIGTERM");
    rmSync(stageDir, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  try {
    const args = parseMigrateArgs(process.argv.slice(2));
    await runMigration(args);
  } catch (err) {
    console.error(`migrate-kb-to-vps failed: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
