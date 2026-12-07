// Everything on the wire that must only grow, in one place for scripts/protocol-check.ts (docs/tech/01 CI, IZ-10).
// Add a schema / route / entity here when you add it to the protocol; never remove one.
import { z } from "zod";
import * as F from "./frames.ts";
import * as api from "./api/meta.ts";
import * as form from "./api/config-form.ts";
import * as status from "./api/status.ts";
import * as node from "./node/hello.ts";
import * as ent from "./api/entities.ts";
import * as stream from "./api/stream.ts";
import * as read from "./api/read.ts";
import * as devices from "./api/devices.ts";
import * as pair from "./pair.ts";
import * as write from "./api/write.ts";
import * as push from "./api/push.ts";
import * as nv1 from "./node/v1.ts";
import * as kb from "./node/kb.ts";
import * as tasks from "./api/tasks.ts";
import * as ledgers from "./api/ledgers.ts";
import * as itself from "./api/itself.ts";
import * as traces from "./api/traces.ts";
import * as localImage from "./api/local-image.ts";
import * as localFile from "./api/local-file.ts";
import * as plan from "./plan.ts";
import * as rooms from "./api/rooms.ts";
import * as artifacts from "./api/artifacts.ts";
import * as search from "./api/search.ts";
import * as diagnostics from "./api/diagnostics.ts";
import * as projects from "./api/projects.ts";
import * as apiKb from "./api/kb.ts";
import * as apiWiki from "./api/wiki.ts";

/** Every exported zod schema of a W5+ route file, as `<prefix>.<ExportName>`: renaming an export counts as removing it. */
function exported(prefix: string, mod: Record<string, unknown>): Record<string, z.ZodType> {
  return Object.fromEntries(Object.entries(mod).filter(([, v]) => v instanceof z.ZodType).map(([k, v]) => [`${prefix}.${k}`, v as z.ZodType]));
}

export const SCHEMAS: Record<string, z.ZodType> = {
  "frame.req": F.Req, "frame.res": F.Res, "frame.cancel": F.Cancel, "frame.ev": F.Ev, "frame.delta": F.Delta,
  "frame.snapshot": F.Snap, "frame.beat": F.Beat, "frame.reset": F.Reset, "frame.auth": F.Auth, "frame.pair": F.Pair,
  "api.meta.res": api.MetaRes, "api.status.res": status.StatusRes,
  "api.system.storage.res": status.StorageRes,
  "api.system.storage.prune.req": status.StoragePruneReq,
  "api.system.storage.prune.res": status.StoragePruneRes,
  "api.config.form_spec": form.FormSpec, "api.config.form": form.FormPayload, "api.config.form_preview": form.FormPreview,
  "api.error": read.ErrorRes,
  "api.bootstrap.req": stream.BootstrapReq, "api.bootstrap.res": stream.BootstrapRes,
  "api.stream.req": stream.StreamReq, "api.stream.res": stream.StreamRes,
  "api.stream.item.req": stream.StreamItemReq, "api.stream.item.res": stream.StreamItemRes,
  "api.threads.query": read.ThreadsQuery, "api.threads.res": read.ThreadsRes,
  "api.thread_items.query": read.ThreadItemsQuery, "api.thread_items.res": read.ThreadItemsRes,
  "api.approvals.query": read.ApprovalsQuery, "api.approvals.res": read.ApprovalsRes,
  "api.devices.query": read.DevicesQuery, "api.devices.res": read.DevicesRes,
  "api.blobs.query": read.BlobQuery, "api.blobs.res": read.BlobRes,
  ...Object.fromEntries(Object.entries(ent.ENTITY_DATA).map(([k, s]) => [`entity.${k}`, s])),
  "node.hello": node.Hello, "node.hello.res": node.HelloRes, "node.agent_probe": node.AgentProbe,
  "node.exec": node.Exec, "node.exec.res": node.ExecRes,
  "node.fs.read": node.FsRead, "node.fs.read.res": node.FsReadRes, "node.fs.write": node.FsWrite,
  "api.devices.rename": devices.DeviceRename,
  "api.devices.invite": devices.InviteReq, "api.devices.invite.res": devices.InviteRes, "pair.code": pair.PairCode,
  // W3: writes
  "api.client_op_id": write.CLIENT_OP_ID, "api.conflict": write.Conflict,
  "api.threads.create": write.ThreadCreateReq, "api.threads.patch": write.ThreadPatchReq, "api.thread.res": write.ThreadRes,
  "api.messages.req": write.MessageReq, "api.messages.res": write.MessageRes, "api.input.res": write.InputRes,
  "api.runs.stop": write.RunStopReq, "api.runs.stop.res": write.RunStopRes,
  "api.approvals.decide": write.DecideReq, "api.approval.res": write.ApprovalRes, "api.approvals.draft": write.DraftReq,
  "api.approvals.redraft": write.RedraftReq, "api.approvals.snooze": write.SnoozeReq, "api.approvals.snooze.res": write.SnoozeRes,
  "api.approvals.retry": write.ApprovalRetryReq,
  "api.approvals.delivery.query": read.ApprovalsDeliveryQuery, "api.approvals.delivery.res": read.ApprovalsDeliveryRes,
  "api.approvals.retry_stuck": write.ApprovalsRetryStuckReq, "api.approvals.retry_stuck.res": write.ApprovalsRetryStuckRes,
  "api.presence.req": push.PresenceReq, "api.presence.res": push.PresenceRes,
  "api.reads.req": push.ReadReq, "api.reads.res": push.ReadRes,
  "api.push_token.req": push.PushTokenReq, "api.push_token.res": push.PushTokenRes,
  "api.ease.req": push.EaseReq, "api.ease.res": push.EaseRes, "push.data": push.PushData,
  // W4: tasks and nodes
  "api.tasks.query": tasks.TasksQuery, "api.tasks.res": tasks.TasksRes, "api.task.res": tasks.TaskRes, "api.nodes.res": tasks.NodesRes,
  "api.tasks.start": tasks.TaskStart, "api.tasks.start.res": tasks.TaskStartRes,
  "api.tasks.steer": tasks.TaskSteer, "api.tasks.steer.res": tasks.TaskSteerRes,
  "api.tasks.move": tasks.TaskMove, "api.tasks.action.res": tasks.TaskActionRes,
  "api.tasks.dep": tasks.TaskDep, "api.tasks.patch": tasks.TaskPatchReq,
  "api.tasks.watch": tasks.TaskWatchReq, "api.tasks.watch.res": tasks.TaskWatchRes,
  "api.worktrees.cleanup": tasks.WorktreeCleanupReq, "api.worktrees.cleanup.res": tasks.WorktreeCleanupRes,
  "node.agent_event": nv1.AgentEvent, "node.event": nv1.NodeEvent,
  "node.task_events": nv1.TaskEvents, "node.task_events.res": nv1.TaskEventsRes,
  "node.tool_call": nv1.ToolCall, "node.tool_call.res": nv1.ToolCallRes,
  "node.permission": nv1.PermissionPost, "node.permission.res": nv1.PermissionPostRes,
  "node.permission.answer": nv1.PermissionAnswer, "node.permission.answer.res": nv1.PermissionAnswerRes,
  "node.status": nv1.NodeStatus, "node.blob_put": nv1.BlobPut, "node.blob_put.res": nv1.BlobPutRes,
  "node.session.open": nv1.SessionOpen, "node.session.open.res": nv1.SessionOpenRes,
  "node.session.turn": nv1.TurnReq, "node.session.steer.res": nv1.SteerRes, "node.session.release.res": nv1.ReleaseRes,
  "node.git.checks": nv1.GitChecks, "node.git.checks.res": nv1.GitChecksRes,
  "node.worktrees.cleanup": nv1.WorktreeCleanup, "node.worktrees.cleanup.res": nv1.WorktreeCleanupRes,
  "node.kb.capability": kb.KbCapability,
  "node.kb.query": kb.KbQueryReq,
  "node.kb.query.res": kb.KbQueryRes,
  "node.kb.l3_result_item": kb.L3ResultItem,
  "node.kb.l3_batch_response": kb.L3BatchResponse,
  "node.kb.apply_meta": kb.KbApplyMetaReq,
  "node.kb.apply_meta.res": kb.KbApplyMetaRes,
  "node.kb.apply_l3": kb.KbApplyL3Req,
  "node.kb.apply_l3.res": kb.KbApplyL3Res,
  "node.kb.notify": kb.KbNotifyReq,
  "node.kb.notify.res": kb.KbNotifyRes,
  "node.kb.missing_blobs": kb.KbMissingBlobsReq,
  "node.kb.missing_blobs.res": kb.KbMissingBlobsRes,
  "node.kb.commit_blob": kb.KbCommitBlobReq,
  "node.kb.commit_blob.res": kb.KbCommitBlobRes,
  "node.kb.delta_upsert_item": kb.KbDeltaUpsertItem,
  "node.kb.push_delta": kb.KbPushDeltaReq,
  "node.kb.push_delta.res": kb.KbPushDeltaRes,
  "node.kb.render_preview": kb.KbRenderPreviewReq,
  "node.kb.render_preview.res": kb.KbRenderPreviewRes,
  "plan.step": plan.PlanStep,
  // W5: 读参觉改、它自己. The entities are in ENTITY_DATA since W5a (same keys; registering twice is harmless).
  ...Object.fromEntries(Object.entries(ent.W5_ENTITY_DATA).map(([k, s]) => [`entity.${k}`, s])),
  "entity.revisit": ent.Revisit,
  "entity.chart_data": ent.ChartData,
  "entity.chart_data.bazi": ent.BaziChartData,
  "entity.chart_data.ziwei": ent.ZiweiChartData,
  "entity.chart_data.liuyao": ent.LiuyaoChartData,
  ...exported("api.ledgers", ledgers),
  ...exported("api.itself", itself),
  ...exported("api.traces", traces),
  ...exported("api.local_image", localImage),
  ...exported("api.local_file", localFile),
  // v0.27: War Rooms, HTML Artifacts/Widgets, Global Search/Workspace, Diagnostics/MCP Test/Compaction
  ...exported("api.rooms", rooms),
  ...exported("api.artifacts", artifacts),
  ...exported("api.search", search),
  ...exported("api.diagnostics", diagnostics),
  // PD-08 (#307): Lightweight Project containers
  ...exported("api.projects", projects),
  // KB 1.0 Wave 1-C
  ...exported("api.kb", apiKb),
  // KB 1.0 Wave 2-A/2-B: Layer 1 Entity Wiki
  ...exported("api.wiki", apiWiki),
};

/** Routes implemented so far ("METHOD path"). 02's table is the plan; this is what exists. */
export const ROUTES: readonly string[] = [
  "GET /api/v1/meta", "GET /api/v1/status",
  "GET /api/v1/system/storage", "POST /api/v1/system/storage/prune",
  // W2b: read-only
  "POST /api/v1/bootstrap", "POST /api/v1/stream", "POST /api/v1/stream/expand", "POST /api/v1/stream/collapse",
  "GET /api/v1/threads", "GET /api/v1/threads/:id/items", "GET /api/v1/approvals", "GET /api/v1/devices",
  "GET /api/v1/blobs/:sha", "GET /api/v1/local-image", "GET /api/v1/local-file",
  // W2a: device writes (W3a: exposed over paired clients via client_ops too)
  "PATCH /api/v1/devices/:id", "DELETE /api/v1/devices/:id", "POST /api/v1/devices/invites",
  // W3a: writes (threads, messages/inputs, run stop, approvals)
  "POST /api/v1/threads", "PATCH /api/v1/threads/:id", "POST /api/v1/threads/:id/messages",
  "DELETE /api/v1/inputs/:id", "POST /api/v1/runs/:id/stop",
  "POST /api/v1/approvals/:id/decide", "PUT /api/v1/approvals/:id/draft",
  "POST /api/v1/approvals/:id/redraft", "POST /api/v1/approvals/:id/snooze",
  "POST /api/v1/approvals/:id/retry",
  // S3: batch delivery summary and 「全部重试」
  "GET /api/v1/approvals/delivery", "POST /api/v1/approvals/retry-stuck",
  // W3b: push, presence, read marks, 省心
  "POST /api/v1/presence", "POST /api/v1/reads", "PUT /api/v1/devices/self/push-token", "PUT /api/v1/ease",
  // W4a: task and node reads; task writes (W3a write layer, client_ops)
  "GET /api/v1/tasks", "GET /api/v1/tasks/:id", "GET /api/v1/nodes",
  "POST /api/v1/tasks", "PATCH /api/v1/tasks/:id", "POST /api/v1/tasks/:id/watch",
  "POST /api/v1/tasks/:id/steer", "POST /api/v1/tasks/:id/stop",
  "POST /api/v1/tasks/:id/cancel", "POST /api/v1/tasks/:id/move", "POST /api/v1/nodes/:id/worktrees/cleanup",
  // W5a: 读参觉改 (ledgers)
  "GET /api/v1/morning",
  "GET /api/v1/matters", "GET /api/v1/matters/:id", "POST /api/v1/matters/:id/regroup", "PATCH /api/v1/matters/:id/stage",
  "POST /api/v1/matters/:id/review",
  "POST /api/v1/matter-ops/:id/undo",
  // #160: a matter (mainline or 子事) opened by hand
  "POST /api/v1/matters",
  // #107: matter ↔ KB entity, one timeline per matter / project
  "GET /api/v1/matters/:id/kb", "POST /api/v1/matters/:id/kb", "POST /api/v1/matters/:id/kb/unbind",
  "GET /api/v1/matters/:id/timeline", "GET /api/v1/kb/entities/:id/timeline",
  "GET /api/v1/events", "PATCH /api/v1/events/:id",
  "GET /api/v1/topics", "GET /api/v1/topics/events", "POST /api/v1/topics/link",
  "GET /api/v1/tidy", "POST /api/v1/tidy/:id", "POST /api/v1/tidy/:id/undo", "POST /api/v1/tidy/run",
  "GET /api/v1/timeline", "POST /api/v1/notes",
  "GET /api/v1/persons", "GET /api/v1/persons/:id", "PATCH /api/v1/persons/:id", "POST /api/v1/persons/merge", "POST /api/v1/persons/:id/split",
  "POST /api/v1/relations", "POST /api/v1/relations/:id",
  "GET /api/v1/graph", "GET /api/v1/graph/path", "POST /api/v1/graph/rebuild",
  "GET /api/v1/imports", "POST /api/v1/imports/preview", "POST /api/v1/imports", "POST /api/v1/imports/:id/undo",
  "GET /api/v1/body", "POST /api/v1/body", "POST /api/v1/body/uploads", "POST /api/v1/body/:id/confirm", "DELETE /api/v1/body/:id",
  "PUT /api/v1/body/sync", "POST /api/v1/body/sync/days",
  "GET /api/v1/self/items", "POST /api/v1/self/items", "PATCH /api/v1/self/items/:id", "POST /api/v1/self/items/:id/mark", "DELETE /api/v1/self/items/:id",
  "GET /api/v1/self/pages", "GET /api/v1/self/page", "PUT /api/v1/self/page", "GET /api/v1/self/charts",
  "GET /api/v1/self/page/history", "POST /api/v1/self/page/rollback",
  "GET /api/v1/self/profile", "PUT /api/v1/self/profile", "POST /api/v1/self/profile/rollback",
  "GET /api/v1/lenses", "POST /api/v1/lenses/preview", "GET /api/v1/lenses/cities", "GET /api/v1/lenses/mirror", "POST /api/v1/lenses/mirror/feedback",
  "GET /api/v1/readings", "GET /api/v1/readings/:id", "POST /api/v1/readings", "POST /api/v1/readings/:id/revisits",
  "GET /api/v1/crosschecks", "POST /api/v1/crosschecks", "GET /api/v1/crosschecks/:id", "POST /api/v1/crosschecks/:id/revisit", "GET /api/v1/disagreements",
  "GET /api/v1/outlooks", "POST /api/v1/outlooks/:id/revisits",
  "GET /api/v1/reviews", "GET /api/v1/reviews/:id",
  "GET /api/v1/suggestions", "POST /api/v1/suggestions/:id/act",
  "GET /api/v1/dismissals", "POST /api/v1/dismissals", "POST /api/v1/dismissals/:id/lift",
  // W5b: 它自己 (status, models + probe, config, secrets, learned, proposals)
  "GET /api/v1/usage", "GET /api/v1/runs", "GET /api/v1/runs/:id", "GET /api/v1/runs/:id/requests", "GET /api/v1/overview",
  "GET /api/v1/traces", "GET /api/v1/traces/:traceId",
  "GET /api/v1/sources", "POST /api/v1/sources/:id/run",
  "GET /api/v1/jobs", "POST /api/v1/jobs/:name/run",
  "GET /api/v1/dream", "GET /api/v1/health",
  "GET /api/v1/memory/log", "GET /api/v1/memory/pages", "GET /api/v1/memory/page", "GET /api/v1/memory/search",
  "GET /api/v1/memory/kb-status", "GET /api/v1/memory/kb-query", "POST /api/v1/memory/kb-query",
  "GET /api/v1/memory/kb-board", "POST /api/v1/memory/kb-claim-stage",
  "GET /api/v1/memory/commits/:sha", "POST /api/v1/memory/rollback",
  "GET /api/v1/models", "POST /api/v1/models/probe", "PUT /api/v1/models/:tier",
  "GET /api/v1/groups", "POST /api/v1/groups/:id",
  "GET /api/v1/learned", "POST /api/v1/learned/:id/veto",
  "GET /api/v1/proposals", "GET /api/v1/proposals/:id", "POST /api/v1/proposals/:id/decide",
  "GET /api/v1/config", "GET /api/v1/config/changes", "GET /api/v1/config/:file", "PUT /api/v1/config/:file",
  "GET /api/v1/config/:file/form", "POST /api/v1/config/:file/form/preview", "PUT /api/v1/config/:file/form", "POST /api/v1/config/:file/rollback",
  "GET /api/v1/secrets", "PUT /api/v1/secrets/:name", "DELETE /api/v1/secrets/:name",
  // Connectors: Feishu status, lark-cli sync, group review & QR auth flow
  "GET /api/v1/connectors/feishu/status", "POST /api/v1/connectors/feishu/sync-lark",
  "POST /api/v1/connectors/feishu/groups/review",
  "POST /api/v1/connectors/feishu/qr/start",
  "GET /api/v1/connectors/feishu/qr/:id", "POST /api/v1/connectors/feishu/qr/:id/apply",
  // v0.27: Multi-Agent War Rooms (work domain)
  "GET /api/v1/rooms", "POST /api/v1/rooms", "GET /api/v1/rooms/:id", "PATCH /api/v1/rooms/:id",
  "POST /api/v1/rooms/:id/members", "DELETE /api/v1/rooms/:id/members/:agentId",
  "GET /api/v1/rooms/:id/messages", "POST /api/v1/rooms/:id/messages",
  // v0.27: In-App HTML Artifacts & Inline Widgets
  "GET /api/v1/artifacts", "POST /api/v1/artifacts", "GET /api/v1/artifacts/:id", "PATCH /api/v1/artifacts/:id",
  "GET /api/v1/artifacts/:id/bundle",
  // v0.27: Global Full-Text Search & Read-Only Workspace Files
  "GET /api/v1/search", "GET /api/v1/workspace/files", "GET /api/v1/workspace/file",
  // v0.27: Diagnostics, MCP Test & Thread Context Compaction
  "GET /api/v1/diagnostics/overview", "GET /api/v1/diagnostics/logs", "GET /api/v1/diagnostics/problems",
  "POST /api/v1/diagnostics/bundle", "POST /api/v1/mcp/test",
  "GET /api/v1/threads/:id/context", "POST /api/v1/threads/:id/compact",
  // PD-08 (#307): Lightweight Project containers
  "GET /api/v1/projects", "POST /api/v1/projects", "PATCH /api/v1/projects/:id", "POST /api/v1/projects/:id/archive",
  // KB 1.0 Wave 1-C
  "GET /api/v1/kb/docs", "GET /api/v1/kb/doc", "POST /api/v1/kb/doc-meta", "GET /api/v1/kb/original",
  // KB 1.0 Wave 2-A/2-B: Layer 1 Entity Wiki
  "GET /api/v1/wiki/entities", "GET /api/v1/wiki/entity", "POST /api/v1/wiki/curate", "POST /api/v1/wiki/compile",
  // /node/v1: node → hub (served by the hub), then hub → node (served by the node, W4b)
  "POST /node/v1/hello", "POST /node/v1/status",
  "POST /node/v1/tasks/:id/events", "POST /node/v1/permissions", "POST /node/v1/tool-calls", "POST /node/v1/blobs",
  "POST /node/v1/sessions", "POST /node/v1/sessions/:ref/turns", "POST /node/v1/sessions/:ref/steer",
  "POST /node/v1/sessions/:ref/interrupt", "DELETE /node/v1/sessions/:ref",
  "POST /node/v1/permissions/:request_id", "POST /node/v1/git/checks", "POST /node/v1/worktrees/cleanup",
  "POST /node/v1/kb/query", "POST /node/v1/kb/apply-meta", "POST /node/v1/kb/apply-l3", "POST /node/v1/kb/notify",
  "POST /node/v1/kb/render-preview",
  "POST /node/v1/exec", "POST /node/v1/fs/read", "POST /node/v1/fs/write",
];

/** Entity names carried by `ev` frames. */
export const ENTITIES: readonly string[] = [...ent.ENTITY_NAMES];
