import { join } from "node:path";
import { runBench } from "./bench.ts";
import { loadKbConfig } from "./config.ts";
import { migrateCurationV1 } from "./curation/migrate.ts";
import {
  acquireIngestLease,
  compactDb,
  IngestLeaseBusyError,
  IngestLeaseLostError,
  KbReadOnlyRecoveryError,
  openDb,
  recoverDb,
  releaseIngestLease,
  withReadOnlyDb,
} from "./db.ts";
import { runIngest } from "./ingest.ts";
import { startMcpServer } from "./mcp.ts";
import {
  browseTarget,
  formatLifecyclePrefix,
  getDocumentOutline,
  getEntityEvidenceBundle,
  getMcpTelemetry,
  getOverview,
  getPeople,
  getRecentDocs,
  queryClaims,
  queryKbDocs,
  searchKb,
} from "./query.ts";
import type { DocClass, LifecycleStatus } from "./types.ts";
import { exportStandaloneHtml, startInspectorServer } from "./server.ts";
import { startLocalWatchers } from "./watch.ts";

const USAGE =
  "Usage: node kb/src/cli.ts [--config <path>] <ingest|compact|recover|migrate-curation|docs|evidence|overview|recent|browse|search|claims|bench|people|outline|mcp|mcp-logs|export-ui|serve>";

function parseArgs(argv: string[]): { configPath?: string; cmd?: string; rest: string[] } {
  let configPath: string | undefined;
  const positional: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === undefined) continue;
    if (arg === "--config" && argv[i + 1]) {
      configPath = argv[++i];
    } else if (arg.startsWith("--config=")) {
      configPath = arg.slice("--config=".length);
    } else {
      positional.push(arg);
    }
  }
  return { configPath, cmd: positional[0], rest: positional.slice(1) };
}

function fmtBytes(n: number): string {
  if (n >= 1_048_576) return `${(n / 1_048_576).toFixed(2)} MiB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${n} B`;
}

const { configPath, cmd, rest } = parseArgs(process.argv.slice(2));
if (!cmd || cmd === "help" || cmd === "--help" || cmd === "-h") {
  console.log(USAGE);
  process.exit(0);
}

const loaded = loadKbConfig(configPath, { fallbackExample: true });
if (!loaded) {
  console.error(
    "KB config not found. Set UNTREAD_KB_CONFIG, place kb.json in $UT_HOME or ~/.config/ut/kb.json, or pass --config <path>.",
  );
  process.exit(1);
}

const { cfg, kbRoot } = loaded;
const tplPath = join(kbRoot, "ui", "inspector.html");
const snapshotOut = cfg.snapshotHtmlPath;
const mcpLogPath = cfg.mcpLogPath;

try {
  if (cmd === "ingest") {
    const db = openDb(cfg.dbPath);
    try {
      const st = await runIngest(db, cfg, kbRoot, {
        forceReindex: rest.includes("--force"),
        skipOnline: rest.includes("--skip-online"),
        allowMassPrune: rest.includes("--allow-mass-prune"),
        enableLegacyWikiView: rest.includes("--legacy-wiki-view") ? true : undefined,
      });
      console.log("=== UnTread KB Ingest Complete ===");
      console.log(
        `Elapsed: ${st.elapsedMs} ms (skipped: ${st.incrementalSkipped}, updated: ${st.incrementalUpdated}, pruned: ${st.prunedVanished}, dup: ${st.duplicatesDetected}) | DB: ${cfg.dbPath}`,
      );
      if (st.pruneCircuitBreakers.length > 0) {
        const tripped = st.pruneCircuitBreakers
          .map((b) => `${b.scope} (${b.vanishedCount}/${b.priorCount} = ${(b.ratio * 100).toFixed(1)}%)`)
          .join(", ");
        console.log(`Mass-Prune Circuit Breaker Preserved Scopes: ${tripped}`);
      }
      console.log(
        `Entities: ${st.entities} (repos: ${st.reposDiscovered}, projects: ${st.projectsDiscovered}, people: ${st.peopleDiscovered}) | Artifacts: ${st.artifacts} (AI: ${st.aiArtifactsIndexed}, online: ${st.onlineSourcesIndexed}, archive: ${st.archiveIndexed}, office fresh: ${st.officeParsed}, cached: ${st.officeCacheHits}, OCR: ${st.ocrUsedCount}, err: ${st.officeErrors})`,
      );
      console.log(
        `Events: ${st.events} | Claims: ${st.claims} (superseded: ${st.claimsSuperseded}, disputed: ${st.claimsDisputed}) | Views: ${st.views} | Edges: ${st.edges} | Chunks: ${st.chunks}`,
      );
      console.log(
        `Git Wiki View: ${st.wikiViewPages} pages (commit ${st.wikiViewCommit}) | Sessions: ${(st.sessionRawBytes / 1048576).toFixed(1)} MB -> ${(st.sessionDistilledBytes / 1024).toFixed(1)} KB (subagents dropped: ${st.subagentsDropped}, worktrees merged: ${st.worktreesMerged})`,
      );
      if (rest.includes("--export-ui")) {
        exportStandaloneHtml(db, tplPath, snapshotOut, cfg);
        console.log(`Exported standalone console: ${snapshotOut}`);
      }
    } finally {
      db.close();
    }
  } else if (cmd === "compact") {
    const db = openDb(cfg.dbPath);
    let lease: ReturnType<typeof acquireIngestLease> | null = null;
    try {
      lease = acquireIngestLease(db, `compact_${Date.now().toString(36)}_${process.pid}`);
      if (!lease.acquired) throw new IngestLeaseBusyError(lease.holder);
      const res = compactDb(db);
      console.log(
        `Compacted & vacuumed SQLite DB: ${cfg.dbPath} (db=${fmtBytes(res.dbBytesAfter)}, wal=${fmtBytes(res.walBytesAfter)}, wal_busy=${res.walBusy})`,
      );
    } finally {
      if (lease?.acquired) {
        try { releaseIngestLease(db, lease.lease); } catch { /* ignore */ }
      }
      db.close();
    }
  } else if (cmd === "recover") {
    const res = recoverDb(cfg.dbPath);
    console.log(
      `Recovered SQLite WAL: ${res.dbPath} (quick_check=${res.quickCheck}, wal=${fmtBytes(res.walBytesAfter)}, checkpointed=${res.walCheckpointed}/${res.walLog}, wal_busy=${res.walBusy})`,
    );
  } else if (cmd === "migrate-curation") {
    const db = openDb(cfg.dbPath);
    try {
      const res = migrateCurationV1(db, cfg);
      console.log(
        res.migrated
          ? `Migrated KB curation metadata: updated=${res.updated} (${cfg.dbPath})`
          : `KB curation migration already applied (${cfg.dbPath})`,
      );
    } finally {
      db.close();
    }
  } else if (cmd === "docs") {
    const optVal = (prefix: string) => rest.find((a) => a.startsWith(prefix))?.slice(prefix.length);
    const lifecycle = optVal("--lifecycle=") as LifecycleStatus | "all" | undefined;
    const docClass = optVal("--class=") as DocClass | undefined;
    const entityId = optVal("--entity=");
    const q = optVal("--q=");
    const limit = optVal("--limit=") ? Number(optVal("--limit=")) : 30;
    const inbox = rest.includes("--inbox");
    withReadOnlyDb(cfg.dbPath, (db) => {
      const res = queryKbDocs(db, { lifecycle, docClass, entityId, q, limit, inbox, scope: "owner" });
      console.log(
        `Docs: ${res.items.length}/${res.total} (canonical=${res.counts.canonical}, draft=${res.counts.draft}, superseded=${res.counts.superseded}, legacy=${res.counts.legacy}, inbox=${res.counts.inbox_pending})`,
      );
      for (const d of res.items) {
        const ver = d.version_label ? ` (${d.version_label})` : "";
        console.log(`- [${d.lifecycle_status}/${d.doc_class}] ${d.title}${ver} (${d.entity_id ?? d.domain}) \`${d.id}\``);
      }
    });
  } else if (cmd === "evidence") {
    const entityId = rest.find((a) => !a.startsWith("--")) ?? "";
    withReadOnlyDb(cfg.dbPath, (db) => {
      const b = getEntityEvidenceBundle(db, entityId, "owner");
      console.log(b.markdown);
    });
  } else if (cmd === "mcp") {
    // Pass dbPath string so startMcpServer opens short-lived read-only handles per tool call (0 open FDs while idle).
    startMcpServer(cfg.dbPath, mcpLogPath, { domainLabels: cfg.routingRules?.domainLabels });
  } else if (cmd === "people") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      for (const p of getPeople(db, rest.join(" ") || undefined)) {
        console.log(`${p.name} (${p.id}, ${p.domain}) — ${p.summary}`);
      }
    });
  } else if (cmd === "outline") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      console.log(getDocumentOutline(db, rest.join(" ")).markdown);
    });
  } else if (cmd === "overview") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      const ov = getOverview(db, "owner", cfg.routingRules?.domainLabels);
      console.log(ov.markdown);
      console.log(`\n[Token Budget] L0 ~${ov.estTokens} tokens vs Flat Index ~${ov.flatIndexEstTokens} tokens (saves ${ov.savingsPct}%)`);
    });
  } else if (cmd === "recent") {
    const days = Number(rest[0] ?? 7);
    withReadOnlyDb(cfg.dbPath, (db) => {
      const r = getRecentDocs(db, { days, limit: 25 });
      console.log(r.markdown);
    });
  } else if (cmd === "browse") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      const b = browseTarget(db, rest.join(" "));
      console.log(b.markdown);
    });
  } else if (cmd === "search") {
    const includeLegacy = rest.includes("--include-legacy");
    const includeSuperseded = rest.includes("--include-superseded");
    const includeDrafts = rest.includes("--include-drafts");
    const qText = rest.filter((a) => !a.startsWith("--include-")).join(" ");
    withReadOnlyDb(cfg.dbPath, (db) => {
      const r = searchKb(db, qText, { includeLegacy, includeSuperseded, includeDrafts });
      console.log(`[${r.elapsedMs}ms] ${r.completeness}`);
      for (const [i, h] of r.hits.entries()) {
        const prefix = formatLifecyclePrefix(h.lifecycle_status, h.canonical_title, h.superseded_by);
        console.log(`${i + 1}. ${prefix}[${h.domain}/${h.category}] ${h.title} (${h.artifact_id} #${h.chunk_id}) — ${h.heading}`);
      }
    });
  } else if (cmd === "claims") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      for (const c of queryClaims(db, rest.join(" "), true)) {
        console.log(`[${String(c.status).toUpperCase().padEnd(8)}] ${c.topic} => ${String(c.text).slice(0, 100)}`);
      }
    });
  } else if (cmd === "bench") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      const rep = runBench(db, cfg);
      console.log(`=== UnTread KB Benchmark (${rep.total} queries) ===`);
      console.log(
        `Raw BM25: ${rep.rawHit}/${rep.total} (misfire ${rep.rawCrossTalk}) | Ontology Boosted: ${rep.ontHit}/${rep.total} (misfire ${rep.ontCrossTalk})`,
      );
      console.log(
        `L0: ~${rep.l0Tokens} vs ~${rep.flatIndexTokens} (-${rep.l0SavingsPct}%) | Avg Search: ~${rep.avgReturnedTokens} vs ~${rep.avgFullDocsTokens} (-${rep.avgTokenSavingsPct}%)`,
      );
      const failedRows = rep.rows.filter((r) => !r.ontOk);
      if (failedRows.length) {
        console.log("Failed queries (ontology_boosted):");
        for (const r of failedRows) console.log(`  [FAIL] ${r.id} (${r.label}) "${r.query}" -> top1=${r.ontTop1}`);
      }
      const skipNote = rep.hygiene.skipped > 0 ? `, ${rep.hygiene.skipped} skipped` : "";
      const gateStatus = rep.hygiene.failed > 0 ? "FAIL" : rep.hygiene.skipped > 0 ? "PARTIAL" : "PASS";
      console.log(`=== Data Hygiene Gate (${rep.hygiene.passed}/${rep.hygiene.total} ${gateStatus}${skipNote}) ===`);
      for (const c of rep.hygiene.checks) {
        const tag = c.skipped ? "SKIP" : c.passed ? "PASS" : "FAIL";
        console.log(`  [${tag}] ${c.id}: ${c.label} — ${c.detail}`);
      }
    });
  } else if (cmd === "mcp-logs") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      const t = getMcpTelemetry(db);
      console.log(JSON.stringify(t.summary, null, 2));
      for (const row of t.recent.slice(0, 15)) {
        console.log(
          `${row.ts} [${row.client}] ${row.tool} ${row.args_json} -> hits=${row.hit_count}, saved=${row.saved_tokens} tok, ${row.latency_ms}ms`,
        );
      }
    });
  } else if (cmd === "export-ui") {
    withReadOnlyDb(cfg.dbPath, (db) => {
      exportStandaloneHtml(db, tplPath, snapshotOut, cfg);
      console.log(`Exported standalone console: ${snapshotOut}`);
    });
  } else if (cmd === "serve") {
    const port = Number(rest.find((x) => /^\d+$/.test(x)) ?? 7842);
    const db = openDb(cfg.dbPath);
    // Both startInspectorServer and startLocalWatchers share `db` and coordinate writes/ingests via per-db mutexes in db.ts.
    startInspectorServer(db, tplPath, port, { cfg, rootDir: kbRoot, snapshotOut });
    if (!rest.includes("--no-watch")) {
      startLocalWatchers(db, cfg, kbRoot, tplPath, snapshotOut);
    }
  } else {
    console.log(USAGE);
    process.exitCode = 2;
  }
} catch (err) {
  if (
    err instanceof IngestLeaseBusyError ||
    err instanceof IngestLeaseLostError ||
    err instanceof KbReadOnlyRecoveryError
  ) {
    console.error(err.message);
    process.exitCode = 1;
  } else {
    throw err;
  }
}
