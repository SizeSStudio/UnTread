import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import type { DatabaseSync } from "node:sqlite";
import {
  dispatchKbTool,
  KB_TOOLS,
  openDb,
  openKb,
  runIngest,
  saveHumanOverride,
  syncSensitivityByDomain,
} from "../src/index.ts";
import { cjkTokenize } from "../src/tokenize.ts";
import type { AccessScope, KbConfig, KbToolName } from "../src/types.ts";

const tempRoots: string[] = [];
function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempRoots.push(dir);
  return dir;
}

after(() => {
  for (const dir of tempRoots) {
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      // ignore cleanup errors
    }
  }
});

// Distinct synthetic canaries per domain/sensitivity so any leak is immediately detectable.
const CANARY = {
  workDoc: "WORK_GATEWAY_SPEC_101",
  workClaim: "WORK_CLAIM_CANARY_102",
  workEvent: "WORK_EVENT_CANARY_103",
  workView: "WORK_VIEW_CANARY_104",
  workPerson: "Lin Workmate",
  workEntity: "Helios Gateway",

  studyDoc: "STUDY_AI_PAPER_201",
  studyClaim: "STUDY_CLAIM_CANARY_202",
  studyEvent: "STUDY_EVENT_CANARY_203",
  studyView: "STUDY_VIEW_CANARY_204",
  studyPerson: "Sam Scholar",
  studyEntity: "Neural Notebook",

  privateDoc: "PRIVATE_DIARY_SECRET_301",
  privateClaim: "PRIVATE_CLAIM_SECRET_302",
  privateEvent: "PRIVATE_EVENT_SECRET_303",
  privateView: "PRIVATE_VIEW_SECRET_304",
  privatePerson: "Morgan Confidant",
  privateEntity: "Private Sanctuary",

  dmDoc: "DM_PRIVATE_TOKEN_401",
  dmEvent: "DM_EVENT_SECRET_402",
} as const;

interface SeededIds {
  workArtId: string;
  studyArtId: string;
  privateArtId: string;
  dmArtId: string;
  workChunkId: number;
  studyChunkId: number;
  privateChunkId: number;
  dmChunkId: number;
  privateClaimId: number;
}

function seedMultiTierDb(db: DatabaseSync): SeededIds {
  const now = Date.now();
  const insEnt = db.prepare(
    "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at) VALUES (?, ?, ?, ?, ?, ?, '{}', 'seed', '2026-06-01T00:00:00Z')",
  );
  insEnt.run("ent:repo:helios", "repo", "work:main", CANARY.workEntity, "Work gateway repository", JSON.stringify(["Helios"]));
  insEnt.run("ent:person:lin-workmate", "person", "work:main", CANARY.workPerson, "Work collaborator", JSON.stringify(["Lin"]));

  insEnt.run("ent:topic:neural", "topic", "study:ai", CANARY.studyEntity, "Personal AI study notes", JSON.stringify(["Neural"]));
  insEnt.run("ent:person:sam-scholar", "person", "study:ai", CANARY.studyPerson, "Study peer", JSON.stringify(["Sam"]));

  insEnt.run("ent:proj:sanctuary", "project", "study:personal", CANARY.privateEntity, "Private reflection space", JSON.stringify(["Sanctuary"]));
  insEnt.run("ent:person:morgan-confidant", "person", "study:personal", CANARY.privatePerson, "Private contact", JSON.stringify(["Morgan"]));

  const insArt = db.prepare(`
    INSERT INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes, parsed_chars, headings_json, sensitivity)
    VALUES (?, ?, ?, ?, ?, 'test', ?, ?, ?, ?, 400, 400, ?, ?)
  `);
  const workArtId = "art:work:helios-spec";
  const studyArtId = "art:study:neural-note";
  const privateArtId = "art:private:sanctuary-diary";
  const dmArtId = "art:online:feishu:dm:dm99";

  insArt.run(
    workArtId,
    "markdown",
    "repo_doc",
    "work:main",
    "ent:repo:helios",
    "/tmp/fictional/work/helios.md",
    `Helios Spec ${CANARY.workDoc}`,
    `Summary for ${CANARY.workDoc}`,
    now - 1000,
    JSON.stringify(["Overview", "Protocol"]),
    "public_work",
  );
  insArt.run(
    studyArtId,
    "markdown",
    "wiki_note",
    "study:ai",
    "ent:topic:neural",
    "/tmp/fictional/study/neural.md",
    `Neural Notes ${CANARY.studyDoc}`,
    `Summary for ${CANARY.studyDoc}`,
    now - 2000,
    JSON.stringify(["Reading Notes"]),
    "standard",
  );
  insArt.run(
    privateArtId,
    "markdown",
    "wiki_note",
    "study:personal",
    "ent:proj:sanctuary",
    "/tmp/fictional/personal/diary.md",
    `Diary ${CANARY.privateDoc}`,
    `Summary for ${CANARY.privateDoc}`,
    now - 3000,
    JSON.stringify(["Private Log"]),
    "private_self",
  );
  // Feishu DM lives under work:main domain yet MUST remain private_self
  insArt.run(
    dmArtId,
    "feishu_dm",
    "online_source",
    "work:main",
    "ent:repo:helios",
    "feishu://dm/dm99",
    `Direct Message ${CANARY.dmDoc}`,
    `Private DM ${CANARY.dmDoc}`,
    now - 4000,
    JSON.stringify(["DM Thread"]),
    "private_self",
  );

  const insChunk = db.prepare(
    "INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens) VALUES (?, ?, ?, 0, ?, ?, 60)",
  );
  const insFts = db.prepare("INSERT INTO chunks_fts(rowid, heading_tok, body_tok) VALUES (?, ?, ?)");
  const addChunk = (aid: string, domain: string, entId: string, heading: string, body: string): number => {
    const r = insChunk.run(aid, domain, entId, heading, body);
    const cid = Number(r.lastInsertRowid);
    insFts.run(cid, cjkTokenize(heading), cjkTokenize(body));
    return cid;
  };

  // Include shared keyword "SHARED_PROBE_KEYWORD" across all 4 docs to test search isolation directly
  const workChunkId = addChunk(
    workArtId,
    "work:main",
    "ent:repo:helios",
    "Overview",
    `SHARED_PROBE_KEYWORD ${CANARY.workDoc} architecture details for Helios Gateway.`,
  );
  const studyChunkId = addChunk(
    studyArtId,
    "study:ai",
    "ent:topic:neural",
    "Reading Notes",
    `SHARED_PROBE_KEYWORD ${CANARY.studyDoc} personal study summary on neural indexing.`,
  );
  const privateChunkId = addChunk(
    privateArtId,
    "study:personal",
    "ent:proj:sanctuary",
    "Private Log",
    `SHARED_PROBE_KEYWORD ${CANARY.privateDoc} confidential personal reflection.`,
  );
  const dmChunkId = addChunk(
    dmArtId,
    "work:main",
    "ent:repo:helios",
    "DM Thread",
    `SHARED_PROBE_KEYWORD ${CANARY.dmDoc} private one-on-one chat message.`,
  );

  // Claims in all 3 tiers (plus a shared topic keyword "SHARED_TOPIC")
  const insClaim = db.prepare(`
    INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, source_artifact, doc_date, sensitivity)
    VALUES (?, ?, ?, ?, ?, 'active', ?, '2026-06-01', ?)
  `);
  insClaim.run("ck:work:1", "work:main", "ent:repo:helios", "SHARED_TOPIC Work", CANARY.workClaim, workArtId, "public_work");
  insClaim.run("ck:study:1", "study:ai", "ent:topic:neural", "SHARED_TOPIC Study", CANARY.studyClaim, studyArtId, "standard");
  const privClaimRes = insClaim.run(
    "ck:priv:1",
    "study:personal",
    "ent:proj:sanctuary",
    "SHARED_TOPIC Private",
    CANARY.privateClaim,
    privateArtId,
    "private_self",
  );
  const privateClaimId = Number(privClaimRes.lastInsertRowid);

  // Events in all tiers
  const insEv = db.prepare(`
    INSERT INTO events(event_key, kind, domain, entity_id, ts, agent, summary, artifact_id, decision_cues, sensitivity)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, ?)
  `);
  insEv.run("ev:work:1", "decision", "work:main", "ent:repo:helios", "2026-06-01 10:00", "human", CANARY.workEvent, workArtId, "public_work");
  insEv.run("ev:study:1", "decision", "study:ai", "ent:topic:neural", "2026-06-01 11:00", "human", CANARY.studyEvent, studyArtId, "standard");
  insEv.run("ev:priv:1", "decision", "study:personal", "ent:proj:sanctuary", "2026-06-01 12:00", "human", CANARY.privateEvent, privateArtId, "private_self");
  insEv.run("ev:dm:1", "feishu_dm", "work:main", "ent:repo:helios", "2026-06-01 13:00", "feishu", CANARY.dmEvent, dmArtId, "private_self");

  // Views in all 3 tiers
  const insView = db.prepare(`
    INSERT INTO views(view_key, domain, entity_id, observer, topic, text, source_artifact, sensitivity)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
  `);
  insView.run("vw:work:1", "work:main", "ent:repo:helios", "reviewer-work", "SHARED_VIEW Work", CANARY.workView, workArtId, "public_work");
  insView.run("vw:study:1", "study:ai", "ent:topic:neural", "reviewer-study", "SHARED_VIEW Study", CANARY.studyView, studyArtId, "standard");
  insView.run("vw:priv:1", "study:personal", "ent:proj:sanctuary", "reviewer-priv", "SHARED_VIEW Private", CANARY.privateView, privateArtId, "private_self");

  // Graph edges linking work person/doc to private entities & private docs (cross-boundary edge leakage test!)
  const insEdge = db.prepare("INSERT OR REPLACE INTO graph_edges(src, dst, rel, weight) VALUES (?, ?, ?, 1.0)");
  insEdge.run("ent:person:lin-workmate", "ent:repo:helios", "collaborates_on");
  insEdge.run("ent:person:lin-workmate", "ent:proj:sanctuary", "collaborates_on");
  insEdge.run("ent:person:lin-workmate", privateArtId, "collaborates_on");
  insEdge.run("ent:person:lin-workmate", dmArtId, "collaborates_on");
  insEdge.run("ent:person:sam-scholar", "ent:topic:neural", "collaborates_on");
  insEdge.run("ent:person:morgan-confidant", "ent:proj:sanctuary", "collaborates_on");
  insEdge.run(workArtId, privateArtId, "links_to");
  insEdge.run(workArtId, studyArtId, "links_to");
  insEdge.run(workArtId, dmArtId, "links_to");

  syncSensitivityByDomain(db);

  return {
    workArtId,
    studyArtId,
    privateArtId,
    dmArtId,
    workChunkId,
    studyChunkId,
    privateChunkId,
    dmChunkId,
    privateClaimId,
  };
}

const NON_WORK_SECRETS = [
  CANARY.studyDoc,
  CANARY.studyClaim,
  CANARY.studyEvent,
  CANARY.studyView,
  CANARY.studyPerson,
  CANARY.studyEntity,
  CANARY.privateDoc,
  CANARY.privateClaim,
  CANARY.privateEvent,
  CANARY.privateView,
  CANARY.privatePerson,
  CANARY.privateEntity,
  CANARY.dmDoc,
  CANARY.dmEvent,
  "study:ai",
  "study:personal",
];

const PRIVATE_ONLY_SECRETS = [
  CANARY.privateDoc,
  CANARY.privateClaim,
  CANARY.privateEvent,
  CANARY.privateView,
  CANARY.privatePerson,
  CANARY.privateEntity,
  CANARY.dmDoc,
  CANARY.dmEvent,
  "study:personal",
];

function assertNoForbiddenStrings(label: string, payload: string, forbidden: readonly string[]): void {
  for (const s of forbidden) {
    assert.ok(!payload.includes(s), `[${label}] leaked forbidden token ${JSON.stringify(s)} in output:\n${payload}`);
  }
}

describe("kb privacy scope isolation across all 11 read-only tools", () => {
  it("work_only blocks every personal/study/private/DM doc, chunk, claim, event, view, entity, and person across all 11 KB_TOOLS", () => {
    const db = openDb(":memory:");
    try {
      const ids = seedMultiTierDb(db);

      const calls: { tool: KbToolName; args: Record<string, unknown>; label: string }[] = [
        { tool: "kb_overview", args: { rows: true }, label: "kb_overview" },
        { tool: "kb_recent", args: { days: 30, rows: true }, label: "kb_recent" },
        { tool: "kb_timeline", args: { limit: 50, rows: true }, label: "kb_timeline" },
        { tool: "kb_browse", args: { target: "ent:repo:helios" }, label: "kb_browse(work entity)" },
        { tool: "kb_browse", args: { target: "ent:topic:neural" }, label: "kb_browse(study entity)" },
        { tool: "kb_browse", args: { target: "ent:proj:sanctuary" }, label: "kb_browse(private entity)" },
        { tool: "kb_browse", args: { target: "study:personal" }, label: "kb_browse(study:personal domain)" },
        { tool: "kb_search", args: { query: "SHARED_PROBE_KEYWORD", limit: 20 }, label: "kb_search(shared)" },
        { tool: "kb_search", args: { query: CANARY.privateDoc, scope: "owner" }, label: "kb_search(widen attempt private)" },
        { tool: "kb_search", args: { query: CANARY.dmDoc, scope: "owner" }, label: "kb_search(widen attempt dm)" },
        { tool: "kb_search", args: { query: CANARY.studyDoc, scope: "non_sensitive" }, label: "kb_search(widen attempt study)" },
        { tool: "kb_outline", args: { artifact_id: ids.workArtId }, label: "kb_outline(work)" },
        { tool: "kb_outline", args: { artifact_id: ids.studyArtId }, label: "kb_outline(study)" },
        { tool: "kb_outline", args: { artifact_id: ids.privateArtId }, label: "kb_outline(private)" },
        { tool: "kb_outline", args: { artifact_id: ids.dmArtId }, label: "kb_outline(dm)" },
        { tool: "kb_read_chunk", args: { artifact_id: ids.workArtId, chunk_id: ids.workChunkId }, label: "kb_read_chunk(work)" },
        { tool: "kb_read_chunk", args: { artifact_id: ids.studyArtId, chunk_id: ids.studyChunkId }, label: "kb_read_chunk(study)" },
        { tool: "kb_read_chunk", args: { artifact_id: ids.privateArtId, chunk_id: ids.privateChunkId }, label: "kb_read_chunk(private)" },
        { tool: "kb_read_chunk", args: { artifact_id: ids.dmArtId, chunk_id: ids.dmChunkId }, label: "kb_read_chunk(dm)" },
        { tool: "kb_claims", args: { topic: "", rows: true }, label: "kb_claims(all)" },
        { tool: "kb_people", args: {}, label: "kb_people(all)" },
        { tool: "kb_people", args: { query: "Morgan" }, label: "kb_people(private query)" },
        { tool: "kb_views", args: {}, label: "kb_views(all)" },
        { tool: "kb_evidence_bundle", args: { entity_id: "ent:repo:helios" }, label: "kb_evidence_bundle(work)" },
        { tool: "kb_evidence_bundle", args: { entity_id: "ent:proj:sanctuary" }, label: "kb_evidence_bundle(private)" },
      ];

      // Ensure all 11 tools in KB_TOOLS are tested
      const testedTools = new Set(calls.map((c) => c.tool));
      assert.deepEqual([...testedTools].sort(), [...KB_TOOLS].sort());

      for (const c of calls) {
        const res = dispatchKbTool(db, c.tool, c.args, { scope: "work_only", readOnly: true });
        assert.equal(res.ok, true, `${c.label} should succeed`);
        assert.equal(res.scope, "work_only", `${c.label} must enforce work_only ceiling`);
        const combined = `${res.text}\n${JSON.stringify(res.rows ?? [])}`;
        // Exclude only the caller-supplied `target` string echoed back in `kb_browse`'s empty header
        const echoedTarget = c.tool === "kb_browse" ? String(c.args.target ?? "") : "";
        const forbidden = echoedTarget ? NON_WORK_SECRETS.filter((s) => s !== echoedTarget) : NON_WORK_SECRETS;
        assertNoForbiddenStrings(c.label, combined, forbidden);
      }
      const browsePrivDom = dispatchKbTool(db, "kb_browse", { target: "study:personal" }, { scope: "work_only", readOnly: true });
      assert.equal(browsePrivDom.hitCount, 0);
      assert.ok(browsePrivDom.text.includes("当前权限域 `work_only` 下无可见内容"));

      // Direct negative hit checks for private/study/DM artifacts under work_only
      assert.equal(dispatchKbTool(db, "kb_outline", { artifact_id: ids.privateArtId }, { scope: "work_only", readOnly: true }).hitCount, 0);
      assert.equal(dispatchKbTool(db, "kb_outline", { artifact_id: ids.dmArtId }, { scope: "work_only", readOnly: true }).hitCount, 0);
      assert.equal(dispatchKbTool(db, "kb_read_chunk", { artifact_id: ids.privateArtId, chunk_id: ids.privateChunkId }, { scope: "work_only", readOnly: true }).hitCount, 0);
      assert.equal(dispatchKbTool(db, "kb_read_chunk", { artifact_id: ids.dmArtId, chunk_id: ids.dmChunkId }, { scope: "work_only", readOnly: true }).hitCount, 0);

      // Positive checks: work items ARE visible under work_only
      assert.ok(dispatchKbTool(db, "kb_overview", { rows: true }, { scope: "work_only", readOnly: true }).text.includes(CANARY.workEntity));
      assert.ok(dispatchKbTool(db, "kb_recent", { days: 30 }, { scope: "work_only", readOnly: true }).text.includes(CANARY.workDoc));
      assert.ok(dispatchKbTool(db, "kb_timeline", { limit: 20 }, { scope: "work_only", readOnly: true }).text.includes(CANARY.workEvent));
      assert.ok(dispatchKbTool(db, "kb_search", { query: "SHARED_PROBE_KEYWORD" }, { scope: "work_only", readOnly: true }).text.includes(CANARY.workDoc));
      assert.ok(dispatchKbTool(db, "kb_claims", { topic: "SHARED_TOPIC" }, { scope: "work_only", readOnly: true }).text.includes(CANARY.workClaim));
      assert.ok(dispatchKbTool(db, "kb_people", {}, { scope: "work_only", readOnly: true }).text.includes(CANARY.workPerson));
      assert.ok(dispatchKbTool(db, "kb_views", {}, { scope: "work_only", readOnly: true }).text.includes(CANARY.workView));
    } finally {
      db.close();
    }
  });

  it("progressive visibility: non_sensitive unlocks standard (study:ai) while still blocking private_self & feishu_dm; owner sees all", () => {
    const db = openDb(":memory:");
    try {
      const ids = seedMultiTierDb(db);

      const checkScope = (scope: AccessScope) => ({
        overview: dispatchKbTool(db, "kb_overview", { rows: true }, { scope, readOnly: true }),
        recent: dispatchKbTool(db, "kb_recent", { days: 30, rows: true }, { scope, readOnly: true }),
        timeline: dispatchKbTool(db, "kb_timeline", { limit: 50, rows: true }, { scope, readOnly: true }),
        browseStudy: dispatchKbTool(db, "kb_browse", { target: "ent:topic:neural" }, { scope, readOnly: true }),
        browsePrivate: dispatchKbTool(db, "kb_browse", { target: "ent:proj:sanctuary" }, { scope, readOnly: true }),
        search: dispatchKbTool(db, "kb_search", { query: "SHARED_PROBE_KEYWORD", limit: 20 }, { scope, readOnly: true }),
        outlineStudy: dispatchKbTool(db, "kb_outline", { artifact_id: ids.studyArtId }, { scope, readOnly: true }),
        outlinePrivate: dispatchKbTool(db, "kb_outline", { artifact_id: ids.privateArtId }, { scope, readOnly: true }),
        chunkStudy: dispatchKbTool(db, "kb_read_chunk", { artifact_id: ids.studyArtId, chunk_id: ids.studyChunkId }, { scope, readOnly: true }),
        chunkPrivate: dispatchKbTool(db, "kb_read_chunk", { artifact_id: ids.privateArtId, chunk_id: ids.privateChunkId }, { scope, readOnly: true }),
        chunkDm: dispatchKbTool(db, "kb_read_chunk", { artifact_id: ids.dmArtId, chunk_id: ids.dmChunkId }, { scope, readOnly: true }),
        claims: dispatchKbTool(db, "kb_claims", { topic: "SHARED_TOPIC", rows: true }, { scope, readOnly: true }),
        people: dispatchKbTool(db, "kb_people", {}, { scope, readOnly: true }),
        views: dispatchKbTool(db, "kb_views", {}, { scope, readOnly: true }),
      });

      // non_sensitive: sees work + study:ai, NEVER sees study:personal or feishu_dm
      const ns = checkScope("non_sensitive");
      for (const [k, res] of Object.entries(ns)) {
        assert.equal(res.ok, true, `non_sensitive.${k} ok`);
        const combined = `${res.text}\n${JSON.stringify(res.rows ?? [])}`;
        assertNoForbiddenStrings(`non_sensitive.${k}`, combined, PRIVATE_ONLY_SECRETS);
      }
      assert.ok(ns.overview.text.includes("study:ai"));
      assert.ok(ns.recent.text.includes(CANARY.studyDoc));
      assert.ok(ns.timeline.text.includes(CANARY.studyEvent));
      assert.ok(ns.browseStudy.text.includes(CANARY.studyEntity));
      assert.ok(ns.search.text.includes(CANARY.workDoc) && ns.search.text.includes(CANARY.studyDoc));
      assert.equal(ns.search.hitCount, 2);
      assert.equal(ns.outlineStudy.hitCount > 0, true);
      assert.equal(ns.outlinePrivate.hitCount, 0);
      assert.ok(ns.chunkStudy.text.includes(CANARY.studyDoc));
      assert.equal(ns.chunkPrivate.hitCount, 0);
      assert.equal(ns.chunkDm.hitCount, 0);
      assert.ok(ns.claims.text.includes(CANARY.studyClaim));
      assert.ok(ns.people.text.includes(CANARY.studyPerson));
      assert.ok(ns.views.text.includes(CANARY.studyView));

      // Attempt to widen non_sensitive -> owner via args.scope MUST be rejected
      const widenNs = dispatchKbTool(
        db,
        "kb_search",
        { query: CANARY.privateDoc, scope: "owner" },
        { scope: "non_sensitive", readOnly: true },
      );
      assert.equal(widenNs.scope, "non_sensitive");
      assert.equal(widenNs.hitCount, 0);

      // owner: sees all 4 docs, all 3 people, all claims/events/views
      const ow = checkScope("owner");
      assert.equal(ow.search.hitCount, 4);
      assert.ok(ow.search.text.includes(CANARY.workDoc));
      assert.ok(ow.search.text.includes(CANARY.studyDoc));
      assert.ok(ow.search.text.includes(CANARY.privateDoc));
      assert.ok(ow.search.text.includes(CANARY.dmDoc));
      assert.ok(ow.overview.text.includes("study:personal"));
      assert.ok(ow.recent.text.includes(CANARY.privateDoc) && ow.recent.text.includes(CANARY.dmDoc));
      assert.ok(ow.timeline.text.includes(CANARY.privateEvent) && ow.timeline.text.includes(CANARY.dmEvent));
      assert.ok(ow.browsePrivate.text.includes(CANARY.privateEntity));
      assert.ok(ow.outlinePrivate.hitCount > 0);
      assert.ok(ow.chunkPrivate.text.includes(CANARY.privateDoc));
      assert.ok(ow.chunkDm.text.includes(CANARY.dmDoc));
      assert.ok(ow.claims.text.includes(CANARY.privateClaim));
      assert.ok(ow.people.text.includes(CANARY.privatePerson));
      assert.ok(ow.views.text.includes(CANARY.privateView));
    } finally {
      db.close();
    }
  });
});

describe("kb human_overrides sensitivity boundaries (demote guard & promote isolation)", () => {
  it("blocks demoting private_self / feishu_dm to work_only, allows upgrading work -> private_self across derived rows, and keeps private claim overrides out of work_only timeline", () => {
    const db = openDb(":memory:");
    try {
      const ids = seedMultiTierDb(db);

      // 1. Demotion guard: reassigning a private_self diary doc AND a feishu_dm to a work:main entity MUST preserve private_self
      saveHumanOverride(db, {
        targetKey: `doc:${ids.privateArtId}`,
        targetKind: "artifact",
        verdict: "reassigned",
        reassignEntity: "ent:repo:helios",
        note: "PRIVATE_REASSIGN_NOTE_501",
      });
      saveHumanOverride(db, {
        targetKey: `doc:${ids.dmArtId}`,
        targetKind: "artifact",
        verdict: "reassigned",
        reassignEntity: "ent:repo:helios",
        note: "DM_REASSIGN_NOTE_502",
      });
      syncSensitivityByDomain(db);

      for (const scope of ["work_only", "non_sensitive"] as AccessScope[]) {
        const srch = dispatchKbTool(db, "kb_search", { query: "SHARED_PROBE_KEYWORD", limit: 20 }, { scope, readOnly: true });
        assertNoForbiddenStrings(`after-demote-attempt search(${scope})`, srch.text, [
          CANARY.privateDoc,
          CANARY.dmDoc,
        ]);
        const recent = dispatchKbTool(db, "kb_recent", { days: 30 }, { scope, readOnly: true });
        assertNoForbiddenStrings(`after-demote-attempt recent(${scope})`, recent.text, [
          CANARY.privateDoc,
          CANARY.dmDoc,
        ]);
        const tl = dispatchKbTool(db, "kb_timeline", { limit: 50 }, { scope, readOnly: true });
        assertNoForbiddenStrings(`after-demote-attempt timeline(${scope})`, tl.text, [
          "PRIVATE_REASSIGN_NOTE_501",
          "DM_REASSIGN_NOTE_502",
          CANARY.privateEvent,
          CANARY.dmEvent,
        ]);
        assert.equal(dispatchKbTool(db, "kb_outline", { artifact_id: ids.privateArtId }, { scope, readOnly: true }).hitCount, 0);
        assert.equal(dispatchKbTool(db, "kb_read_chunk", { artifact_id: ids.dmArtId }, { scope, readOnly: true }).hitCount, 0);
      }

      // 2. Legitimate reclassification (standard -> work): study:ai artifact reassigned to work:main becomes visible in work_only
      saveHumanOverride(db, {
        targetKey: `doc:${ids.studyArtId}`,
        targetKind: "artifact",
        verdict: "reassigned",
        reassignEntity: "ent:repo:helios",
        note: "reclassified standard study note to work",
      });
      const studyInWork = dispatchKbTool(db, "kb_search", { query: CANARY.studyDoc }, { scope: "work_only", readOnly: true });
      assert.equal(studyInWork.hitCount, 1, "standard artifact explicitly reassigned to work:main should be searchable under work_only");
      assert.ok(studyInWork.text.includes(CANARY.studyDoc));

      // 3. Sensitivity promotion (work -> private_self): upgrading work doc to study:personal hides doc AND its claims/views/events from work_only & non_sensitive
      saveHumanOverride(db, {
        targetKey: `doc:${ids.workArtId}`,
        targetKind: "artifact",
        verdict: "reassigned",
        reassignEntity: "ent:proj:sanctuary",
        note: "PROMOTE_WORK_TO_PRIVATE_503",
      });
      for (const scope of ["work_only", "non_sensitive"] as AccessScope[]) {
        assert.equal(
          dispatchKbTool(db, "kb_search", { query: CANARY.workDoc }, { scope, readOnly: true }).hitCount,
          0,
          `promoted work doc must not appear in ${scope} search`,
        );
        assert.equal(
          dispatchKbTool(db, "kb_outline", { artifact_id: ids.workArtId }, { scope, readOnly: true }).hitCount,
          0,
        );
        assert.equal(
          dispatchKbTool(db, "kb_read_chunk", { artifact_id: ids.workArtId }, { scope, readOnly: true }).hitCount,
          0,
        );
        assertNoForbiddenStrings(
          `promoted-work claims(${scope})`,
          dispatchKbTool(db, "kb_claims", { topic: "" }, { scope, readOnly: true }).text,
          [CANARY.workClaim],
        );
        assertNoForbiddenStrings(
          `promoted-work views(${scope})`,
          dispatchKbTool(db, "kb_views", {}, { scope, readOnly: true }).text,
          [CANARY.workView],
        );
        assertNoForbiddenStrings(
          `promoted-work timeline(${scope})`,
          dispatchKbTool(db, "kb_timeline", { limit: 50 }, { scope, readOnly: true }).text,
          [CANARY.workEvent, "PROMOTE_WORK_TO_PRIVATE_503"],
        );
      }
      // Still visible to owner
      assert.equal(dispatchKbTool(db, "kb_search", { query: CANARY.workDoc }, { scope: "owner", readOnly: true }).hitCount, 1);

      // 4. Private claim human override audit event MUST NOT leak into work_only or non_sensitive timeline
      saveHumanOverride(db, {
        targetKey: `claim:${ids.privateClaimId}`,
        targetKind: "claim",
        verdict: "ok",
        note: "PRIVATE_CLAIM_OVERRIDE_NOTE_504",
      });
      for (const scope of ["work_only", "non_sensitive"] as AccessScope[]) {
        const tl = dispatchKbTool(db, "kb_timeline", { limit: 50 }, { scope, readOnly: true });
        assertNoForbiddenStrings(`private-claim-override timeline(${scope})`, tl.text, ["PRIVATE_CLAIM_OVERRIDE_NOTE_504"]);
      }
      const ownerTl = dispatchKbTool(db, "kb_timeline", { limit: 50 }, { scope: "owner", readOnly: true });
      assert.ok(ownerTl.text.includes("PRIVATE_CLAIM_OVERRIDE_NOTE_504"));

      // 5. Noise verdict hides artifact from search even in work_only
      saveHumanOverride(db, {
        targetKey: `doc:${ids.studyArtId}`,
        targetKind: "artifact",
        verdict: "noise",
        note: "mark noisy doc",
      });
      const noisySearch = dispatchKbTool(db, "kb_search", { query: CANARY.studyDoc }, { scope: "work_only", readOnly: true });
      assert.equal(noisySearch.hitCount, 0);
    } finally {
      db.close();
    }
  });

  it("re-running incremental runIngest preserves private_self even when a study:personal doc has a human_override pointing to a work entity", async () => {
    const root = makeTempDir("kb-scope-reingest-");
    const privDir = join(root, "personal");
    const workDir = join(root, "work");
    const dataDir = join(root, "data");
    mkdirSync(privDir, { recursive: true });
    mkdirSync(workDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });

    writeFileSync(
      join(privDir, "journal.md"),
      "# Personal Journal\n## 核心原则\n- **隐私红线**：PRIVATE_REINGEST_CANARY_601 绝不能在重索引后降密。\n",
      "utf8",
    );
    writeFileSync(
      join(workDir, "spec.md"),
      "# Work Spec\n## 核心原则\n- **工作边界**：WORK_REINGEST_CANARY_602 正常出现在工作域。\n",
      "utf8",
    );

    const cfgPath = join(root, "kb.json");
    const rawCfg: KbConfig = {
      dbPath: join(dataDir, "kb.sqlite"),
      snapshotHtmlPath: join(dataDir, "inspector.html"),
      mcpLogPath: join(dataDir, "mcp.jsonl"),
      wikiViewDir: join(dataDir, "wiki-view"),
      sessionLookbackDays: 30,
      maxFileBytes: 5_000_000,
      excludePatterns: [],
      seedEntities: [
        { id: "ent:org:workcorp", kind: "org", domain: "work:main", name: "WorkCorp", summary: "Synthetic org" },
      ],
      routingRules: { defaultWorkDomain: "work:main", defaultWorkEntityId: "ent:org:workcorp" },
      repoRoots: [],
      wikiMounts: [
        { id: "priv", path: privDir, defaultDomain: "study:personal", category: "wiki_note" },
        { id: "work", path: workDir, defaultDomain: "work:main", defaultEntityId: "ent:org:workcorp", category: "wiki_note" },
      ],
      agentLogSources: [],
      onlineSources: [],
    };
    writeFileSync(cfgPath, JSON.stringify(rawCfg, null, 2), "utf8");

    const opened = openKb(cfgPath);
    try {
      await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true, forceReindex: true });
      const privId = "art:priv:journal.md";

      // Reassign private journal to a work entity via human_overrides
      saveHumanOverride(opened.db, {
        targetKey: `doc:${privId}`,
        targetKind: "artifact",
        verdict: "reassigned",
        reassignEntity: "ent:org:workcorp",
        note: "reassigned entity but must stay private",
      });

      // Run incremental ingest (file unchanged -> hits touchSeen path)
      await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true });
      assert.equal(
        dispatchKbTool(opened.db, "kb_search", { query: "PRIVATE_REINGEST_CANARY_601" }, { scope: "work_only", readOnly: true }).hitCount,
        0,
        "incremental re-ingest must never downgrade private_self to public_work",
      );

      // Run forced full reindex (hits upsertArtifactFull path)
      await runIngest(opened.db, opened.cfg, opened.kbRoot, { skipOnline: true, forceReindex: true });
      assert.equal(
        dispatchKbTool(opened.db, "kb_search", { query: "PRIVATE_REINGEST_CANARY_601" }, { scope: "work_only", readOnly: true }).hitCount,
        0,
        "forced re-ingest must never downgrade private_self to public_work",
      );
      assert.equal(
        dispatchKbTool(opened.db, "kb_claims", { topic: "隐私红线" }, { scope: "work_only", readOnly: true }).hitCount,
        0,
        "claims extracted from private_self doc must stay hidden from work_only after reindex",
      );
      assert.equal(
        dispatchKbTool(opened.db, "kb_search", { query: "PRIVATE_REINGEST_CANARY_601" }, { scope: "owner", readOnly: true }).hitCount,
        1,
        "owner must still see the private doc",
      );
      assert.equal(
        dispatchKbTool(opened.db, "kb_search", { query: "WORK_REINGEST_CANARY_602" }, { scope: "work_only", readOnly: true }).hitCount,
        1,
      );
    } finally {
      opened.close();
    }
  });
});
