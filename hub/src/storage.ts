// Local storage breakdown & safe whitelisted Hub-side cache pruning (#145, AR-05, AR-02).
// - Distinguishes sovereign core data (ut.db, agent-home/, config/, live blobs) from local reconstructible caches
//   (kb.sqlite observed read-only, runtime cache, orphan blobs) and encrypted archive backups (backup-staging/).
// - Directory scans use lstatSync + inode dedupe + entry/depth/time bounds to stay immune to symlink loops.
// - Pruning is guarded by assertPrunableTarget() dual red-line assertions + strict Hub-side allowlist:
//   never touches ut.db, self/, config/, keys/, secrets.env, valid backups, active hub.log/relay.log, or kb.sqlite.
// - Respects import-check: opens kb.sqlite strictly read-only via node:sqlite (never imports kb/src/db.ts or node/).
import { existsSync, lstatSync, readdirSync, realpathSync, rmSync, unlinkSync } from "node:fs";
import { basename, dirname, join, relative, resolve, sep } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { loadKbConfig } from "../../kb/src/config.ts";
import type { StorageItem, StoragePruneRes, StorageRes } from "../../protocol/api/status.ts";
import { recordTrace } from "./audit/traces.ts";
import { blobGc, cleanupDaily, cleanupHourly, referencedBlobs } from "./db/cleanup.ts";
import type { Db } from "./db/db.ts";
import type { Home } from "./home.ts";
import { resolveHubLocalKbConfig } from "./kb/local-transport.ts";

const DAY = 86_400_000;
const STAGING_GRACE_MS = DAY;
const BLOB_GRACE_MS = DAY;
const LANE_ATT_GRACE_MS = DAY;
const LOG_GRACE_MS = 7 * DAY;

const BLOB_TMP_RE = /^\.tmp/;
const KB_INCOMING_TMP_RE = /^\.tmp-[0-9a-f]{12}-[0-9a-f]{64}$/;
const STAGING_COLLECT_RE = /^\.collect-/;
const STAGING_TMP_RE = /\.tmp-\d+$/;
const VALID_BACKUP_RE = /^(?:ut|sbot)-\d{4}-\d{2}-\d{2}\.tar\.age(?:\.sha256)?$/;
const BLOB_SHA_RE = /^[0-9a-f]{64}$/;
const OLD_LOG_RE = /\.(?:log|jsonl|gz)$/i;
const ACTIVE_LOG_NAMES = new Set(["hub.log", "relay.log"]);

export interface ScanOpts {
  maxEntries?: number;
  maxDepth?: number;
  deadlineMs?: number;
}

export interface ScanResult {
  exists: boolean;
  bytes: number;
  files: number;
  truncated: boolean;
}

/**
 * Bounded, symlink-safe directory byte & file counter.
 * Never follows symlinks (blocks symlink cycles and out-of-tree escapes) and deduplicates hard links by dev:ino.
 */
export function scanDirSafe(dirPath: string, opts: ScanOpts = {}): ScanResult {
  const maxEntries = opts.maxEntries ?? 50_000;
  const maxDepth = opts.maxDepth ?? 16;
  const deadlineMs = opts.deadlineMs ?? Date.now() + 1_500;
  let rootStat;
  try {
    rootStat = lstatSync(dirPath);
  } catch {
    return { exists: false, bytes: 0, files: 0, truncated: false };
  }
  if (rootStat.isSymbolicLink()) return { exists: true, bytes: 0, files: 0, truncated: false };
  if (rootStat.isFile()) return { exists: true, bytes: rootStat.size, files: 1, truncated: false };
  if (!rootStat.isDirectory()) return { exists: true, bytes: 0, files: 0, truncated: false };

  let bytes = 0;
  let files = 0;
  let entries = 0;
  let truncated = false;
  const seenInodes = new Set<string>();
  const stack: { dir: string; depth: number }[] = [{ dir: dirPath, depth: 0 }];

  while (stack.length > 0) {
    if (Date.now() > deadlineMs) {
      truncated = true;
      break;
    }
    const cur = stack.pop()!;
    let list;
    try {
      list = readdirSync(cur.dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const dirent of list) {
      entries++;
      if (entries > maxEntries || Date.now() > deadlineMs) {
        truncated = true;
        break;
      }
      if (dirent.isSymbolicLink()) continue;
      const full = join(cur.dir, dirent.name);
      let st;
      try {
        st = lstatSync(full);
      } catch {
        continue;
      }
      if (st.isSymbolicLink()) continue;
      if (st.ino > 0) {
        const key = `${st.dev}:${st.ino}`;
        if (seenInodes.has(key)) continue;
        seenInodes.add(key);
      }
      if (st.isDirectory()) {
        if (cur.depth + 1 > maxDepth) {
          truncated = true;
          continue;
        }
        stack.push({ dir: full, depth: cur.depth + 1 });
      } else if (st.isFile()) {
        bytes += st.size;
        files++;
      }
    }
    if (truncated) break;
  }

  return { exists: true, bytes, files, truncated };
}

function fileSizeNoFollow(p: string): { exists: boolean; bytes: number } {
  try {
    const st = lstatSync(p);
    if (st.isSymbolicLink() || !st.isFile()) return { exists: false, bytes: 0 };
    return { exists: true, bytes: st.size };
  } catch {
    return { exists: false, bytes: 0 };
  }
}

function sqliteFootprint(dbPath: string): { exists: boolean; mainBytes: number; walBytes: number; totalBytes: number; files: number } {
  const main = fileSizeNoFollow(dbPath);
  const wal = fileSizeNoFollow(`${dbPath}-wal`);
  const shm = fileSizeNoFollow(`${dbPath}-shm`);
  const files = (main.exists ? 1 : 0) + (wal.exists ? 1 : 0) + (shm.exists ? 1 : 0);
  const walBytes = wal.bytes + shm.bytes;
  return {
    exists: main.exists,
    mainBytes: main.bytes,
    walBytes,
    totalBytes: main.bytes + walBytes,
    files,
  };
}

function resolveLocalKbDbPath(h: Home): string | null {
  try {
    const cfgPath = resolveHubLocalKbConfig({ homeRoot: h.root });
    if (!cfgPath) return null;
    const loaded = loadKbConfig(cfgPath);
    const dbPath = loaded?.cfg.dbPath;
    if (!dbPath || dbPath === ":memory:") return null;
    return dbPath;
  } catch {
    return null;
  }
}

function inspectKbParseCache(kbDbPath: string | null): { available: boolean; rows: number; est_bytes: number } {
  if (!kbDbPath || !existsSync(kbDbPath)) return { available: false, rows: 0, est_bytes: 0 };
  let kbDb: DatabaseSync | undefined;
  try {
    kbDb = new DatabaseSync(kbDbPath, { readOnly: true });
    kbDb.exec("PRAGMA busy_timeout = 1500; PRAGMA query_only = ON;");
    const row = kbDb.prepare(
      `SELECT COUNT(*) AS n,
              COALESCE(SUM(LENGTH(CAST(text AS BLOB)) + COALESCE(LENGTH(text_gz), 0) + LENGTH(CAST(uri AS BLOB)) + LENGTH(CAST(headings_json AS BLOB)) + 32), 0) AS est_bytes
         FROM parse_cache`,
    ).get() as { n?: number; est_bytes?: number } | undefined;
    return {
      available: true,
      rows: Math.max(0, Math.round(Number(row?.n ?? 0))),
      est_bytes: Math.max(0, Math.round(Number(row?.est_bytes ?? 0))),
    };
  } catch {
    return { available: false, rows: 0, est_bytes: 0 };
  } finally {
    try { kbDb?.close(); } catch { /* ignore */ }
  }
}

function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function isSameOrInside(target: string, base: string): boolean {
  const b = base.endsWith(sep) ? base.slice(0, -1) : base;
  return target === b || target.startsWith(`${b}${sep}`);
}

function isStrictlyInside(target: string, base: string): boolean {
  const b = base.endsWith(sep) ? base.slice(0, -1) : base;
  return target.startsWith(`${b}${sep}`);
}

function canonOrResolve(p: string): string {
  const abs = resolve(p);
  try {
    return realpathSync(abs);
  } catch {
    try {
      return join(realpathSync(dirname(abs)), abs.slice(dirname(abs).length + 1));
    } catch {
      return abs;
    }
  }
}

/**
 * Dual-lock red-line guard invoked before EVERY file or directory deletion in pruneStorage().
 * 1. Refuses symlinks outright.
 * 2. Refuses any sovereign/protected path (db/, agent-home/, config/, keys/, secrets.env, raw/, run/, node/).
 * 3. Requires target to be strictly inside one of the 5 allowlisted Hub cache/staging roots (never the root itself),
 *    AND passes root-specific filename red lines (refusing valid backups, active hub.log/relay.log, etc.).
 */
export function assertPrunableTarget(targetPath: string, h: Home): void {
  const abs = resolve(targetPath);
  try {
    const st = lstatSync(abs);
    if (st.isSymbolicLink()) {
      throw new Error(`refusing to prune symlink: ${abs}`);
    }
  } catch (e) {
    if ((e as NodeJS.ErrnoException)?.code !== "ENOENT") throw e;
  }

  const protectedRoots = [
    dirname(resolve(h.db)),
    resolve(h.agentHome),
    resolve(h.config),
    resolve(h.keys),
    resolve(h.secrets),
    resolve(h.raw),
    resolve(h.run),
    resolve(h.node),
  ];
  const canonAbs = canonOrResolve(abs);
  for (const prot of protectedRoots) {
    const canonProt = canonOrResolve(prot);
    if (isSameOrInside(abs, prot) || isSameOrInside(canonAbs, canonProt)) {
      throw new Error(`refusing to prune protected sovereign path: ${abs}`);
    }
  }

  const blobsRoot = resolve(h.blobs);
  const kbIncomingRoot = resolve(h.kbIncoming ?? join(h.root, "kb-incoming"));
  const stagingRoot = resolve(h.staging);
  const lanesRoot = resolve(join(h.pi, "agy-lanes"));
  const logsRoot = resolve(h.logs);

  const inRoot = (root: string): boolean => {
    const canonRoot = canonOrResolve(root);
    return isStrictlyInside(abs, root) && isStrictlyInside(canonAbs, canonRoot);
  };

  if (inRoot(blobsRoot)) {
    const rel = relative(blobsRoot, abs);
    if (rel.includes(sep) || (!BLOB_SHA_RE.test(rel) && !BLOB_TMP_RE.test(rel))) {
      throw new Error(`refusing to prune non-allowlisted blob entry: ${abs}`);
    }
    return;
  }

  if (inRoot(kbIncomingRoot)) {
    const rel = relative(kbIncomingRoot, abs);
    if (rel.includes(sep) || !KB_INCOMING_TMP_RE.test(rel)) {
      throw new Error(`refusing to prune non-allowlisted kb-incoming entry: ${abs}`);
    }
    return;
  }

  if (inRoot(stagingRoot)) {
    const base = basename(abs);
    const relParts = relative(stagingRoot, abs).split(sep);
    if (VALID_BACKUP_RE.test(base)) {
      throw new Error(`refusing to prune valid encrypted backup: ${abs}`);
    }
    const first = relParts[0] ?? "";
    const okStagingTmp =
      (relParts.length === 1 && (STAGING_COLLECT_RE.test(first) || STAGING_TMP_RE.test(first)))
      || (relParts.length > 1 && STAGING_COLLECT_RE.test(first));
    if (!okStagingTmp) {
      throw new Error(`refusing to prune non-temp staging entry: ${abs}`);
    }
    return;
  }

  if (inRoot(lanesRoot)) {
    const relParts = relative(lanesRoot, abs).split(sep);
    if (relParts.length !== 3 || relParts[1] !== "attachments" || !relParts[2]) {
      throw new Error(`refusing to prune non-attachment lane entry: ${abs}`);
    }
    return;
  }

  if (inRoot(logsRoot)) {
    const rel = relative(logsRoot, abs);
    if (rel.includes(sep) || ACTIVE_LOG_NAMES.has(rel) || !OLD_LOG_RE.test(rel)) {
      throw new Error(`refusing to prune active or non-rotated log entry: ${abs}`);
    }
    return;
  }

  throw new Error(`refusing to prune path outside cache allowlist: ${abs}`);
}

function collectBlobReclaimable(db: Db, blobsDir: string, now: number): {
  orphanFiles: { path: string; bytes: number }[];
  tmpFiles: { path: string; bytes: number }[];
} {
  const orphanFiles: { path: string; bytes: number }[] = [];
  const tmpFiles: { path: string; bytes: number }[] = [];
  if (!existsSync(blobsDir)) return { orphanFiles, tmpFiles };
  const live = referencedBlobs(db);
  let list;
  try {
    list = readdirSync(blobsDir, { withFileTypes: true });
  } catch {
    return { orphanFiles, tmpFiles };
  }
  for (const dirent of list) {
    if (dirent.isSymbolicLink() || !dirent.isFile()) continue;
    const full = join(blobsDir, dirent.name);
    let st;
    try { st = lstatSync(full); } catch { continue; }
    if (st.isSymbolicLink() || !st.isFile()) continue;
    if (BLOB_SHA_RE.test(dirent.name)) {
      if (!live.has(dirent.name) && st.mtimeMs <= now - BLOB_GRACE_MS) {
        orphanFiles.push({ path: full, bytes: st.size });
      }
    } else if (BLOB_TMP_RE.test(dirent.name) && st.mtimeMs <= now - STAGING_GRACE_MS) {
      tmpFiles.push({ path: full, bytes: st.size });
    }
  }
  return { orphanFiles, tmpFiles };
}

function collectStaging(stagingDir: string, now: number): {
  exists: boolean;
  archiveBytes: number;
  archiveFiles: number;
  tmpTotalBytes: number;
  tmpTotalFiles: number;
  truncated: boolean;
  staleTmpDirs: { path: string; bytes: number }[];
  staleTmpFiles: { path: string; bytes: number }[];
} {
  let archiveBytes = 0;
  let archiveFiles = 0;
  let tmpTotalBytes = 0;
  let tmpTotalFiles = 0;
  let truncated = false;
  const staleTmpDirs: { path: string; bytes: number }[] = [];
  const staleTmpFiles: { path: string; bytes: number }[] = [];
  if (!existsSync(stagingDir)) {
    return { exists: false, archiveBytes, archiveFiles, tmpTotalBytes, tmpTotalFiles, truncated, staleTmpDirs, staleTmpFiles };
  }
  let list;
  try {
    list = readdirSync(stagingDir, { withFileTypes: true });
  } catch {
    return { exists: true, archiveBytes, archiveFiles, tmpTotalBytes, tmpTotalFiles, truncated, staleTmpDirs, staleTmpFiles };
  }

  for (const dirent of list) {
    if (dirent.isSymbolicLink()) continue;
    const full = join(stagingDir, dirent.name);
    let st;
    try { st = lstatSync(full); } catch { continue; }
    if (st.isSymbolicLink()) continue;

    if (st.isDirectory() && STAGING_COLLECT_RE.test(dirent.name)) {
      const scan = scanDirSafe(full);
      tmpTotalBytes += scan.bytes;
      tmpTotalFiles += scan.files;
      if (scan.truncated) truncated = true;
      if (st.mtimeMs <= now - STAGING_GRACE_MS) {
        staleTmpDirs.push({ path: full, bytes: scan.bytes });
      }
    } else if (st.isFile() && !VALID_BACKUP_RE.test(dirent.name) && STAGING_TMP_RE.test(dirent.name)) {
      tmpTotalBytes += st.size;
      tmpTotalFiles++;
      if (st.mtimeMs <= now - STAGING_GRACE_MS) {
        staleTmpFiles.push({ path: full, bytes: st.size });
      }
    } else if (st.isFile()) {
      archiveBytes += st.size;
      archiveFiles++;
    } else if (st.isDirectory()) {
      const scan = scanDirSafe(full);
      archiveBytes += scan.bytes;
      archiveFiles += scan.files;
      if (scan.truncated) truncated = true;
    }
  }

  return {
    exists: true,
    archiveBytes,
    archiveFiles,
    tmpTotalBytes,
    tmpTotalFiles,
    truncated,
    staleTmpDirs,
    staleTmpFiles,
  };
}

function collectKbIncoming(kbIncomingDir: string, now: number): {
  exists: boolean;
  totalBytes: number;
  totalFiles: number;
  staleTmpFiles: { path: string; bytes: number }[];
} {
  let totalBytes = 0;
  let totalFiles = 0;
  const staleTmpFiles: { path: string; bytes: number }[] = [];
  if (!existsSync(kbIncomingDir)) return { exists: false, totalBytes, totalFiles, staleTmpFiles };
  let list;
  try {
    list = readdirSync(kbIncomingDir, { withFileTypes: true });
  } catch {
    return { exists: true, totalBytes, totalFiles, staleTmpFiles };
  }
  for (const dirent of list) {
    if (dirent.isSymbolicLink() || !dirent.isFile()) continue;
    const full = join(kbIncomingDir, dirent.name);
    let st;
    try { st = lstatSync(full); } catch { continue; }
    if (st.isSymbolicLink() || !st.isFile()) continue;
    totalBytes += st.size;
    totalFiles++;
    if (KB_INCOMING_TMP_RE.test(dirent.name) && st.mtimeMs <= now - STAGING_GRACE_MS) {
      staleTmpFiles.push({ path: full, bytes: st.size });
    }
  }
  return { exists: true, totalBytes, totalFiles, staleTmpFiles };
}

function collectRuntimeCache(h: Home, now: number): {
  totalBytes: number;
  totalFiles: number;
  exists: boolean;
  truncated: boolean;
  staleLaneAttachments: { path: string; bytes: number }[];
  staleLogFiles: { path: string; bytes: number }[];
} {
  let totalBytes = 0;
  let totalFiles = 0;
  let exists = false;
  let truncated = false;
  const staleLaneAttachments: { path: string; bytes: number }[] = [];
  const staleLogFiles: { path: string; bytes: number }[] = [];

  const lanesRoot = join(h.pi, "agy-lanes");
  if (existsSync(lanesRoot)) {
    try {
      for (const laneEntry of readdirSync(lanesRoot, { withFileTypes: true })) {
        if (laneEntry.isSymbolicLink() || !laneEntry.isDirectory()) continue;
        const attDir = join(lanesRoot, laneEntry.name, "attachments");
        if (!existsSync(attDir)) continue;
        exists = true;
        let attList;
        try { attList = readdirSync(attDir, { withFileTypes: true }); } catch { continue; }
        for (const f of attList) {
          if (f.isSymbolicLink() || !f.isFile()) continue;
          const full = join(attDir, f.name);
          let st;
          try { st = lstatSync(full); } catch { continue; }
          if (st.isSymbolicLink() || !st.isFile()) continue;
          totalBytes += st.size;
          totalFiles++;
          if (st.mtimeMs <= now - LANE_ATT_GRACE_MS) {
            staleLaneAttachments.push({ path: full, bytes: st.size });
          }
        }
      }
    } catch { /* ignore */ }
  }

  const logsScan = scanDirSafe(h.logs);
  if (logsScan.exists) {
    exists = true;
    totalBytes += logsScan.bytes;
    totalFiles += logsScan.files;
    if (logsScan.truncated) truncated = true;
    try {
      for (const entry of readdirSync(h.logs, { withFileTypes: true })) {
        if (entry.isSymbolicLink() || !entry.isFile()) continue;
        if (ACTIVE_LOG_NAMES.has(entry.name)) continue;
        if (!OLD_LOG_RE.test(entry.name)) continue;
        const full = join(h.logs, entry.name);
        let st;
        try { st = lstatSync(full); } catch { continue; }
        if (st.isSymbolicLink() || !st.isFile()) continue;
        if (st.mtimeMs <= now - LOG_GRACE_MS) {
          staleLogFiles.push({ path: full, bytes: st.size });
        }
      }
    } catch { /* ignore */ }
  }

  return { totalBytes, totalFiles, exists, truncated, staleLaneAttachments, staleLogFiles };
}

/** Measure local UnTread storage grouped into sovereign core, local reconstructible cache, and encrypted archives. */
export function inspectStorage(db: Db, h: Home, now = Date.now()): StorageRes {
  const utDb = sqliteFootprint(h.db);
  const agentHome = scanDirSafe(h.agentHome);
  const config = scanDirSafe(h.config);
  const blobs = scanDirSafe(h.blobs);
  const blobRec = collectBlobReclaimable(db, h.blobs, now);
  const blobsReclaimable =
    blobRec.orphanFiles.reduce((s, x) => s + x.bytes, 0)
    + blobRec.tmpFiles.reduce((s, x) => s + x.bytes, 0);

  const staging = collectStaging(h.staging, now);
  const stagingTmpReclaimable =
    staging.staleTmpDirs.reduce((s, x) => s + x.bytes, 0)
    + staging.staleTmpFiles.reduce((s, x) => s + x.bytes, 0);

  const kbDbPath = resolveLocalKbDbPath(h);
  const kbFootprint = kbDbPath
    ? sqliteFootprint(kbDbPath)
    : { exists: false, mainBytes: 0, walBytes: 0, totalBytes: 0, files: 0 };
  // AR-02: Hub strictly observes kb.sqlite read-only; never mutates or counts it as Hub-reclaimable.
  const kbParseCache = inspectKbParseCache(kbFootprint.exists ? kbDbPath : null);

  const kbIncoming = collectKbIncoming(h.kbIncoming ?? join(h.root, "kb-incoming"), now);
  const kbIncomingReclaimable = kbIncoming.staleTmpFiles.reduce((s, x) => s + x.bytes, 0);

  const runtime = collectRuntimeCache(h, now);
  const runtimeTotalBytes = runtime.totalBytes + staging.tmpTotalBytes + kbIncoming.totalBytes;
  const runtimeTotalFiles = runtime.totalFiles + staging.tmpTotalFiles + kbIncoming.totalFiles;
  const runtimeExists =
    runtime.exists || staging.tmpTotalFiles > 0 || staging.staleTmpDirs.length > 0 || kbIncoming.totalFiles > 0;
  const runtimeTruncated = runtime.truncated || staging.truncated;
  const stagingTmpCount = staging.staleTmpDirs.length + staging.staleTmpFiles.length + kbIncoming.staleTmpFiles.length;
  const runtimeReclaimable =
    runtime.staleLaneAttachments.reduce((s, x) => s + x.bytes, 0)
    + runtime.staleLogFiles.reduce((s, x) => s + x.bytes, 0)
    + stagingTmpReclaimable
    + kbIncomingReclaimable;

  const runtimeDetailParts: string[] = [];
  if (runtime.staleLaneAttachments.length > 0) runtimeDetailParts.push(`过期附件 ${runtime.staleLaneAttachments.length} 个`);
  if (runtime.staleLogFiles.length > 0) runtimeDetailParts.push(`过期旧日志 ${runtime.staleLogFiles.length} 个`);
  if (stagingTmpCount > 0) runtimeDetailParts.push(`打包临时残片 ${stagingTmpCount} 个`);

  const items: StorageItem[] = [
    {
      key: "ut_db",
      label: "主权事务库 (ut.db)",
      hint: "事项、审批、对话与账本；进每晚加密备份，迁 VPS 必带。",
      tier: "sovereign",
      bytes: utDb.totalBytes,
      wal_bytes: utDb.walBytes,
      files: utDb.files,
      exists: utDb.exists,
      reclaimable_bytes: 0,
      detail: utDb.walBytes > 0 ? `含 WAL/SHM ${fmtBytes(utDb.walBytes)}` : null,
    },
    {
      key: "agent_home",
      label: "记忆与人格库 (agent-home/)",
      hint: "记忆页面、self/ 与版本历史；进每晚加密备份，迁 VPS 必带。",
      tier: "sovereign",
      bytes: agentHome.bytes,
      files: agentHome.files,
      exists: agentHome.exists,
      reclaimable_bytes: 0,
      ...(agentHome.truncated ? { truncated: true } : {}),
      detail: agentHome.truncated ? "目录项较多，已按上限展示下限体积" : null,
    },
    {
      key: "config",
      label: "实例配置仓 (config/)",
      hint: "全部 YAML 配置与变更历史；进每晚加密备份，迁 VPS 必带。",
      tier: "sovereign",
      bytes: config.bytes,
      files: config.files,
      exists: config.exists,
      reclaimable_bytes: 0,
      ...(config.truncated ? { truncated: true } : {}),
      detail: null,
    },
    {
      key: "blobs",
      label: "内容寻址载荷 (blobs/)",
      hint: "对话大载荷与 diff；活跃引用随主权保留，超 24h 孤儿载荷与残留临时文件可安全回收。",
      tier: "sovereign",
      bytes: blobs.bytes,
      files: blobs.files,
      exists: blobs.exists,
      reclaimable_bytes: blobsReclaimable,
      ...(blobs.truncated ? { truncated: true } : {}),
      detail: blobRec.orphanFiles.length || blobRec.tmpFiles.length
        ? `孤儿载荷 ${blobRec.orphanFiles.length} 个 · 残留临时 ${blobRec.tmpFiles.length} 个`
        : null,
    },
    {
      key: "backups",
      label: "本机加密备份 (backup-staging/)",
      hint: "每晚 age 加密快照；由备份保留策略独立管理，缓存清理绝不触碰任何有效备份。",
      tier: "archive",
      bytes: staging.archiveBytes,
      files: staging.archiveFiles,
      exists: staging.exists,
      reclaimable_bytes: 0,
      ...(staging.truncated ? { truncated: true } : {}),
      detail: null,
    },
    {
      key: "kb_sqlite",
      label: "本机知识库索引 (kb.sqlite)",
      hint: "物理双库大索引，留在 Mac 本机、不进主备份；Hub 仅只读观测，绝不直接写入。",
      tier: "reconstructible",
      bytes: kbFootprint.totalBytes,
      wal_bytes: kbFootprint.walBytes,
      files: kbFootprint.files,
      exists: kbFootprint.exists,
      reclaimable_bytes: 0,
      detail: kbParseCache.available
        ? `只读观测：parse_cache ${kbParseCache.rows} 条（约 ${fmtBytes(kbParseCache.est_bytes)}，由本机 ut-kb 维护）`
        : kbFootprint.exists ? "parse_cache 暂不可读" : "未配置本机知识库",
    },
    {
      key: "runtime_cache",
      label: "运行态派生缓存",
      hint: "会话附件副本（>24h）、备份打包半截残片（>24h）与非活跃旧日志（>7d），绝不碰 hub.log / relay.log。",
      tier: "reconstructible",
      bytes: runtimeTotalBytes,
      files: runtimeTotalFiles,
      exists: runtimeExists,
      reclaimable_bytes: runtimeReclaimable,
      ...(runtimeTruncated ? { truncated: true } : {}),
      detail: runtimeDetailParts.length > 0 ? runtimeDetailParts.join(" · ") : null,
    },
  ];

  const sovereignBytes =
    utDb.totalBytes
    + agentHome.bytes
    + config.bytes
    + Math.max(0, blobs.bytes - blobsReclaimable);
  const reconstructibleBytes = kbFootprint.totalBytes + runtimeTotalBytes + blobsReclaimable;
  const archiveBytes = staging.archiveBytes;
  const totalBytes = items.reduce((s, it) => s + it.bytes, 0);
  const reclaimableBytes = items.reduce((s, it) => s + it.reclaimable_bytes, 0);

  return {
    measured_at: now,
    total_bytes: totalBytes,
    sovereign_bytes: sovereignBytes,
    reconstructible_bytes: reconstructibleBytes,
    archive_bytes: archiveBytes,
    reclaimable_bytes: reclaimableBytes,
    items,
    kb_parse_cache: kbParseCache,
  };
}

/**
 * Safely prune ONLY the 5 whitelisted Hub-side reconstructible caches:
 * 1. orphan_blobs (>24h unreferenced 64-hex blobs)
 * 2. stale_staging (>24h .tmp* in blobs/ and .collect-* / *.tmp-<n> in backup-staging/; NEVER valid backups)
 * 3. old_logs (>7d rotated logs in logs/; NEVER active hub.log or relay.log)
 * 4. lane_attachments (>24h agy-lanes/<lane>/attachments/*)
 * 5. expired_history (routine cleanupHourly/cleanupDaily in ut.db)
 * Strictly read-only on kb.sqlite (AR-02): Hub never opens kb.sqlite writable or runs DELETE/VACUUM on it.
 */
export function pruneStorage(db: Db, h: Home, opts: { now?: number; actor?: string } = {}): StoragePruneRes {
  const now = opts.now ?? Date.now();
  const actor = opts.actor ?? "user";
  let freedBytes = 0;
  let orphanBlobs = 0;
  let staleTmpFiles = 0;
  let laneAttachments = 0;

  // 1. Orphan blobs (>24h and unreferenced by BLOB_REFS)
  const blobRec = collectBlobReclaimable(db, h.blobs, now);
  const orphanBytesByName = new Map<string, number>();
  for (const item of blobRec.orphanFiles) {
    assertPrunableTarget(item.path, h);
    const name = item.path.slice(item.path.lastIndexOf(sep) + 1);
    orphanBytesByName.set(name, item.bytes);
  }
  const gc = blobGc(db, h.blobs, now);
  orphanBlobs = gc.deleted.length;
  for (const sha of gc.deleted) {
    freedBytes += orphanBytesByName.get(sha) ?? 0;
  }

  // 2a. Stale blob temp files (>24h)
  for (const item of blobRec.tmpFiles) {
    assertPrunableTarget(item.path, h);
    try {
      unlinkSync(item.path);
      staleTmpFiles++;
      freedBytes += item.bytes;
    } catch { /* already gone */ }
  }

  // 2b. Stale backup-staging temp debris ONLY (>24h .collect-* dirs & *.tmp-<n> files; valid backups untouched)
  const staging = collectStaging(h.staging, now);
  for (const dir of staging.staleTmpDirs) {
    assertPrunableTarget(dir.path, h);
    try {
      rmSync(dir.path, { recursive: true, force: true });
      staleTmpFiles++;
      freedBytes += dir.bytes;
    } catch { /* ignore */ }
  }
  for (const tmp of staging.staleTmpFiles) {
    assertPrunableTarget(tmp.path, h);
    try {
      unlinkSync(tmp.path);
      staleTmpFiles++;
      freedBytes += tmp.bytes;
    } catch { /* ignore */ }
  }

  // 2c. Stale kb-incoming orphan upload staging files (>24h .tmp-<12hex>-<64hex> ONLY)
  const kbIncoming = collectKbIncoming(h.kbIncoming ?? join(h.root, "kb-incoming"), now);
  for (const tmp of kbIncoming.staleTmpFiles) {
    assertPrunableTarget(tmp.path, h);
    try {
      unlinkSync(tmp.path);
      staleTmpFiles++;
      freedBytes += tmp.bytes;
    } catch { /* ignore */ }
  }

  // 3 & 4. Stale Agy lane temporary attachment copies (>24h) & expired rotated logs (>7d; excludes hub.log/relay.log)
  const runtime = collectRuntimeCache(h, now);
  for (const att of runtime.staleLaneAttachments) {
    assertPrunableTarget(att.path, h);
    try {
      unlinkSync(att.path);
      laneAttachments++;
      freedBytes += att.bytes;
    } catch { /* ignore */ }
  }
  for (const lf of runtime.staleLogFiles) {
    assertPrunableTarget(lf.path, h);
    try {
      unlinkSync(lf.path);
      staleTmpFiles++;
      freedBytes += lf.bytes;
    } catch { /* ignore */ }
  }

  // 5. Routine derived log rolling in ut.db (does not touch sovereign tables)
  try {
    cleanupHourly(db, now);
    cleanupDaily(db, now);
  } catch { /* ignore */ }

  const deleted = {
    orphan_blobs: orphanBlobs,
    stale_tmp_files: staleTmpFiles,
    expired_backups: 0,
    lane_attachments: laneAttachments,
    kb_parse_cache_rows: 0,
  };

  recordTrace(db, {
    trace_id: `storage:prune:${now}`,
    category: "guard",
    actor,
    stage: "storage_prune",
    status: "done",
    summary: `清理 Hub 侧白名单缓存，释放 ${fmtBytes(freedBytes)}`,
    detail: {
      freed_bytes: freedBytes,
      ...deleted,
    },
    ts: now,
  });

  const storage = inspectStorage(db, h, now);
  return {
    pruned_at: now,
    freed_bytes: freedBytes,
    deleted,
    storage,
  };
}
