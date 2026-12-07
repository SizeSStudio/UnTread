// The hub process (03 「启动顺序」): config → db → config repo seed + default jobs → agent-home seed → secrets + redact
// → proxy → inbox.recover → hub.sock (local node) → channels, timers, Sentinel, sources, triage → outbox, dispatcher →
// api (read-only /api/v1 + event pump, W2b) → hub-admin.sock → the relay link (only when console.yaml relay.enabled)
// → "hub up" → notices through the admin outlet. Shutdown is the reverse. push comes in W3.
import { randomBytes, randomUUID } from "node:crypto";
import { existsSync, readFileSync, statSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { Server } from "node:net";
import { PROTOCOL } from "../../protocol/version.ts";
import { StatusRes } from "../../protocol/api/status.ts";
import type { Req } from "../../protocol/frames.ts";
import { openDb, type Db } from "./db/db.ts";
import { home as homeOf, larkHomeEnv, type Home } from "./home.ts";
import { log } from "./log.ts";
import * as notify from "./notify.ts";
import { backupConf, channelsConf, loadAll, reposConf, specialistById, TIERS, useConfigDir, type Tier } from "./config/load.ts";
import { resolveSpecialistInstructions } from "./config/specialists.ts";
import { ensureAgentHome, ensureConfigRepo, seedNotice } from "./config/seed.ts";
import { onConfigSaved } from "./config/write.ts";
import { addDefaultJobs } from "./config/default-jobs.ts";
import { startAdminSocket, type Handler } from "./admin-socket.ts";
import { loadSecrets } from "./secrets.ts";
import { onSecretWritten } from "./secrets-edit.ts";
import { redact, refreshKnown } from "./tools/redact.ts";
import { setRedactor } from "./log.ts";
import { Outbox, enqueue, parseOutlet, toOutlet } from "./outbox.ts";
import { issueToken, revokeRun, startProxy } from "./proxy.ts";
import { NodeLink } from "./node-link.ts";
import { Dispatcher } from "./dispatch.ts";
import { createThreadAutoTitler } from "./api/auto-title.ts";
import { proxyCommitChecker } from "./commit-check.ts";
import { HarnessRunner, harnessCommitChecker, harnessComplete } from "./runner/harness.ts";
import { AgyTriagePool } from "./runner/agy-triage.ts";
import { refreshAgyDetection } from "./runner/agy-acp.ts";
import { clearSpecialistLanePolicy, setSpecialistLanePolicy } from "./runner/agy-permission.ts";
import { promptFiles, systemPrompt, type SpecialistPromptInfo } from "./runner/prompt.ts";
import { harnessConf } from "./config/load.ts";
import type { Runner } from "./runner/types.ts";
import { registerBuiltinTools } from "./tools/builtin.ts";
import { createLocalKbTransport, type LocalKbTransport, type LocalNodeCaller } from "./kb/local-transport.ts";
import { runKbL3Classify } from "./kb/l3-job.ts";
import { registerKbTools, setKbNodes } from "./tools/kb.ts";
import { registerTaskTools, setTaskRuntime } from "./tools/tasks.ts";
import { allTools, toolsFor, toolsForSpecialist, WORK_SPECIALIST_FORBIDDEN_TOOLS, type SpecialistRunMeta, type ToolCtx } from "./tools/registry.ts";
import { ArtifactService, registerArtifactTools, setArtifactRuntime } from "./artifacts/index.ts";
import { startDiagnostics, type DiagnosticsRuntime } from "./diagnostics/index.ts";
import { RoomService, registerRoomTools, setRoomRuntime, type RoomWakeContext, type RoomWakeResult } from "./rooms/index.ts";
import { handleApprovalDeliverySettled, invalidateForOwnerMessage, submitApproval, sweepApprovals } from "./approvals.ts";
import { kickInbox } from "./inbox.ts";
import { setDb } from "./db/ambient.ts";
import { channel, registerChannel, startChannels, stopChannels, unregisterChannel } from "./channels/registry.ts";
import { channelHost } from "./channels/host.ts";
import { cardRows } from "./channels/card-rows.ts";
import { cardReplies, channelCommands } from "./channels/commands.ts";
import { ensureMainThread } from "./api/writes.ts";
import { FeishuChannel, feishuConfigured } from "./channels/feishu/plugin.ts";
import { saveNoticeCardState } from "./channels/feishu/actions.ts";
import { triageNoticeCard } from "./channels/feishu/cards.ts";
import { feishuAuthFlows } from "./channels/feishu/auth-flow.ts";
import { observerHooks } from "./channels/feishu/observer.ts";
import { larkCli, userIdentityReady } from "./channels/feishu/user.ts";
import { Scheduler } from "./timers/schedule.ts";
import { Sentinel } from "./timers/sentinel.ts";
import { Sources, configureSources } from "./sources/index.ts";
import { localPluginRunner } from "./sources/command.ts";
import { Triage, readByMe, type SendApproval } from "./triage/triage.ts";
import { sha8, type NoticeBatch } from "./triage/prompts.ts";
import { holdNotice, isQuiet } from "./import/quiet.ts";
import { proxyCall, proxyComplete } from "./triage/complete.ts";
import { runBackup } from "./backup.ts";
import { nodeCheck } from "./check.ts";
import { createApi, type Api, type WorkspaceRootSpec } from "./api/index.ts";
import { Push, morningFacts, enqueue as pushEnqueue } from "./push/queue.ts";
import { httpFcm } from "./push/fcm.ts";
import { OWNER_LANE } from "./timers/schedule.ts";
import { useCrypto } from "../../protocol/noise/crypto.ts";
import { nodeAead, nodeDh } from "../../protocol/noise/node-crypto.ts";
import { loadOrCreateHubKey, type HubKey } from "./link/keys.ts";
import { LinkService } from "./link/service.ts";
import { RelayLink } from "./link/relay-link.ts";
import { authorize } from "./link/roles.ts";
import { secret } from "./secrets.ts";
import { consoleConf } from "./config/load.ts";
import type { NodePeer, Session } from "./link/session.ts";
import { NodeRegistry } from "./tasks/nodes.ts";
import { TaskEngine } from "./tasks/engine.ts";
import { nodeRoutes } from "./tasks/node-api.ts";
import { nodeTools } from "./tasks/tools.ts";
import { runSourceNow } from "./sources/index.ts";
import { initProposals, review as improveReview, tick as improveTick } from "./improve/proposals.ts";
import { learnedSection } from "./improve/learned.ts";
import { runImprove, type ImproveJob } from "./improve/run.ts";
import { proxyLlm } from "./improve/llm.ts";
import { jobsConf } from "./config/load.ts";
import { ledgerHandlers, ledgerHooks, ledgerTexts, morningLedgerText } from "./ledgers/jobs.ts";
import { runTidy, shouldRunStartupTidy } from "./ledgers/tidy.ts";
import { registerLedgerTools } from "./ledgers/tools.ts";
import { setLedgerComplete } from "./ledgers/model.ts";
import { setImportComplete } from "./ledgers/imports.ts";
import { kickLens, recoverLens, setLensRunner } from "./lens/lens.ts";
import { chartFiles, pluginVersion } from "./lens/chart.ts";
import { LENS_NODE, nodeLensRunner } from "./lens/runner.ts";
import { dreamExpert, postDreamDiff, runDream } from "./memory/dream.ts";
import { migrateGovernanceToWiki, runScheduledWikiCompile } from "./memory/wiki-compiler.ts";
import { importRoutes } from "./import/routes.ts";
import { liveImportDeps } from "./import/wire.ts";
import { releaseNotice } from "./release.ts";
import { countActiveBlockers } from "./audit/traces.ts";

const APP = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

/** The running commit: REVISION (line 1 = sha) that deploy writes into a release; a dev checkout says "dev". */
export function revision(appDir = APP): { sha: string; subject: string } {
  const f = join(appDir, "REVISION");
  if (!existsSync(f)) return { sha: "dev", subject: "" };
  const [sha = "dev", , ...rest] = readFileSync(f, "utf8").trim().split("\n");
  return { sha, subject: rest.join(" ") };
}
export const VERSION = (JSON.parse(readFileSync(join(APP, "hub", "package.json"), "utf8")) as { version?: string }).version ?? "0.0.0";

export interface Hub {
  h: Home; db: Db; admin: Server; startedAt: number;
  proxy: import("node:http").Server; outbox: Outbox; node: NodeLink; dispatcher: Dispatcher; runner: Runner; api: Api;
  hubKey: HubKey; link: LinkService; nodes: NodeRegistry; tasks: TaskEngine;
  diagnostics: DiagnosticsRuntime; rooms: RoomService; artifacts: ArtifactService;
  close(): Promise<void>;
}

export interface BootOpts {
  /** tests inject a runner; the hub itself always uses pi */
  runner?: (proxyBase: string) => Runner;
  proxyPort?: number;
  /** tests hand the real FCM sender (push/fcm.ts) a fake fetch; the hub itself always uses the global one */
  fcmFetch?: typeof fetch;
  /** tests stand in for the lens plugin's chart scripts (lens/chart.ts); the hub itself always runs them */
  lensCharts?: typeof chartFiles;
  /** tests hand `sbot import` fake Feishu readers and a fake model; the hub builds them from lark-cli, secrets and the proxy */
  importDeps?: (proxyBase: string) => import("./import/routes.ts").ImportCtx["deps"];
  /** Optional read-only workspace roots exposed through `/api/v1/workspace/{files,file}`. */
  workspaceRoots?: readonly WorkspaceRootSpec[];
}

/** A triage draft (triage.ts) filed as W1d's send approval: the only way it leaves, and only as me after I approve. */
export const sendApproval = (db: Db) => (a: SendApproval) => submitApproval(db, {
  kind: "send", title: a.title, draft: a.draft, run_id: a.run_id, requester: a.requester, channel: a.channel, as_identity: a.as_identity,
  target: a.target, context: a.context, origin_lane: "triage",
  checks: { hits: Array.isArray((a.checks as { hits?: unknown })?.hits) ? ((a.checks as { hits: unknown[] }).hits.filter((x) => typeof x === "string") as string[]) : ["承诺检测结果读不出"] },
  trigger: { chat: a.trigger_chat, msg_id: a.trigger_msg_id, ts: a.trigger_ts },
  ...(a.redraft_of != null ? { redraft_of: a.redraft_of } : {}),
});

/** Sentinel's sink: one push row per alert (a fresh ref each time; Sentinel itself keeps a finding from repeating). */
export const sentinelAlert = (db: Db) => (cat: "alert_ops" | "alert_security", text: string) => {
  pushEnqueue(db, { cat, ref: `sentinel:${cat}:${Date.now()}:${randomUUID().slice(0, 8)}`, lane: "outlet:admin", text });
};

/**
 * Route a triage notice batch across admin outlets (#164):
 * - Feishu outlets (when plugin is running with cards capability): interactive Card JSON 2.0 + persisted batch state
 * - Non-Feishu outlets (client, future text-only channels): plain-text fallback
 */
export function deliverTriageNotice(db: Db, outbox: Pick<Outbox, "kick">, text: string, batch?: NoticeBatch): number[] {
  if (isQuiet()) {
    log("triage", "triage notice held back during import", { chars: text.length });
    holdNotice(text);
    return [];
  }
  const entries = channelsConf().outlets.admin ?? [];
  const ids: number[] = [];
  let savedBatchId: string | undefined;
  let cardPayload: string | undefined;

  for (const e of entries) {
    const { channel: chId, to } = parseOutlet(e);
    const p = chId === "client" ? undefined : channel(chId);
    if (chId !== "client" && !p) {
      log("outbox", "outlet has no channel running, skipped", { group: "admin", outlet: e });
      continue;
    }
    const target = { outlet: "admin", ...(to ? { to } : {}), surface: chId === "client" ? "client" : `${chId}:${to ?? ""}` };
    if (chId === "feishu" && p?.caps.cards && batch && batch.items.length > 0) {
      if (!savedBatchId) {
        savedBatchId = saveNoticeCardState(batch);
        cardPayload = JSON.stringify(triageNoticeCard({ ...batch, batchId: savedBatchId }));
      }
      ids.push(enqueue(db, {
        channel: chId,
        kind: "card",
        target,
        payload: cardPayload!,
        lane: "outlet:admin",
        idem_key: `tn:${savedBatchId}:${sha8(e)}`,
      }));
    } else {
      ids.push(enqueue(db, {
        channel: chId,
        kind: "text",
        target,
        payload: text,
        lane: "outlet:admin",
        ...(savedBatchId ? { idem_key: `tn:${savedBatchId}:${sha8(e)}` } : {}),
      }));
    }
  }
  if (ids.length) outbox.kick();
  return ids;
}

/**
 * The channel side (03 「channels」「timers 和 Sentinel」): Feishu when channels.yaml has it, then timers, Sentinel,
 * sources and triage. Every wake-up goes to the dispatcher (kickInbox). Returns the stop, in reverse order.
 */
async function startChannelSide(db: Db, h: Home, proxyBase: string, dispatcher: Dispatcher, outbox: Outbox, node: NodeLink, side: { triage?: Triage; scheduler?: Scheduler }, runner: Runner, triagePool: AgyTriagePool, kbTransport: LocalKbTransport, callLocalNode: LocalNodeCaller): Promise<() => Promise<void>> {
  // the morning report's facts from push (夜里来的, 省心中 · 第 N 天); what it took is marked once its input is written ※
  // (approvals, tasks, matters, lens, tidy, outlook: the ledgers' half, ledgers/morning.ts)
  let tookNight: (() => void) | undefined;
  const morning = (_name: string, j: { lane?: string; text?: string }) => {
    const f = morningFacts(db, Date.now(), j.lane ?? OWNER_LANE);
    tookNight = f.commit;
    return ["【早报：定时任务。下面是代码整理的事实，请据此给我发今天的早报】", j.text, morningLedgerText(), f.text].filter(Boolean).join("\n\n");
  };
  const host = channelHost(db);
  let ours = feishuConfigured() && !channel("feishu");
  if (ours) registerChannel(new FeishuChannel());
  const feishu = () => {
    const ch = channel("feishu");
    return ch instanceof FeishuChannel ? ch : undefined;
  };
  // a message (or confirmation reaction) from the user voids pending drafts (§触2.4, §读2.5, 03 作废)
  observerHooks.ownerMessage = (chat, ts, msgId, opts) => {
    invalidateForOwnerMessage(db, opts?.triggerOnly ? { trigger_msg_id: msgId } : { chat, after_ts: ts });
  };
  await startChannels(host);
  const f = feishu();
  const fallbackLark = larkCli(undefined, larkHomeEnv() ?? join(h.root, "lark"));
  // a command plugin runs as its own user on Linux (worker-exec plugin mode, not built yet) — never as the hub ※
  configureSources({ lark: f?.lark ?? fallbackLark, runner: process.platform === "linux" ? undefined : localPluginRunner });
  // Hot-reload Feishu channel when channels.yaml or FEISHU_APP_ID/FEISHU_APP_SECRET changes (no hub restart needed).
  let stopped = false;
  let feishuSync: Promise<void> = Promise.resolve();
  const syncFeishu = () => {
    const step = async () => {
      if (stopped) return;
      if (feishuConfigured()) {
        const cur = channel("feishu");
        if (!cur) {
          const ch = new FeishuChannel();
          registerChannel(ch);
          ours = true;
          await startChannels(host);
          configureSources({ lark: ch.lark });
        } else if (cur instanceof FeishuChannel) {
          await cur.reload();
        }
      } else if (ours) {
        const cur = feishu();
        if (cur) {
          await cur.stop();
          unregisterChannel("feishu");
          ours = false;
          configureSources({ lark: fallbackLark });
        }
      }
    };
    const next = feishuSync.then(step, step);
    feishuSync = next.catch((e) => log("feishu", "hot-reload failed", { err: String((e as Error)?.message ?? e).slice(0, 200) }));
    return next;
  };
  const unsubConfig = onConfigSaved((file) => {
    if (file === "channels.yaml") return syncFeishu();
  });
  const unsubSecret = onSecretWritten((name) => {
    if (name === "FEISHU_APP_ID" || name === "FEISHU_APP_SECRET") return syncFeishu();
  });
  const scheduler = new Scheduler({
    onFire: kickInbox, check: nodeCheck(node, h.root),
    replying: (l) => !!dispatcher.activeRun(l),
    texts: { morning, ...ledgerTexts },
    hooks: {
      ...ledgerHooks,
      opened: (n, j, key) => { if (j.do === "morning") { tookNight?.(); tookNight = undefined; } return ledgerHooks.opened(n, j, key); },
    },
    // the nightly backup (default job `backup`); a thrown error is the job's `failed`, which Sentinel reports
    handlers: {
      backup: async () => { await runBackup(db, h, backupConf()); },
      // §进2 (W5b): the run checks max_days / min_signals itself; review is the two-week look-back, then apply what's approved
      improve: async (_n, j) => { await runImprove({ db, blobs: h.blobs, llm: proxyLlm(db, proxyBase) }, j as ImproveJob); },
      improve_review: async () => { improveReview(db); await improveTick(); },
      // §读1.3 (W5d): the nightly tidy on the work tier, USER.md past the expert; the diff goes to the admin outlet
      dream: async () => { await runDream({ db, h, runner, expert: dreamExpert(harnessComplete(db, proxyBase, triagePool)) }); },
      dream_diff: async () => { await postDreamDiff(db, h); },
      // KB 1.0 Wave 1-C: lightweight batch LLM classifier (budgeted in ut.db:kv, writes via live local node)
      kb_l3_classify: async () => {
        const res = await runKbL3Classify({
          db,
          localKb: kbTransport,
          callLocalNode,
          complete: proxyCall(db, proxyBase, 60_000, "kb_l3:"),
        });
        if (!res.ok && res.error) throw new Error(res.error);
      },
      // KB 1.0 Wave 2-A: Layer 1 Entity Wiki compiler (hard-clamped work_only, <=5/run, <=10/day, <=80k input tokens/day)
      wiki_compile: async () => {
        await migrateGovernanceToWiki({ db, agentHome: h.agentHome, localKb: kbTransport });
        const res = await runScheduledWikiCompile({
          db,
          agentHome: h.agentHome,
          localKb: kbTransport,
          complete: proxyCall(db, proxyBase, 90_000, "wiki_compile:"),
        });
        if (!res.ok && res.error) throw new Error(res.error);
      },
      ...ledgerHandlers,
    },
  });
  side.scheduler = scheduler;
  // alerts go through push (03 Sentinel, §触1.1 D1): the route table decides night, FCM and the admin outlet
  const sentinel = new Sentinel({
    userReady: () => { const cur = feishu(); return cur ? userIdentityReady(cur.lark) : Promise.resolve(true); },
    alert: sentinelAlert(db),
  });
  const sources = new Sources();
  // group & DM drafts: W1d's runner in the others' read-only scope, W1d's commitment check, out only as a send approval
  const triage = new Triage({
    complete: harnessComplete(db, proxyBase, triagePool), runDraft: (j) => dispatcher.runDraft(j), commitCheck: harnessCommitChecker(db, proxyBase, triagePool),
    submitSend: sendApproval(db),
    notice: (text, batch) => { deliverTriageNotice(db, outbox, text, batch); },
    readIds: (ids) => { const cur = feishu(); return cur ? readByMe(cur.lark)(ids) : Promise.resolve(new Set<string>()); },
    kick: kickInbox,
  });
  side.triage = triage;
  scheduler.start(); sentinel.start(); sources.start(); triage.start();
  const startupTidyTimer = setTimeout(() => {
    if (stopped) return;
    try {
      if (!shouldRunStartupTidy()) return;
      void runTidy({ reason: "startup", windowDays: 14 }).catch((e) =>
        log("main", "startup auto-tidy failed", { err: String((e as Error)?.message ?? e).slice(0, 200) }),
      );
    } catch (e) {
      log("main", "startup auto-tidy check failed", { err: String((e as Error)?.message ?? e).slice(0, 200) });
    }
  }, 6_000);
  startupTidyTimer.unref?.();
  return async () => {
    stopped = true;
    clearTimeout(startupTidyTimer);
    unsubConfig();
    unsubSecret();
    await feishuSync;
    side.triage = undefined; side.scheduler = undefined;
    triage.stop(); sources.stop(); sentinel.stop(); scheduler.stop();
    await stopChannels();
    observerHooks.ownerMessage = () => {};
    if (ours) unregisterChannel("feishu");
  };
}

export function statusOf(hub: Pick<Hub, "db" | "startedAt" | "hubKey" | "link">): StatusRes {
  const tc = countActiveBlockers(hub.db);
  return StatusRes.parse({
    version: VERSION, hub_sha: revision().sha, protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
    hub_key_fingerprint: hub.hubKey.fingerprint, hub_pk: hub.hubKey.publicB64u,
    started_at: hub.startedAt, db_version: hub.db.userVersion(),
    relay: relayStatus(hub),
    trace_summary: { blocked: tc.blocked, failed: tc.failed },
  });
}

/** S7-M2: `remote` only once relay.remote is filled in, so a hub without one reads as it did before. */
function relayStatus(hub: Pick<Hub, "link">): StatusRes["relay"] {
  const r = consoleConf().relay;
  return {
    enabled: r.enabled, connected: hub.link.relay?.connected ?? false,
    ...(r.remote.enabled || r.remote.url ? { remote: { enabled: r.remote.enabled, connected: hub.link.remote?.connected ?? false } } : {}),
  };
}

/**
 * hub-admin.sock: the CLI is the client device `cli` (03 link). Everything goes through the one api dispatcher, writes
 * included (W3: the device writes moved there, inside client_ops; adminRequest gives each write its own op id).
 */
export function router(hub: Pick<Hub, "api">, adminOnly?: (req: Req) => Promise<{ status: number; body?: unknown } | undefined>): Handler {
  const cli = { device_id: "cli", role: "client" } as const;
  return async (req: Req) => {
    // `sbot import` (import/routes.ts): answered here, so only hub-admin.sock reaches it, never the relay
    const own = await adminOnly?.(req);
    if (own) return own;
    const out = await hub.api.dispatch(req, cli);
    return { status: out.status, body: out.body, ...(out.seq != null ? { seq: out.seq } : {}) };
  };
}

export async function boot(h: Home = homeOf(), o: BootOpts = {}): Promise<Hub> {
  const startedAt = Date.now();
  // 02 ※: hub and nodes use node:crypto (OpenSSL) for the Noise primitives
  useCrypto({ aead: nodeAead, dh: nodeDh });
  useConfigDir(h.config);
  // the config repo exists before it is read, so a fresh home starts with the seeded files
  const seeded = await ensureConfigRepo(h.config);
  loadAll();
  const db = openDb(h.db);
  const opened: { close(): unknown }[] = [];
  try {
    await addDefaultJobs(db, h.config);
    const rep = await ensureAgentHome(db, h.agentHome, undefined, revision().sha);
    // 06: the hub key exists from the first start (status shows it, pairing needs it); made before the secrets are
    // read so redact() learns it like every other file in keys/
    const hubKey = loadOrCreateHubKey(h.keys);
    const link = new LinkService(db, hubKey);
    // secrets go into memory once; from here on every log line, run item, event and card is redacted
    loadSecrets(h.secrets, h.keys);
    refreshKnown();
    setRedactor(redact);
    const diagnostics = startDiagnostics(h.root, { dbPath: h.db });
    opened.push({ close: () => diagnostics.close({ clean: false }) });
    if (!allTools().length) registerBuiltinTools();
    registerLedgerTools();
    registerKbTools();
    registerTaskTools();
    registerRoomTools();
    registerArtifactTools();

    const artifacts = new ArtifactService({ db, blobs: h.blobs });
    setArtifactRuntime(artifacts);
    opened.push({ close: () => setArtifactRuntime(undefined) });

    const outbox = new Outbox(db);
    outbox.onSettled((row, st, detail) => handleApprovalDeliverySettled(db, h.blobs, row, st, detail));
    notify.setAdminSink((text) => { toOutlet(db, "admin", text, { lane: "outlet:admin" }); outbox.kick(); });
    const node = new NodeLink(revision().sha);
    const proxy = await startProxy(db, h.blobs, o.proxyPort);
    opened.push({ close: () => proxy.close() });
    const proxyBase = `http://127.0.0.1:${(proxy.address() as { port: number }).port}/llm`;
    const harnessRunner = o.runner ? undefined : new HarnessRunner(h.pi, proxyBase);
    const runner = o.runner ? o.runner(proxyBase) : harnessRunner!;
    const triagePool = new AgyTriagePool(h.pi);
    opened.push({ close: () => { harnessRunner?.close(); triagePool.close(); } });
    if (process.env.UT_SKIP_AGY_PROBE !== "1") void refreshAgyDetection(harnessConf().binary).catch(() => {});
    // nodes and tasks (W4a): the registry answers hello; the engine runs task lanes and talks to sessions on nodes
    const nodes = new NodeRegistry({ db, hubSha: () => revision().sha, tools: nodeTools });
    // Wave R1 (AR-02): prefer local read-only kb.sqlite in-process, falling back to federated remote KB nodes.
    const kbTransport = createLocalKbTransport({ homeRoot: h.root, fallback: nodes });
    setKbNodes(kbTransport);
    opened.push({ close: () => { setKbNodes(undefined); kbTransport.close(); } });
    let pumpItem: ((run: string, lane: string, e: import("./runner/types.ts").ItemEvent) => void) | undefined;
    let tasksRef: TaskEngine | undefined;
    const wakeRoomParticipant = async (wakeCtx: RoomWakeContext): Promise<RoomWakeResult> => {
      const { room, participant, trigger, briefing } = wakeCtx;
      if (participant.kind === "node_agent") {
        if (!tasksRef) {
          return { text: "后台任务引擎尚未就绪，暂时无法派发节点智能体任务。" };
        }
        const dispatched = tasksRef.start({
          goal: trigger.text,
          context: briefing.text,
          node: participant.node_id ?? room.node_id ?? undefined,
          agent: participant.agent_type ?? undefined,
          repo: room.repo ?? undefined,
          room_id: room.id,
          matter_id: room.matter_id ?? undefined,
          origin_lane: `room:${room.id}`,
          room_mentions: [room.steward_id],
        });
        const taskId = String(dispatched.id);
        const taskStatus = String(dispatched.status);
        return {
          text: `已为 ${participant.label} 派发后台任务 ${taskId}（状态：${taskStatus}），执行完成后将自动回告本作战室。`,
          meta: { task_id: taskId, status: taskStatus },
        };
      }

      // `main` and `specialist` participants run strictly in work domain (§读5.1: zero personal/self data).
      const roomLane = `room:${room.id}:${participant.agent_id}`;
      const roomRunId = `rmr_${Date.now().toString(36)}_${randomBytes(3).toString("hex")}`;
      let specialistMeta: SpecialistRunMeta | undefined;
      let specialistPrompt: SpecialistPromptInfo | undefined;
      let tier: Tier = "chat";
      let specialistPolicySet = false;

      if (participant.kind === "specialist") {
        const spId = participant.specialist_id?.trim();
        const sp = spId ? specialistById(spId) : undefined;
        if (!sp || !sp.enabled) {
          throw new Error(`专项幕僚「${spId ?? participant.label}」未启用或不存在，无法在作战室中唤醒`);
        }
        const resolved = resolveSpecialistInstructions(sp, h.agentHome);
        specialistMeta = {
          id: sp.id,
          name: sp.name,
          domain: "work",
          readonly: sp.readonly,
          mcp_servers: [...sp.mcp_servers],
        };
        specialistPrompt = {
          id: sp.id,
          name: sp.name,
          description: sp.description,
          instructions: resolved.text,
          domain: "work",
          readonly: sp.readonly,
        };
        if (sp.tier && TIERS.includes(sp.tier)) tier = sp.tier;
        setSpecialistLanePolicy(roomLane, {
          id: sp.id,
          domain: "work",
          readonly: sp.readonly,
          allowedMcpIds: new Set(sp.mcp_servers),
        });
        specialistPolicySet = true;
      }

      const token = issueToken(db, { run_id: roomRunId, tier, requester: "room" });
      wakeCtx.onSteer((steerBriefing, steerMessage) =>
        runner.steer(roomLane, steerBriefing, steerMessage.seq),
      );

      const turn = { channel: "client", surface: "room", lane: roomLane, src: "owner@client" };
      const toolCtx: ToolCtx = {
        db,
        h,
        run_id: roomRunId,
        lane: roomLane,
        src: "owner@client",
        col: "typed",
        turn,
        node,
        kbNodes: kbTransport,
        tasks: tasksRef,
        taskNodes: nodes,
        replies: 0,
        signal: wakeCtx.signal,
        ...(specialistMeta ? { specialist: specialistMeta } : {}),
      };
      const tools = specialistMeta
        ? toolsForSpecialist("typed", specialistMeta)
        : toolsFor("typed").filter((t) => !WORK_SPECIALIST_FORBIDDEN_TOOLS.has(t.name));

      try {
        const res = await runner.run({
          lane: roomLane,
          role: "main",
          tier,
          session_ref: participant.session_ref ?? undefined,
          system: systemPrompt({
            files: promptFiles(h.agentHome, "typed", roomLane, { workOnly: true }),
            turn,
            src: "owner@client",
            col: "typed",
            lane: roomLane,
            learned: learnedSection(db, { mine: true, personal: false }),
            ...(specialistPrompt ? { specialist: specialistPrompt } : {}),
          }),
          input: briefing.text,
          tools,
          ctx: toolCtx,
          token,
          onItem: (e) => pumpItem?.(roomRunId, roomLane, e),
          signal: wakeCtx.signal,
        });
        if (res.stop === "error" && res.error) {
          throw new Error(res.error);
        }
        return {
          text: (res.output || res.fullText || "").trim() || "（本轮无文本输出）",
          ...(res.session_ref ? { session_ref: res.session_ref } : {}),
        };
      } finally {
        if (specialistPolicySet) clearSpecialistLanePolicy(roomLane);
        revokeRun(db, roomRunId);
      }
    };
    const rooms = new RoomService({ db, onWakeParticipant: wakeRoomParticipant });
    setRoomRuntime(rooms);
    opened.push({ close: () => setRoomRuntime(undefined) });

    const tasks = new TaskEngine({ db, h, nodes, rooms, onItem: (run, lane, e) => pumpItem?.(run, lane, e) });
    tasksRef = tasks;
    setTaskRuntime({ tasks, nodes });
    opened.push({ close: () => setTaskRuntime(undefined) });

    const resolveWorkspaceRoots = (): WorkspaceRootSpec[] => {
      const list: WorkspaceRootSpec[] = [];
      const seen = new Set<string>();
      const addRoot = (id: string, label: string, dirPath: string) => {
        const abs = resolve(dirPath);
        if (seen.has(abs) || !existsSync(abs)) return;
        try {
          if (!statSync(abs).isDirectory()) return;
        } catch {
          return;
        }
        seen.add(abs);
        list.push({ id, label, path: abs });
      };
      for (const spec of o.workspaceRoots ?? []) addRoot(spec.id, spec.label, spec.path);
      const envRoots = (process.env.UT_WORKSPACE_ROOTS ?? "")
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      envRoots.forEach((p, idx) => addRoot(`workspace-${idx + 1}`, basename(p) || `Workspace ${idx + 1}`, p));
      try {
        for (const [slug, spec] of Object.entries(reposConf())) {
          if (typeof spec?.url === "string" && existsSync(spec.url)) {
            addRoot(`repo:${slug}`, slug, spec.url);
          }
        }
      } catch {
        // repos.yaml optional
      }
      addRoot("agent-home", "Agent Home", h.agentHome);
      return list;
    };
    // the one role check (link/roles.ts) at the dispatcher's entry, for every transport
    // triage is started with the channels below; a redraft for one of its cards goes to it (approvals.requestRedraft)
    const side: { triage?: Triage; scheduler?: Scheduler } = {};
    // improve's proposals (W5b): C goes to the default node as a task in the improve job's repo ※
    initProposals({ db, blobs: h.blobs, agentHome: h.agentHome,
      startTask: (o) => tasks.start({ goal: o.goal, ...(o.context ? { context: o.context } : {}), ...(o.repo ? { repo: o.repo } : {}) }),
      repo: () => { const j = Object.values(jobsConf()).find((x) => x.do === "improve"); return typeof j?.repo === "string" ? j.repo : undefined; } });
    const redraftTriage = (id: number) => { void side.triage?.redraft(id); };
    const late: { d?: Dispatcher } = {};   // the api is made first (the dispatcher streams into its pump)
    // FCM stays off unless console.yaml fcm.enabled and the service account is in secrets.env (Push.fcmEnabled)
    const push = new Push({ db, fcm: httpFcm(o.fcmFetch), replying: (l) => !!late.d?.activeRun(l) });
    // Live local-node RPC bridge backed strictly by NodeLink live socket (503 local_node_offline if disconnected).
    const callLocalNode: LocalNodeCaller = async (path, body, timeoutMs = 15_000) => {
      if (!node.connected()) {
        return { status: 503, body: { error: "本机知识库写入节点未连接", code: "local_node_offline" } };
      }
      try {
        const r = await node.peerRequest("POST", path, body, { timeoutMs });
        return { status: r.status, body: r.body };
      } catch (e) {
        if (!node.connected()) {
          return { status: 503, body: { error: "本机知识库写入节点已断开", code: "local_node_offline" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        if (/没连上|断开了/.test(msg)) {
          return { status: 503, body: { error: msg, code: "local_node_offline" } };
        }
        return { status: 503, body: { error: msg || "本机知识库写入节点无响应", code: "kb_busy" } };
      }
    };
    const api = createApi({ push,
      db, blobs: h.blobs, home: h, hubSha: () => revision().sha, status: () => statusOf({ db, startedAt, hubKey, link }), authorize,
      runs: {
        activeRun: (l) => late.d?.activeRun(l),
        stopLane: (l) => late.d?.stopLane(l) ?? false,
        contextUsage: (l) => late.d?.contextUsage(l) ?? null,
        compactLane: (l, ins) => late.d
          ? late.d.compactLane(l, ins)
          : Promise.resolve({ ok: false, compacted: false, message: "当前运行调度器尚未就绪" }),
      },
      devices: link, redraftTriage, tasks, kbNodes: kbTransport, callLocalNode,
      wikiComplete: proxyCall(db, proxyBase, 90_000, "wiki_compile:"),
      rooms, artifacts, diagnostics, workspaceRoots: resolveWorkspaceRoots, startedAt, version: VERSION,
      node: nodeRoutes({ db, blobs: h.blobs, kbIncoming: h.kbIncoming, kbNodes: kbTransport, nodes, engine: tasks, callLocalNode }),
      itself: {
        status: {
          home: () => h,
          kbNodes: kbTransport,
          runSource: (id) => { void runSourceNow(id).catch(() => {}); return true; },
          runJob: (name) => { const s = side.scheduler; if (!s) return false; void s.runNow(name).catch((e) => log("timer", "run now failed", { job: name, err: String((e as Error)?.message ?? e).slice(0, 200) })); return true; },
        },
        writes: { agentHome: h.agentHome, secretsFile: h.secrets, keysDir: h.keys },
      },
    });
    ensureMainThread(db);
    pumpItem = (run, lane, e) => api.pump.onItem(run, lane, e);
    // the local node's requests: the same dispatcher, as device `local`, role `node`
    node.handle = (req, peer) => api.dispatch(req, { device_id: "local", role: "node", peer });
    node.onGone = () => nodes.gone("local");
    // the ledgers' model calls (tidy, body extract, imports, thread auto-title) follow active harness (agy Hydrogen when configured, else proxy)
    const ledgerModel = harnessComplete(db, proxyBase, triagePool);
    const autoTitler = createThreadAutoTitler(db, ledgerModel);
    const dispatcher = late.d = new Dispatcher({ db, h, runner, node, kbNodes: kbTransport, nodes, tasks, commitCheck: harnessCommitChecker(db, proxyBase, triagePool),
      onItem: (run, lane, e) => api.pump.onItem(run, lane, e),
      onRunDone: (o) => { void autoTitler(o).catch((e) => log("auto-title", "failed", { lane: o.lane, err: String((e as Error)?.message ?? e).slice(0, 200) })); },
      onCard: cardRows(db, () => channel("feishu") as FeishuChannel | undefined, {
        blobs: h.blobs,
        draftMessage: (msg, why) => side.triage ? side.triage.draft(msg, why, undefined, { onDemand: true }) : Promise.resolve(undefined),
      }),
      stream: (c) => channel(c.turn.channel)?.stream?.(c),
      // §触6.9 并行 F: the lists and /help, then W2a's /pair and /devices
      command: channelCommands(db, link.command), cardReply: cardReplies(db, redraftTriage) });
    // 06 删设备 step 4: stop a run the removed device started, if it is still its lane's run
    link.stopRun = (run, lane) => { if (dispatcher.activeRun(lane) === run) dispatcher.stopLane(lane); };
    // before anything can take new rows: what the last process left half done (§底1.2)
    dispatcher.recover();
    rooms.recover();
    await node.listen(h.node);
    opened.push(node);
    // channels before the outbox drains: a row for a channel that isn't registered yet would be marked unrouted
    setDb(db);   // the ported ledger/timer modules use the ambient db (db/ambient.ts)
    opened.push({ close: () => setDb(undefined) });
    setLedgerComplete((c) => ledgerModel({ ...c, tier: c.tier === "work" ? "work" : "light" }));
    setImportComplete((c) => ledgerModel({ tier: "light", system: c.system, user: c.user, maxTokens: c.maxTokens ?? 4000, json: true, requester: c.requester ?? "import" }));
    opened.push({ close: () => setLedgerComplete(undefined) });
    // readings a crash left running go back to the queue; the queue runs once a runner is set (lens/lens.ts ※)
    recoverLens();
    // W5d + #282: offline local node → loopback Ollama → explicit opt-in anonymized cloud → synchronous local_engine
    const lens = nodeLensRunner({
      db, engine: tasks, nodes, cloudComplete: ledgerModel,
      ...(o.lensCharts ? { charts: o.lensCharts } : {}),
    });
    lens.recover();
    setLensRunner(lens.run, pluginVersion(), lens.ready, lens.status);
    opened.push({ close: () => { setLensRunner(undefined); tasks.registerProfile("lens", undefined); } });
    const onOnline = nodes.onOnline;
    nodes.onOnline = (dev, hello) => { onOnline(dev, hello); if (dev === LENS_NODE) void kickLens(); };
    void kickLens();
    const stopSide = await startChannelSide(db, h, proxyBase, dispatcher, outbox, node, side, runner, triagePool, kbTransport, callLocalNode);
    opened.push({ close: stopSide });
    outbox.start();
    opened.push({ close: () => outbox.stop() });
    sweepApprovals(db);
    // the minute sweep also follows improve's C tasks and their PRs (improve/proposals.ts tick)
    const sweeper = setInterval(() => {
      try { sweepApprovals(db); } catch (e) { log("main", "approval sweep failed", { err: String((e as Error).message).slice(0, 200) }); }
      improveTick().catch((e) => log("main", "improve tick failed", { err: String((e as Error)?.message ?? e).slice(0, 200) }));
      // readings whose not_before passed, or that waited for the node
      void kickLens();
    }, 60_000);
    sweeper.unref();
    dispatcher.start();
    tasks.startLoop();
    opened.push({ close: () => tasks.stopLoop() });
    api.start();
    opened.push({ close: () => api.stop() });
    push.start();
    opened.push({ close: () => push.stop() });
    // threads that were never titled (older ones, Feishu topics from before auto-title covered them): once, off the start path
    const backfillTimer = setTimeout(() => {
      void autoTitler.backfillUntitled().catch((e) =>
        log("auto-title", "startup backfill failed", { err: String((e as Error)?.message ?? e).slice(0, 200) }));
    }, 8_000);
    backfillTimer.unref?.();
    const stopAutoTitle = () => { clearTimeout(backfillTimer); autoTitler.stop(); };
    opened.push({ close: stopAutoTitle });

    const hub: Hub = {
      h, db, startedAt, admin: undefined as unknown as Server, proxy, outbox, node, dispatcher, runner, api, hubKey, link, nodes, tasks,
      diagnostics, rooms, artifacts,
      async close() {
        await Promise.all(link.links().map((l) => l.close()));
        tasks.stopLoop();
        clearInterval(sweeper);
        stopAutoTitle();
        initProposals(undefined);
        push.stop();
        api.stop();
        await dispatcher.stop();
        harnessRunner?.close();
        triagePool.close();
        outbox.stop();
        await outbox.idle();
        feishuAuthFlows.closeAll();
        await stopSide();
        setRoomRuntime(undefined);
        setArtifactRuntime(undefined);
        setTaskRuntime(undefined);
        setKbNodes(undefined);
        kbTransport.close();
        setDb(undefined);
        await node.close();
        await new Promise<void>((res) => proxy.close(() => res()));
        proxy.closeAllConnections?.();
        await new Promise<void>((res) => hub.admin.close(() => res()));
        diagnostics.close({ clean: true });
        db.close();
      },
    };
    hub.admin = await startAdminSocket(h.run, router(hub, importRoutes({ db, h, deps: o.importDeps?.(proxyBase) ?? liveImportDeps(db, proxyBase) })));
    startRelayLink(hub);
    log("main", "hub up", { db_version: db.userVersion(), seeded_config: seeded.length });
    // one start, one notice: what was deployed (or rolled back to) and what the seed changed (10 「release.ts」)
    const startText = [releaseNotice(db, APP), seedNotice(rep)].filter(Boolean).join("\n\n");
    if (startText) await notify.admin(startText);
    return hub;
  } catch (e) {
    for (const x of opened.reverse()) { try { await x.close(); } catch { /* best effort */ } }
    db.close();
    throw e;
  }
}

/**
 * 06 「开关」: the link to the relay is off unless console.yaml relay.enabled (turning it on is a widening, config/
 * widening.ts). Read at boot ※: flipping it takes effect on the next start. RELAY_TOKEN stays in secrets.ts memory.
 * S7-M2: a second link to relay.remote (for the phone), under its own switch and its own RELAY_REMOTE_TOKEN — a
 * separate token because `ut up` rewrites RELAY_TOKEN for the loopback relay on every start. Off = no socket at all.
 */
function startRelayLink(hub: Hub) {
  const r = consoleConf().relay;
  if (r.enabled) {
    const token = secret("RELAY_TOKEN");
    if (!r.url || !token) log("link", "relay.enabled but relay.url or RELAY_TOKEN is missing; not connecting");
    else (hub.link.relay = relayLink(hub, r.url, token, "main")).start();
  }
  if (r.remote.enabled) {
    const token = secret("RELAY_REMOTE_TOKEN");
    if (!r.remote.url || !token) log("link", "relay.remote.enabled but relay.remote.url or RELAY_REMOTE_TOKEN is missing; not connecting");
    else (hub.link.remote = relayLink(hub, r.remote.url, token, "remote")).start();
  }
}

function relayLink(hub: Hub, url: string, token: string, label: "main" | "remote"): RelayLink {
  return new RelayLink({
    db: hub.db, hubKey: hub.hubKey, url, token, label,
    // a channel's `req` frames: straight to the api dispatcher (it authorizes); the session is the stream's conn
    // a node's channel also carries the hub's requests down (Session.request): it is that node's peer
    handle: (req, caller, conn) => hub.api.dispatch(req, { ...caller, conn, ...(caller.role === "node" ? { peer: conn as unknown as NodePeer } : {}) }),
    closed: (conn) => {
      hub.api.closeConn(conn);
      const who = (conn as unknown as Session).who;
      if (who?.role === "node") hub.nodes.gone(who.device_id, conn as unknown as NodePeer);
    },
    onPaired: hub.link.onPaired, onNewIp: hub.link.onNewIp,
  });
}

if (import.meta.main) {
  const hub = await boot();
  let stopping = false;
  const stop = async () => {
    if (stopping) return;
    stopping = true;
    log("main", "stopping");
    await hub.close();
    process.exit(0);
  };
  process.on("SIGINT", stop);
  process.on("SIGTERM", stop);
}
