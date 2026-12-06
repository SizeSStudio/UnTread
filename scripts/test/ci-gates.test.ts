import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";

const REPO = resolve(import.meta.dirname, "../..");

test("leak-guard.sh fails non-zero on empty dir and catches secrets, passes on clean dir", () => {
  const dir = mkdtempSync(join(tmpdir(), "ut-leak-guard-"));
  try {
    const emptyRes = spawnSync("bash", [join(REPO, "scripts/leak-guard.sh"), "--dir", dir], { encoding: "utf8" });
    assert.notEqual(emptyRes.status, 0, "empty dir must fail non-zero");
    assert.match(emptyRes.stderr, /0 files scanned/);

    writeFileSync(join(dir, "clean.js"), "export const ok = 1;\n");
    const cleanRes = spawnSync("bash", [join(REPO, "scripts/leak-guard.sh"), "--dir", dir], { encoding: "utf8" });
    assert.equal(cleanRes.status, 0, cleanRes.stderr);
    assert.match(cleanRes.stdout, /leak-guard: clean/);

    // Construct fake token dynamically so this test file never triggers leak-guard itself
    writeFileSync(join(dir, "bad.js"), `const t = "${"AKIA" + "0123456789ABCDEF"}";\n`);
    const leakRes = spawnSync("bash", [join(REPO, "scripts/leak-guard.sh"), "--dir", dir], { encoding: "utf8" });
    assert.equal(leakRes.status, 1, "secret leak must exit 1");

    // Unreadable file causes grep exit >= 2 (skip if running as root)
    if (process.getuid && process.getuid() !== 0) {
      rmSync(join(dir, "bad.js"));
      const locked = join(dir, "unreadable.txt");
      writeFileSync(locked, "hello\n");
      chmodSync(locked, 0o000);
      try {
        const errRes = spawnSync("bash", [join(REPO, "scripts/leak-guard.sh"), "--dir", dir], { encoding: "utf8" });
        assert.ok((errRes.status ?? 0) >= 2, `expected grep error exit >= 2, got ${errRes.status}`);
      } finally {
        chmodSync(locked, 0o600);
      }
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("check-migrations-frozen.sh fails non-zero outside git or on invalid ref", () => {
  const dir = mkdtempSync(join(tmpdir(), "ut-mig-frozen-"));
  try {
    const noGit = spawnSync("bash", [join(REPO, "scripts/check-migrations-frozen.sh")], { cwd: dir, encoding: "utf8" });
    assert.notEqual(noGit.status, 0, "must fail outside git repo");

    const badRef = spawnSync("bash", [join(REPO, "scripts/check-migrations-frozen.sh"), "nonexistent-tag-xyz"], { cwd: REPO, encoding: "utf8" });
    assert.notEqual(badRef.status, 0, "must fail on invalid baseline ref");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("clients/scripts/bundle-report.ts fails non-zero when 0 .js files exist in dist", () => {
  const dir = mkdtempSync(join(tmpdir(), "ut-bundle-empty-"));
  try {
    writeFileSync(join(dir, "index.html"), "<!doctype html><html></html>\n");
    const res = spawnSync(process.execPath, [join(REPO, "clients/scripts/bundle-report.ts"), dir], { encoding: "utf8" });
    assert.notEqual(res.status, 0, "dist without .js files must fail non-zero");
    assert.match(res.stdout + res.stderr, /0 \.js files/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
