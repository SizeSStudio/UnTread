// SQLite WAL silent-rollback guard tests (database-mark.ts + db.ts + Sentinel reporting).
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { copyFileSync, existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { tempHome } from "./helpers.ts";
import { openDb } from "../src/db/db.ts";
import {
  advanceMark,
  markFilePath,
  markOf,
  readMarkFile,
  rollbackOf,
  stampRestoredDb,
  walBackupDir,
  writeMarkFile,
} from "../src/db/database-mark.ts";
import { setDb } from "../src/db/ambient.ts";
import { checks } from "../src/timers/sentinel.ts";

test("file-backed DB writes monotonic kv db.mark + 0600 mark.json; :memory: stays untouched", () => {
  const mem = openDb(":memory:");
  mem.kvSet("k", "v");
  assert.equal(mem.rollbackInfo, undefined);
  assert.equal(mem.quickCheckResult, undefined);
  assert.equal(mem.flushMark(), false);
  mem.close();

  const h = tempHome("db-mark-basic");
  const db = openDb(h.db);
  const m1 = markOf(db.raw);
  const f1 = readMarkFile(h.db);
  assert.ok(m1 && f1);
  assert.equal(m1.count, f1.count);
  assert.equal(statSync(markFilePath(h.db)).mode & 0o777, 0o600, "mark.json must be 0600");

  // No writes -> flushMark is a no-op
  assert.equal(db.flushMark(), false);
  assert.equal(readMarkFile(h.db)!.count, m1.count);

  // Write + flush -> count advances in DB and sidecar
  db.kvSet("hello", "world");
  assert.equal(db.flushMark(), true);
  const m2 = markOf(db.raw)!;
  const f2 = readMarkFile(h.db)!;
  assert.equal(m2.count, m1.count + 1);
  assert.equal(f2.count, m2.count);

  // Write + close -> close flushes final mark automatically
  db.kvSet("hello", "world-2");
  db.close();
  const f3 = readMarkFile(h.db)!;
  assert.equal(f3.count, m2.count + 1);
});

test("startup detects silent DB rollback, backs up raw -wal before truncation, runs quick_check, and Sentinel reports it", async () => {
  const h = tempHome("db-mark-rollback");
  const db1 = openDb(h.db);
  db1.kvSet("fact", "v1");
  db1.close();

  // Take an older snapshot of the DB file at count = N
  const oldCopy = join(h.root, "old-ut.db");
  copyFileSync(h.db, oldCopy);
  const oldCount = readMarkFile(h.db)!.count;

  // Advance live DB several marks ahead
  const db2 = openDb(h.db);
  db2.kvSet("fact", "v2");
  db2.flushMark();
  db2.kvSet("fact", "v3");
  db2.close();
  const expectedMark = readMarkFile(h.db)!;
  assert.ok(expectedMark.count > oldCount);

  // Simulate silent rollback: older DB file put back + damaged/uncheckpointed -wal file left beside it
  copyFileSync(oldCopy, h.db);
  const fakeWalBytes = Buffer.from("WAL-CORRUPT-FRAMES-SAMPLE-BYTES", "utf8");
  writeFileSync(`${h.db}-wal`, fakeWalBytes);
  // Restore sidecar mark.json to expectedMark (ahead of oldCopy)
  writeMarkFile(h.db, expectedMark);

  // Verify pure rollbackOf helper on an isolated copy (opening & closing the live DB first would checkpoint/delete -wal)
  const probeRaw = new DatabaseSync(oldCopy, { readOnly: true });
  const preRb = rollbackOf(probeRaw, h.db);
  probeRaw.close();
  assert.ok(preRb);
  assert.equal(preRb.found?.count, oldCount);
  assert.equal(preRb.expected.count, expectedMark.count);

  // Now open via openDb: must detect rollback, save -wal backup BEFORE truncation, run quick_check, and advance above expected
  const db3 = openDb(h.db);
  try {
    assert.ok(db3.rollbackInfo, "db.rollbackInfo must be populated on rollback");
    assert.equal(db3.rollbackInfo.found?.count, oldCount);
    assert.equal(db3.rollbackInfo.expected.count, expectedMark.count);
    assert.ok(db3.rollbackInfo.walBackupPath, "raw -wal must be backed up");
    assert.equal(
      db3.rollbackInfo.walBackupPath,
      join(walBackupDir(h.db), `rolledback-${expectedMark.count}.sqlite-wal`),
    );
    assert.equal(existsSync(db3.rollbackInfo.walBackupPath), true);
    assert.deepEqual(readFileSync(db3.rollbackInfo.walBackupPath), fakeWalBytes);

    assert.ok(db3.quickCheckResult, "PRAGMA quick_check must run on rollback / unclean startup");
    assert.equal(db3.quickCheckResult.ok, true);

    // Timeline moved strictly above expected.count
    const newMark = readMarkFile(h.db)!;
    assert.ok(newMark.count > expectedMark.count);

    // Sentinel surfaces rollback alert_security finding
    const prevHome = process.env.UT_HOME;
    process.env.UT_HOME = h.root;
    setDb(db3);
    try {
      const findings = await checks();
      const rbFinding = findings.find((f) => f.kind === "db_rollback");
      assert.ok(rbFinding, "Sentinel must report db_rollback finding");
      assert.equal(rbFinding.cat, "alert_security");
      assert.match(rbFinding.text, /数据库回退/);
    } finally {
      if (prevHome === undefined) delete process.env.UT_HOME;
      else process.env.UT_HOME = prevHome;
    }
  } finally {
    setDb(undefined);
    db3.close();
  }

  // Subsequent clean open has no rollbackInfo and skips quick_check
  const db4 = openDb(h.db);
  assert.equal(db4.rollbackInfo, undefined);
  assert.equal(db4.quickCheckResult, undefined);
  db4.close();
});

test("unclean startup with leftover non-empty -wal triggers PRAGMA quick_check, and stampRestoredDb resets timeline cleanly", () => {
  const h = tempHome("db-mark-unclean-restore");
  const db1 = openDb(h.db);
  db1.kvSet("state", "clean");
  db1.close();

  const backup = join(h.root, "good-backup.db");
  copyFileSync(h.db, backup);

  // Advance mark on live DB
  const db2 = openDb(h.db);
  advanceMark(db2.raw, h.db, { now: Date.now() });
  const high = readMarkFile(h.db)!;
  db2.close();

  // Intentional restore from older backup followed by stampRestoredDb -> opens cleanly with ZERO rollback alert
  copyFileSync(backup, h.db);
  const stamped = stampRestoredDb(h.db);
  assert.ok(stamped && stamped.count > high.count);

  // Leave a non-empty -wal next to it to simulate unclean shutdown without rollback
  writeFileSync(`${h.db}-wal`, Buffer.alloc(32, 0));
  const db3 = openDb(h.db);
  assert.equal(db3.rollbackInfo, undefined, "stamped restore must not false-alarm rollback");
  assert.ok(db3.quickCheckResult, "non-empty leftover -wal must trigger PRAGMA quick_check");
  assert.equal(db3.quickCheckResult.ok, true);
  db3.close();
});
