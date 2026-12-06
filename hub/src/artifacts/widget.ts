// UnTread Generative UI widget guidelines and Hub artifact/widget tools (`visualize_guidelines`, `render_widget`, `publish_artifact`).
// Adapted from Eta `widget/guidelines.ts` and `widget/tools.ts` for UnTread's isolated `ut-artifact://` runtime,
// CSS theme variables, `sendPrompt(text)` composer bridge, and versioned CAS ArtifactService.
// Column policy (§底3.1): available in `typed` and `system` turns; NEVER exposed in `others` conversations.
import { z } from "zod";
import { putBlob } from "../blobs.ts";
import { redact, redactDeep } from "../tools/redact.ts";
import { registerTool, toolNamed, type ToolCtx } from "../tools/registry.ts";
import { ArtifactService } from "./service.ts";

export const WIDGET_MODULES = [
  "interactive",
  "chart",
  "diagram",
  "mockup",
  "art",
] as const;

export type WidgetModule = (typeof WIDGET_MODULES)[number];

export const ARTIFACT_TOOL_NAMES = [
  "visualize_guidelines",
  "render_widget",
  "publish_artifact",
] as const;

const MAX_INLINE_WIDGET_BYTES = 120_000;
const RUN_ITEM_INLINE_MAX_BYTES = 16 * 1024;
const RUN_ITEM_PREVIEW_CHARS = 2048;

let boundArtifactService: ArtifactService | undefined;

/** Bind the live Hub ArtifactService for artifact/widget tools (mirrors `setRoomRuntime` / `setTaskRuntime`). */
export function setArtifactRuntime(service: ArtifactService | undefined): void {
  boundArtifactService = service;
}

function serviceFor(ctx: ToolCtx): ArtifactService {
  if (boundArtifactService) return boundArtifactService;
  return new ArtifactService({ db: ctx.db, blobs: ctx.h.blobs });
}

const CORE_GUIDELINES = `# UnTread Generative UI Widgets

A widget is an HTML or SVG fragment rendered inline below your reply inside an isolated sandboxed frame (Electron \`ut-artifact://\` origin or sandboxed iframe, ~640px wide in chat).
Use a widget when visual structure beats prose: charts, interactive explainers, architecture diagrams, KPI dashboards, or UI mockups. Keep your prose summary to 1-2 sentences highlighting the takeaway without repeating every number.

## Structure & Sizing
- Emit an HTML fragment (no \`<!doctype>\`, \`<html>\`, \`<head>\`, or \`<body>\`), or a standalone \`<svg viewBox="0 0 640 H" width="100%">\`.
- Order: compact \`<style>\` first, semantic HTML markup with real initial text/numbers second, and \`<script>\` last.
- Keep inline widgets compact (ideally under 40 KB; hard cap 120 KB). Height auto-resizes to fit content; never hardcode \`height: 100vh\`.
- For full multi-file HTML pages or downloadable sites the user should keep and version (v1/v2/...), use \`publish_artifact\` instead of \`render_widget\`.

## UnTread Theme Variables (Light & Dark Adaptive)
Always style with the host CSS variables so widgets adapt seamlessly when the user switches themes:
- Text: \`--color-text-primary\`, \`--color-text-secondary\`, \`--color-text-tertiary\`
- Surfaces: \`--color-background-primary\` (transparent page backdrop), \`--color-background-secondary\` (cards/panels)
- Borders: \`--color-border-primary\`, \`--color-border-secondary\`, \`--color-border-tertiary\`
- Semantic states: \`--color-text-info\`, \`--color-text-success\`, \`--color-text-warning\`, \`--color-text-danger\` and \`--color-background-info\`, \`--color-background-success\`, \`--color-background-warning\`, \`--color-background-danger\`
- Data palette: \`--color-series-1\` through \`--color-series-6\`
- Typography: \`--font-sans\`, \`--font-mono\` (tabular numbers, code)

## Libraries, Network & Composer Bridge
- External network access (\`allow_network: true\`) is enabled by default so you may load pinned CDN libraries (e.g. Chart.js 4.4.1, D3 7.8.5, Mermaid) or remote resources; the user can toggle any widget/artifact offline at any time.
- Call \`sendPrompt(text)\` ONLY from an explicit user click (e.g. a follow-up action button) to prefill the user's composer without auto-sending. Never call \`sendPrompt\` on page load.
- Write all labels and copy in the user's language.
`;

const MODULE_SECTIONS: Record<WidgetModule, string> = {
  interactive: `## Interactive Explainers
- Place controls (range sliders, segmented buttons, selects) above or beside the output they update so cause and effect remain visible together.
- Update on \`input\` events (not \`change\`) for live feedback, and compute the initial state in script to match initial markup.
- Format numbers with \`Intl.NumberFormat\` and present 2-4 headline KPI cards in a responsive grid (\`repeat(auto-fit, minmax(140px, 1fr))\`).
`,
  chart: `## Charts (Chart.js / SVG)
- Wrap Chart.js canvases in an explicit-height container: \`<div style="position:relative;height:260px"><canvas id="c"></canvas></div>\` with \`responsive: true, maintainAspectRatio: false\`.
- Read live theme tokens via \`const css = (n) => getComputedStyle(document.documentElement).getPropertyValue(n).trim();\` and apply \`--color-series-1..6\`, \`--color-text-secondary\`, and \`--color-border-tertiary\`.
- Keep 1-3 focused charts per widget; place concise metric cards above the chart and format axes cleanly (k, %, currency).
`,
  diagram: `## Diagrams (SVG)
- Use \`<svg viewBox="0 0 640 H" width="100%">\` with tight vertical bounds.
- Lay nodes on a clean grid with generous text padding, centered labels (\`text-anchor="middle" dominant-baseline="central"\`), and crisp orthogonal or straight connectors with arrowheads.
- Maintain a single primary reading direction (top-to-bottom or left-to-right) and avoid crossing arrows over boxes.
`,
  mockup: `## UI Mockups
- Render at realistic target width (e.g. 340px centered for mobile, 100% for desktop panels) using clean hairlines (\`--color-border-secondary\`) and realistic sample data (never lorem ipsum).
- Provide compact state-switch buttons at the top when illustrating multiple UI states.
`,
  art: `## Illustration & Animation
- Prefer lightweight inline SVG for static visuals, or a DPR-scaled \`<canvas>\` with \`requestAnimationFrame\` for motion.
- Respect \`matchMedia('(prefers-reduced-motion: reduce)').matches\` by rendering a single clean static frame.
`,
};

/** Return concise UnTread Generative UI widget guidelines for the requested module(s). */
export function visualizeGuidelines(modules: readonly WidgetModule[] = ["interactive", "chart"]): string {
  const unique = [...new Set(modules)].filter((m): m is WidgetModule =>
    (WIDGET_MODULES as readonly string[]).includes(m),
  );
  return [CORE_GUIDELINES, ...unique.map((m) => MODULE_SECTIONS[m])].join("\n");
}

function slugName(raw: string, fallback: string): string {
  const normalized = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9\u4e00-\u9fff_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 80);
  return normalized || fallback;
}

function scopeFromCtx(ctx: ToolCtx): { thread_id?: string; room_id?: string; task_id?: string } {
  if (ctx.lane.startsWith("room:")) {
    const roomId = ctx.lane.slice(5).split(":")[0]?.trim();
    if (roomId) return { room_id: roomId };
  }
  if (ctx.lane.startsWith("task:")) {
    const taskId = ctx.lane.slice(5).trim();
    if (taskId) return { task_id: taskId };
  }
  const thread = ctx.db.one<{ id: string }>("SELECT id FROM threads WHERE lane = ?", ctx.lane);
  if (thread?.id) return { thread_id: String(thread.id) };
  return {};
}

/**
 * Emit a `kind='widget'` run_item so timeline views render inline widgets or HTML artifact bars immediately
 * without shifting `liveKeyOf` assistant message counters (`views.ts` counts only `kind='assistant'`).
 */
function emitWidgetRunItem(ctx: ToolCtx, name: string, payload: Record<string, unknown>): void {
  if (!ctx.lane || !ctx.run_id) return;
  const redacted = redactDeep(payload);
  const rawJson = JSON.stringify(redacted);
  const now = Date.now();
  let bodyJson = rawJson;
  let bodyRef: string | null = null;
  if (Buffer.byteLength(rawJson, "utf8") > RUN_ITEM_INLINE_MAX_BYTES) {
    bodyRef = putBlob(ctx.h.blobs, rawJson);
    bodyJson = JSON.stringify({
      ...redacted,
      ...(typeof (redacted as { widget?: { html?: string } }).widget?.html === "string"
        ? {
            widget: {
              ...(redacted as { widget: Record<string, unknown> }).widget,
              html: String((redacted as { widget: { html: string } }).widget.html).slice(0, RUN_ITEM_PREVIEW_CHARS),
            },
          }
        : {}),
      preview: rawJson.slice(0, RUN_ITEM_PREVIEW_CHARS),
    });
  }
  ctx.db.run(
    "INSERT INTO run_items(lane, run_id, kind, status, ts, ended, name, call_id, body_json, body_ref, truncated) VALUES (?, ?, 'widget', 'done', ?, ?, ?, ?, ?, ?, 0)",
    ctx.lane,
    ctx.run_id,
    now,
    now,
    name,
    ctx.call_id ?? null,
    bodyJson,
    bodyRef,
  );
}

function sanitizeFenceTitle(title: string): string {
  return redact(title).replace(/["\r\n]+/g, " ").trim().slice(0, 60) || "交互视图";
}

function buildFencedWidget(title: string, html: string, allowNetwork: boolean): string {
  const safeTitle = sanitizeFenceTitle(title);
  const netTag = allowNetwork ? "" : " offline";
  // Pick a fence length strictly longer than any backtick run inside `html`.
  let maxTicks = 2;
  for (const m of html.matchAll(/`+/g)) {
    if (m[0].length > maxTicks) maxTicks = m[0].length;
  }
  const fence = "`".repeat(Math.max(3, maxTicks + 1));
  return `${fence}ut-widget title="${safeTitle}"${netTag}\n${html}\n${fence}`;
}

/** Register Hub Generative UI widget & HTML artifact tools (`visualize_guidelines`, `render_widget`, `publish_artifact`). Idempotent. */
export function registerArtifactTools(): void {
  if (toolNamed("visualize_guidelines")) return;

  registerTool({
    name: "visualize_guidelines",
    level: "L0",
    readOnly: true,
    cols: { typed: true, system: true, others: false },
    description:
      "获取 UnTread 内联可视化小组件（render_widget）与 HTML 产物（publish_artifact）的布局、主题 CSS 变量、图表库与 sendPrompt 交互规范。",
    schema: z.object({
      modules: z
        .array(z.enum(WIDGET_MODULES))
        .max(WIDGET_MODULES.length)
        .optional()
        .describe("要加载的规范模块：interactive | chart | diagram | mockup | art"),
    }),
    async exec(args) {
      return visualizeGuidelines(args.modules ?? ["interactive", "chart"]);
    },
  });

  registerTool({
    name: "render_widget",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: true, others: false },
    description:
      "持久化并即时内联渲染一个交互式 HTML/SVG 可视化小组件（图表、架构图、交互式计算器、仪表盘等）。客户端会在隔离沙箱内直接绘制，默认允许加载外部 CDN 资源且可随时切离线。",
    schema: z.object({
      title: z.string().trim().min(1).max(160).describe("小组件标题（简短清晰）"),
      html: z
        .string()
        .min(1)
        .max(MAX_INLINE_WIDGET_BYTES)
        .describe("HTML 片段（<style> + 语义化标签 + <script>）或完整 <svg> 片段"),
      name: z.string().trim().min(1).max(160).optional().describe("可选稳定名称（同名多次渲染自动递增版本号）"),
      allow_network: z.boolean().optional().describe("是否允许沙箱加载外部 CDN/图片资源，默认 true"),
    }),
    async exec(args, ctx) {
      const svc = serviceFor(ctx);
      const scope = scopeFromCtx(ctx);
      const name = args.name?.trim() || slugName(args.title, "widget");
      const allowNetwork = args.allow_network !== false;
      const artifact = svc.publish({
        kind: "widget",
        name,
        title: args.title,
        entry: "index.html",
        html: args.html,
        allow_network: allowNetwork,
        ...scope,
      });

      const cleanTitle = artifact.title ?? args.title;
      // Emit structured inline widget item so desktop/web timelines render it immediately.
      emitWidgetRunItem(ctx, "render_widget", {
        widget: {
          id: artifact.id,
          artifact_id: artifact.id,
          title: cleanTitle,
          html: args.html,
          allow_network: artifact.allow_network,
        },
      });

      const fenced = buildFencedWidget(cleanTitle, args.html, artifact.allow_network);
      return [
        `已内联渲染小组件「${cleanTitle}」（artifact_id=${artifact.id}，v${artifact.version}，allow_network=${artifact.allow_network}，${artifact.size} bytes）。`,
        "客户端已直接展示该视图，请在最终回复中用 1-2 句概括关键结论即可（若在纯文本作战室中需要附带内联块，可直接引用下方 ut-widget 片段）：",
        fenced,
      ].join("\n\n");
    },
  });

  registerTool({
    name: "publish_artifact",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: true, others: false },
    description:
      "发布一个持久化的单文件或多文件 HTML 站点产物（kind='site'），自动按名称递增版本号（v1/v2/...）并在客户端提供全屏隔离预览、在线/离线网络开关与 ZIP 下载。",
    schema: z.object({
      name: z.string().trim().min(1).max(160).describe("产物标识名称（同作用域下同名发布自动递增版本号）"),
      title: z.string().trim().min(1).max(200).optional().describe("产物展示标题"),
      entry: z.string().trim().min(1).max(300).optional().describe("入口相对路径，默认 index.html"),
      html: z.string().max(600_000).optional().describe("单文件 HTML 内容（与 files 二选一）"),
      files: z
        .array(
          z.object({
            path: z.string().trim().min(1).max(300),
            content: z.string().max(600_000).optional(),
            data_b64: z.string().max(800_000).optional(),
            mime: z.string().trim().min(1).max(160).optional(),
          }),
        )
        .max(100)
        .optional()
        .describe("多文件站点清单（相对路径，禁止 .. 与绝对路径）"),
      allow_network: z.boolean().optional().describe("是否允许产物加载外部网络资源，默认 true"),
    }),
    async exec(args, ctx) {
      const svc = serviceFor(ctx);
      const scope = scopeFromCtx(ctx);
      const artifact = svc.publish({
        kind: "site",
        name: args.name,
        ...(args.title ? { title: args.title } : {}),
        ...(args.entry ? { entry: args.entry } : {}),
        ...(args.html !== undefined ? { html: args.html } : {}),
        ...(args.files !== undefined ? { files: args.files } : {}),
        allow_network: args.allow_network !== false,
        ...scope,
      });

      // Emit structured artifact card item so ChatTimeline / HtmlArtifactBar renders preview & download bar.
      emitWidgetRunItem(ctx, "publish_artifact", {
        artifact: {
          ...artifact,
          artifact_id: artifact.id,
        },
      });

      const fileCount = artifact.files?.length ?? 1;
      return JSON.stringify(
        {
          ok: true,
          artifact_id: artifact.id,
          kind: artifact.kind,
          name: artifact.name,
          title: artifact.title,
          version: artifact.version,
          entry: artifact.entry,
          size: artifact.size,
          files_count: fileCount,
          allow_network: artifact.allow_network,
          preview_url: `/api/v1/artifacts/${artifact.id}/bundle`,
        },
        null,
        2,
      );
    },
  });
}
