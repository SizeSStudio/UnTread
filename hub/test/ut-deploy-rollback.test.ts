// End-to-end rollback drill for deploy/hub/ut-deploy:
// Simulates deploying a good release v1, then deploying a bad release v2 that mutates SQLite
// and crashes during the health settle window — proving ut-deploy restores BOTH the previous
// release symlink AND the pre-upgrade SQLite DB snapshot (clearing -wal/-shm), stamps db.mark
// cleanly, restarts v1 healthy, and prunes upgrade snapshots to the latest 3.
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, mkdirSync, readdirSync, readFileSync, readlinkSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";
import { openDb } from "../src/db/db.ts";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const UT_DEPLOY = join(REPO_ROOT, "deploy", "hub", "ut-deploy");

function git(cwd: string, args: string[]) {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "ut-test",
      GIT_AUTHOR_EMAIL: "ut@localhost",
      GIT_COMMITTER_NAME: "ut-test",
      GIT_COMMITTER_EMAIL: "ut@localhost",
    },
  }).trim();
}

function writeFakeSystemd(binDir: string, appDir: string, dataDir: string, stateDir: string) {
  const pidFile = join(stateDir, "unit.pid");
  const statusFile = join(stateDir, "unit.status");
  const logFile = join(stateDir, "journal.log");

  // Fake `systemctl`: starts/stops `$APP/current/hub/src/main.ts` cleanly using real node.
  const systemctl = join(binDir, "systemctl");
  writeFileSync(
    systemctl,
    `#!/usr/bin/env bash
set -euo pipefail
PIDF=${JSON.stringify(pidFile)}
STF=${JSON.stringify(statusFile)}
LOGF=${JSON.stringify(logFile)}
APP=${JSON.stringify(appDir)}
DATA=${JSON.stringify(dataDir)}
NODE_BIN=${JSON.stringify(process.execPath)}

stop_proc() {
  if [ -f "$PIDF" ]; then
    pid="$(cat "$PIDF" 2>/dev/null || true)"
    if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
      kill "$pid" 2>/dev/null || true
      for _ in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.05
      done
      kill -9 "$pid" 2>/dev/null || true
    fi
    rm -f "$PIDF"
  fi
  echo "inactive" > "$STF"
}

is_alive() {
  [ -f "$PIDF" ] || return 1
  pid="$(cat "$PIDF" 2>/dev/null || true)"
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null
}

case "\${1:-}" in
  stop)
    stop_proc
    ;;
  restart)
    stop_proc
    : > "$LOGF"
    UT_HOME="$DATA" "$NODE_BIN" "$APP/current/hub/src/main.ts" </dev/null >> "$LOGF" 2>&1 9>&- &
    pid=$!
    echo "$pid" > "$PIDF"
    echo "active" > "$STF"
    ;;
  is-active)
    if is_alive; then
      [ "\${2:-}" = "-q" ] || echo "active"
      exit 0
    fi
    [ "\${2:-}" = "-q" ] || echo "inactive"
    exit 3
    ;;
  is-failed)
    if is_alive; then
      echo "active"
      exit 1
    fi
    if [ -f "$PIDF" ]; then
      echo "failed"
      exit 0
    fi
    echo "inactive"
    exit 1
    ;;
  show)
    cat "$PIDF" 2>/dev/null || echo "0"
    ;;
  *)
    exit 0
    ;;
esac
`,
    "utf8",
  );
  chmodSync(systemctl, 0o755);

  const journalctl = join(binDir, "journalctl");
  writeFileSync(
    journalctl,
    `#!/usr/bin/env bash
cat ${JSON.stringify(logFile)} 2>/dev/null || true
`,
    "utf8",
  );
  chmodSync(journalctl, 0o755);

  // Stub `npm` so ut-deploy builds instantaneously offline without network calls.
  const npmStub = join(binDir, "npm");
  writeFileSync(
    npmStub,
    `#!/usr/bin/env bash
mkdir -p node_modules
exit 0
`,
    "utf8",
  );
  chmodSync(npmStub, 0o755);

  return { pidFile, logFile };
}

test("ut-deploy snapshots SQLite before upgrade and rolls back BOTH code symlink and DB on bad build crash", () => {
  const root = mkdtempSync(join(tmpdir(), "ut-deploy-drill-"));
  const workRepo = join(root, "work");
  const bareRepo = join(root, "origin.git");
  const appDir = join(root, "app");
  const dataDir = join(root, "data");
  const binDir = join(root, "bin");
  const stateDir = join(root, "state");
  for (const d of [workRepo, appDir, dataDir, binDir, stateDir]) mkdirSync(d, { recursive: true });

  const { pidFile } = writeFakeSystemd(binDir, appDir, dataDir, stateDir);

  const stopLeftover = () => {
    if (existsSync(pidFile)) {
      const pid = Number(readFileSync(pidFile, "utf8").trim());
      if (Number.isFinite(pid) && pid > 1) {
        try { process.kill(pid, "SIGKILL"); } catch { /* already gone */ }
      }
    }
  };

  try {
    // 1. Seed a real UnTread SQLite DB at $DATA/db/ut.db with initial committed state
    const dbFile = join(dataDir, "db", "ut.db");
    const initDb = openDb(dbFile);
    initDb.kvSet("important.data", "good-v1-state");
    initDb.close();

    // 2. Build local origin repo with v1 (good) commit
    git(bareRepo.replace(/origin\.git$/, ""), ["init", "--bare", bareRepo]);
    git(workRepo, ["init", "-b", "main"]);
    mkdirSync(join(workRepo, "hub", "src"), { recursive: true });
    writeFileSync(
      join(workRepo, "package.json"),
      JSON.stringify({ name: "ut-drill", private: true, workspaces: ["hub"] }, null, 2),
    );
    writeFileSync(
      join(workRepo, "package-lock.json"),
      JSON.stringify({ name: "ut-drill", lockfileVersion: 3, packages: {} }, null, 2),
    );
    writeFileSync(
      join(workRepo, "hub", "package.json"),
      JSON.stringify({ name: "@ut/hub", type: "module" }, null, 2),
    );
    // Good v1 main.ts: opens DB, verifies good-v1-state, prints hub up, stays alive
    writeFileSync(
      join(workRepo, "hub", "src", "main.ts"),
      `import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
const db = new DatabaseSync(join(process.env.UT_HOME, "db", "ut.db"));
const row = db.prepare("SELECT v FROM kv WHERE k = ?").get("important.data");
db.close();
if (row?.v !== "good-v1-state") {
  console.error("unexpected DB state:", row);
  process.exit(1);
}
console.log(JSON.stringify({ msg: "hub up", version: "v1" }));
setInterval(() => {}, 1000);
`,
    );
    git(workRepo, ["add", "."]);
    git(workRepo, ["commit", "-m", "v1 good release"]);
    git(workRepo, ["remote", "add", "origin", bareRepo]);
    git(workRepo, ["push", "-u", "origin", "main"]);
    const v1Sha = git(workRepo, ["rev-parse", "HEAD"]);

    const deployEnv = {
      ...process.env,
      UT_DEPLOY_ALLOW_NONROOT: "1",
      UT_DEPLOY_ENV: join(root, "nonexistent.env"),
      UT_DEPLOY_REPO: bareRepo,
      UT_DEPLOY_BRANCH: "main",
      UT_DEPLOY_APP: appDir,
      UT_DEPLOY_DATA: dataDir,
      UT_DEPLOY_UNIT: "ut-hub-drill.service",
      UT_DEPLOY_LAYOUT: "workspace",
      UT_DEPLOY_PATHS: "hub",
      UT_DEPLOY_WORKSPACES: "hub",
      UT_DEPLOY_TEST_PATH: `${binDir}:${dirname(process.execPath)}`,
      UT_DEPLOY_HEALTH_POLLS: "15",
      UT_DEPLOY_HEALTH_SETTLE: "1",
      UT_DEPLOY_HEALTH_STEP: "0.2",
    };

    // 3. Deploy v1 -> succeeds cleanly
    const out1 = execFileSync("bash", [UT_DEPLOY], { env: deployEnv, encoding: "utf8" });
    assert.match(out1, /is live/);
    assert.equal(readlinkSync(join(appDir, "current")), `releases/${v1Sha}`);

    // 4. Push bad v2 commit: mutates DB (overwrites important.data, inserts corrupt row, bumps mark.json, leaves -wal) then crashes during settle window!
    writeFileSync(
      join(workRepo, "hub", "src", "main.ts"),
      `import { DatabaseSync } from "node:sqlite";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
const dbFile = join(process.env.UT_HOME, "db", "ut.db");
const db = new DatabaseSync(dbFile);
db.exec("PRAGMA journal_mode=WAL;");
db.prepare("INSERT INTO kv(k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v").run("important.data", "CORRUPTED-BY-V2");
db.prepare("INSERT INTO kv(k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v").run("bad.migration", "1");
writeFileSync(join(process.env.UT_HOME, "db", "mark.json"), JSON.stringify({ count: 99, at: Date.now() }) + "\\n");
console.log(JSON.stringify({ msg: "hub up", version: "v2" }));
// Crash right inside the 1s health settle window while holding DB open (leaves -wal behind!)
setTimeout(() => process.exit(42), 150);
`,
    );
    git(workRepo, ["add", "."]);
    git(workRepo, ["commit", "-m", "v2 bad release mutating DB and crashing"]);
    git(workRepo, ["push", "origin", "main"]);
    const v2Sha = git(workRepo, ["rev-parse", "HEAD"]);

    // 5. Deploy v2 -> MUST exit non-zero and roll back BOTH symlink and DB snapshot!
    let deployFailed = false;
    let combined = "";
    try {
      combined = execFileSync("bash", [UT_DEPLOY], { env: deployEnv, encoding: "utf8", stdio: "pipe" });
    } catch (e: any) {
      deployFailed = true;
      combined = `${e.stdout ?? ""}\n${e.stderr ?? ""}`;
    }
    assert.equal(deployFailed, true, `bad v2 deploy must exit non-zero after rollback; output:\n${combined}`);
    assert.match(combined, /rolling back/);
    assert.match(combined, /restored DB snapshot/);

    // Code symlink rolled back to v1 and ROLLBACK_FROM records v2
    assert.equal(readlinkSync(join(appDir, "current")), `releases/${v1Sha}`);
    assert.equal(readFileSync(join(appDir, "releases", v1Sha, "ROLLBACK_FROM"), "utf8").trim(), v2Sha);

    // Pre-upgrade DB snapshot exists in $DATA/backups/upgrade-*.db
    const snaps = readdirSync(join(dataDir, "backups")).filter((f) => /^upgrade-.*\.db$/.test(f));
    assert.ok(snaps.length >= 1 && snaps.length <= 3, `expected 1..3 upgrade snapshots, got ${snaps.length}`);

    // Stop rolled-back v1 process, then inspect DB: v2's mutations MUST be completely reverted and openDb must NOT false-alarm rollback!
    stopLeftover();
    const raw = new DatabaseSync(dbFile, { readOnly: true });
    const important = raw.prepare("SELECT v FROM kv WHERE k = ?").get("important.data") as { v?: string } | undefined;
    const badMig = raw.prepare("SELECT v FROM kv WHERE k = ?").get("bad.migration") as { v?: string } | undefined;
    raw.close();
    assert.equal(important?.v, "good-v1-state", "DB must be restored to pre-upgrade v1 state");
    assert.equal(badMig, undefined, "v2 DB mutation must not survive rollback");

    // Re-opening restored DB via openDb() sees a clean timeline (mark.json stamped above v2's count=99!)
    const reopened = openDb(dbFile);
    assert.equal(reopened.rollbackInfo, undefined, "rolled-back DB stamped cleanly must not trigger false rollback alert");
    reopened.close();
  } finally {
    stopLeftover();
    rmSync(root, { recursive: true, force: true });
  }
});
