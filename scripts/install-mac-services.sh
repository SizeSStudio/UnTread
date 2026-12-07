#!/usr/bin/env bash
# Manage UnTread macOS LaunchAgents (com.untread.relay, com.untread.hub, com.untread.node)
# Decouples the 7x24 local backend from the Electron desktop client lifecycle.
#
# Usage:
#   bash scripts/install-mac-services.sh <install|status|restart|stop|uninstall|pair> [options]
#
# Options:
#   --home <dir>         UT_HOME data dir (default: "$HOME/Library/Application Support/UnTread/local-hub")
#   --repo <dir>         UnTread repo root (default: derived from script location)
#   --port <num>         Loopback relay port (default: saved port or 17840)
#   --proxy-port <num>   Hub local LLM proxy port (default: 17811)
#   --node <path>        Path to Node >= 24 binary (default: detected from PATH)
#   --agents-dir <dir>   LaunchAgents directory (default: "$HOME/Library/LaunchAgents")
#   --no-load            Generate config and plist files only; skip launchctl calls (for tests/dry-run)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEFAULT_REPO="$(cd "$SCRIPT_DIR/.." && pwd)"
DEFAULT_HOME="$HOME/Library/Application Support/UnTread/local-hub"
DEFAULT_AGENTS_DIR="$HOME/Library/LaunchAgents"

CMD=""
UT_HOME_DIR="$DEFAULT_HOME"
REPO_DIR="$DEFAULT_REPO"
RELAY_PORT=""
PROXY_PORT="17811"
NODE_BIN=""
AGENTS_DIR="$DEFAULT_AGENTS_DIR"
NO_LOAD="0"

usage() {
  cat <<'EOF'
Usage: scripts/install-mac-services.sh <command> [options]

Commands:
  install     Prepare UT_HOME configs, render LaunchAgents, and load relay -> hub -> node
  status      Show launchctl status, Relay /healthz, Hub admin status, and KB node status
  restart     Restart relay -> hub -> node LaunchAgents cleanly
  stop        Unload relay, hub, and node LaunchAgents (keeps plist files and data)
  uninstall   Unload and remove LaunchAgent plist files (never deletes UT_HOME data)
  pair        Mint a single-use untread://pair# link via hub-admin.sock

Options:
  --home <dir>         Data directory (default: ~/Library/Application Support/UnTread/local-hub)
  --repo <dir>         Repository root (default: auto-detected)
  --port <port>        Loopback relay port (default: saved port or 17840)
  --proxy-port <port>  Hub LLM proxy port (default: 17811)
  --node <path>        Node >= 24 executable path
  --agents-dir <dir>   Target LaunchAgents directory (default: ~/Library/LaunchAgents)
  --no-load            Write configs and plists only; do not call launchctl
  -h, --help           Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    install|status|restart|stop|uninstall|pair)
      if [[ -n "$CMD" ]]; then
        echo "Error: duplicate command '$1' (already '$CMD')" >&2
        exit 2
      fi
      CMD="$1"
      shift
      ;;
    --home)
      UT_HOME_DIR="${2:?missing value for --home}"
      shift 2
      ;;
    --repo)
      REPO_DIR="${2:?missing value for --repo}"
      shift 2
      ;;
    --port)
      RELAY_PORT="${2:?missing value for --port}"
      shift 2
      ;;
    --proxy-port)
      PROXY_PORT="${2:?missing value for --proxy-port}"
      shift 2
      ;;
    --node)
      NODE_BIN="${2:?missing value for --node}"
      shift 2
      ;;
    --agents-dir)
      AGENTS_DIR="${2:?missing value for --agents-dir}"
      shift 2
      ;;
    --no-load)
      NO_LOAD="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown argument '$1'" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "$CMD" ]]; then
  usage >&2
  exit 2
fi

resolve_node() {
  if [[ -n "$NODE_BIN" ]]; then
    if [[ ! -x "$NODE_BIN" ]]; then
      echo "Error: --node binary not executable: $NODE_BIN" >&2
      exit 1
    fi
  else
    for candidate in "$(command -v node 2>/dev/null || true)" /opt/homebrew/bin/node /usr/local/bin/node /opt/node/bin/node; do
      if [[ -n "$candidate" && -x "$candidate" ]]; then
        NODE_BIN="$candidate"
        break
      fi
    done
  fi
  if [[ -z "$NODE_BIN" ]]; then
    echo "Error: Node >= 24 not found. Install Node 24+ or pass --node <path>." >&2
    exit 1
  fi
  local major
  major="$("$NODE_BIN" -p 'Number(process.versions.node.split(".")[0])' 2>/dev/null || echo 0)"
  if [[ "$major" -lt 24 ]]; then
    echo "Error: Node >= 24 required (found $("$NODE_BIN" -v 2>/dev/null || echo unknown) at $NODE_BIN)." >&2
    exit 1
  fi
}

UID_NUM="$(id -u)"
DOMAIN="gui/$UID_NUM"
LABELS=("com.untread.relay" "com.untread.hub" "com.untread.node")

require_macos_launchctl() {
  if [[ "$NO_LOAD" == "1" ]]; then
    return 0
  fi
  if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "Error: launchd commands require macOS (pass --no-load for config/plist dry-run)." >&2
    exit 1
  fi
  if ! command -v launchctl >/dev/null 2>&1; then
    echo "Error: launchctl not found." >&2
    exit 1
  fi
}

build_service_path() {
  local node_dir
  node_dir="$(dirname "$NODE_BIN")"
  local parts=(
    "$node_dir"
    "/opt/ut/bin"
    "/opt/sbot/bin"
    "/opt/homebrew/bin"
    "/usr/local/bin"
    "$HOME/.local/bin"
    "$HOME/.npm-global/bin"
    "/usr/bin"
    "/bin"
    "/usr/sbin"
    "/sbin"
  )
  local seen=":"
  local out=""
  for p in "${parts[@]}"; do
    [[ -z "$p" ]] && continue
    if [[ "$seen" != *":$p:"* ]]; then
      seen="${seen}${p}:"
      out="${out:+${out}:}${p}"
    fi
  done
  printf '%s' "$out"
}

bootstrap_and_render() {
  local svc_path
  svc_path="$(build_service_path)"
  UT_SVC_HOME="$UT_HOME_DIR" \
  UT_SVC_REPO="$REPO_DIR" \
  UT_SVC_PORT="$RELAY_PORT" \
  UT_SVC_PROXY_PORT="$PROXY_PORT" \
  UT_SVC_NODE="$NODE_BIN" \
  UT_SVC_AGENTS_DIR="$AGENTS_DIR" \
  UT_SVC_PATH="$svc_path" \
  "$NODE_BIN" --input-type=module <<'NODE'
import { createHash, randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

const dataDir = path.resolve(process.env.UT_SVC_HOME);
const repoDir = path.resolve(process.env.UT_SVC_REPO);
const nodeBin = process.env.UT_SVC_NODE;
const agentsDir = path.resolve(process.env.UT_SVC_AGENTS_DIR);
const svcPath = process.env.UT_SVC_PATH;
const proxyPort = Number(process.env.UT_SVC_PROXY_PORT || "17811");
const userHome = os.homedir();

if (!existsSync(path.join(repoDir, "hub", "src", "main.ts")) || !existsSync(path.join(repoDir, "relay", "src", "main.ts"))) {
  throw new Error(`Invalid --repo directory (missing hub/src/main.ts or relay/src/main.ts): ${repoDir}`);
}

const { nodeDh } = await import(pathToFileURL(path.join(repoDir, "protocol", "noise", "node-crypto.ts")).href);
const { b64u, fromB64u } = await import(pathToFileURL(path.join(repoDir, "protocol", "pair.ts")).href);

function atomicWrite(file, content, mode = 0o600) {
  mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
  const tmp = `${file}.${process.pid}.${Date.now()}.tmp`;
  writeFileSync(tmp, content, { mode });
  chmodSync(tmp, mode);
  renameSync(tmp, file);
}

function xmlEscape(s) {
  return String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

mkdirSync(dataDir, { recursive: true, mode: 0o700 });
chmodSync(dataDir, 0o700);
for (const sub of ["config", "agent-home", "db", "keys", "run", "node", "node/state", "node/config", "pi", "blobs", "raw", "logs", "lark", "kb", "backup-staging"]) {
  mkdirSync(path.join(dataDir, sub), { recursive: true, mode: 0o700 });
}

// 1) Hub x25519 key (0600)
const keyFile = path.join(dataDir, "keys", "hub.key");
if (!existsSync(keyFile)) {
  const kp = nodeDh.generateKeyPair();
  writeFileSync(keyFile, `x25519:${b64u(kp.secretKey)}\n`, { mode: 0o600, flag: "wx" });
}
if ((statSync(keyFile).mode & 0o077) !== 0) chmodSync(keyFile, 0o600);
const keyMatch = /^x25519:([A-Za-z0-9_-]{43})\s*$/.exec(readFileSync(keyFile, "utf8"));
if (!keyMatch) throw new Error(`Invalid keys/hub.key format in ${keyFile}`);
const hubPk = b64u(nodeDh.publicKey(fromB64u(keyMatch[1])));

// 2) Resolve relay port (explicit -> local-hub.json -> local-relay.yaml -> 17840)
let port = Number(process.env.UT_SVC_PORT || "");
if (!Number.isInteger(port) || port < 1024 || port > 65535) {
  try {
    const saved = JSON.parse(readFileSync(path.join(dataDir, "local-hub.json"), "utf8"));
    if (Number.isInteger(saved?.port) && saved.port >= 1024 && saved.port <= 65535) port = saved.port;
  } catch { /* fallback */ }
}
const relayYamlPath = path.join(dataDir, "local-relay.yaml");
if ((!Number.isInteger(port) || port < 1024 || port > 65535) && existsSync(relayYamlPath)) {
  const m = /port:\s*(\d+)/.exec(readFileSync(relayYamlPath, "utf8"));
  if (m) {
    const p = Number(m[1]);
    if (Number.isInteger(p) && p >= 1024 && p <= 65535) port = p;
  }
}
if (!Number.isInteger(port) || port < 1024 || port > 65535) port = 17840;

// 3) Preserve existing RELAY_TOKEN when present; otherwise mint a fresh one (0600, never logged)
const secretsPath = path.join(dataDir, "secrets.env");
let existingToken = null;
let secretLines = [];
if (existsSync(secretsPath)) {
  const raw = readFileSync(secretsPath, "utf8");
  secretLines = raw.split(/\r?\n/);
  while (secretLines.length && secretLines[secretLines.length - 1] === "") secretLines.pop();
  for (const line of secretLines) {
    const m = /^\s*(?:export\s+)?RELAY_TOKEN\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s#]+))/.exec(line);
    if (m) existingToken = m[1] ?? m[2] ?? m[3] ?? null;
  }
}
const token = existingToken && existingToken.length >= 16 ? existingToken : randomBytes(32).toString("base64url");
const tokenHash = createHash("sha256").update(token).digest("hex");
if (!existingToken || existingToken !== token) {
  const kept = secretLines.filter((l) => !/^\s*(?:export\s+)?RELAY_TOKEN\s*=/.test(l));
  kept.push(`RELAY_TOKEN="${token}"`);
  atomicWrite(secretsPath, `${kept.join("\n")}\n`, 0o600);
}

// 4) Write local-relay.yaml + config/console.yaml + config/channels.yaml + local-hub.json
atomicWrite(
  relayYamlPath,
  `listen: { host: 127.0.0.1, port: ${port} }\nhubs:\n  - { hub_pk: "${hubPk}", token_hash: "${tokenHash}" }\n`,
  0o600,
);

const channelsPath = path.join(dataDir, "config", "channels.yaml");
if (!existsSync(channelsPath)) {
  atomicWrite(channelsPath, "feishu:\n  mode: shadow\n", 0o600);
}

const consolePath = path.join(dataDir, "config", "console.yaml");
const relayUrl = `ws://127.0.0.1:${port}/v1/hub`;
const relayBlock = `relay:\n  enabled: true\n  url: ${relayUrl}`;
const existingConsole = existsSync(consolePath) ? readFileSync(consolePath, "utf8") : "";
let updatedConsole;
if (!existingConsole.trim()) {
  updatedConsole = `${relayBlock}\nmcp_open: false\nfcm:\n  enabled: false\n`;
} else {
  const lines = existingConsole.split(/\r?\n/);
  const out = [];
  let i = 0;
  let replaced = false;
  while (i < lines.length) {
    const line = lines[i];
    if (/^relay\s*:/.test(line)) {
      out.push(relayBlock);
      replaced = true;
      i++;
      while (i < lines.length && (/^\s+/.test(lines[i]) || lines[i].trim() === "")) {
        if (lines[i].trim() === "" && i + 1 < lines.length && !/^\s+/.test(lines[i + 1])) break;
        i++;
      }
      continue;
    }
    out.push(line);
    i++;
  }
  if (!replaced) {
    while (out.length && out[out.length - 1] === "") out.pop();
    out.push(relayBlock);
  }
  updatedConsole = `${out.join("\n").replace(/\n*$/, "")}\n`;
}
atomicWrite(consolePath, updatedConsole, 0o600);

atomicWrite(
  path.join(dataDir, "local-hub.json"),
  `${JSON.stringify({ port, managedBy: "launchd" }, null, 2)}\n`,
  0o600,
);

// 5) Resolve lark home (same rule as clients/desktop/local-hub.ts)
const isolatedLark = path.join(dataDir, "lark");
let larkHome = isolatedLark;
let larkReusedHost = "0";
if (!existsSync(path.join(isolatedLark, ".lark-cli", "config.json")) && existsSync(path.join(userHome, ".lark-cli", "config.json"))) {
  larkHome = userHome;
  larkReusedHost = "1";
}

// 6) Resolve/create kb.json
const utKb = path.join(userHome, ".config", "ut", "kb.json");
const sbotKb = path.join(userHome, ".config", "sbot", "kb.json");
const kbConfig = existsSync(utKb) ? utKb : existsSync(sbotKb) ? sbotKb : path.join(dataDir, "kb.json");
if (!existsSync(kbConfig)) {
  const kbDir = path.join(dataDir, "kb");
  mkdirSync(kbDir, { recursive: true, mode: 0o700 });
  const minimal = {
    dbPath: path.join(kbDir, "kb.sqlite"),
    snapshotHtmlPath: path.join(kbDir, "inspector.html"),
    mcpLogPath: path.join(kbDir, "mcp-usage.jsonl"),
    watchDirs: [],
    sessionLookbackDays: 30,
    maxFileBytes: 35_000_000,
    seedEntities: [{ id: "ent:domain:work", kind: "domain", domain: "work:main", name: "Workspace", summary: "Local UnTread workspace knowledge base" }],
    routingRules: {
      defaultWorkDomain: "work:main",
      domainLabels: { "work:main": "Work", "work:untread": "UnTread", "study:ai": "AI Research", "study:personal": "Personal", "ref:external": "Reference", "archive:legacy": "Archive" },
    },
    excludePatterns: [
      "/(?:\\.git|node_modules|\\.venv|venv|site-packages|__pycache__|\\.next|\\.nuxt|\\.expo|dist|build|target|Pods|DerivedData|vendor|\\.obsidian|\\.cache|\\.Trash|\\.system_generated|wiki-view)/",
      "inspector(?:-snapshot)?\\.html$",
      "/(?:me|cases|self|secrets|\\.ssh|\\.aws)/",
      "(?:\\.env|secrets\\.env|id_rsa|\\.pem$|\\.key$|\\.resolved$|package-lock\\.json|pnpm-lock\\.yaml)",
      "(?:bank\\s*statement|balance_transaction|账单|帳單|地址证明|身份证|护照|简历|resume|birth|bazi)",
      "(?:^|/)LICENSE(?:\\.md|\\.txt)?$",
    ],
    repoRoots: [],
    wikiMounts: [],
    folderMounts: [],
    agentLogSources: [],
    onlineSources: [],
  };
  atomicWrite(kbConfig, `${JSON.stringify(minimal, null, 2)}\n`, 0o600);
}

const utDb = path.join(dataDir, "db", "ut.db");
const sbotDb = path.join(dataDir, "db", "sbot.db");
const dbPath = existsSync(utDb) ? utDb : existsSync(sbotDb) ? sbotDb : utDb;

// 7) Render LaunchAgent plists from deploy/macos/*.plist.in
mkdirSync(agentsDir, { recursive: true, mode: 0o755 });
const vars = {
  "@NODE@": xmlEscape(nodeBin),
  "@REPO@": xmlEscape(repoDir),
  "@UT_HOME@": xmlEscape(dataDir),
  "@USER_HOME@": xmlEscape(userHome),
  "@PROXY_PORT@": xmlEscape(String(proxyPort)),
  "@LARK_HOME@": xmlEscape(larkHome),
  "@LARK_REUSED_HOST@": xmlEscape(larkReusedHost),
  "@KB_CONFIG@": xmlEscape(kbConfig),
  "@DB_PATH@": xmlEscape(dbPath),
  "@PATH@": xmlEscape(svcPath),
};

const templateDir = path.join(repoDir, "deploy", "macos");
for (const label of ["com.untread.relay", "com.untread.hub", "com.untread.node"]) {
  let content = readFileSync(path.join(templateDir, `${label}.plist.in`), "utf8");
  for (const [k, v] of Object.entries(vars)) {
    content = content.split(k).join(v);
  }
  atomicWrite(path.join(agentsDir, `${label}.plist`), content, 0o644);
}

console.log(JSON.stringify({ port, proxyPort, hubPk, dataDir, kbConfig, dbPath, larkHome, larkReusedHost: larkReusedHost === "1", agentsDir }));
NODE
}

wait_healthz() {
  local port="$1"
  local timeout="${2:-12}"
  "$NODE_BIN" -e '
    const http = require("node:http");
    const port = Number(process.argv[1]);
    const deadline = Date.now() + Number(process.argv[2]) * 1000;
    const probe = () => new Promise((res) => {
      const req = http.get({ host: "127.0.0.1", port, path: "/healthz", timeout: 800 }, (r) => { r.resume(); res(r.statusCode === 200); });
      req.once("timeout", () => { req.destroy(); res(false); });
      req.once("error", () => res(false));
    });
    (async () => {
      while (Date.now() < deadline) {
        if (await probe()) process.exit(0);
        await new Promise((r) => setTimeout(r, 150));
      }
      process.exit(1);
    })();
  ' "$port" "$timeout"
}

wait_hub_connected() {
  local run_dir="$UT_HOME_DIR/run"
  local timeout="${1:-25}"
  "$NODE_BIN" --input-type=module -e '
    import net from "node:net";
    import path from "node:path";
    import { pathToFileURL } from "node:url";
    const repo = process.argv[1];
    const runDir = process.argv[2];
    const deadline = Date.now() + Number(process.argv[3]) * 1000;
    const { encodeFrame, parseFrame } = await import(pathToFileURL(path.join(repo, "protocol", "frames.ts")).href);
    const { encodeLen, FrameReader } = await import(pathToFileURL(path.join(repo, "protocol", "lenframe.ts")).href);
    const ask = () => new Promise((resolve) => {
      const sock = net.createConnection(path.join(runDir, "hub-admin.sock"));
      const reader = new FrameReader();
      let done = false;
      const finish = (v) => { if (!done) { done = true; clearTimeout(t); sock.destroy(); resolve(v); } };
      const t = setTimeout(() => finish(null), 1200);
      sock.once("error", () => finish(null));
      sock.on("connect", () => sock.write(encodeLen(encodeFrame({ t: "req", id: 1, method: "GET", path: "/api/v1/status" }))));
      sock.on("data", (c) => {
        try {
          for (const txt of reader.push(c)) {
            const f = parseFrame(txt);
            if (f?.t === "res" && f.id === 1) return finish(f);
          }
        } catch { finish(null); }
      });
    });
    while (Date.now() < deadline) {
      const r = await ask();
      if (r?.status === 200 && r.body?.relay?.connected === true) process.exit(0);
      await new Promise((r) => setTimeout(r, 200));
    }
    process.exit(1);
  ' "$REPO_DIR" "$run_dir" "$timeout"
}

bootout_all() {
  for label in com.untread.node com.untread.hub com.untread.relay; do
    launchctl bootout "$DOMAIN/$label" >/dev/null 2>&1 || true
  done
}

case "$CMD" in
  install)
    resolve_node
    require_macos_launchctl
    META_JSON="$(bootstrap_and_render)"
    RESOLVED_PORT="$("$NODE_BIN" -e 'console.log(JSON.parse(process.argv[1]).port)' "$META_JSON")"
    KB_CFG="$("$NODE_BIN" -e 'console.log(JSON.parse(process.argv[1]).kbConfig)' "$META_JSON")"
    DB_PATH="$("$NODE_BIN" -e 'console.log(JSON.parse(process.argv[1]).dbPath)' "$META_JSON")"

    if [[ "$NO_LOAD" == "1" ]]; then
      echo "Rendered LaunchAgents (no-load mode): $AGENTS_DIR"
      echo "$META_JSON"
      exit 0
    fi

    # Initialize KB sqlite quickly on first install if missing
    if [[ -f "$REPO_DIR/kb/src/cli.ts" && ! -f "$UT_HOME_DIR/kb/kb.sqlite" ]]; then
      UNTREAD_KB_CONFIG="$KB_CFG" UNTREAD_DB_PATH="$DB_PATH" \
        "$NODE_BIN" "$REPO_DIR/kb/src/cli.ts" --config "$KB_CFG" ingest --skip-online >/dev/null 2>&1 || true
    fi

    bootout_all
    launchctl bootstrap "$DOMAIN" "$AGENTS_DIR/com.untread.relay.plist"
    if ! wait_healthz "$RESOLVED_PORT" 12; then
      echo "Error: com.untread.relay did not become healthy on 127.0.0.1:$RESOLVED_PORT. Check $UT_HOME_DIR/logs/relay.log" >&2
      exit 1
    fi

    launchctl bootstrap "$DOMAIN" "$AGENTS_DIR/com.untread.hub.plist"
    if ! wait_hub_connected 25; then
      echo "Error: com.untread.hub did not connect to local relay within 25s. Check $UT_HOME_DIR/logs/hub.log" >&2
      exit 1
    fi

    launchctl bootstrap "$DOMAIN" "$AGENTS_DIR/com.untread.node.plist"
    echo "UnTread macOS LaunchAgents installed and running:"
    echo "  - com.untread.relay (127.0.0.1:$RESOLVED_PORT)"
    echo "  - com.untread.hub   (UT_HOME=$UT_HOME_DIR)"
    echo "  - com.untread.node  (local KB & coding node)"
    echo "  - logs: $UT_HOME_DIR/logs/{relay,hub,node}.log"
    echo "Desktop app will now auto-attach to this launchd backend; quitting UnTread.app will not stop it."
    ;;

  restart)
    resolve_node
    require_macos_launchctl
    PORT_CUR="$("$NODE_BIN" -e '
      const fs = require("node:fs");
      try { console.log(JSON.parse(fs.readFileSync(process.argv[1], "utf8")).port || 17840); }
      catch { console.log(17840); }
    ' "$UT_HOME_DIR/local-hub.json")"
    if [[ "$NO_LOAD" == "1" ]]; then
      echo "Dry-run restart (no-load)"
      exit 0
    fi
    launchctl kickstart -k "$DOMAIN/com.untread.relay"
    wait_healthz "$PORT_CUR" 12
    launchctl kickstart -k "$DOMAIN/com.untread.hub"
    wait_hub_connected 25
    launchctl kickstart -k "$DOMAIN/com.untread.node" || true
    echo "UnTread LaunchAgents restarted (relay port $PORT_CUR)."
    ;;

  stop)
    require_macos_launchctl
    if [[ "$NO_LOAD" != "1" ]]; then
      bootout_all
    fi
    echo "UnTread LaunchAgents stopped."
    ;;

  uninstall)
    resolve_node
    require_macos_launchctl
    if [[ "$NO_LOAD" != "1" ]]; then
      bootout_all
    fi
    for label in "${LABELS[@]}"; do
      rm -f "$AGENTS_DIR/$label.plist"
    done
    # Remove managedBy marker from local-hub.json without losing saved port or user data
    if [[ -f "$UT_HOME_DIR/local-hub.json" ]]; then
      "$NODE_BIN" -e '
        const fs = require("node:fs");
        const f = process.argv[1];
        try {
          const j = JSON.parse(fs.readFileSync(f, "utf8"));
          delete j.managedBy;
          fs.writeFileSync(f, JSON.stringify(j, null, 2) + "\n", { mode: 0o600 });
        } catch {}
      ' "$UT_HOME_DIR/local-hub.json"
    fi
    echo "UnTread LaunchAgents uninstalled (data preserved at $UT_HOME_DIR)."
    ;;

  status)
    resolve_node
    echo "=== UnTread macOS LaunchAgents ==="
    for label in "${LABELS[@]}"; do
      if [[ "$NO_LOAD" == "0" && "$(uname -s)" == "Darwin" ]]; then
        if launchctl print "$DOMAIN/$label" >/dev/null 2>&1; then
          pid="$(launchctl print "$DOMAIN/$label" 2>/dev/null | awk '/pid = / { print $3; exit }')"
          echo "  $label: loaded (pid=${pid:-starting})"
        else
          echo "  $label: not loaded"
        fi
      else
        if [[ -f "$AGENTS_DIR/$label.plist" ]]; then
          echo "  $label: plist present ($AGENTS_DIR/$label.plist)"
        else
          echo "  $label: not installed"
        fi
      fi
    done

    "$NODE_BIN" --input-type=module -e '
      import { existsSync, readFileSync } from "node:fs";
      import http from "node:http";
      import net from "node:net";
      import path from "node:path";
      import { pathToFileURL } from "node:url";

      const repo = process.argv[1];
      const homeDir = process.argv[2];
      const { encodeFrame, parseFrame } = await import(pathToFileURL(path.join(repo, "protocol", "frames.ts")).href);
      const { encodeLen, FrameReader } = await import(pathToFileURL(path.join(repo, "protocol", "lenframe.ts")).href);

      let port = 17840;
      let managedBy = "unknown";
      try {
        const meta = JSON.parse(readFileSync(path.join(homeDir, "local-hub.json"), "utf8"));
        if (meta.port) port = meta.port;
        if (meta.managedBy) managedBy = meta.managedBy;
      } catch {}

      const relayOk = await new Promise((res) => {
        const req = http.get({ host: "127.0.0.1", port, path: "/healthz", timeout: 1000 }, (r) => { r.resume(); res(r.statusCode === 200); });
        req.once("timeout", () => { req.destroy(); res(false); });
        req.once("error", () => res(false));
      });
      console.log(`  Relay 127.0.0.1:${port}/healthz: ${relayOk ? "OK" : "DOWN"} (managedBy=${managedBy})`);

      const ask = (p) => new Promise((resolve) => {
        const sock = net.createConnection(path.join(homeDir, "run", "hub-admin.sock"));
        const reader = new FrameReader();
        let done = false;
        const finish = (v) => { if (!done) { done = true; clearTimeout(t); sock.destroy(); resolve(v); } };
        const t = setTimeout(() => finish(null), 1500);
        sock.once("error", () => finish(null));
        sock.on("connect", () => sock.write(encodeLen(encodeFrame({ t: "req", id: 1, method: "GET", path: p }))));
        sock.on("data", (c) => {
          try {
            for (const txt of reader.push(c)) {
              const f = parseFrame(txt);
              if (f?.t === "res" && f.id === 1) return finish(f);
            }
          } catch { finish(null); }
        });
      });

      const st = await ask("/api/v1/status");
      if (st?.status === 200) {
        const b = st.body ?? {};
        console.log(`  Hub admin.sock: OK (relay_connected=${Boolean(b.relay?.connected)}, version=${b.version ?? "?"})`);
      } else {
        console.log(`  Hub admin.sock: DOWN (${existsSync(path.join(homeDir, "run", "hub-admin.sock")) ? "socket unresponsive" : "socket missing"})`);
      }

      const kb = await ask("/api/v1/memory/kb-status");
      if (kb?.status === 200) {
        const b = kb.body ?? {};
        console.log(`  Local KB node: ${b.connected ? "CONNECTED" : "DISCONNECTED"} (tools=${Array.isArray(b.kb?.tools) ? b.kb.tools.length : 0})`);
      }
    ' "$REPO_DIR" "$UT_HOME_DIR"
    ;;

  pair)
    resolve_node
    "$NODE_BIN" --input-type=module -e '
      import { randomUUID } from "node:crypto";
      import net from "node:net";
      import path from "node:path";
      import { pathToFileURL } from "node:url";

      const repo = process.argv[1];
      const homeDir = process.argv[2];
      const { encodeFrame, parseFrame } = await import(pathToFileURL(path.join(repo, "protocol", "frames.ts")).href);
      const { encodeLen, FrameReader } = await import(pathToFileURL(path.join(repo, "protocol", "lenframe.ts")).href);
      const { UT_PAIR_LINK_PREFIX } = await import(pathToFileURL(path.join(repo, "protocol", "pair.ts")).href);

      const res = await new Promise((resolve, reject) => {
        const sock = net.createConnection(path.join(homeDir, "run", "hub-admin.sock"));
        const reader = new FrameReader();
        let done = false;
        const finish = (fn) => { if (!done) { done = true; clearTimeout(t); sock.destroy(); fn(); } };
        const t = setTimeout(() => finish(() => reject(new Error("hub-admin.sock timeout"))), 5000);
        sock.once("error", (e) => finish(() => reject(e)));
        sock.on("connect", () => sock.write(encodeLen(encodeFrame({
          t: "req", id: 1, method: "POST", path: "/api/v1/devices/invites",
          body: { role: "client" }, client_op_id: `mac-svc-${randomUUID()}`,
        }))));
        sock.on("data", (c) => {
          try {
            for (const txt of reader.push(c)) {
              const f = parseFrame(txt);
              if (f?.t === "res" && f.id === 1) return finish(() => resolve(f));
            }
          } catch (e) { finish(() => reject(e)); }
        });
      });
      if (res.status !== 200) throw new Error(`Invite failed: ${JSON.stringify(res.body)}`);
      const link = typeof res.body?.code === "string" ? `${UT_PAIR_LINK_PREFIX}${res.body.code}` : res.body?.link;
      if (!link) throw new Error("Empty pair link returned");
      console.log(link);
    ' "$REPO_DIR" "$UT_HOME_DIR"
    ;;
esac
