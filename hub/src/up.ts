// `ut up` — zero-VPS local one-command launcher (Wave 3 · Track 1).
//
// Starts a loopback-only relay child process (127.0.0.1) + the hub in-process, wires a fresh per-run
// RELAY_TOKEN (written 0600 to secrets.env without touching other secrets, never logged), updates
// config/console.yaml to point at ws://127.0.0.1:<port>/v1/hub, waits for the relay registration to
// come up, and issues a one-time `untread://pair#v1…` pairing link over hub-admin.sock.
//
// Boundary rule: NEVER imports from `relay/`; spawns `relay/src/main.ts` as a child process.
import { spawn, type ChildProcess } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import {
  chmodSync, closeSync, existsSync, fsyncSync, mkdirSync, openSync, readFileSync,
  renameSync, unlinkSync, writeFileSync, writeSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseDocument } from "yaml";
import type { InviteRes } from "../../protocol/api/devices.ts";
import { useCrypto } from "../../protocol/noise/crypto.ts";
import { nodeAead, nodeDh } from "../../protocol/noise/node-crypto.ts";
import { UT_PAIR_LINK_PREFIX } from "../../protocol/pair.ts";
import { adminRequest } from "./admin-socket.ts";
import type { WorkspaceRootSpec } from "./api/index.ts";
import { ensureConfigRepo } from "./config/seed.ts";
import { home, type Home } from "./home.ts";
import { loadOrCreateHubKey } from "./link/keys.ts";
import { boot, type BootOpts, type Hub } from "./main.ts";
import { nodeSocketPath } from "./node-link.ts";

const DEFAULT_RELAY_PORT = 7840;
const RELAY_READY_TIMEOUT_MS = 15_000;
const RELAY_CONNECT_TIMEOUT_MS = 15_000;
const CHILD_STOP_TIMEOUT_MS = 3_000;

export interface UpOpts {
  /** Home directory override; defaults to UT_HOME ?? SBOT_HOME ?? ~/.untread. */
  home?: string;
  /** Loopback relay port (default 7840; 0 allocates an ephemeral port). */
  port?: number;
  /** Skip generating a pairing link on startup. */
  noPair?: boolean;
  /** Optional proxy port override (defaults to 0 when port === 0 to avoid collisions). */
  proxyPort?: number;
  /** Override path to relay/src/main.ts (for packaged desktop or tests). */
  relayEntry?: string;
  /** Override path to node/src/main.ts (for packaged desktop or tests). */
  nodeEntry?: string;
  /** Skip auto-spawning the local node child even when a kb.json config exists. */
  noLocalNode?: boolean;
  /** Optional read-only workspace roots exposed to `/api/v1/workspace/{files,file}`. */
  workspaceRoots?: readonly WorkspaceRootSpec[];
  /** Additional boot options (tests only). */
  bootOpts?: BootOpts;
}

export interface LocalUpHandle {
  home: Home;
  hub: Hub;
  hubPk: string;
  hubFingerprint: string;
  relayPort: number;
  relayUrl: string;
  relayPid: number;
  nodePid: number | null;
  pairLink: string | null;
  pairExpires: number | null;
  stop(): Promise<void>;
}

const APP_ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const SECRET_LINE_NAME = /^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=/;

export function defaultLocalHome(env: NodeJS.ProcessEnv = process.env): string {
  return resolve(env.UT_HOME ?? env.SBOT_HOME ?? join(homedir(), ".untread"));
}

function atomicWrite(file: string, text: string, mode = 0o600) {
  mkdirSync(dirname(file), { recursive: true, mode: 0o700 });
  const tmp = join(dirname(file), `.${basename(file)}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`);
  const fd = openSync(tmp, "wx", mode);
  try {
    writeSync(fd, text);
    fsyncSync(fd);
  } catch (e) {
    closeSync(fd);
    try { unlinkSync(tmp); } catch { /* already gone */ }
    throw e;
  }
  closeSync(fd);
  renameSync(tmp, file);
}

/** Update or append RELAY_TOKEN in secrets.env (0600) while preserving every other line untouched. */
function upsertRelayToken(secretsFile: string, token: string) {
  const lines = existsSync(secretsFile) ? readFileSync(secretsFile, "utf8").split(/\r?\n/) : [];
  if (lines.length && lines[lines.length - 1] === "") lines.pop();
  const kept = lines.filter((l) => SECRET_LINE_NAME.exec(l)?.[1] !== "RELAY_TOKEN");
  kept.push(`RELAY_TOKEN="${token}"`);
  atomicWrite(secretsFile, `${kept.join("\n")}\n`, 0o600);
}

/** Update relay.enabled + relay.url in config/console.yaml while preserving all other fields and comments. */
function upsertConsoleRelay(configDir: string, relayUrl: string) {
  const file = join(configDir, "console.yaml");
  const raw = existsSync(file) ? readFileSync(file, "utf8") : "";
  let doc = parseDocument(raw || "relay:\n  enabled: true\n");
  if (!doc.contents || typeof doc.contents !== "object" || !("set" in doc.contents)) {
    doc = parseDocument("relay:\n  enabled: true\n");
  }
  doc.setIn(["relay", "enabled"], true);
  doc.setIn(["relay", "url"], relayUrl);
  writeFileSync(file, doc.toString(), { mode: 0o600 });
}

function ensureHomeDirs(h: Home) {
  const dirs = [
    h.root, dirname(h.db), h.config, h.agentHome, h.blobs, h.raw,
    h.keys, h.run, h.node, h.pi, h.staging, h.logs,
  ];
  for (const d of dirs) mkdirSync(d, { recursive: true, mode: 0o700 });
  if (process.platform !== "win32") {
    chmodSync(h.root, 0o700);
    chmodSync(h.keys, 0o700);
    chmodSync(h.run, 0o700);
  }
}

function pidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try { process.kill(pid, 0); return true; } catch (e) {
    return (e as NodeJS.ErrnoException).code === "EPERM";
  }
}

function acquireLock(lockFile: string) {
  if (existsSync(lockFile)) {
    const raw = readFileSync(lockFile, "utf8").trim();
    const pid = Number(raw);
    if (pidAlive(pid)) {
      throw new Error(`该目录已有运行中的 ut up（pid ${pid}）；请先停止后再启动`);
    }
    try { unlinkSync(lockFile); } catch { /* race */ }
  }
  const fd = openSync(lockFile, "wx", 0o600);
  try { writeSync(fd, `${process.pid}\n`); } finally { closeSync(fd); }
}

function removeIfExists(file: string) {
  try { if (existsSync(file)) unlinkSync(file); } catch { /* best effort */ }
}

async function stopChild(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return;
  await new Promise<void>((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(killTimer);
      resolve();
    };
    child.once("exit", finish);
    child.once("close", finish);
    try { child.kill("SIGTERM"); } catch { finish(); return; }
    const killTimer = setTimeout(() => {
      try { child.kill("SIGKILL"); } catch { /* already gone */ }
      finish();
    }, CHILD_STOP_TIMEOUT_MS);
    killTimer.unref?.();
  });
}

async function spawnLoopbackRelay(
  relayEntry: string,
  configPath: string,
  portFile: string,
): Promise<{ child: ChildProcess; port: number }> {
  if (!existsSync(relayEntry)) {
    throw new Error(`找不到本地中继入口：${relayEntry}`);
  }
  removeIfExists(portFile);
  // Minimal sanitized env: never leak hub secrets to the relay process
  const env: NodeJS.ProcessEnv = {
    PATH: process.env.PATH ?? "/usr/bin:/bin",
    NODE_ENV: process.env.NODE_ENV ?? "production",
    UT_RELAY_CONFIG: configPath,
    UT_RELAY_PORT_FILE: portFile,
  };
  const child = spawn(process.execPath, [relayEntry], { env, stdio: ["ignore", "pipe", "pipe"] });
  let outBuf = "";
  let errBuf = "";

  const port = await new Promise<number>((resolvePort, rejectPort) => {
    let settled = false;
    const done = (ok: boolean, val: number | Error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (ok) resolvePort(val as number);
      else rejectPort(val as Error);
    };

    const timer = setTimeout(() => {
      done(false, new Error("本地中继启动超时（未收到 ready 事件）"));
    }, RELAY_READY_TIMEOUT_MS);
    timer.unref?.();

    child.stdout?.on("data", (chunk: Buffer) => {
      outBuf += chunk.toString("utf8");
      let nl: number;
      while ((nl = outBuf.indexOf("\n")) >= 0) {
        const line = outBuf.slice(0, nl).trim();
        outBuf = outBuf.slice(nl + 1);
        if (!line) continue;
        try {
          const ev = JSON.parse(line) as { ev?: string; port?: unknown };
          if (ev.ev === "ready" && typeof ev.port === "number" && Number.isInteger(ev.port) && ev.port > 0) {
            done(true, ev.port);
            return;
          }
        } catch { /* ignore non-json stdout */ }
      }
    });

    child.stderr?.on("data", (chunk: Buffer) => {
      if (errBuf.length < 4096) errBuf += chunk.toString("utf8");
    });

    child.once("error", (e) => done(false, new Error(`启动本地中继失败：${e.message}`)));
    child.once("exit", (code, sig) => {
      if (settled) return;
      // Fallback: check port file only if exit wasn't expected — exiting before ready is always an error
      const detail = errBuf.trim().slice(0, 240);
      done(false, new Error(`本地中继提前退出（${code ?? sig ?? "unknown"}）${detail ? `：${detail}` : ""}`));
    });
  }).catch(async (err) => {
    await stopChild(child);
    removeIfExists(portFile);
    throw err;
  });

  return { child, port };
}

async function waitForRelayConnected(runDir: string, timeoutMs = RELAY_CONNECT_TIMEOUT_MS): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const r = await adminRequest(runDir, "GET", "/api/v1/status");
      const body = r.body as { relay?: { connected?: boolean } } | undefined;
      if (r.status === 200 && body?.relay?.connected === true) return;
    } catch { /* retry until ready */ }
    await new Promise((r) => setTimeout(r, 60));
  }
  throw new Error("主节点在限定时间内未连上本地中继");
}

function resolveLocalKbConfig(homeRoot: string, env: NodeJS.ProcessEnv = process.env): string | null {
  if (env.UT_KB_DISABLE === "1" || env.SBOT_KB_DISABLE === "1") return null;
  if ("UNTREAD_KB_CONFIG" in env) {
    const raw = (env.UNTREAD_KB_CONFIG ?? "").trim();
    if (!raw || raw === "off" || raw === "none") return null;
    const abs = resolve(raw);
    return existsSync(abs) ? abs : null;
  }
  const candidates = [
    join(homeRoot, "kb.json"),
    join(homedir(), ".config", "ut", "kb.json"),
    join(homedir(), ".config", "sbot", "kb.json"),
  ];
  for (const c of candidates) {
    if (existsSync(c)) return resolve(c);
  }
  return null;
}

/**
 * Spawn the local node daemon over hub.sock so built-in KB tools are live out of the box in `ut up`.
 * Boundary rule: never imports from `node/`; passes a minimal sanitized env without hub secrets.
 */
function spawnLocalNode(nodeEntry: string, h: Home, kbConfigPath: string): ChildProcess | undefined {
  if (!existsSync(nodeEntry)) return undefined;
  const env: NodeJS.ProcessEnv = {
    PATH: process.env.PATH ?? "/usr/bin:/bin",
    HOME: process.env.HOME ?? homedir(),
    NODE_ENV: process.env.NODE_ENV ?? "production",
    UT_HOME: h.root,
    UT_NODE_SOCK: nodeSocketPath(h.node),
    UT_NODE_STATE: join(h.node, "state"),
    UNTREAD_KB_CONFIG: kbConfigPath,
    ...(process.env.UT_LOG ? { UT_LOG: process.env.UT_LOG } : {}),
  };
  const child = spawn(process.execPath, [nodeEntry], { env, stdio: ["ignore", "ignore", "ignore"] });
  child.on("error", () => { /* non-fatal: hub falls back to agent-home memory_search */ });
  return child;
}

/**
 * Start a complete zero-VPS local UnTread stack (loopback relay child + in-process hub).
 * Call `handle.stop()` to shut down the hub and relay child cleanly and remove lock/port files.
 */
export async function startLocalUp(opts: UpOpts = {}): Promise<LocalUpHandle> {
  const requestedPort = opts.port ?? DEFAULT_RELAY_PORT;
  if (!Number.isInteger(requestedPort) || requestedPort < 0 || requestedPort > 65535) {
    throw new Error(`非法端口：${requestedPort}`);
  }

  const root = opts.home ? resolve(opts.home) : defaultLocalHome();
  const h = home(root);
  ensureHomeDirs(h);

  const lockFile = join(h.run, "up.lock");
  const portFile = join(h.run, "local-relay.port");
  const relayConfigPath = join(h.root, "local-relay.yaml");
  const relayEntry = opts.relayEntry ?? process.env.UT_RELAY_ENTRY ?? join(APP_ROOT, "relay", "src", "main.ts");
  const nodeEntry = opts.nodeEntry ?? process.env.UT_NODE_ENTRY ?? join(APP_ROOT, "node", "src", "main.ts");

  acquireLock(lockFile);

  let relayChild: ChildProcess | undefined;
  let nodeChild: ChildProcess | undefined;
  let hub: Hub | undefined;

  try {
    // Initialize Node Noise crypto before generating/loading hub.key
    useCrypto({ aead: nodeAead, dh: nodeDh });
    const hubKey = loadOrCreateHubKey(h.keys);

    // Per-run random RELAY_TOKEN -> secrets.env (0600, preserves all other secrets, never logged)
    const relayToken = randomBytes(32).toString("base64url");
    const tokenHash = createHash("sha256").update(relayToken, "utf8").digest("hex");
    upsertRelayToken(h.secrets, relayToken);

    // Loopback-only relay config
    const relayYaml = [
      "listen:",
      "  host: 127.0.0.1",
      `  port: ${requestedPort}`,
      "trust_proxy: false",
      "hubs:",
      `  - hub_pk: "${hubKey.publicB64u}"`,
      `    token_hash: "${tokenHash}"`,
      "",
    ].join("\n");
    atomicWrite(relayConfigPath, relayYaml, 0o600);

    // Spawn relay child and wait for actual bound port (supports port: 0)
    const spawned = await spawnLoopbackRelay(relayEntry, relayConfigPath, portFile);
    relayChild = spawned.child;
    const relayPort = spawned.port;
    const relayUrl = `ws://127.0.0.1:${relayPort}/v1/hub`;

    // Ensure config repo exists and wire console.yaml -> loopback relay (preserving existing fields)
    await ensureConfigRepo(h.config);
    upsertConsoleRelay(h.config, relayUrl);

    // Boot hub pointing at this home
    const cwdPath = resolve(process.cwd());
    const userHomePath = resolve(homedir());
    const defaultCwdRoots: WorkspaceRootSpec[] | undefined =
      opts.workspaceRoots || opts.bootOpts?.workspaceRoots
        ? undefined
        : cwdPath !== "/" && cwdPath !== userHomePath && cwdPath !== h.root && existsSync(cwdPath)
          ? [{ id: "workspace", label: basename(cwdPath) || "Workspace", path: cwdPath }]
          : undefined;
    const bootOpts: BootOpts = {
      ...opts.bootOpts,
      ...(opts.workspaceRoots ? { workspaceRoots: opts.workspaceRoots } : defaultCwdRoots ? { workspaceRoots: defaultCwdRoots } : {}),
      ...(opts.proxyPort !== undefined ? { proxyPort: opts.proxyPort } : requestedPort === 0 ? { proxyPort: 0 } : {}),
    };
    hub = await boot(h, bootOpts);

    // Wait until the hub registers on the loopback relay
    await waitForRelayConnected(h.run);

    // Auto-start local node over hub.sock when a kb.json config exists so built-in KB tools connect automatically
    if (!opts.noLocalNode) {
      const kbConfigPath = resolveLocalKbConfig(h.root);
      if (kbConfigPath) {
        nodeChild = spawnLocalNode(nodeEntry, h, kbConfigPath);
      }
    }

    // Generate a one-time pairing link over hub-admin.sock unless --no-pair
    let pairLink: string | null = null;
    let pairExpires: number | null = null;
    if (!opts.noPair) {
      const invRes = await adminRequest(h.run, "POST", "/api/v1/devices/invites", { role: "client" });
      if (invRes.status !== 200) {
        throw new Error(`生成配对链接失败（HTTP ${invRes.status}）`);
      }
      const inv = invRes.body as InviteRes;
      pairLink = `${UT_PAIR_LINK_PREFIX}${inv.code}`;
      pairExpires = inv.expires;
    }

    let stopPromise: Promise<void> | undefined;
    const stop = () => {
      if (stopPromise) return stopPromise;
      stopPromise = (async () => {
        if (nodeChild) await stopChild(nodeChild);
        try { await hub?.close(); } catch { /* best effort */ }
        if (relayChild) await stopChild(relayChild);
        removeIfExists(portFile);
        removeIfExists(lockFile);
      })();
      return stopPromise;
    };

    return {
      home: h,
      hub,
      hubPk: hubKey.publicB64u,
      hubFingerprint: hubKey.fingerprint,
      relayPort,
      relayUrl,
      relayPid: relayChild.pid ?? -1,
      nodePid: nodeChild?.pid ?? null,
      pairLink,
      pairExpires,
      stop,
    };
  } catch (err) {
    if (nodeChild) await stopChild(nodeChild);
    try { await hub?.close(); } catch { /* best effort */ }
    if (relayChild) await stopChild(relayChild);
    removeIfExists(portFile);
    removeIfExists(lockFile);
    throw err;
  }
}
