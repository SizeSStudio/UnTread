// Comprehensive unit & integration tests for UnTread diagnostics:
// - Standalone logs.sqlite store, scrub-on-ingest, error fingerprinting, problem grouping, 14d & 50k pruning
// - In-memory ring buffer fallback on corrupted DB & strict recursion guards (store + log.ts sink)
// - Event-loop block vs host-sleep pulse classification, alive heartbeat, unclean shutdown + macOS .ips crash names
// - Sanitized diagnostics bundle ($HOME -> ~ everywhere; zero ut.db content / secrets.env / config leaks) & `ut diagnose` CLI
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import "./helpers.ts";
import { tempHome } from "./helpers.ts";
import { recordTrace } from "../src/audit/traces.ts";
import { Usage, parseArgs, run as runCli } from "../src/cli.ts";
import { openDb } from "../src/db/db.ts";
import { LATEST } from "../src/db/migrate.ts";
import {
  DiagnosticsStore,
  KEEP_DAYS,
  MAX_ROWS,
  attachStoreToLog,
  buildDiagnosticsBundle,
  classifyPulseStall,
  fingerprintOf,
  listMacCrashReports,
  openDiagnostics,
  scrubDiagnosticText,
  stallOf,
  startDiagnostics,
  startPulse,
} from "../src/diagnostics/index.ts";
import { attachDiagnosticsSink, log, setQuiet } from "../src/log.ts";
import { loadSecrets } from "../src/secrets.ts";
import { refreshKnown } from "../src/tools/redact.ts";

// Dynamically constructed test tokens so scripts/leak-guard.sh never matches literal patterns in source.
const FAKE_OPENAI_KEY = ["sk", "DiagTestSecretKey1234567890abcdef"].join("-");
const FAKE_BEARER = ["opaque", "BearerTokenValue9876543210"].join("_");
const FAKE_JWT = [
  "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
  "eyJzdWIiOiJ1c2VyXzEyMyIsImV4cCI6OTk5OTk5OTk5OX0",
  "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
].join(".");
const FAKE_ENV_SECRET = ["mySuperPrivate", "VaultSecret99887766"].join("_");

test("scrub-on-ingest: removes Bearer, sk-..., token=, URL credentials, JWTs, and known secrets before persistence", () => {
  const h = tempHome("diag-scrub");
  writeFileSync(h.secrets, `CUSTOM_KEY=${FAKE_ENV_SECRET}\n`, { mode: 0o600 });
  loadSecrets(h.secrets, h.keys);
  refreshKnown();

  const store = openDiagnostics(h.root);
  try {
    store.setSecrets(() => ["DynamicExtraSecretValue12345"]);
    const basicAuthUrl = ["https://user_name:s3cr3tPass", "api.example.invalid/v1?token=tok_secret_value_12345"].join("@");
    store.log({
      level: "error",
      source: "proxy",
      message: [
        `Authorization: Bearer ${FAKE_BEARER}`,
        `key=${FAKE_OPENAI_KEY}`,
        `url=${basicAuthUrl}`,
        `jwt=${FAKE_JWT}`,
        `env=${FAKE_ENV_SECRET}`,
        `dyn=DynamicExtraSecretValue12345`,
      ].join(" | "),
      detail: {
        header: `Bearer ${FAKE_BEARER}`,
        nested: { api_key: FAKE_OPENAI_KEY, jwt: FAKE_JWT, secret: "DynamicExtraSecretValue12345" },
      },
    });

    const page = store.queryLogs({ limit: 10 });
    assert.equal(page.entries.length, 1);
    const entry = page.entries[0]!;
    const combined = `${entry.message}\n${entry.detail_json ?? ""}`;

    for (const leaked of [
      FAKE_BEARER,
      FAKE_OPENAI_KEY,
      "s3cr3tPass",
      "tok_secret_value_12345",
      FAKE_JWT,
      FAKE_ENV_SECRET,
      "DynamicExtraSecretValue12345",
    ]) {
      assert.equal(combined.includes(leaked), false, `must scrub ${leaked} from stored log entry`);
    }

    // Verify raw SQLite file bytes on disk do not contain any of the secret values either.
    const rawDbText = readFileSync(join(h.root, "logs.sqlite"), "latin1");
    assert.equal(rawDbText.includes(FAKE_BEARER), false);
    assert.equal(rawDbText.includes(FAKE_OPENAI_KEY), false);
    assert.equal(rawDbText.includes(FAKE_JWT), false);
    assert.equal(rawDbText.includes(FAKE_ENV_SECRET), false);

    // Direct helper check for scrubDiagnosticText
    const directUrl = ["https://bob:mySecretPw", "host.local/x?token=abc999999"].join("@");
    const scrubbed = scrubDiagnosticText(
      `GET ${directUrl} Authorization: Bearer ${FAKE_BEARER}`,
    );
    assert.equal(scrubbed.includes("mySecretPw"), false);
    assert.equal(scrubbed.includes("abc999999"), false);
    assert.equal(scrubbed.includes(FAKE_BEARER), false);
  } finally {
    store.close();
  }
});

test("fingerprintOf & listProblems: normalizes IPs, file paths, UUIDs, numbers, and quoted strings", () => {
  const m1 =
    'Connection to 192.168.1.10:8080 failed at /Users/alice/app/worker.ts req 550e8400-e29b-41d4-a716-446655440000 after 42ms: "ECONNRESET"';
  const m2 =
    'Connection to 10.0.0.5:9443 failed at /home/bob/srv/index.ts req 123e4567-e89b-12d3-a456-426614174000 after 1520ms: "ETIMEDOUT"';
  const m3 = "Completely unrelated TLS handshake error";

  const fp1 = fingerprintOf("error", "relay", m1);
  const fp2 = fingerprintOf("error", "relay", m2);
  const fp3 = fingerprintOf("error", "relay", m3);
  const fpWarn = fingerprintOf("warn", "relay", m1);

  assert.equal(fp1, fp2, "variable IPs, paths, UUIDs, numbers, and quoted strings should produce same fingerprint");
  assert.notEqual(fp1, fp3, "different error messages should produce different fingerprints");
  assert.notEqual(fp1, fpWarn, "different severity levels should produce distinct fingerprints");

  let clock = 1_700_000_000_000;
  const store = new DiagnosticsStore(":memory:", { now: () => clock });
  try {
    store.log({ level: "info", source: "relay", message: "connected ok" });
    store.log({ level: "error", source: "relay", message: m1 });
    clock += 10_000;
    store.log({ level: "error", source: "relay", message: m2 });
    clock += 5_000;
    store.log({ level: "warn", source: "proxy", message: "upstream slow 2100ms" });

    const problems = store.listProblems({ hours: 24, limit: 20 });
    assert.equal(problems.length, 2, "info entries excluded; two matching errors collapsed into one problem");

    const relayProb = problems.find((p) => p.source === "relay")!;
    assert.ok(relayProb);
    assert.equal(relayProb.fingerprint, fp1);
    assert.equal(relayProb.level, "error");
    assert.equal(relayProb.count, 2);
    assert.equal(relayProb.first_ts, 1_700_000_000_000);
    assert.equal(relayProb.last_ts, 1_700_000_010_000);
    assert.equal(relayProb.sample_message, m2);

    // Filter queryLogs by fingerprint, level, source, q, and before_id
    const byFp = store.queryLogs({ fingerprint: fp1 });
    assert.equal(byFp.entries.length, 2);
    const byQ = store.queryLogs({ q: "upstream slow" });
    assert.equal(byQ.entries.length, 1);
    assert.equal(byQ.entries[0]!.source, "proxy");

    const paged1 = store.queryLogs({ limit: 2 });
    assert.equal(paged1.entries.length, 2);
    assert.equal(paged1.has_more, true);
    assert.ok(paged1.next_before_id !== null);
    const paged2 = store.queryLogs({ limit: 2, before_id: paged1.next_before_id! });
    assert.equal(paged2.entries.length, 2);
    assert.equal(paged2.has_more, false);

    // overview() counts 24h errors/warns
    const ov = store.overview();
    assert.equal(ov.errors_24h, 2);
    assert.equal(ov.warns_24h, 1);
    assert.equal(ov.problems_24h, 2);
    assert.equal(ov.total_entries, 4);

    // clear() removes entries but keeps host_state intact
    store.setHostState("clean_stop", "1");
    store.clear();
    assert.equal(store.overview().total_entries, 0);
    assert.equal(store.getHostState("clean_stop"), "1");
  } finally {
    store.close();
  }
});

test("pruning: enforces 14-day age limit and 50,000-row cap cleanly", () => {
  const dayMs = 24 * 60 * 60 * 1000;
  let clock = 1_750_000_000_000;
  const h = tempHome("diag-prune");
  const dbPath = join(h.root, "logs.sqlite");

  const store = new DiagnosticsStore(dbPath, { now: () => clock });
  try {
    // 1) Age pruning (> 14 days)
    store.log({ level: "info", source: "t", message: "old entry", ts: clock - (KEEP_DAYS + 1) * dayMs });
    store.log({ level: "info", source: "t", message: "fresh entry", ts: clock - 1000 });
    store.prune();
    const afterAge = store.queryLogs({ limit: 10 });
    assert.equal(afterAge.entries.length, 1);
    assert.equal(afterAge.entries[0]!.message, "fresh entry");

    // 2) Real 50,000-row cap: bulk-insert 50,150 rows directly into logs.sqlite and run store.prune()
    store.clear();
    const bulk = new DatabaseSync(dbPath);
    try {
      bulk.exec("BEGIN IMMEDIATE");
      const stmt = bulk.prepare(
        "INSERT INTO log_entries(ts, level, source, message, detail_json, fingerprint) VALUES (?, ?, ?, ?, ?, ?)",
      );
      const total = MAX_ROWS + 150;
      for (let i = 1; i <= total; i++) {
        stmt.run(clock + i, "info", "bench", `row #${i}`, null, "fp_bench");
      }
      bulk.exec("COMMIT");
    } finally {
      bulk.close();
    }

    store.prune();
    const ov = store.overview();
    assert.equal(ov.total_entries, MAX_ROWS, `expected prune() to cap rows at exact MAX_ROWS=${MAX_ROWS}`);
    const newest = store.queryLogs({ limit: 1 }).entries[0]!;
    assert.equal(newest.message, `row #${MAX_ROWS + 150}`);
  } finally {
    store.close();
  }
});

test("ring-buffer fallback on corrupt logs.sqlite and recursion guards (store + hub/src/log.ts)", () => {
  const h = tempHome("diag-fallback");
  // Corrupt the SQLite file so disk open fails
  writeFileSync(join(h.root, "logs.sqlite"), "definitely-not-a-valid-sqlite-database-header");

  const store = openDiagnostics(h.root, { maxRows: 20, pruneEvery: 5 });
  try {
    assert.equal(store.mode, "memory", "must fall back to in-memory ring buffer when logs.sqlite is corrupted");

    // Recursion guard inside store.onChange listener
    let listenerCalls = 0;
    store.onChange(() => {
      listenerCalls += 1;
      store.log({ level: "warn", source: "recursive", message: "must be ignored while writing" });
    });

    for (let i = 0; i < 30; i++) {
      store.log({ level: i % 2 === 0 ? "error" : "info", source: "mem", message: `msg ${i}` });
    }
    store.prune();
    assert.equal(listenerCalls, 30, "re-entrant store.log() inside listener must be suppressed");
    assert.ok(store.overview().total_entries <= 20, "ring buffer must enforce maxRows");
    assert.equal(store.listProblems().length, 1, "ring buffer listProblems groups errors by fingerprint");

    // Recursion guard & non-throwing guarantee in hub/src/log.ts attachDiagnosticsSink
    let sinkCalls = 0;
    const detachRecursive = attachDiagnosticsSink(() => {
      sinkCalls += 1;
      log("nested", "re-entrant log call from sink");
      throw new Error("sink boom");
    });
    try {
      assert.doesNotThrow(() => log("outer", "outer log message", { count: 1 }));
      assert.equal(sinkCalls, 1, "sink must not recurse on nested log() and must swallow sink throws");
    } finally {
      detachRecursive();
    }

    // Wire store via attachStoreToLog and verify stderr JSON format stays intact
    const detach = attachStoreToLog(store);
    const stderrWrites: string[] = [];
    const origWrite = process.stderr.write.bind(process.stderr);
    process.stderr.write = ((chunk: unknown) => {
      stderrWrites.push(String(chunk));
      return true;
    }) as typeof process.stderr.write;
    try {
      setQuiet(false);
      log("relay", "connection failed", { err: "ECONNREFUSED", attempt: 2 });
    } finally {
      setQuiet(true);
      process.stderr.write = origWrite;
      detach();
    }

    assert.equal(stderrWrites.length, 1);
    const parsedStderr = JSON.parse(stderrWrites[0]!) as Record<string, unknown>;
    assert.equal(parsedStderr.mod, "relay");
    assert.equal(parsedStderr.msg, "connection failed");
    assert.equal(parsedStderr.attempt, 2);
    assert.equal(typeof parsedStderr.t, "string");

    const latest = store.queryLogs({ source: "relay", limit: 1 }).entries[0]!;
    assert.equal(latest.level, "error");
    assert.equal(latest.message, "connection failed");
  } finally {
    store.close();
  }
});

test("pulse stall classification separates CPU-bound event-loop blocks from host sleep/starvation", () => {
  // Below threshold
  assert.equal(classifyPulseStall(1500, 1200), undefined, "< 2s delay even with high CPU is not a stall");
  assert.equal(classifyPulseStall(5000, 100), undefined, "5s delay with idle CPU (< 10s) is not reported");
  assert.equal(classifyPulseStall(0, 0), undefined);

  // CPU-bound event-loop block: >= 2s delay with >= 20% CPU busy -> warn
  const blocked = classifyPulseStall(2500, 600);
  assert.ok(blocked);
  assert.equal(blocked.kind, "event_loop_block");
  assert.equal(blocked.level, "warn");
  assert.equal(blocked.source, "pulse");
  assert.equal(blocked.detail.late_ms, 2500);
  assert.equal(blocked.detail.cpu_ms, 600);

  // Host sleep / starvation: >= 10s delay with idle CPU (< 20%) -> info
  const slept = classifyPulseStall(15_000, 120);
  assert.ok(slept);
  assert.equal(slept.kind, "host_sleep");
  assert.equal(slept.level, "info");
  assert.equal(slept.source, "pulse");
  assert.equal(slept.detail.late_ms, 15_000);
  assert.equal(slept.detail.cpu_ms, 120);

  // Long delay with high CPU (>= 20%) -> still classified as CPU-bound event-loop block (warn)
  const longBlock = stallOf(12_000, 3_000);
  assert.ok(longBlock);
  assert.equal(longBlock.level, "warn");
  assert.match(longBlock.message, /event loop blocked/);
});

test("unclean shutdown detection, alive heartbeat, and macOS .ips crash report listing", () => {
  const h = tempHome("diag-unclean");
  const fakeReportsDir = join(h.root, "fake-mac-reports");
  mkdirSync(fakeReportsDir, { recursive: true });
  const recentIps = join(fakeReportsDir, "node-2026-12-05-120000.ips");
  const oldIps = join(fakeReportsDir, "node-2025-01-01-000000.ips");
  const ignoredTxt = join(fakeReportsDir, "notes.txt");
  writeFileSync(recentIps, '{"pid": 12345}');
  writeFileSync(oldIps, '{"pid": 11111}');
  writeFileSync(ignoredTxt, "ignore me");
  const oldDate = new Date(Date.now() - 30 * 24 * 60 * 60 * 1000);
  utimesSync(oldIps, oldDate, oldDate);

  // Non-darwin returns empty list
  assert.deepEqual(listMacCrashReports({ dir: fakeReportsDir, platform: "linux" }), []);
  // Darwin returns only recent .ips filenames
  assert.deepEqual(listMacCrashReports({ dir: fakeReportsDir, platform: "darwin" }), [
    "node-2026-12-05-120000.ips",
  ]);

  // Boot 1: fresh DB -> clean start, then clean stop
  const store1 = openDiagnostics(h.root);
  const pulse1 = startPulse(store1, { platform: "darwin", crashReportsDir: fakeReportsDir });
  assert.equal(pulse1.startup.unclean, false, "first boot must not report unclean shutdown");
  assert.ok(store1.getHostState("alive"), "pulse must record alive PID/RSS immediately");
  pulse1.stop({ clean: true });
  store1.close();

  // Boot 2: previous run stopped cleanly -> clean start; simulate crash (stop without clean mark)
  const store2 = openDiagnostics(h.root);
  const pulse2 = startPulse(store2, { platform: "darwin", crashReportsDir: fakeReportsDir });
  assert.equal(pulse2.startup.unclean, false, "clean stop before Boot 2 must not trigger unclean_shutdown");
  pulse2.stop({ clean: false });
  store2.close();

  // Boot 3: previous run crashed -> MUST detect unclean_shutdown and list recent macOS .ips names
  const store3 = openDiagnostics(h.root);
  const pulse3 = startPulse(store3, { platform: "darwin", crashReportsDir: fakeReportsDir });
  try {
    assert.equal(pulse3.startup.unclean, true);
    assert.equal(pulse3.startup.prev_pid, process.pid);
    assert.deepEqual(pulse3.startup.crash_reports, ["node-2026-12-05-120000.ips"]);

    const ov = store3.overview();
    assert.equal(ov.unclean_exit.detected, true);
    assert.deepEqual(ov.unclean_exit.crash_reports, ["node-2026-12-05-120000.ips"]);
    assert.ok(
      ov.latest_pulse_events.some((e) => e.kind === "unclean_shutdown" && e.level === "warn"),
      "overview latest_pulse_events should include unclean_shutdown warn entry",
    );
  } finally {
    pulse3.stop({ clean: true });
    store3.close();
  }
});

test("sanitized diagnostics bundle: replaces $HOME with ~ everywhere and excludes ut.db conversations, secrets.env, and raw configs", () => {
  const fakeHome = mkdtempSync(join(tmpdir(), "ut-fake-home-"));
  const dataDir = join(fakeHome, ".untread-data");
  mkdirSync(join(dataDir, "config"), { recursive: true });
  mkdirSync(join(dataDir, "db"), { recursive: true });

  const privateChatText = "TOP_SECRET_CONVERSATION_DIARY_ENTRY_DO_NOT_EXPORT";
  const privateConfigText = "PRIVATE_SELF_YAML_BIRTH_DETAIL_DO_NOT_EXPORT";
  const privateSecretVal = ["vault", "SecretTokenBundleGuard123456"].join("_");

  writeFileSync(join(dataDir, "secrets.env"), `MY_API_KEY=${privateSecretVal}\n`, { mode: 0o600 });
  writeFileSync(join(dataDir, "config", "self.yaml"), `bio: "${privateConfigText}"\n`);

  const dbPath = join(dataDir, "db", "ut.db");
  const db = openDb(dbPath);
  try {
    // Insert private conversation message into ut.db (must NEVER appear in bundle)
    db.run(
      "INSERT INTO threads(id, lane, kind, domain, title, created_at) VALUES (?, ?, ?, ?, ?, ?)",
      "th_priv",
      "console:main",
      "general",
      "personal",
      "Private Diary",
      Date.now(),
    );
    db.run(
      "INSERT INTO messages(id, surface, thread_id, sender_kind, ts, text, domain, lane) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
      "msg_priv",
      "console",
      "th_priv",
      "owner",
      Date.now(),
      privateChatText,
      "personal",
      "console:main",
    );
    // Insert one sanitized action_trace row (summary SHOULD appear in bundle)
    recordTrace(db, {
      trace_id: "tr_diag_1",
      category: "guard",
      actor: "test",
      stage: "check",
      status: "blocked",
      summary: `Blocked access under ${fakeHome}/secret-dir`,
      blocker_reason: "policy guard",
    });
  } finally {
    db.close();
  }

  const fakeReportsDir = join(fakeHome, "Library", "Logs", "DiagnosticReports");
  mkdirSync(fakeReportsDir, { recursive: true });
  writeFileSync(join(fakeReportsDir, "untread-2026-12-05.ips"), '{"pid": 99}');

  const rt = startDiagnostics(dataDir, { dbPath, pulse: { platform: "darwin", crashReportsDir: fakeReportsDir } });
  try {
    rt.store.log({
      level: "error",
      source: "runner",
      message: `Failed loading ${fakeHome}/workspace/project with key=${FAKE_OPENAI_KEY}`,
      detail: { cwd: `${fakeHome}/workspace/project` },
    });

    const built = rt.bundle({
      homeDir: fakeHome,
      platform: "darwin",
      crashReportsDir: fakeReportsDir,
    });

    assert.match(built.filename, /^untread-diagnose-\d{8}T\d{6}Z\.json$/);
    assert.equal(built.bundle.schema_version, 1);
    assert.equal(built.bundle.database.exists, true);
    assert.equal(built.bundle.database.user_version, LATEST);
    assert.equal(built.bundle.action_traces.available, true);
    assert.equal(built.bundle.action_traces.counts.blocked, 1);
    assert.deepEqual(built.bundle.crash_reports, ["untread-2026-12-05.ips"]);
    assert.ok(built.bundle.disk_usage.total_bytes > 0);
    assert.ok(built.bundle.logs.length >= 1);

    // $HOME must NEVER appear anywhere in the serialized bundle JSON
    assert.equal(built.json.includes(fakeHome), false, "bundle JSON must replace $HOME with ~ everywhere");
    assert.equal(built.json.includes("~/workspace/project"), true);
    assert.equal(built.bundle.disk_usage.data_dir, "~/.untread-data");

    // Sensitive content must NEVER appear anywhere in the bundle JSON
    assert.equal(built.json.includes(privateChatText), false, "must never include ut.db messages");
    assert.equal(built.json.includes(privateConfigText), false, "must never include raw config values");
    assert.equal(built.json.includes(privateSecretVal), false, "must never include secrets.env values");
    assert.equal(built.json.includes(FAKE_OPENAI_KEY), false, "must scrub secrets from log entries");

    // Offline bundle generation (no live store passed) also succeeds
    rt.close({ clean: true });
    const offline = buildDiagnosticsBundle({
      dataDir,
      dbPath,
      homeDir: fakeHome,
      platform: "darwin",
      crashReportsDir: fakeReportsDir,
    });
    assert.equal(offline.bundle.database.user_version, LATEST);
    assert.equal(offline.json.includes(fakeHome), false);
    assert.ok(offline.bundle.logs.length >= 1);
  } finally {
    rt.close({ clean: true });
    rmSync(fakeHome, { recursive: true, force: true });
  }
});

test("CLI: ut diagnose [--bundle [path]] parses args and runs offline without a running hub", async () => {
  assert.deepEqual(parseArgs(["diagnose"]), { cmd: "diagnose", bundle: false });
  assert.deepEqual(parseArgs(["diagnose", "--bundle"]), { cmd: "diagnose", bundle: true });
  assert.deepEqual(parseArgs(["diagnose", "--bundle", "/tmp/out.json"]), {
    cmd: "diagnose",
    bundle: true,
    outFile: "/tmp/out.json",
  });
  assert.deepEqual(parseArgs(["diagnose", "--bundle=/tmp/eq.json"]), {
    cmd: "diagnose",
    bundle: true,
    outFile: "/tmp/eq.json",
  });
  for (const bad of [
    ["diagnose", "extra"],
    ["diagnose", "--bogus"],
    ["diagnose", "--bundle", "--bundle"],
    ["diagnose", "--bundle="],
  ]) {
    assert.throws(() => parseArgs(bad), Usage, bad.join(" "));
  }

  const h = tempHome("diag-cli");
  const prevHome = process.env.UT_HOME;
  const prevSbot = process.env.SBOT_HOME;
  process.env.UT_HOME = h.root;
  delete process.env.SBOT_HOME;

  try {
    const db = openDb(h.db);
    db.close();
    const store = openDiagnostics(h.root);
    store.log({ level: "warn", source: "cli-test", message: "sample diagnostic warning" });
    store.close();

    // 1) Concise offline summary
    const summaryOut: string[] = [];
    const summaryErr: string[] = [];
    const code1 = await runCli(["diagnose"], (s) => summaryOut.push(s), (s) => summaryErr.push(s));
    assert.equal(code1, 0, summaryErr.join("\n"));
    assert.match(summaryOut.join("\n"), /UnTread 诊断摘要/);
    assert.match(summaryOut.join("\n"), new RegExp(`v${LATEST}`));

    // 2) Export sanitized bundle to explicit path
    const outPath = join(h.root, "exports", "diag-bundle.json");
    const bundleOut: string[] = [];
    const bundleErr: string[] = [];
    const code2 = await runCli(["diagnose", "--bundle", outPath], (s) => bundleOut.push(s), (s) => bundleErr.push(s));
    assert.equal(code2, 0, bundleErr.join("\n"));
    assert.equal(existsSync(outPath), true);
    const parsed = JSON.parse(readFileSync(outPath, "utf8")) as {
      schema_version: number;
      database: { user_version: number };
      logs: Array<{ message: string }>;
    };
    assert.equal(parsed.schema_version, 1);
    assert.equal(parsed.database.user_version, LATEST);
    assert.ok(parsed.logs.some((e) => e.message === "sample diagnostic warning"));

    // 3) Export sanitized bundle to default ./untread-diagnose-<ts>.json in cwd
    const outDir = mkdtempSync(join(tmpdir(), "ut-diag-cwd-"));
    const prevCwd = process.cwd();
    try {
      process.chdir(outDir);
      const defOut: string[] = [];
      const defErr: string[] = [];
      const code3 = await runCli(["diagnose", "--bundle"], (s) => defOut.push(s), (s) => defErr.push(s));
      assert.equal(code3, 0, defErr.join("\n"));
      const written = readdirSync(outDir).filter((f) => /^untread-diagnose-\d{8}T\d{6}Z\.json$/.test(f));
      assert.equal(written.length, 1, "must write default ./untread-diagnose-<ts>.json");
    } finally {
      process.chdir(prevCwd);
      rmSync(outDir, { recursive: true, force: true });
    }
  } finally {
    if (prevHome === undefined) delete process.env.UT_HOME;
    else process.env.UT_HOME = prevHome;
    if (prevSbot !== undefined) process.env.SBOT_HOME = prevSbot;
  }
});
