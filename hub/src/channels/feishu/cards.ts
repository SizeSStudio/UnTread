// Feishu card JSON 2.0 (update_multi) for the channel-neutral Card model (03 「approvals」), plus the builders the
// Feishu-only cards (group switches, review) use. Builders copied from core/src/cards.ts. Message and mail text that
// ends up in a card is untrusted: it is quoted and cut, never used as card structure.
import type { Card } from "../types.ts";
import type { SendCardMeta } from "../../approvals.ts";
import { LEVEL_ZH, KIND_ZH } from "../../ledgers/events.ts";
import { noticeCounts, type NoticeBatch, type NoticeItem } from "../../triage/prompts.ts";
import { UNNAMED_GROUP, scrubIds } from "../../triage/names.ts";
import { localStamp } from "../../time.ts";
import { redact } from "../../tools/redact.ts";
import { channelsConf } from "../../config/load.ts";

export type FeishuCard = Record<string, unknown>;
export type Color = "blue" | "green" | "red" | "grey" | "orange" | "yellow" | "wathet" | "turquoise";

export function card(o: { title: string; subtitle?: string; color: Color; tag?: [string, Color]; tags?: [string, Color][]; summary?: string; elements: unknown[] }): FeishuCard {
  const tagList = o.tags?.length ? o.tags : o.tag ? [o.tag] : [];
  return {
    schema: "2.0",
    config: { update_multi: true, summary: { content: o.summary ?? o.title } },
    header: {
      title: { tag: "plain_text", content: o.title },
      ...(o.subtitle ? { subtitle: { tag: "plain_text", content: o.subtitle } } : {}),
      template: o.color,
      ...(tagList.length
        ? { text_tag_list: tagList.map(([text, color]) => ({ tag: "text_tag", text: { tag: "plain_text", content: text }, color })) }
        : {}),
    },
    body: { direction: "vertical", vertical_spacing: "10px", elements: o.elements },
  };
}

export const md = (content: string, grey = false) => ({ tag: "markdown", content: grey ? `<font color='grey'>${content}</font>` : content });
export const hr = () => ({ tag: "hr" });
export const button = (text: string, value: Record<string, unknown>, type: "primary_filled" | "danger" | "default" = "default") =>
  ({ tag: "button", text: { tag: "plain_text", content: text }, type, width: "fill", behaviors: [{ type: "callback", value }] });
export const linkButton = (text: string, url: string, type: "primary_filled" | "danger" | "default" = "default") =>
  ({ tag: "button", text: { tag: "plain_text", content: text }, type, width: "fill",
    behaviors: [{ type: "open_url", default_url: url, pc_url: url, ios_url: url, android_url: url }] });
export const buttons = (...bs: unknown[]) => ({
  tag: "column_set", flex_mode: "none", horizontal_spacing: "8px",
  columns: bs.map((b) => ({ tag: "column", width: "weighted", weight: 1, elements: [b] })),
});
export const quote = (s: string, max = 600) => (s.length > max ? s.slice(0, max) + "…" : s).split("\n").map((l) => `> ${l}`).join("\n");

/** Only http(s) URLs (such as Feishu applinks) are allowed on open_url buttons. */
export function safeUrl(u: unknown): string | undefined {
  if (typeof u !== "string") return undefined;
  const s = u.trim();
  if (!s) return undefined;
  try {
    const parsed = new URL(s);
    if (parsed.protocol === "https:" || parsed.protocol === "http:") return parsed.toString();
  } catch { /* ignore invalid URLs */ }
  return undefined;
}

/**
 * S7-M3 (§触6.3 「手机通知」 first step): an urgent card can say 「在 App 里打开」. The link is the App's own scheme
 * (app.json; the hub mints untread://pair too) and carries the entity type and id only, never any content: the App
 * opens /item/<ref> and shows the hub's state for that ref, the same landing a tapped phone notification uses.
 */
export const APP_ITEM_PREFIX = "untread://item/";
/** what the App's item page opens (clients/app/app/item/[ref].tsx): its 等你 card, a conversation, a task */
const APP_ENTITIES = new Set(["approval", "thread", "task"]);
const APP_ID = /^[A-Za-z0-9_-]{1,64}$/;
/** a Feishu chat, user or message id is never an App id: one in a link would put instance data in front of Feishu */
const RAW_CHANNEL_ID = /^(?:oc|ou|on|om|omt|cli)_/;

/** untread://item/<entity>:<id>, or undefined for anything that isn't a plain id of a type the App opens */
export function appItemLink(entity: string, id: unknown): string | undefined {
  if (!APP_ENTITIES.has(entity)) return undefined;
  const s = typeof id === "number" ? (Number.isSafeInteger(id) && id > 0 ? String(id) : "") : typeof id === "string" ? id : "";
  return APP_ID.test(s) && !RAW_CHANNEL_ID.test(s) ? `${APP_ITEM_PREFIX}${entity}:${s}` : undefined;
}

/** channels.yaml feishu.app_links, default off: a new way in from Feishu (§底 「新入口默认关」), and the phone only
 *  reaches the hub once the second relay is on (S7-M2). A config that can't be read counts as off. */
function appLinksOn(): boolean {
  try { return channelsConf().feishu.app_links; } catch { return false; }
}

/** the 「在 App 里打开」 button, when switched on and the id is clean */
export function appButton(entity: string, id: unknown): unknown | undefined {
  if (!appLinksOn()) return undefined;
  const u = appItemLink(entity, id);
  return u ? linkButton("在 App 里打开", u, "default") : undefined;
}

const MAX_NOTICE_ITEMS = 12;

const stripAngle = (s: string) => s.replace(/[<>]/g, "");
/** S4: the last guard before a reminder goes out: no raw channel id (oc_ / ou_ / om_ …) in anything he reads */
const shown = (s: unknown) => redact(scrubIds(s));
const groupName = (place: string | undefined) => place && place !== "?" ? place : UNNAMED_GROUP;
/** what happens after he answers (§读2.5 怎么关): no need to come back to this card */
export const AFTER_REPLY_HINT = "回完不用回来点：在飞书里直接回复，这件会自动关掉；不用回的点「不是事 / 忽略」。";

function noticePlaceLabel(it: NoticeItem): string {
  if (it.surface === "feishu:p2p") {
    return it.place && it.place !== "私聊" && it.place !== it.actor ? `私聊「${it.place}」` : "私聊";
  }
  if (it.surface?.startsWith("source:")) {
    return `信息源「${it.place || it.surface.slice(7)}」`;
  }
  return `群「${groupName(it.place)}」`;
}

function noticeHeading(it: NoticeItem): string {
  if (it.matterId != null && it.matterTitle) return `事 #${it.matterId} ${it.matterTitle}`;
  if (it.topic) return it.topic;
  if (it.surface === "feishu:p2p") return `私聊 · ${it.actor || (it.place && it.place !== "?" ? it.place : "对方")}`;
  if (it.surface?.startsWith("source:")) return `信息源 · ${it.place}`;
  return `群 · ${groupName(it.place)}`;
}

/**
 * Interactive Feishu Card JSON 2.0 for a batch of triage reminders (#164):
 * priority-colored header + text_tag_list counts, per-matter/topic blocks with grey meta line,
 * summary + quoted excerpt, hr dividers, and per-item action buttons (`k: "notice"` + open_url).
 */
export function triageNoticeCard(batch: NoticeBatch): FeishuCard {
  const counts = noticeCounts(batch.items);
  const openCount = counts.open;
  let color: Color = "blue";
  const tags: [string, Color][] = [];
  if (openCount === 0) {
    color = "green";
    tags.push([counts.total > 0 ? `已处理 ${counts.total}` : "已清空", "green"]);
  } else {
    if (counts.decide > 0) {
      color = "red";
      tags.push([`要拍板 ${counts.decide}`, "red"]);
    }
    if (counts.reply > 0) {
      if (color === "blue") color = "orange";
      tags.push([`要你回 ${counts.reply}`, "orange"]);
    }
    if (!tags.length && counts.watch > 0) {
      color = "blue";
      tags.push([`要盯 ${counts.watch}`, "blue"]);
    }
    if (!tags.length && counts.fyi > 0) {
      color = "blue";
      tags.push([`知道就行 ${counts.fyi}`, "wathet"]);
    }
  }

  const title = openCount > 0 ? `待你处理 · ${openCount} 件` : counts.total > 0 ? `待你处理 · 已处理完` : "待你处理 · 0 件";
  const doneCount = counts.total - openCount;
  const subtitle = openCount > 0 && doneCount > 0 ? `本批共 ${counts.total} 件 · 已处理 ${doneCount} 件` : undefined;
  const elements: unknown[] = [];
  const visible = batch.items.slice(0, MAX_NOTICE_ITEMS);
  let asks = 0;

  visible.forEach((it, idx) => {
    if (idx > 0) elements.push(hr());
    const heading = shown(noticeHeading(it));
    elements.push(md(`**${heading}**`));

    const levelZh = LEVEL_ZH[it.level] ?? (it.level === "escalate" ? "紧急" : it.level);
    const kindZh = it.kind ? KIND_ZH[it.kind] : undefined;
    const placeText = noticePlaceLabel(it);
    const metaParts = [
      it.time,
      placeText,
      it.actor && !placeText.includes(it.actor) ? it.actor : "",
      levelZh,
      kindZh && kindZh !== "信息" ? kindZh : "",
    ].filter(Boolean);
    elements.push(md(stripAngle(shown(metaParts.join(" · "))), true));

    const summary = shown(it.summary || "").trim();
    const excerpt = shown(it.excerpt || "").trim();
    // S4: an open ask says plainly what he is asked for; the quoted line below is what was actually said
    const ask = (it.level === "reply" || it.level === "decide" || it.level === "escalate") && (it.status === "open" || it.status === "drafting");
    if (ask) asks++;
    if (summary && ask) {
      elements.push(md(`**${levelZh}：${summary}**`));
    } else if (summary && (!excerpt || summary !== excerpt)) {
      elements.push(md(summary));
    }
    if (excerpt) {
      elements.push(md(quote(excerpt, 220)));
    } else if (!summary) {
      elements.push(md("（无摘要）", true));
    }

    const url = safeUrl(it.link);
    const b = batch.batchId;

    if (it.status === "open" || it.status === "skipped") {
      if (it.statusNote) {
        const icon = it.status === "skipped" ? "ℹ️" : "⚠️";
        elements.push(md(`${icon} ${redact(it.statusNote)}`, true));
      }
      const actionBtns: unknown[] = [];
      if (b && it.status === "open" && it.canDraft) {
        actionBtns.push(button("起草回复", { k: "notice", b, i: it.key, a: "draft" }, "primary_filled"));
      }
      if (b) {
        actionBtns.push(button("已回复", { k: "notice", b, i: it.key, a: "done" }, "default"));
        actionBtns.push(button("不是事 / 忽略", { k: "notice", b, i: it.key, a: "drop" }, "default"));
      }
      if (url) actionBtns.push(linkButton("打开原对话", url, "default"));
      if (actionBtns.length === 4) {
        elements.push(buttons(actionBtns[0], actionBtns[1]));
        elements.push(buttons(actionBtns[2], actionBtns[3]));
      } else if (actionBtns.length > 0) {
        elements.push(buttons(...actionBtns));
      }
    } else if (it.status === "drafting") {
      elements.push(md("⏳ 正在起草回复草稿，请稍候…", true));
      if (url) elements.push(buttons(linkButton("打开原对话", url, "default")));
    } else if (it.status === "drafted") {
      elements.push(md(`✅ 已生成发送审批卡${it.approvalId != null ? ` #${it.approvalId}` : ""}，请在审批卡上确认后发送`, true));
      if (url) elements.push(buttons(linkButton("打开原对话", url, "default")));
    } else if (it.status === "done") {
      elements.push(md(`✅ 已标记为「已回复」${it.opId != null ? `（操作 #${it.opId}）` : ""}`, true));
      if (url) elements.push(buttons(linkButton("打开原对话", url, "default")));
    } else if (it.status === "dropped") {
      elements.push(md(`🚫 已标记为「不是事 / 忽略」${it.opId != null ? `（已记入学习，操作 #${it.opId}）` : "（已记入学习）"}`, true));
      if (url) elements.push(buttons(linkButton("打开原对话", url, "default")));
    }
  });

  if (asks) elements.push(md(AFTER_REPLY_HINT, true));

  if (batch.items.length > MAX_NOTICE_ITEMS) {
    elements.push(hr());
    elements.push(md(`另有 ${batch.items.length - MAX_NOTICE_ITEMS} 条未展开，请到客户端或发送 /todo 查看。`, true));
  }

  return card({
    title,
    ...(subtitle ? { subtitle } : {}),
    color,
    tags: tags.slice(0, 2),
    summary: title,
    elements: elements.length ? elements : [md("当前没有待处理提醒。", true)],
  });
}

export interface SendApprovalCardInput {
  approval_id?: number;
  title: string;
  draft_version?: number;
  status?: string;
  lines?: string[];
  send_meta?: SendCardMeta;
  done?: [string, Color];
}

/**
 * Rich Feishu Card JSON 2.0 layout for `send` approval cards (#164):
 * separates incoming context/quote from the suggested draft with an hr divider,
 * keeps `[发送]` / `[改一改]` / `[不用回]` callbacks compatible with `{k:"appr", id, v, o}`,
 * and adds an `[打开原对话]` open_url button when a valid link is available.
 */
export function renderSendApprovalCard(c: SendApprovalCardInput): FeishuCard {
  const m = c.send_meta ?? {};
  const done = c.done;
  const hasHits = Boolean(m.checks_hits?.length);
  const color: Color = done ? done[1] : hasHits ? "orange" : "blue";
  const tags: [string, Color][] = done
    ? [[done[0], done[1]]]
    : hasHits
      ? [["待审批", "orange"], ["含承诺", "red"]]
      : [["待审批", "blue"]];
  const subParts = [
    c.approval_id != null ? `#${c.approval_id}` : "",
    typeof c.draft_version === "number" ? `草稿 v${c.draft_version}` : "",
    !done && m.expires_at ? `${localStamp(m.expires_at).slice(5, 16)} 前有效` : "",
  ].filter(Boolean);

  const elements: unknown[] = [];
  const hasContext = Boolean(m.place || m.sender_name || m.trigger_text || m.recent_lines?.length);
  if (hasContext) {
    const whoLine = [m.place, m.sender_name && (!m.place || !m.place.includes(m.sender_name)) ? m.sender_name : ""].filter(Boolean).join(" · ");
    elements.push(md(`**对方原话**${whoLine ? `  <font color='grey'>${stripAngle(redact(whoLine))}</font>` : ""}`));
    if (m.trigger_text) {
      elements.push(md(quote(redact(m.trigger_text), 400)));
    }
    if (m.recent_lines?.length) {
      elements.push({
        tag: "collapsible_panel",
        expanded: false,
        header: { title: { tag: "plain_text", content: `查看近期上下文（${m.recent_lines.length} 条）` } },
        elements: [md(m.recent_lines.map((l) => `- ${redact(l)}`).join("\n"), true)],
      });
    }
    elements.push(hr());
  }

  const targetMeta = [
    m.to_label ? `发到 ${m.to_label}` : "",
    m.as_identity === "user" ? "以你的身份" : m.as_identity === "bot" ? "以机器人身份" : "",
  ].filter(Boolean).join(" · ");
  elements.push(md(`**建议回复草稿**${targetMeta ? `  <font color='grey'>${stripAngle(redact(targetMeta))}</font>` : ""}`));

  if (m.draft) {
    elements.push(md(redact(m.draft)));
  } else if (c.lines?.length) {
    for (const line of c.lines) elements.push(md(redact(line)));
  }

  if (m.checks_hits?.length) {
    elements.push(md(`⚠️ **承诺检测**：${redact(m.checks_hits.join("；"))}`));
  }
  if (m.revise_notes && !done) {
    elements.push(md(`✏️ **在改稿**：${redact(m.revise_notes)}`));
  }
  if (m.revise_hint && !done) {
    elements.push(md("✏️ **请直接在这张卡片下「回复话题」说明要怎么改**，新稿生成后会自动替换本卡。"));
  }
  if (m.after_lines?.length) {
    elements.push(md(redact(m.after_lines.join("\n")), true));
  }

  const url = safeUrl(m.link);
  if (done) {
    elements.push(md(`**${done[0]}**`));
    if (url) elements.push(buttons(linkButton("打开原对话", url, "default")));
  } else if (c.approval_id != null) {
    const base: Record<string, unknown> = {
      k: "appr",
      id: c.approval_id,
      ...(typeof c.draft_version === "number" ? { v: c.draft_version } : {}),
    };
    const row1: unknown[] = [
      button("发送", { ...base, o: "approve" }, "primary_filled"),
      button("改一改", { ...base, o: "revise" }, "default"),
      button("不用回", { ...base, o: "reject" }, "danger"),
    ];
    elements.push(buttons(...row1));
    const links = [url ? linkButton("打开原对话", url, "default") : undefined, appButton("approval", c.approval_id)].filter(Boolean);
    if (links.length) elements.push(buttons(...links));
    elements.push(md("要改字：点「改一改」或直接在卡片下「回复话题」说出怎么改。", true));
  }

  return card({
    title: redact(c.title),
    ...(subParts.length ? { subtitle: subParts.join(" · ") } : {}),
    color,
    tags,
    summary: `${done ? done[0] : "待审批"}：${redact(c.title)}`,
    elements,
  });
}

const fence = (kind: string, text: string) => "```" + (kind === "diff" ? "diff" : "") + "\n" + text.replace(/```/g, "ˋˋˋ") + "\n```";

/** Card → Feishu JSON. Each option is a button carrying {...card.value, o: option.id}. */
export function renderCard(c: Card): FeishuCard {
  const els: unknown[] = c.lines.map((l) => md(l));
  if (c.detail) {
    const body = md(fence(c.detail.kind, c.detail.text.length > 4000 ? c.detail.text.slice(0, 4000) + "\n…" : c.detail.text));
    els.push(c.detail.folded
      ? { tag: "collapsible_panel", expanded: false, header: { title: { tag: "plain_text", content: "详情" } }, elements: [body] }
      : body);
  }
  if (c.question) els.push(md(`**${c.question}**`));
  if (c.options.length) {
    els.push(buttons(...c.options.map((o) => button(o.cost ? `${o.label}（${o.cost}）` : o.label, { ...(c.value ?? {}), o: o.id },
      o.recommended ? "primary_filled" : "default"))));
  }
  // a pending approval (plugin.ts cardFor sets value {k:"appr", id} only while it waits): 等你回、审批 open in the App too
  const app = c.value?.k === "appr" ? appButton("approval", c.value.id) : undefined;
  if (app) els.push(buttons(app));
  return card({ title: c.title, color: c.tone ?? "blue", elements: els });
}

/** the post body for a markdown text message */
export const postContent = (text: string) => JSON.stringify({ zh_cn: { content: [[{ tag: "md", text }]] } });

function extractCardLines(node: unknown, out: string[], depth = 0): void {
  if (!node || depth > 12 || out.length >= 80) return;
  if (Array.isArray(node)) {
    // Feishu REST `im/v1/messages/:id` often converts card elements into 2D inline rows like `post`
    if (node.length > 0 && node.every((n) => n && typeof n === "object" && !Array.isArray(n) && ("text" in (n as any) || (n as any).tag === "at" || (n as any).tag === "a"))) {
      const line = node.map((n: any) => (typeof n?.text === "string" ? n.text : n?.tag === "at" ? `@${n.user_name ?? ""}` : "")).join("").trim();
      if (line) out.push(line);
      return;
    }
    for (const item of node) extractCardLines(item, out, depth + 1);
    return;
  }
  if (typeof node !== "object") return;
  const o = node as Record<string, any>;
  const tag = typeof o.tag === "string" ? o.tag : "";
  if (tag === "button" || tag === "action") return;   // action buttons are UI chrome, not body text
  if (tag === "markdown" || tag === "lark_md" || tag === "plain_text") {
    const s = typeof o.content === "string" ? o.content.trim() : typeof o.text === "string" ? o.text.trim() : "";
    if (s) out.push(s);
    return;
  }
  if (tag === "div") {
    extractCardLines(o.text, out, depth + 1);
    if (Array.isArray(o.fields)) {
      for (const f of o.fields) extractCardLines(f?.text, out, depth + 1);
    }
    return;
  }
  if (tag === "collapsible_panel") {
    const h = typeof o.header?.title?.content === "string" ? o.header.title.content.trim() : "";
    if (h) out.push(h);
    extractCardLines(o.elements, out, depth + 1);
    return;
  }
  if (tag === "column_set") {
    if (Array.isArray(o.columns)) {
      for (const col of o.columns) extractCardLines(col?.elements, out, depth + 1);
    }
    return;
  }
  if (tag === "note") {
    extractCardLines(o.elements, out, depth + 1);
    return;
  }
  if (typeof o.content === "string" && o.content.trim()) {
    out.push(o.content.trim());
    return;
  }
  if (typeof o.text === "string" && o.text.trim()) {
    out.push(o.text.trim());
    return;
  }
  if (o.text && typeof o.text === "object") extractCardLines(o.text, out, depth + 1);
  if (Array.isArray(o.elements)) extractCardLines(o.elements, out, depth + 1);
}

/** Extract readable summary text from a Feishu `interactive` card payload (JSON 2.0, JSON 1.0, or REST-converted rows). */
export function interactiveText(j: Record<string, any>): string {
  const lines: string[] = [];
  const pushUnique = (s: unknown) => {
    if (typeof s !== "string") return;
    const t = s.trim();
    if (t && lines[lines.length - 1] !== t) lines.push(t);
  };
  pushUnique(typeof j.title === "string" ? j.title : j.header?.title?.content);
  pushUnique(j.header?.subtitle?.content);
  if (Array.isArray(j.body?.elements)) extractCardLines(j.body.elements, lines);
  if (Array.isArray(j.elements)) extractCardLines(j.elements, lines);
  if (!lines.length) pushUnique(j.config?.summary?.content);
  return lines.join("\n").trim();
}

/** `content` of an incoming message → plain text (text, post and interactive cards; other types become a [type] marker) */
export function contentText(type: string | undefined, content: string | undefined): string {
  if (!content) return "";
  let j: any;
  try { j = JSON.parse(content); } catch { return content; }
  if (type === "text" || (j && typeof j.text === "string")) return String(j.text ?? "").trim();
  if (type === "post") {
    const body = j.content ? j : j.zh_cn ?? j.en_us ?? Object.values(j)[0];
    const rows: any[][] = Array.isArray(body?.content) ? body.content : [];
    const text = rows.map((r) => (Array.isArray(r) ? r : []).map((n) => n?.text ?? (n?.tag === "at" ? `@${n.user_name ?? ""}` : "")).join("")).join("\n");
    return [body?.title, text].filter(Boolean).join("\n").trim();
  }
  if (type === "interactive" && j && typeof j === "object") {
    return interactiveText(j) || "[interactive]";
  }
  return `[${type ?? "message"}]`;
}
