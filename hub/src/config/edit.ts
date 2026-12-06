// Client edits of config files (W5; protocol/api/itself.ts 「config」, §触5.3, §触6.6). Every write here goes through
// write.ts saveConfigText — hash lock, YAML, zod, widening(), git, config_changes, admin notice — and always passes
// `ack`, so a change that loosens any limit is refused (NeedAck → 409 need_ack) until I resend it with exactly those
// lines confirmed. Nothing in this file decides that something is not a widening, and nothing acknowledges on my
// behalf: `ack` only ever comes from the request body.
//
// self.yaml (birth data) is listed but edited from 读 › 命盘 (/api/v1/self/profile, W5a); secrets.env is never a
// config file here (secrets-edit.ts).
import { parse as parseYaml, parseDocument } from "yaml";
import type { FormContext, FormPayload, FormPreview } from "../../../protocol/api/config-form.ts";
import type { z } from "zod";
import type { ConfigFile as ConfigFileSchema } from "../../../protocol/api/itself.ts";
import type { Db, Row } from "../db/db.ts";
import { configChangeView } from "../api/views.ts";
import { git } from "../memory/repo.ts";
import { evaluateForm, formSpec, formWidening, unknownFields, type FormResult, type WidenCtx } from "./form.ts";
import { configDir, TIERS, type Tier } from "./load.ts";
import { CONFIG_FILES } from "./schemas.ts";
import { widening } from "./widening.ts";
import { ConfigError, NeedAck, configHistory, readConfigFile, saveConfigText, updateConfigFile, type ConfigFile as RawConfigFile, type SaveResult } from "./write.ts";
import { existsSync, statSync } from "node:fs";
import { join } from "node:path";

type ConfigFile = z.infer<typeof ConfigFileSchema>;
const OWNER_FILES = new Set(["self.yaml"]);

/** What a refused write answers (ConfigRefused). */
export interface Refused { status: number; body: { error: string; hash?: string; need_ack?: string[]; errors?: { path: (string | number)[]; label: string; message: string }[] } }
export type Saved<T> = { ok: true; body: T } | { ok: false; refused: Refused };

/** Who did it, for config_changes.actor and the notice: device:<id> or cli. */
export interface EditCtx { actor: string; form?: WidenCtx & { context?: (file: string) => FormContext } }

function editable(file: string) {
  if (!CONFIG_FILES.includes(file)) throw new ConfigError("没有这个配置文件", 404);
  if (OWNER_FILES.has(file)) throw new ConfigError("出生信息在 读 › 命盘 里改", 403);
}

/** A thrown ConfigError / NeedAck as the API body. 400s from the file itself (bad YAML, schema) are 422. */
function refusal(e: unknown, file: string): Refused {
  if (e instanceof NeedAck) return { status: 409, body: { error: e.message, need_ack: e.need } };
  if (e instanceof ConfigError) {
    if (e.status === 409) return { status: 409, body: { error: e.message, hash: readConfigFile(file).hash } };
    if (e.status === 400) return { status: 422, body: { error: e.message, errors: [{ path: [], label: "整个文件", message: e.message }] } };
    return { status: e.status, body: { error: e.message } };
  }
  throw e;
}

async function save(db: Db, file: string, text: string, hash: string, ack: readonly string[] | undefined, c: EditCtx, what: string, widenMore?: (b: unknown, a: unknown) => string[]): Promise<Saved<SaveResult>> {
  try {
    // ack defaults to []: a client save with nothing confirmed may not widen anything
    const r = await saveConfigText(db, file, text, hash, { source: "console", actor: c.actor, what, ack: ack ?? [], ...(widenMore ? { widenMore } : {}) });
    return { ok: true, body: r };
  } catch (e) { return { ok: false, refused: refusal(e, file) }; }
}

async function update(
  db: Db,
  file: string,
  build: (cur: RawConfigFile) => { text: string; hash?: string } | null,
  ack: readonly string[] | undefined,
  c: EditCtx,
  what: string,
  widenMore?: (b: unknown, a: unknown) => string[],
): Promise<Saved<SaveResult>> {
  try {
    const r = await updateConfigFile(db, file, build, {
      source: "console",
      actor: c.actor,
      what,
      ...(ack !== undefined ? { ack } : {}),
      ...(widenMore ? { widenMore } : {}),
    });
    return { ok: true, body: r };
  } catch (e) { return { ok: false, refused: refusal(e, file) }; }
}

// ── reads ───────────────────────────────────────────────────────────────────────────────────────────────────────

export function listConfig(): ConfigFile[] {
  return CONFIG_FILES.map((file) => {
    const f = join(configDir(), file), exists = existsSync(f), s = formSpec(file);
    let hash: string | null = null;
    try { hash = readConfigFile(file).hash; } catch { /* unreadable: leave it null */ }
    return { file, title: s?.title ?? file, exists, hash, form: !!s && !OWNER_FILES.has(file), mtime: exists ? Math.round(statSync(f).mtimeMs) : null, owner: OWNER_FILES.has(file) };
  });
}

export async function readRaw(file: string) {
  editable(file);
  const cur = readConfigFile(file);
  return { file, yaml: cur.text, hash: cur.hash, exists: cur.exists, history: await configHistory(file) };
}

export function configChanges(db: Db, o: { file?: string; before?: number }): { changes: ReturnType<typeof configChangeView>[]; next_before: string | null } {
  const rows = db.all<Row>(`SELECT * FROM config_changes WHERE (?1 IS NULL OR file = ?1) AND (?2 IS NULL OR id < ?2) ORDER BY id DESC LIMIT 101`,
    o.file ?? null, o.before ?? null);
  const page = rows.slice(0, 100);
  return { changes: page.map(configChangeView), next_before: rows.length > 100 ? String(page[page.length - 1]!.id) : null };
}

// ── raw editor ──────────────────────────────────────────────────────────────────────────────────────────────────

export async function putRaw(db: Db, file: string, b: { yaml: string; hash: string; ack?: string[] }, c: EditCtx) {
  editable(file);
  const r = await save(db, file, b.yaml, b.hash, b.ack, c, "edit");
  return r.ok ? { ok: true as const, body: { file, hash: r.body.hash, changed: r.body.changed, widened: r.body.widened } } : r;
}

/** Back to the file as it was at `sha` (a new commit; the same widening rules as any edit, with optional hash CAS). */
export async function rollbackTo(db: Db, file: string, b: { sha: string; ack?: string[]; expectedHash?: string; hash?: string }, c: EditCtx) {
  editable(file);
  let text: string;
  try { text = await git(configDir(), "show", `${b.sha}:${file}`); } catch { throw new ConfigError("这个版本里没有这个文件", 404); }
  const expectedHash = b.expectedHash ?? b.hash;
  const r = expectedHash !== undefined
    ? await save(db, file, text, expectedHash, b.ack, c, `rollback to ${b.sha.slice(0, 12)}`)
    : await update(db, file, () => ({ text }), b.ack ?? [], c, `rollback to ${b.sha.slice(0, 12)}`);
  return r.ok ? { ok: true as const, body: { file, hash: r.body.hash, changed: r.body.changed, widened: r.body.widened } } : r;
}

// ── forms ───────────────────────────────────────────────────────────────────────────────────────────────────────

function needForm(file: string) {
  editable(file);
  const spec = formSpec(file);
  if (!spec) throw new ConfigError("这个文件没有表单", 404);
  return spec;
}

export async function formPayload(file: string, c: EditCtx): Promise<FormPayload> {
  const spec = needForm(file), cur = readConfigFile(file);
  let values: unknown = {}, broken: string | undefined;
  try { values = parseYaml(cur.text) ?? {}; } catch (e) { broken = String((e as Error)?.message ?? e).split("\n")[0]; }
  const context = c.form?.context?.(file) ?? { options: {}, usage: {} };
  return { file, hash: cur.hash, exists: cur.exists, history: await configHistory(file), spec, values, unknown: broken ? [] : unknownFields(spec, values), context, ...(broken ? { broken } : {}) };
}

function evalForm(file: string, text: string, draft: unknown, c: EditCtx): FormResult {
  try { return evaluateForm(file, text, draft, c.form ?? {}); }
  catch (e) { throw new ConfigError(`现在的文件读不了：${String((e as Error)?.message ?? e).split("\n")[0]}。先在原文里修好。`, 422); }
}

const widenMoreOf = (file: string, c: EditCtx) => (b: unknown, a: unknown) => formWidening(file, b, a, c.form ?? {});

/** What saving this draft would do. Writes nothing. */
export function previewForm(file: string, b: { values: unknown; hash: string }, c: EditCtx): FormPreview {
  needForm(file);
  const cur = readConfigFile(file), r = evalForm(file, cur.text, b.values, c);
  let widened: string[] = [];
  if (r.changed && !r.errors.length) {
    const base = widening(file, r.before ?? {}, r.after);
    widened = [...base, ...widenMoreOf(file, c)(r.before, r.after).filter((w) => !base.includes(w))];
  }
  return { stale: cur.hash !== b.hash, changed: r.changed, errors: r.errors, widened, notes: r.notes, diff: r.diff };
}

export async function saveForm(db: Db, file: string, b: { values: unknown; hash: string; ack?: string[] }, c: EditCtx) {
  needForm(file);
  const cur = readConfigFile(file);
  if (cur.hash !== b.hash) return { ok: false as const, refused: { status: 409, body: { error: "这个文件在你打开之后被改过了。刷新后再改。", hash: cur.hash } } };
  const r = evalForm(file, cur.text, b.values, c);
  if (r.errors.length) return { ok: false as const, refused: { status: 422, body: { error: "有几项要改一下才能保存。", errors: r.errors } } };
  if (!r.changed) return { ok: true as const, body: { ...(await formPayload(file, c)), changed: false, widened: [] as string[] } };
  const s = await save(db, file, r.text, b.hash, b.ack, c, "form", widenMoreOf(file, c));
  if (!s.ok) return s;
  return { ok: true as const, body: { ...(await formPayload(file, c)), changed: s.body.changed, widened: s.body.widened } };
}

// ── one-key edits: a tier's model, a group's mode ───────────────────────────────────────────────────────────────

/** PUT /api/v1/models/:tier — models.yaml tiers.<tier>.model, hash-locked like the raw editor. */
export async function setTierModel(db: Db, tier: string, b: { model: string; hash: string }, c: EditCtx) {
  if (!TIERS.includes(tier as Tier)) throw new ConfigError("没有这一档", 404);
  const cur = readConfigFile("models.yaml");
  if (cur.hash !== b.hash) return { ok: false as const, refused: { status: 409, body: { error: "models.yaml 在你打开之后被改过了。刷新后再改。", hash: cur.hash } } };
  const doc = parseDocument(cur.text);
  if (doc.errors.length) throw new ConfigError("models.yaml 现在读不了，先在原文里修好", 422);
  if (!doc.hasIn(["tiers", tier])) throw new ConfigError(`models.yaml 里还没有 ${tier} 这一档，先在原文里加`, 404);
  doc.setIn(["tiers", tier, "model"], b.model);
  // switching a model isn't a widening today; if widening() ever says it is, the refusal reaches the client (ack [])
  return save(db, "models.yaml", doc.toString(), b.hash, [], c, `${tier} → ${b.model}`);
}

const MODE_TO_ACT = { off: "disabled", mention: "when_mentioned", always: "always" } as const;

/**
 * POST /api/v1/groups/:id { mode, ack } — groups.yaml groups.<id>.activation. The entire read-modify-write runs inside
 * `repoQueue` so concurrent per-group mode toggles serialize cleanly without spurious hash conflicts. Listening more is
 * a widening: refused (409 need_ack) unless `ack: true` is passed by the caller.
 */
export async function setGroupMode(db: Db, id: string, b: { mode: "off" | "mention" | "always"; ack?: boolean }, name: string | null, c: EditCtx) {
  editable("groups.yaml");
  const act = MODE_TO_ACT[b.mode];
  const r = await update(
    db,
    "groups.yaml",
    (cur) => {
      const doc = parseDocument(cur.text);
      if (doc.errors.length) throw new ConfigError("groups.yaml 现在读不了，先在原文里修好", 422);
      if (doc.getIn(["groups", id, "activation"]) === act) return null;
      if (!doc.hasIn(["groups", id])) doc.setIn(["groups", id], doc.createNode({ name: name ?? "", activation: act }));
      else doc.setIn(["groups", id, "activation"], act);
      return { text: doc.toString() };
    },
    b.ack ? undefined : [],
    c,
    `${name || id} → ${act}`,
    widenMoreOf("groups.yaml", c),
  );
  if (!r.ok) return { ...r, widened: [] as string[] };
  return { ok: true as const, body: r.body.changed ? r.body : null, widened: r.body.widened };
}
