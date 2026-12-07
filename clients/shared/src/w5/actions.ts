// Every W5 write (读参觉改、它自己), typed, on top of Writes (protocol/api/write.ts WRITES; bodies in api/ledgers.ts and
// api/itself.ts). Routes WRITES marks optimistic lay patches over store rows; confirmed ones only change what the hub
// says. Plain TS, so tests run it against a fake connection.
//
// Targets (what a screen shows 处理中 / a refusal next to) are `<entity>:<id>` like the W3 ones, plus `secret:<NAME>`,
// `config:<file>`, `profile`, `body-sync`, `body-upload:<upload_id>`, `group:<id>`, `job:<name>`, `source:<id>`.
import type {
  BaziChartData, Body, ChartData, Crosscheck, Event, LiuyaoChartData, Note, Outlook, Reading, SelfItem, Suggestion, ZiweiChartData,
} from "../../../../protocol/api/entities.ts";
import type { ArtifactPatchReq } from "../../../../protocol/api/artifacts.ts";
import type { CompactReq } from "../../../../protocol/api/diagnostics.ts";
import type {
  BodyConfirmReq, BodyNoteReq, BodySyncDaysReq, BodyUploadReq, CitiesRes, CityItem, CrosscheckCreateReq, CrosscheckRevisitReq, DueRevisit,
  EventPatchReq, LensPreviewReq, LensPreviewRes, MatterCreateReq, MatterKbBindReq, MatterRegroupReq, MatterReviewReq, MatterReviewRes,
  MatterStageReq, MirrorFeedbackReq, MirrorFeedbackRes, MirrorHypothesis, MirrorPracticeSuggestion, MirrorRes, MirrorVoiceSuggestion,
  NoteReq, Person, PersonMergeReq, PersonPatchReq, PersonSplitReq, ReadingAskReq, Relation, RelationReq, RevisitReq, SelfItemCreateReq,
  SelfItemPatchReq, SelfMarkReq, SuggestionActReq,
} from "../../../../protocol/api/ledgers.ts";
import type { KbClaimGovernanceReq, ProposalDecideReq } from "../../../../protocol/api/itself.ts";
import type { KbDocMetaReq } from "../../../../protocol/api/kb.ts";
import type { RoomMessageCreateReq, RoomPatchReq } from "../../../../protocol/api/rooms.ts";
import type { TaskPatchReq } from "../../../../protocol/api/tasks.ts";
import type { z } from "zod";
import type { Store } from "../store/store.ts";
import type { WriteResult, Writes } from "../conn/writes.ts";
export { fetchCities, fetchMirror, previewLens, type Got, type PostConn, type ReadConn } from "./fetch.ts";
export type {
  BaziChartData, ChartData, CitiesRes, CityItem, CrosscheckCreateReq, DueRevisit, LensPreviewReq, LensPreviewRes,
  LiuyaoChartData, MatterCreateReq, MatterReviewReq, MatterReviewRes, MirrorFeedbackReq, MirrorFeedbackRes, MirrorHypothesis,
  MirrorPracticeSuggestion, MirrorRes, MirrorVoiceSuggestion, ReadingAskReq, ZiweiChartData,
};

const enc = encodeURIComponent;
type In<T extends z.ZodType> = z.input<T>;

export type W5Actions = ReturnType<typeof makeW5Actions>;

export function makeW5Actions(w: Writes, _store: Store, now: () => number = Date.now) {
  const merge = <T>(patch: Partial<T>) => (b: unknown) => (b ? { ...(b as T), ...patch } : b);
  return {
    // ── 办: events, matters, topics, 每日整理 ──────────────────────────────────────────────────────────────────
    patchEvent(id: string, patch: In<typeof EventPatchReq>): Promise<WriteResult> {
      const extra: Partial<Event> = patch.state && patch.state !== "open" ? { done_at: now(), done_by: "owner@client" } : {};
      return w.write({
        method: "PATCH", path: `/api/v1/events/${enc(id)}`, body: patch, target: `event:${id}`,
        patches: () => [{ entity: "event", id, fn: merge<Event>({ ...patch, ...extra }) }],
      });
    },
    regroup(matterId: string, req: In<typeof MatterRegroupReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/matters/${enc(matterId)}/regroup`, body: req, target: `matter:${matterId}` });
    },
    /** #160: open a matter by hand — a new mainline, or a 子事 under `parent_id` (optionally with close_condition / intention / direction) */
    createMatter(req: In<typeof MatterCreateReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/matters", body: req, target: req.parent_id ? `matter:${req.parent_id}` : "matters" });
    },
    /** guided matter closure review (事收): close matter and/or record owner reflection or queue deep chat review */
    submitMatterReview(id: string, body: In<typeof MatterReviewReq> = {}): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/matters/${enc(id)}/review`, body, target: `matter:${id}` });
    },
    undoMatterOp(id: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/matter-ops/${enc(id)}/undo`, body: {}, target: `matter_op:${id}` });
    },
    /** #107: bind / unbind a KB entity (project, repo) to the matter; the timeline is re-read after */
    bindKb(matterId: string, req: In<typeof MatterKbBindReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/matters/${enc(matterId)}/kb`, body: req, target: `matter_kb:${matterId}` });
    },
    unbindKb(matterId: string, entity_id: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/matters/${enc(matterId)}/kb/unbind`, body: { entity_id }, target: `matter_kb:${matterId}` });
    },
    linkTopic(topic: string, matter_id: number): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/topics/link", body: { topic, matter_id }, target: `topic:${topic}` });
    },
    answerTidy(id: string, a: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/tidy/${enc(id)}`, body: { a }, target: `tidy:${id}` });
    },
    /** take the answer back: its op is undone and the question rests for a month */
    undoTidy(id: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/tidy/${enc(id)}/undo`, body: {}, target: `tidy:${id}` });
    },
    /** trigger an immediate auto-tidy pass over the recent window (default 14 days) */
    runTidyNow(days = 14): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/tidy/run", body: { days }, target: "tidy:run" });
    },

    // ── 读: notes, persons, relations, graph, imports ──────────────────────────────────────────────────────────
    /** 随手记: shown at once as `op:<id>` until the hub's row is in. */
    addNote(req: In<typeof NoteReq>): Promise<WriteResult> {
      return w.write({
        method: "POST", path: "/api/v1/notes", body: req, target: "notes",
        patches: (op) => [{
          entity: "note", id: `op:${op}`,
          fn: (): Note => ({ id: `op:${op}`, ts: now(), text: req.text.trim(), domain: req.domain ?? null, matter_id: req.matter_id ?? null, people: req.people ?? [], src: "owner@client" }),
        }],
      });
    },
    /** optimistic: updates cached `person` row in Store when present, rolling back on refusal */
    patchPerson(id: string, patch: In<typeof PersonPatchReq>): Promise<WriteResult> {
      const next: Partial<Person> = {
        ...(patch.name !== undefined ? { name: patch.name.trim() } : {}),
        ...(patch.circle !== undefined ? { circle: patch.circle } : {}),
        ...(patch.note !== undefined ? { note: patch.note } : {}),
        ...(patch.hidden !== undefined ? { status: patch.hidden ? "hidden" : "active" } : {}),
      };
      return w.write({
        method: "PATCH", path: `/api/v1/persons/${enc(id)}`, body: patch, target: `person:${id}`,
        patches: () => [{ entity: "person", id, fn: merge<Person>(next) }],
      });
    },
    mergePersons(req: In<typeof PersonMergeReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/persons/merge", body: req, target: `person:${req.from}` });
    },
    splitPerson(id: string, req: In<typeof PersonSplitReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/persons/${enc(id)}/split`, body: req, target: `person:${id}` });
    },
    addRelation(req: In<typeof RelationReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/relations", body: req, target: `person:${req.a}` });
    },
    /** optimistic: confirms (EXTRACTED) or drops cached `relation` row in Store when present */
    actRelation(id: string, action: "confirm" | "drop"): Promise<WriteResult> {
      const next: Partial<Relation> = action === "confirm" ? { conf: "EXTRACTED" } : { status: "dropped" };
      return w.write({
        method: "POST", path: `/api/v1/relations/${enc(id)}`, body: { action }, target: `relation:${id}`,
        patches: () => [{ entity: "relation", id, fn: merge<Relation>(next) }],
      });
    },
    rebuildGraph(): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/graph/rebuild", body: {}, target: "graph" });
    },
    /** apply exactly the preview `token` stands for */
    applyImport(token: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/imports", body: { token }, target: "import" });
    },
    undoImport(id: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/imports/${enc(id)}/undo`, body: {}, target: `import:${id}` });
    },

    // ── 读: body (§读5.2, P6) ──────────────────────────────────────────────────────────────────────────────────
    /** one sentence about how I feel: booked as I said it (owner_chat, confirmed) */
    bodyNote(req: In<typeof BodyNoteReq>, today: string): Promise<WriteResult> {
      return w.write({
        method: "POST", path: "/api/v1/body", body: req, target: "body",
        patches: (op) => [{
          entity: "body", id: `op:${op}`,
          fn: (): Body => ({
            id: `op:${op}`, ts: now(), date: req.date ?? today, kind: req.kind, summary: req.summary.trim(), metrics: null,
            source: "owner_chat", raw_ref: null, confirmed: true, note: null,
          }),
        }],
      });
    },
    bodyUploadChunk(req: In<typeof BodyUploadReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/body/uploads", body: req, target: `body-upload:${req.upload_id}` });
    },
    confirmBody(id: string, req: In<typeof BodyConfirmReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/body/${enc(id)}/confirm`, body: req, target: `body:${id}` });
    },
    deleteBody(id: string): Promise<WriteResult> {
      return w.write({ method: "DELETE", path: `/api/v1/body/${enc(id)}`, target: `body:${id}` });
    },
    setBodySync(on: boolean): Promise<WriteResult> {
      return w.write({ method: "PUT", path: "/api/v1/body/sync", body: { on }, target: "body-sync" });
    },
    bodySyncDays(req: In<typeof BodySyncDaysReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/body/sync/days", body: req, target: "body-sync-days" });
    },

    // ── 读 / 觉: self_items, self/ pages, profile ─────────────────────────────────────────────────────────────
    createSelfItem(req: In<typeof SelfItemCreateReq>): Promise<WriteResult> {
      return w.write({
        method: "POST", path: "/api/v1/self/items", body: req, target: "self_items",
        patches: (op) => [{
          entity: "self_item", id: `op:${op}`,
          fn: (): SelfItem => ({
            id: `op:${op}`, kind: req.kind, side: req.side ?? null, text: req.text.trim(), status: "endorsed", evidence: [], owner_said: true,
            mismatch: [], first_seen: now(), last_seen: now(), updated_at: now(), note: null,
          }),
        }],
      });
    },
    patchSelfItem(id: string, patch: In<typeof SelfItemPatchReq>): Promise<WriteResult> {
      return w.write({
        method: "PATCH", path: `/api/v1/self/items/${enc(id)}`, body: patch, target: `self_item:${id}`,
        patches: () => [{ entity: "self_item", id, fn: merge<SelfItem>({ ...patch, updated_at: now() } as Partial<SelfItem>) }],
      });
    },
    markSelfItem(id: string, req: In<typeof SelfMarkReq>): Promise<WriteResult> {
      return w.write({
        method: "POST", path: `/api/v1/self/items/${enc(id)}/mark`, body: req, target: `self_item:${id}`,
        patches: () => [{ entity: "self_item", id, fn: merge<SelfItem>({ status: req.status, ...(req.note !== undefined ? { note: req.note } : {}), updated_at: now() }) }],
      });
    },
    deleteSelfItem(id: string): Promise<WriteResult> {
      return w.write({ method: "DELETE", path: `/api/v1/self/items/${enc(id)}`, target: `self_item:${id}` });
    },
    /** locked by `hash`: 409 brings the page as it is now (Conflict.hash); my text stays in the editor */
    putSelfPage(path: string, text: string, hash: string): Promise<WriteResult> {
      return w.write({ method: "PUT", path: "/api/v1/self/page", body: { path, text, hash }, target: `self_page:${path}` });
    },
    /** back to a version from GET /api/v1/self/page/history, as a new commit (VOICE.md's one-click rollback) */
    rollbackSelfPage(path: string, sha: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/self/page/rollback", body: { path, sha }, target: `self_page:${path}` });
    },
    saveProfile(values: unknown, hash: string, ack?: string[]): Promise<WriteResult> {
      return w.write({ method: "PUT", path: "/api/v1/self/profile", body: { values, hash, ...(ack ? { ack } : {}) }, target: "profile" });
    },
    rollbackProfile(sha: string, ack?: string[]): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/self/profile/rollback", body: { sha, ...(ack ? { ack } : {}) }, target: "profile" });
    },

    // ── 参: readings, mirror, crosschecks; 觉: outlooks ───────────────────────────────────────────────────────
    /** ask a lens now (optional method, cast_method, mode, revisit_at, changed_because, matter_id, horizon) */
    askReading(req: In<typeof ReadingAskReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/readings", body: req, target: "reading-ask" });
    },
    submitMirrorFeedback(req: In<typeof MirrorFeedbackReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/lenses/mirror/feedback", body: req, target: `mirror:${req.hypothesis_id}` });
    },
    reviseReading(id: string, req: In<typeof RevisitReq>): Promise<WriteResult> {
      return w.write({
        method: "POST", path: `/api/v1/readings/${enc(id)}/revisits`, body: req, target: `reading:${id}`,
        patches: (op) => [{
          entity: "reading", id,
          fn: (b) => (b ? { ...(b as Reading), revisits: [...(b as Reading).revisits, { id: `op:${op}`, claim_idx: req.claim_idx ?? null, ts: now(), text: req.text, feeling: req.feeling ?? null, src: "owner@client" }] } : b),
        }],
      });
    },
    createCrosscheck(req: In<typeof CrosscheckCreateReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/crosschecks", body: req, target: "crosscheck-create" });
    },
    reviseCrosscheck(id: string, req: In<typeof CrosscheckRevisitReq>): Promise<WriteResult> {
      return w.write({
        method: "POST", path: `/api/v1/crosschecks/${enc(id)}/revisit`, body: req, target: `crosscheck:${id}`,
        patches: () => [{ entity: "crosscheck", id, fn: merge<Crosscheck>({ feeling: req.feeling, owner_words: req.text ?? null, status: "revisited", revisited_at: now() }) }],
      });
    },
    reviseOutlook(id: string, req: Omit<In<typeof RevisitReq>, "claim_idx">): Promise<WriteResult> {
      return w.write({
        method: "POST", path: `/api/v1/outlooks/${enc(id)}/revisits`, body: req, target: `outlook:${id}`,
        patches: (op) => [{
          entity: "outlook", id,
          fn: (b) => (b ? { ...(b as Outlook), status: "revisited", revisits: [...(b as Outlook).revisits, { id: `op:${op}`, ts: now(), text: req.text, feeling: req.feeling ?? null, src: "owner@client" }] } : b),
        }],
      });
    },

    // ── suggestions, dismissals ──────────────────────────────────────────────────────────────────────────────
    actSuggestion(id: string, req: In<typeof SuggestionActReq> = {}): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/suggestions/${enc(id)}/act`, body: req, target: `suggestion:${id}` });
    },
    /**
     * 不要了 for suggestion:<id> | outlook:<id> | tidy:<id> | self_item:<id>. The thing itself moves at once (a suggestion
     * shows dismissed, an outlook or tidy question goes away, a candidate shows dropped); the dismissal row is the hub's.
     */
    dismiss(ref: string, reason?: string): Promise<WriteResult> {
      const sep = ref.indexOf(":");
      const [entity, id] = sep > 0 ? [ref.slice(0, sep), ref.slice(sep + 1)] : ["", ""];
      const patches = () => {
        if (entity === "suggestion") return [{ entity: "suggestion" as const, id, fn: merge<Suggestion>({ status: "dismissed", decided_at: now() }) }];
        if (entity === "outlook") return [{ entity: "outlook" as const, id, fn: () => null }];
        if (entity === "tidy") return [{ entity: "tidy" as const, id, fn: () => null }];
        if (entity === "self_item") return [{ entity: "self_item" as const, id, fn: merge<SelfItem>({ status: "dropped" }) }];
        return [];
      };
      return w.write({ method: "POST", path: "/api/v1/dismissals", body: reason ? { ref, reason } : { ref }, target: ref, patches });
    },
    liftDismissal(id: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/dismissals/${enc(id)}/lift`, body: {}, target: `dismissal:${id}` });
    },

    // ── 它自己: learned, proposals ──────────────────────────────────────────────────────────────────────────
    veto(id: string, reason?: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/learned/${enc(id)}/veto`, body: reason ? { reason } : {}, target: `learned:${id}` });
    },
    decideProposal(id: string, req: In<typeof ProposalDecideReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/proposals/${enc(id)}/decide`, body: req, target: `proposal:${id}` });
    },

    // ── 它自己: config, secrets, models, groups ─────────────────────────────────────────────────────────────
    saveConfigRaw(file: string, yaml: string, hash: string, ack?: string[]): Promise<WriteResult> {
      return w.write({ method: "PUT", path: `/api/v1/config/${enc(file)}`, body: { yaml, hash, ...(ack ? { ack } : {}) }, target: `config:${file}` });
    },
    saveConfigForm(file: string, values: unknown, hash: string, ack?: string[]): Promise<WriteResult> {
      return w.write({ method: "PUT", path: `/api/v1/config/${enc(file)}/form`, body: { values, hash, ...(ack ? { ack } : {}) }, target: `config:${file}` });
    },
    rollbackConfig(file: string, sha: string, ack?: string[]): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/config/${enc(file)}/rollback`, body: { sha, ...(ack ? { ack } : {}) }, target: `config:${file}` });
    },
    /**
     * Write-only (底线): sent only while connected, never queued; the op forgets the value once the hub answered. The
     * caller clears its input right after calling this.
     */
    setSecret(name: string, value: string): Promise<WriteResult> {
      return w.write({ method: "PUT", path: `/api/v1/secrets/${enc(name)}`, body: { value }, target: `secret:${name}`, sensitive: true });
    },
    clearSecret(name: string): Promise<WriteResult> {
      return w.write({ method: "DELETE", path: `/api/v1/secrets/${enc(name)}`, target: `secret:${name}` });
    },
    setTierModel(tier: string, model: string, hash: string): Promise<WriteResult> {
      return w.write({ method: "PUT", path: `/api/v1/models/${enc(tier)}`, body: { model, hash }, target: `tier:${tier}` });
    },
    setGroupMode(id: string, mode: "off" | "mention" | "always", ack?: boolean): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/groups/${enc(id)}`, body: { mode, ...(ack ? { ack: true } : {}) }, target: `group:${id}` });
    },

    // ── 它自己: sources, jobs, memory ──────────────────────────────────────────────────────────────────────
    runSource(id: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/sources/${enc(id)}/run`, body: {}, target: `source:${id}` });
    },
    runJob(name: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/jobs/${enc(name)}/run`, body: {}, target: `job:${name}` });
    },
    rollbackMemory(sha: string): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/memory/rollback", body: { sha }, target: `commit:${sha}` });
    },
    /** #145: safe whitelisted Hub-side cache prune (confirmed idempotent write) */
    pruneStorage(): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/system/storage/prune", body: {}, target: "system:storage" });
    },

    // ── v0.27: war rooms, task DAG/patch, matter Kanban stage, KB governance, compaction, artifacts ──────────
    patchRoom(id: string, patch: In<typeof RoomPatchReq>): Promise<WriteResult> {
      return w.write({ method: "PATCH", path: `/api/v1/rooms/${enc(id)}`, body: patch, target: `room:${id}` });
    },
    postRoomMessage(id: string, req: In<typeof RoomMessageCreateReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/rooms/${enc(id)}/messages`, body: req, target: `room:${id}:messages` });
    },
    patchTask(id: string, patch: In<typeof TaskPatchReq>): Promise<WriteResult> {
      return w.write({ method: "PATCH", path: `/api/v1/tasks/${enc(id)}`, body: patch, target: `task:${id}` });
    },
    patchMatterStage(id: string, req: In<typeof MatterStageReq>): Promise<WriteResult> {
      return w.write({ method: "PATCH", path: `/api/v1/matters/${enc(id)}/stage`, body: req, target: `matter:${id}` });
    },
    kbClaimStage(req: In<typeof KbClaimGovernanceReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/memory/kb-claim-stage", body: req, target: `kb_claim:${req.claim_id}` });
    },
    /** KB 1.0 Wave 1-C/2-C: pin canonical, mark legacy/draft, reassign entity/class, or save routing rule. */
    updateKbDocMeta(req: In<typeof KbDocMetaReq>): Promise<WriteResult> {
      return w.write({ method: "POST", path: "/api/v1/kb/doc-meta", body: req, target: `kb_doc:${req.artifact_id}` });
    },
    compactThread(id: string, req: In<typeof CompactReq> = {}): Promise<WriteResult> {
      return w.write({ method: "POST", path: `/api/v1/threads/${enc(id)}/compact`, body: req, target: `thread:${id}:compact` });
    },
    patchArtifact(id: string, patch: In<typeof ArtifactPatchReq>): Promise<WriteResult> {
      return w.write({ method: "PATCH", path: `/api/v1/artifacts/${enc(id)}`, body: patch, target: `artifact:${id}` });
    },
  };
}
