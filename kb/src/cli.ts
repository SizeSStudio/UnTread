import { join } from "node:path";
import { runBench } from "./bench.ts";
import { compactDb } from "./db.ts";
import { openKb } from "./index.ts";
import { runIngest } from "./ingest.ts";
import { startMcpServer } from "./mcp.ts";
import {
  browseTarget,
  getDocumentOutline,
  getMcpTelemetry,
  getOverview,
  getPeople,
  getRecentDocs,
  queryClaims,
  searchKb,
} from "./query.ts";
import { exportStandaloneHtml, startInspectorServer } from "./server.ts";
import { startLocalWatchers } from "./watch.ts";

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

const { configPath, cmd, rest } = parseArgs(process.argv.slice(2));
const { db, cfg, kbRoot } = openKb(configPath, { fallbackExample: true });
const tplPath = join(kbRoot, "ui", "inspector.html");
const snapshotOut = cfg.snapshotHtmlPath;
const mcpLogPath = cfg.mcpLogPath;

if (cmd === "ingest") {
  const st = await runIngest(db, cfg, kbRoot, {
    forceReindex: rest.includes("--force"),
    skipOnline: rest.includes("--skip-online"),
  });
  console.log("=== UnTread KB Ingest Complete ===");
  console.log(
    `Elapsed: ${st.elapsedMs} ms (skipped: ${st.incrementalSkipped}, updated: ${st.incrementalUpdated}, pruned: ${st.prunedVanished}, dup: ${st.duplicatesDetected}) | DB: ${cfg.dbPath}`,
  );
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
} else if (cmd === "people") {
  for (const p of getPeople(db, rest.join(" ") || undefined)) {
    console.log(`${p.name} (${p.id}, ${p.domain}) — ${p.summary}`);
  }
} else if (cmd === "outline") {
  console.log(getDocumentOutline(db, rest.join(" ")).markdown);
} else if (cmd === "overview") {
  const ov = getOverview(db, "owner", cfg.routingRules?.domainLabels);
  console.log(ov.markdown);
  console.log(`\n[Token Budget] L0 ~${ov.estTokens} tokens vs Flat Index ~${ov.flatIndexEstTokens} tokens (saves ${ov.savingsPct}%)`);
} else if (cmd === "recent") {
  const days = Number(rest[0] ?? 7);
  const r = getRecentDocs(db, { days, limit: 25 });
  console.log(r.markdown);
} else if (cmd === "browse") {
  const b = browseTarget(db, rest.join(" "));
  console.log(b.markdown);
} else if (cmd === "search") {
  const r = searchKb(db, rest.join(" "));
  console.log(`[${r.elapsedMs}ms] ${r.completeness}`);
  for (const [i, h] of r.hits.entries()) {
    console.log(`${i + 1}. [${h.domain}/${h.category}] ${h.title} (${h.artifact_id} #${h.chunk_id}) — ${h.heading}`);
  }
} else if (cmd === "claims") {
  for (const c of queryClaims(db, rest.join(" "), true)) {
    console.log(`[${String(c.status).toUpperCase().padEnd(8)}] ${c.topic} => ${String(c.text).slice(0, 100)}`);
  }
} else if (cmd === "bench") {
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
} else if (cmd === "mcp-logs") {
  const t = getMcpTelemetry(db);
  console.log(JSON.stringify(t.summary, null, 2));
  for (const row of t.recent.slice(0, 15)) {
    console.log(
      `${row.ts} [${row.client}] ${row.tool} ${row.args_json} -> hits=${row.hit_count}, saved=${row.saved_tokens} tok, ${row.latency_ms}ms`,
    );
  }
} else if (cmd === "mcp") {
  startMcpServer(db, mcpLogPath, { domainLabels: cfg.routingRules?.domainLabels });
} else if (cmd === "compact") {
  compactDb(db);
  console.log(`Compacted & vacuumed SQLite DB: ${cfg.dbPath}`);
} else if (cmd === "export-ui") {
  exportStandaloneHtml(db, tplPath, snapshotOut, cfg);
  console.log(`Exported standalone console: ${snapshotOut}`);
} else if (cmd === "serve") {
  const port = Number(rest.find((x) => /^\d+$/.test(x)) ?? 7842);
  // Both startInspectorServer and startLocalWatchers share `db` and coordinate writes/ingests via per-db mutexes in db.ts.
  startInspectorServer(db, tplPath, port, { cfg, rootDir: kbRoot, snapshotOut });
  if (!rest.includes("--no-watch")) {
    startLocalWatchers(db, cfg, kbRoot, tplPath, snapshotOut);
  }
} else {
  console.log(
    "Usage: node src/cli.ts [--config <path>] <ingest|overview|recent|browse|search|claims|bench|people|outline|mcp|mcp-logs|compact|export-ui|serve>",
  );
}
