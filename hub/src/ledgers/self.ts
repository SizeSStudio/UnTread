// My own material (DESIGN §读5.1), ported from core/src/self-profile.ts: birth info and lens settings in
// config/self.yaml, the pages under self/, and VOICE.md at the agent-home root (how it talks to me, §寸7) — the one
// root file allowed here, so the client and self_page can show, edit and roll it back like self/practice.md.
// The client (GET/PUT /api/v1/self/…) and the main agent's self_profile / self_page tools share these functions; who may call them at all is R1 (memory/self-guard.ts), not this file.
// Every change is one git commit plus a config_changes row and can be put back. Commit subjects and the ledger never
// carry the values.
//
// core had its own patch format for the profile; the hub serves it as a form (protocol ProfileRes = FormPayload) with
// its own spec, because form-specs' self.yaml form (分寸) leaves birth and lenses to "their own page" — this one ※.
import { createHash } from "node:crypto";
import { existsSync, lstatSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import { dirname, join, normalize, sep } from "node:path";
import { parse as parseYaml } from "yaml";
import type { FormField, FormPayload, FormSpec } from "../../../protocol/api/config-form.ts";
import { run } from "../db/ambient.ts";
import type { Db } from "../db/db.ts";
import { configDir } from "../config/load.ts";
import { CITIES, SHICHEN_OPTIONS, resolveCity, resolveShichen } from "../config/birth.ts";
import { mergeDraft, renderYaml } from "../config/form.ts";
import { ConfigError, configHistory, readConfigFile, saveConfigText, type Source } from "../config/write.ts";
import { home } from "../home.ts";
import { git, repoQueue } from "../memory/repo.ts";
import { CAST_METHODS, LENSES } from "../lens/lens.ts";

type Obj = Record<string, any>;
const FILE = "self.yaml";
const isObj = (v: unknown): v is Obj => !!v && typeof v === "object" && !Array.isArray(v);

// ───────────── the profile form ─────────────

const lensField = (id: string): FormField => {
  const d = LENSES[id]!;
  const profile: FormField[] = [
    { key: "notes", type: "text", label: "给解读的话", help: "解读时一起看的偏好或背景，比如想多看哪方面。可以不写。" },
  ];
  if (id === "liuyao") profile.unshift({
    key: "cast", type: "select", label: "起卦方法", help: "不填就用大衍筮法。", options: Object.entries(CAST_METHODS).map(([value, label]) => ({ value, label })),
  });
  const birth = Object.values(d.methods).some((m) => m.birth);
  return { key: id, type: "group", label: d.zh, help: birth ? "有的方法要出生信息；改出生信息或这里的设置，盘会换一个新版本。" : "不需要出生信息。", fields: [
    { key: "enabled", type: "bool", label: "启用", help: "关掉后不再用这门镜头解读，以前的解读都留着。默认开。", default: true },
    { key: "profile", type: "group", label: "设置", fields: profile },
  ] };
};

/** birth + lenses of self.yaml. Not in FORM_SPECS: that table is one form per file, and this file has two ※ */
export function profileSpec(): FormSpec {
  return {
    file: FILE, title: "出生信息与镜头", summary: "只给你自己看（§读5.1）。改动是一次 git 提交，可以回滚；改动记录里只写改了几行。",
    sections: [
      { title: "出生信息", help: "八字、紫微这类镜头排盘要用。六爻与紫占不需要。", fields: [{ key: "birth", type: "group", label: "出生信息", fields: [
        { key: "calendar", type: "segment", label: "历法", default: "solar", options: [{ value: "solar", label: "公历" }, { value: "lunar", label: "农历" }] },
        { key: "date", type: "text", label: "日期", placeholder: "1990-05-09", pattern: "^\\d{4}-\\d{2}-\\d{2}$", patternHint: "写成 1990-05-09" },
        { key: "leap_month", type: "bool", label: "闰月", showIf: { key: "calendar", in: ["lunar"] } },
        { key: "time", type: "time", label: "时间", help: "24 小时制，比如 09:40；不确定时可改选下方时辰。", placeholder: "09:40" },
        { key: "gender", type: "segment", label: "性别", options: [{ value: "female", label: "女" }, { value: "male", label: "男" }] },
        { key: "place", type: "select", label: "出生地", help: "选城市会自动填经度和时区；不在列表里就直接写，再填经度。", open: true,
          options: CITIES.map((c) => ({ value: c.name, label: c.name })) },
        { key: "longitude", type: "number", label: "经度", help: "真太阳时要用。", min: -180, max: 180, advanced: true },
        { key: "timezone", type: "number", label: "时区", help: "-12 到 14 的整数；不填按出生地默认。", min: -12, max: 14, integer: true, advanced: true },
        { key: "shichen", type: "select", label: "时辰", help: "记不清精确分钟时可选十二时辰，按该时辰中点排盘。", advanced: true,
          options: SHICHEN_OPTIONS.map((s) => ({ value: s.id, label: `${s.label}（${s.range}）` })) },
        { key: "birth_time_uncertain", type: "bool", label: "出生时间不确定", help: "勾选后可用时辰或正午 12:00 兜底排盘。", advanced: true },
      ] }] },
      { title: "镜头", fields: [{ key: "lenses", type: "group", label: "镜头", fields: Object.keys(LENSES).map(lensField) }] },
      {
        title: "深度解读隐私开关",
        help: "默认仅在本机完成排盘初解，或走本机断网执行器 / 本机回环 Ollama。开启下方选项属于权限放宽，保存时会要求二次确认。",
        fields: [
          {
            key: "anonymized_cloud_deep_read",
            type: "bool",
            label: "允许脱敏盘面结构走主模型深度解读（不传生辰、出生地、姓名与自省笔记，默认关闭）",
            help: "默认关闭。开启后，当本机断网执行器与本地回环 Ollama 均不可用时，仅将剥离了出生日期/时间/城市/农历/姓名/大运起始年份与自省笔记的纯抽象盘面结构发往主模型做深度解读。",
            default: false,
            widen: {
              when: "on",
              note: "开启后，脱敏后的抽象盘面结构（不含生辰、出生地、姓名与自省笔记）将发往主模型做深度解读。",
            },
          },
        ],
      },
    ],
  };
}

const parseOr = (text: string): { v: Obj; broken?: string } => {
  try { const v = parseYaml(text); return { v: isObj(v) ? v : {} }; } catch (e) { return { v: {}, broken: String((e as Error)?.message ?? e).slice(0, 300) }; }
};

export async function profileForm(): Promise<FormPayload> {
  const f = readConfigFile(FILE), { v, broken } = parseOr(f.text);
  const values: Obj = {};
  if (v.birth !== undefined) values.birth = v.birth;
  if (v.lenses !== undefined) values.lenses = v.lenses;
  if (v.anonymized_cloud_deep_read !== undefined) values.anonymized_cloud_deep_read = v.anonymized_cloud_deep_read;
  return {
    file: FILE, hash: f.hash, exists: f.exists, spec: profileSpec(), values,
    // the rest of the file is the 分寸 form's, not unknown to this one
    unknown: [],
    context: { options: {}, usage: {} },
    history: await configHistory(FILE),
    ...(broken ? { broken } : {}),
  };
}

/** a known city fills in what true solar time needs, unless the draft gave its own numbers (core applyPatch) */
function fillCity(after: Obj, draft: unknown) {
  const d = isObj(draft) && isObj(draft.birth) ? draft.birth : undefined, b = after.birth;
  if (!d || !isObj(b) || !("place" in d)) return;
  const city = resolveCity(typeof b.place === "string" ? b.place : undefined);
  if (!city) return;
  if (!("longitude" in d)) b.longitude = city.lon;
  if (!("timezone" in d)) { if (city.tz === undefined) delete b.timezone; else b.timezone = city.tz; }
}

export interface ProfileWrite { source: Source; actor?: string }

/** PUT /api/v1/self/profile and the self_profile tool: hash-locked, validated by self.yaml's schema (birthIssues) + widening ack */
export async function saveProfileForm(db: Db, req: { values: unknown; hash: string; ack?: readonly string[] }, o: ProfileWrite) {
  const cur = readConfigFile(FILE), { v: before, broken } = parseOr(cur.text);
  if (broken) throw new ConfigError("self.yaml 现在解析不了，先在原文里修好", 422);
  const after = mergeDraft(profileSpec(), before, req.values);
  fillCity(after, req.values);
  if (isObj(after.birth)) {
    if (after.birth.calendar !== "lunar") delete after.birth.leap_month;
    if (after.birth.shichen === "") delete after.birth.shichen;
    else if (typeof after.birth.shichen === "string") {
      const sc = resolveShichen(after.birth.shichen);
      if (sc) after.birth.shichen = sc.id;
    }
  }
  let text: string;
  try { text = renderYaml(cur.text, before, after); } catch (e) { throw new ConfigError(String((e as Error)?.message ?? e)); }
  const r = await saveConfigText(db, FILE, text, req.hash, {
    source: o.source,
    actor: o.actor,
    what: "profile",
    ...(req.ack !== undefined ? { ack: req.ack } : {}),
  });
  return { ...(await profileForm()), changed: r.changed, widened: r.widened };
}

export async function rollbackProfile(db: Db, sha: string, o: ProfileWrite & { ack?: readonly string[] }) {
  if (!/^[0-9a-f]{6,40}$/.test(sha)) throw new ConfigError("版本号不对");
  let text: string;
  try { text = await git(configDir(), "show", `${sha}:${FILE}`); } catch { throw new ConfigError(`版本 ${sha} 里没有 ${FILE}`, 404); }
  const cur = readConfigFile(FILE);
  const r = await saveConfigText(db, FILE, text, cur.hash, {
    source: o.source,
    actor: o.actor,
    what: `rollback to ${sha.slice(0, 12)}`,
    ...(o.ack !== undefined ? { ack: o.ack } : {}),
  });
  return { ...(await profileForm()), changed: r.changed, widened: r.widened };
}

// ───────────── pages under self/ ─────────────

const READ_CHUNK = 20_000;
const PAGE_MAX = 200_000;
/** not privacy: these are generated from tables, or frozen so a later hand can't rewrite what was seen at the time */
const WRITE_REFUSED: [RegExp, string][] = [
  [/^self\/(habits|rhythms)\.md$/, "这个文件由习气 / 节律条目生成，手改会被覆盖；用 self_mark 改状态"],
  [/^self\/charts\//, "事实盘按 profile_version 冻结；改出生信息或镜头设置会生成新版本"],
  [/^self\/outlooks\//, "前瞻写下后不改；回看用 outlook_revisit"],
  [/^self\/reviews\//, "复盘由 review_submit 落档，不手改"],
  // generated from body_entries on confirm (ledgers/body.ts); a hand edit would drift from the ledger
  [/^self\/body\//, "身体记录在身体页改或删"],
];
const refusal = (rel: string) => WRITE_REFUSED.find(([re]) => re.test(rel))?.[1];
const pageHash = (s: string) => createHash("sha256").update(s).digest("hex").slice(0, 16);

/**
 * Root files allowed next to self/: VOICE.md only (§寸7). Exact, case-sensitive name, so AGENTS.md, SOUL.md and the
 * rest of the root stay out, and "voice.md" can't reach the same file on a case-insensitive disk.
 */
export const ROOT_PAGES: ReadonlySet<string> = new Set(["VOICE.md"]);
/** runner/prompt.ts LIMITS["VOICE.md"]: a longer file would be cut in the prompt, so it is refused here instead */
export const VOICE_MAX = 3_000;

export function selfPath(rel: string): { rel: string; abs: string } {
  const n = normalize(rel.replace(/^\/+/, "")).split(sep).join("/").replace(/\/$/, "");
  const rootPage = ROOT_PAGES.has(n);
  if (!rootPage && n !== "self" && !n.startsWith("self/")) throw new ConfigError(`只能是 self/ 下的路径或 VOICE.md：${rel}`);
  if (n.split("/").some((x) => x === ".." || x === ".git")) throw new ConfigError(`路径不对：${rel}`);
  const agent = home().agentHome, abs = join(agent, n);
  // nothing should put a link here; if something did, it must not lead out of self/ (or away from the root file)
  if (rootPage) {
    if (existsSync(abs) && (lstatSync(abs).isSymbolicLink() || realpathSync(abs) !== join(realpathSync(agent), n))) throw new ConfigError(`路径不对：${rel}`);
  } else {
    const root = join(agent, "self");
    if (existsSync(abs) && existsSync(root) && !`${realpathSync(abs)}/`.startsWith(`${realpathSync(root)}/`)) throw new ConfigError(`路径不对：${rel}`);
  }
  return { rel: n, abs };
}

function titleOf(text: string): string | null {
  const fm = /^---\n([\s\S]*?)\n---/.exec(text)?.[1];
  const t = fm ? /^title:\s*(.+)$/m.exec(fm)?.[1] : undefined;
  if (t) return t.trim().replace(/^["']|["']$/g, "").slice(0, 120);
  const h = /^#\s+(.+)$/m.exec(text)?.[1];
  return h ? h.trim().slice(0, 120) : null;
}

/** GET /api/v1/self/pages: every file under self/, newest first; at most 500 */
export function selfPages(): { path: string; title: string | null; bytes: number; mtime: number | null; editable: boolean }[] {
  const root = join(home().agentHome, "self");
  if (!existsSync(root)) return [];
  const out: { path: string; title: string | null; bytes: number; mtime: number | null; editable: boolean }[] = [];
  const walk = (dir: string, rel: string) => {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      if (e.name.startsWith(".")) continue;
      const abs = join(dir, e.name), r = `${rel}/${e.name}`;
      if (e.isDirectory()) { walk(abs, r); continue; }
      if (!e.isFile()) continue;   // links aren't followed
      const st = statSync(abs);
      const head = r.endsWith(".md") && st.size < 400_000 ? readFileSync(abs, "utf8").slice(0, 2000) : "";
      out.push({ path: r, title: titleOf(head), bytes: st.size, mtime: Math.round(st.mtimeMs), editable: r.endsWith(".md") && !refusal(r) });
    }
  };
  walk(root, "self");
  return out.sort((a, b) => (b.mtime ?? 0) - (a.mtime ?? 0) || a.path.localeCompare(b.path)).slice(0, 500);
}

/** GET /api/v1/self/page: the whole page. A missing page I may write (practice.md the first time) opens empty. */
export function selfPage(path: string): { path: string; text: string; hash: string; mtime: number | null } {
  const { rel, abs } = selfPath(path);
  if (!existsSync(abs)) {
    if (rel.endsWith(".md") && !refusal(rel)) return { path: rel, text: "", hash: pageHash(""), mtime: null };
    throw new ConfigError(`没有这个页面：${rel}`, 404);
  }
  if (!lstatSync(abs).isFile()) throw new ConfigError(`${rel} 是目录`, 400);
  const text = readFileSync(abs, "utf8");
  if (text.includes("\0")) throw new ConfigError(`${rel} 不是文本文件`, 400);
  return { path: rel, text, hash: pageHash(text), mtime: Math.round(statSync(abs).mtimeMs) };
}

export class PageConflict extends Error {
  readonly page: ReturnType<typeof selfPage>;
  constructor(page: ReturnType<typeof selfPage>) { super("这个页面在你打开之后被改过了，刷新后再改"); this.page = page; }
}

/**
 * One page, one commit of that file only (so it can be undone alone), one config_changes row with version and length.
 * `hash` locks it (the client); the tool passes none and writes over.
 */
export async function writeSelfPage(path: string, text: string, o: { hash?: string; mode?: "replace" | "append"; source: Source; actor?: string }):
  Promise<{ page: ReturnType<typeof selfPage>; changed: boolean; sha: string | null }> {
  const { rel, abs } = selfPath(path);
  if (!rel.endsWith(".md")) throw new ConfigError("只能写 .md 页面");
  const refused = refusal(rel);
  if (refused) throw new ConfigError(refused);
  const agent = home().agentHome;
  const { result } = await repoQueue(agent).write(async (d) => {
    const had = existsSync(abs) ? readFileSync(abs, "utf8") : undefined;
    if (o.hash !== undefined && pageHash(had ?? "") !== o.hash) throw new PageConflict(selfPage(rel));
    const next = o.mode === "append" && had ? `${had.replace(/\n*$/, "\n")}${text}\n` : text === "" || text.endsWith("\n") ? text : `${text}\n`;
    if (next.length > PAGE_MAX) throw new ConfigError("页面太长了");
    if (rel === "VOICE.md" && [...next].length > VOICE_MAX) throw new ConfigError(`VOICE.md 只写怎么说话，最多 ${VOICE_MAX} 字（提示词里只载这么多）`);
    if (next === had) return { sha: null as string | null, note: "" };
    await mkdir(dirname(abs), { recursive: true });
    await writeFile(abs, next);
    const what = o.mode === "append" ? "append" : had === undefined ? "create" : "edit";
    await git(d, "add", "--", rel);
    await git(d, "commit", "-q", "-m", `${rel}: ${what} (via ${o.source})`, "--", rel);
    const sha = (await git(d, "rev-parse", "--short", "HEAD")).trim();
    return { sha, note: `${o.mode ?? "replace"} ${[...next].length} 字` };
  }, () => null);   // committed above, this file only
  if (result.sha) run("INSERT INTO config_changes(ts, file, diff, source, actor) VALUES(?,?,?,?,?)", Date.now(), rel, `${result.sha} ${result.note}`, o.source, o.actor ?? null);
  return { page: selfPage(rel), changed: !!result.sha, sha: result.sha };
}

// the tool's text forms (core listSelf / readSelf / selfHistory / restoreSelf)

export function listSelfText(dir = "self"): string {
  const { rel, abs } = selfPath(dir);
  if (!existsSync(abs)) return `（没有这个目录：${rel}）`;
  if (!lstatSync(abs).isDirectory()) return `${rel}（${lstatSync(abs).size} 字节）`;
  return readdirSync(abs, { withFileTypes: true }).filter((e) => !e.name.startsWith(".")).sort((a, b) => a.name.localeCompare(b.name))
    .map((e) => e.isDirectory() ? `${rel}/${e.name}/` : `${rel}/${e.name}（${lstatSync(join(abs, e.name)).size} 字节）`).join("\n") || "（空）";
}

/** the whole file, in chunks: charts are not all .md and can run past one tool result */
export function readSelfText(path: string, offset = 0): string {
  const { rel, abs } = selfPath(path);
  if (!existsSync(abs)) return `（没有这个页面：${rel}）`;
  if (!lstatSync(abs).isFile()) return listSelfText(rel);
  const s = readFileSync(abs, "utf8");
  if (s.includes("\0")) throw new ConfigError(`${rel} 不是文本文件`);
  const part = s.slice(offset, offset + READ_CHUNK), next = offset + part.length;
  return next < s.length ? `${part}\n…（共 ${s.length} 字，后面的用 offset=${next} 接着读）` : part;
}

export async function selfHistoryText(path: string): Promise<string> {
  const { rel } = selfPath(path);
  try {
    return (await git(home().agentHome, "log", "-n", "15", "--format=%h %ad %s", "--date=format-local:%Y-%m-%d %H:%M", "--", rel)).trim() || "（还没有历史）";
  } catch { return "（还没有历史）"; }
}

export interface PageVersion { sha: string; at: number; subject: string; via: string | null }

/**
 * GET /api/v1/self/page/history: the page's commits, newest first. `via` is who wrote it through writeSelfPage
 * (console, chat…); null for the seed and other commits, so the client can tell "still the default" from "I set it".
 */
export async function selfPageHistory(path: string, limit = 30): Promise<{ path: string; entries: PageVersion[] }> {
  const { rel } = selfPath(path);
  let out = "";
  try { out = await git(home().agentHome, "log", "-n", String(limit), "--format=%h%x09%ct%x09%s", "--", rel); } catch { /* no history yet */ }
  const entries = out.split("\n").filter(Boolean).map((l) => {
    const [sha = "", ct = "0", ...rest] = l.split("\t");
    const subject = rest.join("\t");
    return { sha, at: Number(ct) * 1000, subject, via: /\(via ([\w-]+)\)$/.exec(subject)?.[1] ?? null };
  });
  return { path: rel, entries };
}

/** put the page back as it was at `sha`; a new commit, so this too can be undone */
export async function rollbackSelfPage(path: string, sha: string, o: { source: Source; actor?: string }): Promise<Awaited<ReturnType<typeof writeSelfPage>>> {
  const { rel } = selfPath(path);
  if (!/^[0-9a-f]{6,40}$/.test(sha)) throw new ConfigError("版本号不对");
  const refused = refusal(rel);
  if (refused) throw new ConfigError(refused);
  let text: string;
  try { text = await git(home().agentHome, "show", `${sha}:${rel}`); } catch { throw new ConfigError(`版本 ${sha} 里没有 ${rel}`, 404); }
  return writeSelfPage(rel, text, { source: o.source, actor: o.actor });
}

/** the tool's text form of rollbackSelfPage */
export async function restoreSelfPage(path: string, sha: string, o: { source: Source; actor?: string }): Promise<string> {
  const r = await rollbackSelfPage(path, sha, o);
  return r.changed ? `${r.page.path} 回到了版本 ${sha}（新版本 ${r.sha}）` : `${r.page.path} 已经是这个版本`;
}

// ───────────── frozen charts ─────────────

/** GET /api/v1/self/charts: one per lens and profile version (lens/lens.ts chartsDir), newest first */
export function selfCharts(): { lens: string; lens_name: string | null; profile_version: string | null; at: number | null; path: string; chart_ref: string | null; summary: string | null }[] {
  const root = join(home().agentHome, "self", "charts");
  if (!existsSync(root)) return [];
  const out: ReturnType<typeof selfCharts> = [];
  for (const l of readdirSync(root, { withFileTypes: true })) {
    if (!l.isDirectory() || l.name.startsWith(".")) continue;
    for (const v of readdirSync(join(root, l.name), { withFileTypes: true })) {
      if (!v.isDirectory() || v.name.startsWith(".")) continue;
      const dir = join(root, l.name, v.name), readme = join(dir, "README.md");
      const summary = existsSync(readme) ? readFileSync(readme, "utf8").replace(/^---\n[\s\S]*?\n---\n?/, "").trim().slice(0, 300) || null : null;
      out.push({
        lens: l.name, lens_name: LENSES[l.name]?.zh ?? null, profile_version: v.name, at: Math.round(statSync(dir).mtimeMs),
        path: `self/charts/${l.name}/${v.name}`, chart_ref: null, summary,
      });
    }
  }
  return out.sort((a, b) => (b.at ?? 0) - (a.at ?? 0));
}
