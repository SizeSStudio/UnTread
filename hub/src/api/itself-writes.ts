// The 它自己 routes that change something (W5b; protocol/api/itself.ts, 02 写操作 table): what it learned and vetoing
// it, proposals and deciding them, config files (raw and forms), secrets (write-only), a tier's model, a group's mode.
// The read-only ones are itself-status.ts. The caller is already a client device or the CLI, i.e. me (authz.ts).
//
// Security notes, so this file can be reviewed on its own:
//   - config: every write is config/edit.ts → write.ts saveConfigText with `ack` from the request body only; a write
//     that widens anything not acknowledged answers 409 need_ack and changes nothing
//   - secrets: secrets-edit.ts writeSecret; the route is in NO_BODY_DIGEST (client_ops keeps neither the value nor a
//     hash of it), the answer is { name, set, replaced }, and nothing here logs a body
//   - proposals: approve / reject go through approvals.decide (the card's own path); rollback is improve/proposals.ts
import { existsSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import type { z } from "zod";
import {
  ConfigChangesQuery, ConfigPutReq, ConfigRollbackReq, FeishuGroupsReviewReq, FeishuQrApplyReq, FeishuSyncLarkReq, FormPreviewReq, FormSaveReq, GroupModeReq, LearnedQuery,
  ProposalDecideReq, ProposalsQuery, SecretPutReq, TierModelReq, VetoReq,
} from "../../../protocol/api/itself.ts";
import type { Req } from "../../../protocol/frames.ts";
import { decide, type Refused } from "../approvals.ts";
import { feishuAuthFlows } from "../channels/feishu/auth-flow.ts";
import { confirmGroupsReview } from "../channels/feishu/observer.ts";
import { ConfigError } from "../config/write.ts";
import { configChanges, formPayload, listConfig, previewForm, putRaw, readRaw, rollbackTo, saveForm, setGroupMode, setTierModel, type EditCtx, type Saved } from "../config/edit.ts";
import { gateConf, groupsConf, mcpConf, peopleConf, reposConf, sourcesConf } from "../config/load.ts";
import { isOwnSecret, ownSecrets } from "../config/own-secrets.ts";
import type { Db, Row } from "../db/db.ts";
import { dismissalView } from "../improve/dismiss.ts";
import { listLearned, veto } from "../improve/learned.ts";
import { decideHeldOrRollback } from "../improve/proposals.ts";
import { kickLens } from "../lens/lens.ts";
import { listSecrets, SecretRefused, writeSecret } from "../secrets-edit.ts";
import { pluginsDir } from "../sources/command.ts";
import type { Caller } from "./authz.ts";
import { activationIn } from "./itself-status.ts";
import { withOp, withOpAsync, type Out } from "./ops.ts";
import { headSeq, learnedView, proposalView } from "./views.ts";

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
const bad = (error: string, status = 400): Out => ({ status, body: { error } });
function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}
const via = (c: Caller) => (c.device_id === "cli" ? "cli" : `device:${c.device_id}`);
const STATUS: Record<Refused["code"], number> = { not_me: 403, missing: 404, bad: 400, decided: 409, stale: 409, gone: 410 };

export interface ItselfWriteDeps {
  db: Db;
  blobs: string;
  agentHome: string;
  /** secrets.env and keys/ (home()); the value goes there and to secrets.ts memory only */
  secretsFile: string;
  keysDir: string;
}

const CONFIG_FILE = "([a-z][a-z0-9_-]{0,40}\\.yaml)";

export function itselfWriteRoutes(d: ItselfWriteDeps): { method: Req["method"]; path: string; fn: H }[] {
  const { db, blobs } = d;
  const formContext = (file: string) => {
    const safe = <T,>(f: () => T, fallback: T): T => {
      try { return f(); } catch { return fallback; }
    };
    type Opt = { value: string; label: string; help?: string; warn?: boolean };

    const all = listSecrets(d.secretsFile);
    const own = ownSecrets();
    const secretsOpts: Opt[] = all.map((s) => ({
      value: s.name,
      label: s.set ? s.name : `${s.name}（未设值）`,
      ...(s.set ? {} : { warn: true }),
    }));
    const pluginSecretsOpts: Opt[] = all
      .filter((s) => !isOwnSecret(s.name, own))
      .map((s) => ({
        value: s.name,
        label: s.set ? s.name : `${s.name}（未设值）`,
        ...(s.set ? {} : { warn: true }),
      }));

    // repos: keys from repos.yaml
    const reposOpts: Opt[] = safe(
      () => Object.keys(reposConf() ?? {}).sort().map((name) => ({ value: name, label: name })),
      [],
    );

    // plugins: valid plugin directories under pluginsDir()/sources (empty array if absent)
    const pluginsOpts: Opt[] = safe(() => {
      const dir = join(pluginsDir(), "sources");
      if (!existsSync(dir)) return [];
      const names = readdirSync(dir, { withFileTypes: true })
        .filter((e) => {
          if (!/^[a-z0-9][a-z0-9_-]*$/.test(e.name)) return false;
          if (e.isDirectory()) return true;
          if (e.isSymbolicLink()) {
            try { return statSync(join(dir, e.name)).isDirectory(); } catch { return false; }
          }
          return false;
        })
        .map((e) => e.name)
        .sort();
      return names.map((name) => {
        const hasRun = existsSync(join(dir, name, "run"));
        return hasRun
          ? { value: name, label: name }
          : { value: name, label: name, help: "缺少 run 入口", warn: true };
      });
    }, []);

    // chats: non-p2p rows from chats table + configured groups.yaml entries not yet seen in DB
    const chatsOpts: Opt[] = (() => {
      const out: Opt[] = [];
      const seen = new Set<string>();
      const rows = safe(
        () => db.all<Row>(
          "SELECT chat_id, name, channel, external, muted FROM chats WHERE COALESCE(chat_mode, '') <> 'p2p' ORDER BY seen_at DESC, name ASC LIMIT 500",
        ),
        [],
      );
      const grpConf = safe(() => groupsConf().groups ?? {}, {} as Record<string, { name?: string }>);
      for (const r of rows) {
        const id = String(r.chat_id ?? "");
        if (!id || seen.has(id)) continue;
        seen.add(id);
        const name = String(r.name || grpConf[id]?.name || "").trim();
        const ch = String(r.channel ?? "feishu");
        const help = [
          Number(r.external) === 1 ? "外部群" : "",
          Number(r.muted) === 1 ? "免打扰" : "",
          ch && ch !== "feishu" ? ch : "",
        ].filter(Boolean).join(" · ");
        out.push({ value: id, label: name || id, ...(help ? { help } : {}) });
      }
      for (const [id, entry] of Object.entries(grpConf)) {
        if (!id || seen.has(id)) continue;
        seen.add(id);
        const name = typeof entry?.name === "string" ? entry.name.trim() : "";
        out.push({ value: id, label: name || id });
      }
      return out;
    })();

    // persons: active persons from person_aliases/persons + people.yaml (people.yaml picker only offers Feishu ou_ IDs)
    const personsOpts: Opt[] = (() => {
      const out: Opt[] = [];
      const seen = new Set<string>();
      const feishuOnly = file === "people.yaml";
      const aliasRows = safe(
        () => db.all<Row>(
          feishuOnly
            ? "SELECT a.alias, a.kind, p.name FROM person_aliases a JOIN persons p ON p.id = a.person_id WHERE a.kind = 'feishu' AND p.status = 'active' ORDER BY p.last_seen DESC, p.id DESC LIMIT 500"
            : "SELECT a.alias, a.kind, p.name FROM person_aliases a JOIN persons p ON p.id = a.person_id WHERE p.status = 'active' ORDER BY CASE WHEN a.kind = 'feishu' THEN 0 ELSE 1 END, p.last_seen DESC, p.id DESC LIMIT 500",
        ),
        [],
      );
      for (const r of aliasRows) {
        const alias = String(r.alias ?? "").trim();
        if (!alias || seen.has(alias)) continue;
        if (feishuOnly && !alias.startsWith("ou_")) continue;
        seen.add(alias);
        const name = String(r.name ?? "").trim();
        const kind = String(r.kind ?? "");
        const help = kind && kind !== "feishu" ? `${kind}: ${alias}` : alias;
        out.push({ value: alias, label: name || alias, help });
      }
      const pConf = safe(() => peopleConf(), {});
      for (const [slug, raw] of Object.entries(pConf)) {
        if (slug === "owner" || !raw || typeof raw !== "object" || Array.isArray(raw)) continue;
        const entry = raw as { name?: unknown; relation?: unknown; ids?: { feishu?: unknown; wechat?: unknown } };
        const name = typeof entry.name === "string" ? entry.name.trim() : "";
        const rel = typeof entry.relation === "string" ? entry.relation.trim() : "";
        const ids = entry.ids && typeof entry.ids === "object" ? entry.ids : undefined;
        const feishuId = typeof ids?.feishu === "string" ? ids.feishu.trim() : "";
        const wechatId = typeof ids?.wechat === "string" ? ids.wechat.trim() : "";
        if (feishuId && (!feishuOnly || feishuId.startsWith("ou_")) && !seen.has(feishuId)) {
          seen.add(feishuId);
          out.push({ value: feishuId, label: name || slug, ...(rel ? { help: `${rel} · ${feishuId}` } : { help: feishuId }) });
        } else if (!feishuOnly && wechatId && !seen.has(wechatId)) {
          seen.add(wechatId);
          out.push({ value: wechatId, label: name || slug, ...(rel ? { help: `${rel} · wechat` } : { help: `wechat: ${wechatId}` }) });
        }
      }
      if (!feishuOnly) {
        const bareRows = safe(
          () => db.all<Row>(
            "SELECT p.id, p.name, p.slug, p.config_key FROM persons p WHERE p.status = 'active' AND NOT EXISTS (SELECT 1 FROM person_aliases a WHERE a.person_id = p.id) ORDER BY p.last_seen DESC, p.id DESC LIMIT 200",
          ),
          [],
        );
        for (const r of bareRows) {
          const val = String(r.config_key || r.slug || `person:${r.id}`).trim();
          if (!val || seen.has(val)) continue;
          seen.add(val);
          const name = String(r.name ?? "").trim();
          out.push({ value: val, label: name || val });
        }
      }
      return out;
    })();

    // nodes: online / registered non-removed nodes from nodes + devices
    const NODE_STATUS_ZH: Record<string, string> = { online: "在线", offline: "离线", draining: "排空中", outdated: "需升级" };
    const nodesOpts: Opt[] = safe(
      () => db.all<Row>(
        "SELECT n.device_id, n.status, n.os, d.name FROM nodes n LEFT JOIN devices d ON d.id = n.device_id WHERE d.removed_at IS NULL ORDER BY CASE WHEN n.status = 'online' THEN 0 ELSE 1 END, n.device_id ASC",
      ),
      [],
    ).map((r) => {
      const id = String(r.device_id ?? "");
      const name = String(r.name ?? "").trim();
      const st = String(r.status ?? "offline");
      const os = String(r.os ?? "").trim();
      const help = [NODE_STATUS_ZH[st] ?? st, os].filter(Boolean).join(" · ");
      return {
        value: id,
        label: name || (id === "local" ? "本机节点 (local)" : id),
        ...(help ? { help } : {}),
      };
    });

    // places: common channels + configured sources + known chats + existing gate.yaml attention.places keys
    const placesOpts: Opt[] = (() => {
      const out: Opt[] = [];
      const seen = new Set<string>();
      const push = (opt: Opt) => {
        if (!opt.value || seen.has(opt.value)) return;
        seen.add(opt.value);
        out.push(opt);
      };
      push({ value: "feishu_dm", label: "别人发给我的私聊" });
      for (const s of safe(() => sourcesConf().sources, [])) {
        push({ value: s.id, label: `信息源 ${s.id}`, ...(s.kind ? { help: s.kind } : {}) });
      }
      for (const c of chatsOpts) push(c);
      for (const key of Object.keys(safe(() => gateConf().attention.places, {})).sort()) {
        push({ value: key, label: key });
      }
      return out;
    })();

    // mcp_servers: configured external MCP server IDs from mcp.yaml (for specialists.yaml allowlist)
    const mcpServersOpts: Opt[] = safe(
      () => mcpConf().servers.map((s) => ({
        value: s.id,
        label: s.enabled ? s.id : `${s.id}（已停用）`,
        help: [s.transport, s.write_capable ? "可写" : "只读"].join(" · "),
        ...(!s.enabled ? { warn: true } : {}),
      })),
      [],
    );

    return {
      options: {
        secrets: secretsOpts,
        plugin_secrets: pluginSecretsOpts,
        repos: reposOpts,
        plugins: pluginsOpts,
        chats: chatsOpts,
        persons: personsOpts,
        nodes: nodesOpts,
        places: placesOpts,
        mcp_servers: mcpServersOpts,
      },
      usage: {},
    };
  };
  const ctx = (c: Caller): EditCtx => ({
    actor: via(c),
    form: {
      // the groups form's widening check needs the effective activation, defaults included (form.ts formWidening)
      activation: (chat, conf) => activationIn(db, chat, conf as Parameters<typeof activationIn>[2]),
      chatName: (id) => db.one<{ name: string | null }>("SELECT name FROM chats WHERE chat_id = ?", id)?.name ?? undefined,
      context: formContext,
    },
  });
  const proposalOut = (id: number) => proposalView(blobs, db.one<Row>("SELECT * FROM proposals WHERE id = ?", id)!);
  const saved = <T>(r: Saved<T>, body: (b: T) => unknown): Out => (r.ok ? { status: 200, body: body(r.body) } : { status: r.refused.status, body: r.refused.body });
  /** ConfigError thrown before a save (unknown file, self.yaml, no form) → its status */
  const cfg = async (f: () => Promise<Out>): Promise<Out> => {
    try { return await f(); } catch (e) { if (e instanceof ConfigError) return bad(e.message, e.status); throw e; }
  };

  return [
    // ── 学到的 (§进3.2) ──
    { method: "GET", path: "/api/v1/learned", fn: (req) => {
      const q = parse(LearnedQuery, req.query);
      if (!q) return bad("query: kind?, status?");
      const r = listLearned(db, q);
      return { status: 200, body: { seq: headSeq(db), items: r.items.map(learnedView), live: r.live.map((p) => proposalView(blobs, p)) } };
    } },

    { method: "POST", path: "/api/v1/learned/(\\d{1,15})/veto", fn: (req, c, m) => withOp(db, c, req, "learned.veto", () => {
      const b = parse(VetoReq, req.body);
      if (!b) return bad("body: { reason? }");
      const r = veto(db, Number(m[1]), { reason: b.reason, by: via(c), agentHome: d.agentHome });
      if (!r.ok) return { status: r.status, body: { error: r.error, ...(r.learned ? { learned: learnedView(r.learned) } : {}) } };
      return { status: 200, body: { learned: learnedView(r.learned), dismissal: dismissalView(r.dismissal) }, after: r.after };
    }) },

    // ── proposals (§进2.4) ──
    { method: "GET", path: "/api/v1/proposals", fn: (req) => {
      const q = parse(ProposalsQuery, req.query);
      if (!q) return bad("query: status?");
      const st = q.status ?? "open";
      const rows = st === "all" ? db.all<Row>("SELECT * FROM proposals ORDER BY id DESC LIMIT 500")
        : st === "open" ? db.all<Row>("SELECT * FROM proposals WHERE status IN ('proposed','held','approved','live') ORDER BY id DESC")
        : db.all<Row>("SELECT * FROM proposals WHERE status = ? ORDER BY id DESC LIMIT 500", st);
      return { status: 200, body: { seq: headSeq(db), proposals: rows.map((r) => proposalView(blobs, r)) } };
    } },

    { method: "GET", path: "/api/v1/proposals/(\\d{1,15})", fn: (_req, _c, m) => {
      const r = db.one<Row>("SELECT * FROM proposals WHERE id = ?", Number(m[1]));
      return r ? { status: 200, body: { seq: headSeq(db), proposal: proposalView(blobs, r) } } : bad("没有这条提案", 404);
    } },

    { method: "POST", path: "/api/v1/proposals/(\\d{1,15})/decide", fn: (req, c, m) => withOp(db, c, req, "proposal.decide", () => {
      const b = parse(ProposalDecideReq, req.body);
      if (!b) return bad("body: { action: approve|reject|rollback, note?, draft_version? }");
      const rawBody = req.body && typeof req.body === "object" && !Array.isArray(req.body)
        ? (req.body as Record<string, unknown>)
        : undefined;
      let explicitDraftVersion: number | undefined;
      if (rawBody && rawBody.draft_version !== undefined) {
        const v = rawBody.draft_version;
        if (typeof v !== "number" || !Number.isInteger(v) || v < 1) {
          return bad("draft_version must be a positive integer");
        }
        explicitDraftVersion = v;
      }
      const id = Number(m[1]);
      const p = db.one<Row>("SELECT * FROM proposals WHERE id = ?", id);
      if (!p) return bad("没有这条提案", 404);
      // on a card: the card's own decide (first answer from any end wins; the close hook moves the proposals)
      if (b.action !== "rollback" && p.status === "proposed" && p.approval_id != null) {
        const aid = Number(p.approval_id);
        const card = db.one<{ draft_version: number }>("SELECT draft_version FROM approvals WHERE id = ?", aid);
        const draftVersion = explicitDraftVersion ?? (card ? Number(card.draft_version) : undefined);
        const res = decide(db, aid, {
          decision: b.action,
          by: { kind: "device", device_id: c.device_id, role: c.role },
          ...(draftVersion !== undefined ? { draft_version: draftVersion } : {}),
          ...(b.note ? { note: b.note } : {}),
        });
        if (!res.ok) return { status: STATUS[res.code], body: { error: res.error, proposal: proposalOut(id) } };
        const dis = b.action === "reject" ? db.one<Row>("SELECT * FROM dismissals WHERE kind = 'proposal' AND ref = ?", `proposal:${id}`) : undefined;
        return { status: 200, body: { proposal: proposalOut(id), ...(dis ? { dismissal: dismissalView(dis) } : {}) } };
      }
      const r = decideHeldOrRollback(db, id, b.action, b.note, via(c));
      if (!r.ok) return { status: r.status, body: { error: r.error, proposal: proposalOut(id) } };
      return { status: 200, body: { proposal: proposalView(blobs, r.proposal), ...(r.dismissal ? { dismissal: dismissalView(r.dismissal) } : {}) } };
    }) },

    // ── config (§触6.6) ──
    { method: "GET", path: "/api/v1/config", fn: () => ({ status: 200, body: { files: listConfig() } }) },

    { method: "GET", path: "/api/v1/config/changes", fn: (req) => {
      const q = parse(ConfigChangesQuery, req.query);
      if (!q) return bad("query: file?, before?");
      return { status: 200, body: { seq: headSeq(db), ...configChanges(db, { ...(q.file ? { file: q.file } : {}), ...(q.before ? { before: Number(q.before) } : {}) }) } };
    } },

    { method: "GET", path: `/api/v1/config/${CONFIG_FILE}`, fn: (_req, _c, m) => cfg(async () => ({ status: 200, body: await readRaw(m[1]!) })) },

    { method: "PUT", path: `/api/v1/config/${CONFIG_FILE}`, fn: (req, c, m) => withOpAsync(db, c, req, "config.put", () => cfg(async () => {
      const b = parse(ConfigPutReq, req.body);
      if (!b) return bad("body: { yaml, hash, ack? }");
      const r = await putRaw(db, m[1]!, b, ctx(c));
      if (r.ok && m[1] === "models.yaml") void kickLens();
      return saved(r, (x) => x);
    })) },

    { method: "GET", path: `/api/v1/config/${CONFIG_FILE}/form`, fn: (_req, c, m) => cfg(async () => ({ status: 200, body: await formPayload(m[1]!, ctx(c)) })) },

    { method: "POST", path: `/api/v1/config/${CONFIG_FILE}/form/preview`, fn: (req, c, m) => cfg(async () => {
      const b = parse(FormPreviewReq, req.body);
      if (!b) return bad("body: { values, hash }");
      return { status: 200, body: previewForm(m[1]!, b, ctx(c)) };
    }) },

    { method: "PUT", path: `/api/v1/config/${CONFIG_FILE}/form`, fn: (req, c, m) => withOpAsync(db, c, req, "config.form", () => cfg(async () => {
      const b = parse(FormSaveReq, req.body);
      if (!b) return bad("body: { values, hash, ack? }");
      const r = await saveForm(db, m[1]!, b, ctx(c));
      if (r.ok && m[1] === "models.yaml") void kickLens();
      return saved(r, (x) => x);
    })) },

    { method: "POST", path: `/api/v1/config/${CONFIG_FILE}/rollback`, fn: (req, c, m) => withOpAsync(db, c, req, "config.rollback", () => cfg(async () => {
      const b = parse(ConfigRollbackReq, req.body);
      if (!b) return bad("body: { sha, ack?, hash? }");
      const rawBody = req.body && typeof req.body === "object" && !Array.isArray(req.body)
        ? (req.body as Record<string, unknown>)
        : undefined;
      const rawHash = rawBody?.expectedHash ?? rawBody?.hash;
      let expectedHash: string | undefined;
      if (rawHash !== undefined) {
        if (typeof rawHash !== "string" || rawHash.length < 1 || rawHash.length > 100) {
          return bad("hash must be a non-empty string (1–100 chars)");
        }
        expectedHash = rawHash;
      }
      const r = await rollbackTo(db, m[1]!, { ...b, ...(expectedHash !== undefined ? { expectedHash } : {}) }, ctx(c));
      if (r.ok && m[1] === "models.yaml") void kickLens();
      return saved(r, (x) => x);
    })) },

    // ── secrets: write-only (CLAUDE.md 底线) ──
    { method: "GET", path: "/api/v1/secrets", fn: () => ({ status: 200, body: { secrets: listSecrets(d.secretsFile) } }) },

    { method: "PUT", path: "/api/v1/secrets/([A-Za-z0-9_]{1,64})", fn: (req, c, m) => withOp(db, c, req, "secret.put", () => {
      const b = parse(SecretPutReq, req.body);
      // never echo the body back: the reason is about its shape only
      if (!b) return bad("body: { value }（一行，1–8192 个字符）");
      try {
        const r = writeSecret(db, { file: d.secretsFile, keysDir: d.keysDir, name: m[1]!, value: b.value, actor: via(c) });
        return { status: 200, body: r.res, after: r.after };
      } catch (e) { if (e instanceof SecretRefused) return { status: e.status, body: { error: e.message, ...(e.code ? { code: e.code } : {}) } }; throw e; }
    }) },

    { method: "DELETE", path: "/api/v1/secrets/([A-Za-z0-9_]{1,64})", fn: (req, c, m) => withOp(db, c, req, "secret.delete", () => {
      try {
        const r = writeSecret(db, { file: d.secretsFile, keysDir: d.keysDir, name: m[1]!, value: null, actor: via(c) });
        return { status: 200, body: r.res, after: r.after };
      } catch (e) { if (e instanceof SecretRefused) return { status: e.status, body: { error: e.message, ...(e.code ? { code: e.code } : {}) } }; throw e; }
    }) },

    // ── models, groups ──
    { method: "PUT", path: "/api/v1/models/([a-z]{1,20})", fn: (req, c, m) => withOpAsync(db, c, req, "models.tier", () => cfg(async () => {
      const b = parse(TierModelReq, req.body);
      if (!b) return bad("body: { model, hash }");
      const r = await setTierModel(db, m[1]!, b, ctx(c));
      return saved(r, (x) => ({ file: x.file, hash: x.hash, changed: x.changed, widened: x.widened }));
    })) },

    { method: "POST", path: "/api/v1/groups/([^/]{1,120})", fn: (req, c, m) => withOpAsync(db, c, req, "group.mode", () => cfg(async () => {
      const b = parse(GroupModeReq, req.body);
      if (!b) return bad("body: { mode: off|mention|always, ack? }");
      const id = decodeURIComponent(m[1]!);
      const name = db.one<{ name: string | null }>("SELECT name FROM chats WHERE chat_id = ?", id)?.name ?? null;
      const r = await setGroupMode(db, id, b, name, ctx(c));
      if (!r.ok) return { status: r.refused.status, body: r.refused.body };
      return { status: 200, body: { id, mode: b.mode, widened: r.widened.length > 0 } };
    })) },

    // ── connectors: Feishu QR apply & lark-cli sync (user-confirmed persist with WidenAck + writeSecret + hot-reload) ──
    { method: "POST", path: "/api/v1/connectors/feishu/qr/([A-Za-z0-9_-]{4,64})/apply", fn: (req, c, m) => withOpAsync(db, c, req, "feishu.qr.apply", async () => {
      const b = parse(FeishuQrApplyReq, req.body);
      if (!b) return bad("body: { ack?: string[] }");
      return feishuAuthFlows.applyQr(m[1]!, { db, secretsFile: d.secretsFile, keysDir: d.keysDir, actor: via(c), ack: b.ack });
    }) },
    { method: "POST", path: "/api/v1/connectors/feishu/sync-lark", fn: (req, c) => withOpAsync(db, c, req, "feishu.sync_lark", async () => {
      const b = parse(FeishuSyncLarkReq, req.body ?? {});
      if (!b) return bad("body: { ack?: string[] }");
      return feishuAuthFlows.syncLark({ db, secretsFile: d.secretsFile, keysDir: d.keysDir, actor: via(c), ack: b.ack });
    }) },
    { method: "POST", path: "/api/v1/connectors/feishu/groups/review", fn: (req, c) => withOpAsync(db, c, req, "feishu.groups.review", async () => {
      const b = parse(FeishuGroupsReviewReq, req.body);
      if (!b) return bad("body: { default: 'always' | 'when_mentioned' }");
      try {
        const groups = await confirmGroupsReview(db, b.default, via(c));
        return { status: 200, body: { ok: true as const, groups } };
      } catch (e) {
        if (e instanceof ConfigError) return { status: e.status, body: { error: e.message } };
        throw e;
      }
    }) },
  ];
}
