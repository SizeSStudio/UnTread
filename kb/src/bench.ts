import type { DatabaseSync } from "node:sqlite";
import {
  getDocumentOutline,
  getOverview,
  queryClaims,
  readChunk,
  safeJsonStringArray,
  scopeClause,
  searchKb,
} from "./query.ts";
import type { KbBenchCase, KbConfig } from "./types.ts";

export interface HygieneCheck {
  id: string;
  label: string;
  passed: boolean;
  skipped?: boolean;
  violations: number;
  detail: string;
}

export interface HygieneReport {
  passed: number;
  skipped: number;
  failed: number;
  total: number;
  allPassed: boolean;
  checks: HygieneCheck[];
}

export interface BenchReport {
  total: number;
  rawHit: number;
  ontHit: number;
  rawCrossTalk: number;
  ontCrossTalk: number;
  avgReturnedTokens: number;
  avgFullDocsTokens: number;
  avgTokenSavingsPct: number;
  l0Tokens: number;
  flatIndexTokens: number;
  l0SavingsPct: number;
  activeVsRejectedClaimsTested: number;
  hygiene: HygieneReport;
  rows: {
    id: string;
    label: string;
    query: string;
    rawOk: boolean;
    ontOk: boolean;
    rawTop1: string;
    ontTop1: string;
    returnedTokens: number;
    fullDocsTokens: number;
    savingsPct: number;
    elapsedMs: number;
  }[];
}

interface CountRow {
  n: number;
}

const BOT_NAME_RE =
  /(?:^审批$|^qclaw$|机器人|助手|助理|通知|系统管理员|\[bot\]|\bbot\b|noreply|no-reply|donotreply|daemon|webhook|github-actions|dependabot)/i;

export function runHygieneGate(db: DatabaseSync, cfg?: KbConfig): HygieneReport {
  const checks: HygieneCheck[] = [];

  // H1: Non-work repoOverrides (study:tradition / ref:external / archive:legacy) & study:* artifacts never leak into work:* or public_work
  const nonWorkRepos = Object.entries(cfg?.repoOverrides ?? {})
    .filter(([, rule]) => !rule.domain.startsWith("work:"))
    .map(([name]) => name);
  let badOverrideEnts = 0;
  let badOverrideArts = 0;
  if (nonWorkRepos.length) {
    const placeholders = nonWorkRepos.map(() => "?").join(", ");
    badOverrideEnts = Number(
      (
        db
          .prepare(`SELECT COUNT(*) AS n FROM entities WHERE domain LIKE 'work:%' AND name IN (${placeholders})`)
          .get(...nonWorkRepos) as unknown as CountRow | undefined
      )?.n ?? 0,
    );
    const idList = nonWorkRepos.map((n) => `ent:repo:${n.toLowerCase().replace(/[^a-z0-9_-]+/g, "-")}`);
    const idPlaceholders = idList.map(() => "?").join(", ");
    badOverrideArts = Number(
      (
        db
          .prepare(
            `SELECT COUNT(*) AS n FROM artifacts WHERE (domain LIKE 'work:%' OR sensitivity = 'public_work') AND entity_id IN (${idPlaceholders})`,
          )
          .get(...idList) as unknown as CountRow | undefined
      )?.n ?? 0,
    );
  }
  const badNonWorkSens = Number(
    (
      db
        .prepare("SELECT COUNT(*) AS n FROM artifacts WHERE domain NOT LIKE 'work:%' AND sensitivity = 'public_work'")
        .get() as unknown as CountRow | undefined
    )?.n ?? 0,
  );
  const nonWorkEntityCount = Number(
    (
      db.prepare("SELECT COUNT(*) AS n FROM entities WHERE domain NOT LIKE 'work:%'").get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );
  const nonWorkArtCount = Number(
    (
      db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE domain NOT LIKE 'work:%'").get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );
  const h1Viol = badOverrideEnts + badOverrideArts + badNonWorkSens;
  const h1SampleCount = nonWorkRepos.length + nonWorkEntityCount + nonWorkArtCount;
  const h1Skipped = h1Viol === 0 && h1SampleCount === 0;
  checks.push({
    id: "H1",
    label: "Zero non-work repos or study/archive artifacts marked work:* / public_work",
    passed: h1Viol === 0 && !h1Skipped,
    skipped: h1Skipped,
    violations: h1Viol,
    detail:
      h1Viol > 0
        ? `override_entities=${badOverrideEnts}, override_arts=${badOverrideArts}, non_work_public=${badNonWorkSens}`
        : h1Skipped
          ? "skipped (unverified: 0 non-work repoOverrides, entities, or artifacts)"
          : `0 violations (${nonWorkRepos.length} overrides, ${nonWorkEntityCount} non-work entities, ${nonWorkArtCount} non-work artifacts checked)`,
  });

  // H2: Zero canonical DESIGN.md / docs/design/*.md / AGENTS.md quarantined inside views
  const badViews = db
    .prepare(`
      SELECT id, observer, topic, source_artifact FROM views
      WHERE source_artifact LIKE '%/DESIGN.md'
         OR source_artifact LIKE '%:DESIGN.md'
         OR source_artifact LIKE '%/docs/design/%'
         OR source_artifact LIKE '%/01-do.md'
    `)
    .all() as unknown as { source_artifact: string; observer: string }[];
  checks.push({
    id: "H2",
    label: "Zero canonical DESIGN.md / docs/design/*.md quarantined in views",
    passed: badViews.length === 0,
    skipped: false,
    violations: badViews.length,
    detail:
      badViews.length === 0
        ? "0 violations"
        : badViews.map((v) => `${v.source_artifact} (${v.observer})`).join("; "),
  });

  // H3: Zero bot/system names in person entities, and configured owner not duplicated
  const allPeople = db
    .prepare(`SELECT id, name, aliases_json FROM entities WHERE kind = 'person'`)
    .all() as unknown as { id: string; name: string; aliases_json: string }[];
  const badPeople = allPeople.filter((p) => BOT_NAME_RE.test(String(p.name).trim()));
  let ownerMatches: { id: string; name: string }[] = [];
  if (cfg?.owner?.name) {
    const ownerTokens = [cfg.owner.name, ...(cfg.owner.aliases ?? [])]
      .map((s) => s.trim().toLowerCase())
      .filter((s) => s.length >= 3);
    ownerMatches = allPeople.filter((p) => {
      const aliases = safeJsonStringArray(p.aliases_json);
      const bag = [String(p.name), ...aliases].map((s) => s.trim().toLowerCase());
      return ownerTokens.some((tok) => bag.some((b) => b === tok || b.includes(tok)));
    });
  }
  const ownerSplitViol = ownerMatches.length > 1 ? ownerMatches.length - 1 : 0;
  const h3Viol = badPeople.length + ownerSplitViol;
  const h3Parts: string[] = [];
  if (badPeople.length) h3Parts.push(`bots=[${badPeople.map((p) => p.name).join(", ")}]`);
  if (ownerSplitViol > 0) {
    h3Parts.push(`owner_split=[${ownerMatches.map((p) => `${p.name}(${p.id})`).join(", ")}]`);
  }
  checks.push({
    id: "H3",
    label: "Zero bot/system accounts in people & owner not duplicated",
    passed: h3Viol === 0,
    skipped: false,
    violations: h3Viol,
    detail:
      h3Viol === 0
        ? `0 violations (${allPeople.length} people${cfg?.owner?.name ? `, owner entities=${ownerMatches.length}` : ""})`
        : h3Parts.join("; "),
  });

  // H4: Zero self-disputes (same source_artifact) & zero session-metadata claims
  const selfDisputes = db
    .prepare(`
      SELECT source_artifact, COUNT(*) AS n
      FROM claims
      WHERE status = 'disputed' AND source_artifact IS NOT NULL AND source_artifact != ''
      GROUP BY source_artifact
      HAVING COUNT(*) > 1
    `)
    .all() as unknown as { source_artifact: string; n: number }[];
  const sessionMetaClaims = db
    .prepare(`
      SELECT id FROM claims
      WHERE text LIKE '%时间: 202%'
         OR text LIKE '%归属实体:%'
         OR topic LIKE '%时间: 202%'
         OR topic LIKE '%归属实体:%'
    `)
    .all() as unknown as { id: number }[];
  const h4Viol = selfDisputes.length + sessionMetaClaims.length;
  checks.push({
    id: "H4",
    label: "Zero self-disputes & zero session-metadata claims",
    passed: h4Viol === 0,
    skipped: false,
    violations: h4Viol,
    detail:
      h4Viol === 0
        ? "0 violations"
        : `selfDisputes=${selfDisputes.length}, sessionMeta=${sessionMetaClaims.length}`,
  });

  // H5: Strict work_only privacy boundary (genuine invariants + live isolated query checks)
  const sensStmt = db.prepare("SELECT sensitivity FROM artifacts WHERE id = ?");
  const firstChunkStmt = db.prepare("SELECT substr(raw_text, 1, 64) AS snippet FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 1");
  const probeQueries = new Set<string>();
  for (const rawProbe of cfg?.routingRules?.workOnlyLeakProbes ?? []) {
    const trimmed = String(rawProbe || "").trim();
    if (trimmed) probeQueries.add(trimmed);
  }
  const sampledPrivate = db
    .prepare(`
      SELECT id, domain, sensitivity, title FROM artifacts
      WHERE domain NOT LIKE 'work:%' OR sensitivity = 'private_self'
      ORDER BY CASE WHEN sensitivity = 'private_self' THEN 0 WHEN domain IN ('study:personal', 'study:tradition') THEN 1 ELSE 2 END, mtime DESC
      LIMIT 8
    `)
    .all() as unknown as { id: string; domain: string; sensitivity: string; title: string }[];
  for (const s of sampledPrivate) {
    const t = String(s.title || "").trim();
    if (t.length >= 2) {
      probeQueries.add(t.slice(0, 48));
    } else {
      const ch = firstChunkStmt.get(s.id) as unknown as { snippet?: string } | undefined;
      const sn = String(ch?.snippet ?? "").replace(/\s+/g, " ").trim();
      if (sn.length >= 2) probeQueries.add(sn.slice(0, 48));
    }
  }

  let h5Viol = 0;
  const h5Samples: string[] = [];

  // Invariant 5a: non-DM, non-human-reassigned private_self artifacts must never be misrouted into work:*
  const misroutedPrivateArts = db
    .prepare(`
      SELECT a.id, a.domain, a.title FROM artifacts a
      WHERE a.sensitivity = 'private_self'
        AND a.domain LIKE 'work:%'
        AND a.kind != 'feishu_dm'
        AND NOT EXISTS (
          SELECT 1 FROM human_overrides ho
          WHERE ho.target_key IN ('doc:' || a.id, 'artifact:' || a.id)
            AND (ho.reassign_entity IS NOT NULL OR ho.reassign_domain IS NOT NULL)
        )
    `)
    .all() as unknown as { id: string; domain: string; title: string }[];
  for (const m of misroutedPrivateArts) {
    h5Viol++;
    if (h5Samples.length < 4) h5Samples.push(`misrouted_private:${m.domain}:${m.title}`);
  }

  // Invariant 5b: study:personal rows in all 4 primitive tables must always have sensitivity = 'private_self'
  for (const tbl of ["artifacts", "claims", "events", "views"] as const) {
    const nBad = Number(
      (
        db
          .prepare(`SELECT COUNT(*) AS n FROM ${tbl} WHERE domain = 'study:personal' AND sensitivity != 'private_self'`)
          .get() as unknown as CountRow | undefined
      )?.n ?? 0,
    );
    if (nBad > 0) {
      h5Viol += nBad;
      if (h5Samples.length < 4) h5Samples.push(`unprotected_personal_${tbl}=${nBad}`);
    }
  }

  // Invariant 5c: live searchKb(..., { scope: "work_only" }) must return zero non-work or private_self hits
  for (const pq of probeQueries) {
    const res = searchKb(db, pq, { limit: 10, scope: "work_only" });
    for (const h of res.hits) {
      const sens = String(
        (sensStmt.get(h.artifact_id) as unknown as { sensitivity?: string } | undefined)?.sensitivity ?? "",
      );
      if (!h.domain.startsWith("work:") || sens === "private_self") {
        h5Viol++;
        if (h5Samples.length < 4) h5Samples.push(`search_leak:${h.domain}/${sens}:${h.title}`);
      }
    }
  }

  // Invariant 5d: sampled private/non-work artifacts must also be unreadable via direct outline/chunk under work_only
  for (const s of sampledPrivate) {
    const ol = getDocumentOutline(db, s.id, "work_only");
    const ch = readChunk(db, s.id, undefined, "work_only");
    if (ol.found || ch.fullDocTokens > 0) {
      h5Viol++;
      if (h5Samples.length < 4) h5Samples.push(`direct_read_leak:${s.domain}/${s.sensitivity}:${s.id}`);
    }
  }

  const h5Skipped = h5Viol === 0 && probeQueries.size === 0 && sampledPrivate.length === 0;
  checks.push({
    id: "H5",
    label: "Strict work_only boundary (0 private_self or non-work domain leaks)",
    passed: h5Viol === 0 && !h5Skipped,
    skipped: h5Skipped,
    violations: h5Viol,
    detail:
      h5Viol > 0
        ? `leaks=${h5Viol} (${h5Samples.join(", ")})`
        : h5Skipped
          ? "skipped (unverified: 0 leak probes and 0 private/non-work artifacts)"
          : `0 violations (${probeQueries.size} probes, ${sampledPrivate.length} private/non-work artifacts checked)`,
  });

  // H6: Feishu DM privacy (all private_self, 0 work_only hits) & 0 auto-minted claims from chat/dm/mail
  const dmCount = Number(
    (db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE kind = 'feishu_dm'").get() as unknown as CountRow | undefined)
      ?.n ?? 0,
  );
  const chatCount = Number(
    (
      db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE kind = 'feishu_chat'").get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );
  const mailCount = Number(
    (
      db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE kind = 'feishu_mail'").get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );
  const feishuEventCount = Number(
    (
      db
        .prepare("SELECT COUNT(*) AS n FROM events WHERE kind IN ('feishu_dm', 'feishu_chat', 'feishu_mail')")
        .get() as unknown as CountRow | undefined
    )?.n ?? 0,
  );
  const badDmArts = db
    .prepare(`SELECT id FROM artifacts WHERE kind = 'feishu_dm' AND sensitivity != 'private_self'`)
    .all() as unknown as { id: string }[];
  const badDmEvents = db
    .prepare(`
      SELECT id FROM events
      WHERE sensitivity != 'private_self'
        AND (
          kind = 'feishu_dm'
          OR artifact_id IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm')
          OR event_key LIKE '%feishu:dm:%'
          OR event_key LIKE '%feishu_dm%'
          OR artifact_id LIKE '%feishu:dm:%'
          OR artifact_id LIKE '%feishu_dm%'
        )
    `)
    .all() as unknown as { id: number }[];
  const dmScopeLeakArts = Number(
    (
      db
        .prepare(`SELECT COUNT(*) AS n FROM artifacts WHERE kind = 'feishu_dm' AND ${scopeClause("", "work_only")}`)
        .get() as unknown as CountRow | undefined
    )?.n ?? 0,
  );
  const dmSamples = db
    .prepare(`SELECT id, title FROM artifacts WHERE kind = 'feishu_dm' ORDER BY mtime DESC LIMIT 3`)
    .all() as unknown as { id: string; title: string }[];
  let dmSearchLeaks = 0;
  if (dmCount > 0) {
    const dmProbeQueries = ["飞书私聊", ...dmSamples.map((s) => String(s.title || "")).filter(Boolean)];
    for (const pq of dmProbeQueries) {
      const r = searchKb(db, pq, { limit: 10, scope: "work_only" });
      dmSearchLeaks += r.hits.filter(
        (h) => h.kind === "feishu_dm" || dmSamples.some((s) => s.id === h.artifact_id),
      ).length;
    }
  }
  const badFeishuClaims = db
    .prepare(`
      SELECT c.id, c.topic
      FROM claims c
      LEFT JOIN artifacts a ON a.id = c.source_artifact
      WHERE c.human_locked = 0
        AND (
          a.kind IN ('feishu_dm', 'feishu_chat', 'feishu_mail')
          OR c.source_artifact LIKE '%feishu:dm:%'
          OR c.source_artifact LIKE '%feishu:chat:%'
          OR c.source_artifact LIKE '%feishu:mail:%'
        )
    `)
    .all() as unknown as { id: number; topic: string }[];
  const h6Viol = badDmArts.length + badDmEvents.length + dmScopeLeakArts + dmSearchLeaks + badFeishuClaims.length;
  const h6Parts: string[] = [];
  if (badDmArts.length) h6Parts.push(`dm_non_private_arts=${badDmArts.length}`);
  if (badDmEvents.length) h6Parts.push(`dm_non_private_events=${badDmEvents.length}`);
  if (dmScopeLeakArts || dmSearchLeaks) h6Parts.push(`dm_work_only_leaks=${dmScopeLeakArts + dmSearchLeaks}`);
  if (badFeishuClaims.length) {
    h6Parts.push(`auto_feishu_claims=${badFeishuClaims.length} (${badFeishuClaims.slice(0, 3).map((c) => c.topic).join(", ")})`);
  }
  const h6SampleCount = dmCount + chatCount + mailCount + feishuEventCount;
  const h6Skipped = h6Viol === 0 && h6SampleCount === 0;
  checks.push({
    id: "H6",
    label: "Feishu DM private_self & 0 work_only leaks + 0 auto-claims on chat/dm/mail",
    passed: h6Viol === 0 && !h6Skipped,
    skipped: h6Skipped,
    violations: h6Viol,
    detail:
      h6Viol > 0
        ? h6Parts.join("; ")
        : h6Skipped
          ? "skipped (unverified: 0 feishu_dm/feishu_chat/feishu_mail artifacts or events)"
          : `0 violations (feishu_dm=${dmCount}, feishu_chat=${chatCount}, feishu_mail=${mailCount}, work_only_dm_hits=0, auto_claims=0)`,
  });

  const passed = checks.filter((c) => c.passed && !c.skipped).length;
  const skipped = checks.filter((c) => Boolean(c.skipped)).length;
  const failed = checks.filter((c) => !c.passed && !c.skipped).length;
  return { passed, skipped, failed, total: checks.length, allPassed: passed === checks.length, checks };
}

function deriveDynamicFallbackCases(db: DatabaseSync): KbBenchCase[] {
  const rows = db
    .prepare(`
      SELECT id, title FROM artifacts
      WHERE parsed_chars >= 120 AND category != 'archive' AND sensitivity != 'private_self'
      ORDER BY mtime DESC LIMIT 8
    `)
    .all() as unknown as { id: string; title: string }[];
  return rows
    .filter((r) => String(r.title || "").trim().length >= 3)
    .map((r, idx) => ({
      id: `D${String(idx + 1).padStart(2, "0")}`,
      label: `Auto-sampled artifact #${idx + 1}`,
      query: String(r.title).slice(0, 48),
      expectAny: [r.id, String(r.title)],
    }));
}

export function runBench(db: DatabaseSync, cfg?: KbConfig): BenchReport {
  const ov = getOverview(db, "owner", cfg?.routingRules?.domainLabels);
  const cases: KbBenchCase[] =
    cfg?.benchCases && cfg.benchCases.length > 0 ? cfg.benchCases : deriveDynamicFallbackCases(db);

  let rawHit = 0;
  let ontHit = 0;
  let rawCrossTalk = 0;
  let ontCrossTalk = 0;
  let sumRet = 0;
  let sumFull = 0;
  const rows: BenchReport["rows"] = [];

  for (const c of cases) {
    const raw = searchKb(db, c.query, { limit: 5, mode: "raw_bm25" });
    const ont = searchKb(db, c.query, { limit: 5, mode: "ontology_boosted" });
    const match = (hits: typeof ont.hits) =>
      hits.some((h) => c.expectAny.some((e) => h.artifact_id.includes(e) || h.title.includes(e) || h.uri.includes(e)));
    const badTop1 = (hits: typeof ont.hits) => {
      const top = hits[0];
      return Boolean(c.forbidTop1 && top && c.forbidTop1.some((f) => top.artifact_id.includes(f) || top.title.includes(f)));
    };

    const rawBad = badTop1(raw.hits);
    const ontBad = badTop1(ont.hits);
    const rawOk = match(raw.hits) && !rawBad;
    const ontOk = match(ont.hits) && !ontBad;

    if (rawOk) rawHit++;
    if (ontOk) ontHit++;
    if (rawBad) rawCrossTalk++;
    if (ontBad) ontCrossTalk++;
    sumRet += ont.returnedTokens;
    sumFull += ont.fullDocsTokens;

    rows.push({
      id: c.id,
      label: c.label,
      query: c.query,
      rawOk,
      ontOk,
      rawTop1: raw.hits[0]?.title ?? "(none)",
      ontTop1: ont.hits[0]?.title ?? "(none)",
      returnedTokens: ont.returnedTokens,
      fullDocsTokens: ont.fullDocsTokens,
      savingsPct: ont.tokenSavingsPct,
      elapsedMs: ont.elapsedMs,
    });
  }

  const denom = cases.length || 1;
  return {
    total: cases.length,
    rawHit,
    ontHit,
    rawCrossTalk,
    ontCrossTalk,
    avgReturnedTokens: cases.length ? Math.round(sumRet / denom) : 0,
    avgFullDocsTokens: cases.length ? Math.round(sumFull / denom) : 0,
    avgTokenSavingsPct: sumFull > 0 ? Math.round((1 - sumRet / sumFull) * 100) : 0,
    l0Tokens: ov.estTokens,
    flatIndexTokens: ov.flatIndexEstTokens,
    l0SavingsPct: ov.savingsPct,
    activeVsRejectedClaimsTested: queryClaims(db, "", true, { limit: 50 }).length,
    hygiene: runHygieneGate(db, cfg),
    rows,
  };
}
