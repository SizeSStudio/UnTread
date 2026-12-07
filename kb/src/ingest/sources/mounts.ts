// Sources: folder-like mounts (project hubs, loose root files, topic wikis, AI artifacts, general folders) into the file queue.
import { existsSync, lstatSync, readdirSync, readFileSync, statSync } from "node:fs";
import { extname, join, relative } from "node:path";
import { expandHome } from "../../config.ts";
import { safeJsonStringArray } from "../../query.ts";
import type { DocCategory, EntityKind } from "../../types.ts";
import type { IngestContext } from "../context.ts";
import type { AliasResolver } from "../routing.ts";
import { DOC_ALL_EXTS, walkFiles } from "../util.ts";
import { enqueueFile, registerEntity } from "../writer.ts";

const DATE_PREFIX_RE = /^\d{4}-\d{2}-\d{2}-/;
// Id prefix per entity kind; "project" keeps its historical short form.
const ENTITY_ID_PREFIX: Partial<Record<EntityKind, string>> = { project: "proj" };

/** Drop a leading `YYYY-MM-DD-` work-package date; a name that is only a date is kept as is. */
export function stripDatePrefix(name: string): string {
  const out = name.replace(DATE_PREFIX_RE, "");
  return out || name;
}

function entitySlug(name: string): string {
  return name.toLowerCase().replace(/[^a-z0-9\u4e00-\u9fff_-]+/g, "-");
}

interface KnownEntity {
  id: string;
  kind: string;
}

/**
 * Entities a project-hub folder may fold into: seeds, human-made ones, and whatever this run already registered.
 * Auto entities left over from earlier runs (e.g. the old dated `ent:proj:2026-…` ids) are not candidates, so stale
 * rows can't capture folders. Repos and people are excluded: a work package is not a code repo.
 * Keys: lowercased id, id suffix, name and aliases.
 */
function loadFoldTargets(ctx: IngestContext): Map<string, KnownEntity> {
  const rows = ctx.db
    .prepare(
      `SELECT id, kind, name, aliases_json FROM entities
       WHERE kind NOT IN ('person', 'repo', 'domain') AND domain NOT IN ('archive:legacy', 'ref:external')
         AND (source = 'human' OR updated_at = ?)`,
    )
    .all(ctx.nowIso) as unknown as { id: string; kind: string; name: string; aliases_json: string }[];
  const out = new Map<string, KnownEntity>();
  const add = (k: string, e: KnownEntity) => {
    const key = k.trim().toLowerCase();
    if (key.length >= 2 && !out.has(key)) out.set(key, e);
  };
  for (const r of rows) {
    const id = ctx.canonicalEntity(r.id);
    const e = { id, kind: r.kind };
    out.set(r.id, e);
    if (id !== r.id) continue;
    add(r.id.split(":").pop() ?? "", e);
    add(r.name, e);
    for (const al of safeJsonStringArray(r.aliases_json)) add(al, e);
  }
  return out;
}

export function ingestProjectHubs(ctx: IngestContext): void {
  const { cfg, n } = ctx;
  const { excludeRes } = ctx.routing;
  const { insertEdge } = ctx.st;
  // 2. Project Hubs
  const known = loadFoldTargets(ctx);
  for (const ph of cfg.projectHubMounts ?? []) {
    const base = expandHome(ph.path);
    if (!existsSync(base)) continue;
    if (ph.flatEntityId) {
      for (const fp of walkFiles(base, excludeRes, 5, DOC_ALL_EXTS)) {
        const st = statSync(fp);
        enqueueFile(ctx, {
          id: `art:${ph.id}:${relative(base, fp).replace(/\\/g, "/")}`,
          uri: fp,
          mountId: ph.id,
          domain: ph.domain,
          entityId: ph.flatEntityId,
          category: ph.category,
          mtime: Math.floor(st.mtimeMs),
          bytes: st.size,
          ext: extname(fp).toLowerCase(),
        });
      }
      continue;
    }
    const kind: EntityKind = ph.entityKind ?? "project";
    const bindings = ph.dirBindings ?? {};
    // Entities this mount creates, grouped so dated folders that strip to one name share one entity.
    const created = new Map<string, { name: string; dirs: string[]; paths: string[]; legacyIds: string[]; files: number }>();
    const addCreated = (entityId: string, name: string, dir: string, path: string, files: number, legacyId?: string) => {
      const rec = created.get(entityId) ?? { name, dirs: [], paths: [], legacyIds: [], files: 0 };
      rec.dirs.push(dir);
      rec.paths.push(path);
      rec.files += files;
      if (legacyId && legacyId !== entityId) rec.legacyIds.push(legacyId);
      created.set(entityId, rec);
    };
    const targets: { dir: string; files: string[]; entityId: string }[] = [];
    for (const entry of readdirSync(base, { withFileTypes: true })) {
      if (!entry.isDirectory() || entry.name.startsWith(".")) continue;
      const projPath = join(base, entry.name);
      try {
        if (lstatSync(projPath).isSymbolicLink()) continue;
      } catch {
        continue;
      }
      const files = walkFiles(projPath, excludeRes, 5, DOC_ALL_EXTS);
      if (!files.length) continue;
      n.projectsDiscovered++;
      // 1) explicit binding
      const bound = bindings[entry.name];
      if (bound) {
        const entityId = ctx.canonicalEntity(bound);
        const exists = known.has(entityId) || ctx.st.getEntityDomain.get(entityId) !== undefined;
        // Bound to an id nothing registers: create it so the files don't point at a missing entity.
        if (!exists) addCreated(entityId, entityId.split(":").pop() || entry.name, entry.name, projPath, files.length);
        targets.push({ dir: entry.name, files, entityId });
        continue;
      }
      // 2) date-stripped name matches an existing entity
      const stripped = stripDatePrefix(entry.name);
      const matched = known.get(stripped.toLowerCase());
      if (matched) {
        targets.push({ dir: entry.name, files, entityId: matched.id });
        continue;
      }
      // 3) new entity, never with a date in its id; keep the pre-strip id older runs used so leftovers can be merged
      const entityId = `ent:${ENTITY_ID_PREFIX[kind] ?? kind}:${entitySlug(stripped)}`;
      addCreated(entityId, stripped, entry.name, projPath, files.length, `ent:proj:${entitySlug(entry.name)}`);
      targets.push({ dir: entry.name, files, entityId });
    }

    for (const [entityId, rec] of created) {
      const aliases = [...new Set([rec.name, ...rec.dirs])];
      registerEntity(ctx, entityId, kind, ph.domain, rec.name, `${ph.org} · ${rec.files} 份本地文档`, aliases, {
        path: rec.paths[0],
        ...(rec.paths.length > 1 ? { paths: rec.paths } : {}),
        ...(rec.dirs.length > 1 || rec.dirs[0] !== rec.name ? { workPackages: rec.dirs } : {}),
        ...(rec.legacyIds.length ? { legacyIds: rec.legacyIds } : {}),
      });
      const e = { id: entityId, kind };
      known.set(entityId, e);
      if (!known.has(rec.name.toLowerCase())) known.set(rec.name.toLowerCase(), e);
    }

    for (const { dir, files, entityId } of targets) {
      const targetKind = known.get(entityId)?.kind ?? kind;
      if (ph.parentEntityId && targetKind === "project") insertEdge.run(ph.parentEntityId, entityId, "owns_project", 1.0);
      const projPath = join(base, dir);
      for (const fp of files) {
        const st = statSync(fp);
        enqueueFile(ctx, {
          id: `art:${ph.id}:${dir}/${relative(projPath, fp).replace(/\\/g, "/")}`,
          uri: fp,
          mountId: ph.id,
          domain: ph.domain,
          entityId,
          category: ph.category,
          mtime: Math.floor(st.mtimeMs),
          bytes: st.size,
          ext: extname(fp).toLowerCase(),
        });
      }
    }
  }
}

export function ingestExtraRootFiles(ctx: IngestContext): void {
  const { cfg } = ctx;
  // 2b. Optional top-level loose root files (config-driven)
  for (const erf of cfg.routingRules?.extraRootFiles ?? []) {
    const rootFolder = expandHome(erf.path);
    if (!existsSync(rootFolder)) continue;
    const allowedExts = new Set((erf.extensions ?? [".md"]).map((e) => e.toLowerCase()));
    for (const fn of readdirSync(rootFolder)) {
      const ext = extname(fn).toLowerCase();
      if (!allowedExts.has(ext)) continue;
      const fp = join(rootFolder, fn);
      try {
        if (lstatSync(fp).isSymbolicLink()) continue;
        const st = statSync(fp);
        if (!st.isFile()) continue;
        enqueueFile(ctx, {
          id: `art:${erf.id}:${fn}`,
          uri: fp,
          mountId: erf.id,
          domain: erf.domain,
          entityId: erf.entityId ?? null,
          category: erf.category ?? "repo_doc",
          mtime: Math.floor(st.mtimeMs),
          bytes: st.size,
          ext,
        });
      } catch {
        // ignore unreadable files
      }
    }
  }
}

export function ingestWikiMounts(ctx: IngestContext): void {
  const { cfg } = ctx;
  const { excludeRes, wikiSubdirRules } = ctx.routing;
  // 3. Topic Wikis + Personal Docs/Writing/Skills
  for (const wm of cfg.wikiMounts) {
    const base = expandHome(wm.path);
    if (!existsSync(base)) continue;
    const category: DocCategory = wm.category ?? "wiki_note";
    for (const fp of walkFiles(base, excludeRes, 6, new Set([".md", ".html", ".txt"]))) {
      const st = statSync(fp);
      const rel = relative(base, fp).replace(/\\/g, "/");
      let domain = wm.defaultDomain;
      let entityId: string | null = wm.defaultEntityId ?? null;
      for (const rule of wikiSubdirRules) {
        if (rule.mountIds && !rule.mountIds.has(wm.id)) continue;
        if (rule.re.test(rel)) {
          domain = rule.domain;
          entityId = rule.entityId;
          break;
        }
      }
      enqueueFile(ctx, {
        id: `art:${wm.id}:${rel}`,
        uri: fp,
        mountId: wm.id,
        domain,
        entityId,
        category,
        mtime: Math.floor(st.mtimeMs),
        bytes: st.size,
        ext: extname(fp).toLowerCase(),
      });
    }
  }
}

export function ingestAiArtifacts(ctx: IngestContext, { resolveByAliases }: AliasResolver): void {
  const { cfg, n } = ctx;
  const { isExcluded } = ctx.routing;
  // 4. AI Artifacts
  for (const am of cfg.aiArtifactMounts ?? []) {
    const base = expandHome(am.path);
    if (!existsSync(base)) continue;
    for (const conv of readdirSync(base, { withFileTypes: true })) {
      if (!conv.isDirectory() || conv.name.startsWith(".")) continue;
      const convDir = join(base, conv.name);
      for (const f of readdirSync(convDir, { withFileTypes: true })) {
        if (!f.isFile() || f.name.endsWith(".resolved")) continue;
        const ext = extname(f.name).toLowerCase();
        if (![".md", ".html", ".docx", ".xlsx"].includes(ext)) continue;
        const fp = join(convDir, f.name);
        if (isExcluded(fp)) continue;
        const st = statSync(fp);
        if (st.size < 100) continue;
        const sample = ext === ".md" ? `${f.name} ${readFileSync(fp, "utf8").slice(0, 600)}` : f.name;
        const { domain, entityId } = resolveByAliases(
          sample,
          am.defaultDomain ?? "study:ai",
          am.defaultEntityId ?? null,
        );
        n.aiArtifactsIndexed++;
        enqueueFile(ctx, {
          id: `art:${am.id}:${conv.name.slice(0, 8)}:${f.name}`,
          uri: fp,
          mountId: am.id,
          domain,
          entityId,
          category: "ai_output",
          mtime: Math.floor(st.mtimeMs),
          bytes: st.size,
          ext,
          parseNoteExtra: `conv=${conv.name.slice(0, 8)}`,
        });
      }
    }
  }
}

export function ingestFolderMounts(ctx: IngestContext, { resolveByAliases }: AliasResolver): void {
  const { cfg } = ctx;
  const { excludeRes, defaultWorkDomain, defaultWorkEntityId } = ctx.routing;
  // 5. General Folder Mounts
  for (const fm of cfg.folderMounts ?? []) {
    const base = expandHome(fm.path);
    if (!existsSync(base)) continue;
    const defaultEnt = fm.defaultEntityId ?? (fm.domain === defaultWorkDomain ? defaultWorkEntityId : null);
    for (const fp of walkFiles(base, excludeRes, fm.maxDepth, new Set(fm.extensions), new Set(fm.excludeDirs ?? []))) {
      const st = statSync(fp);
      const rel = relative(base, fp).replace(/\\/g, "/");
      const { domain, entityId } = resolveByAliases(rel, fm.domain, defaultEnt);
      enqueueFile(ctx, {
        id: `art:${fm.id}:${rel}`,
        uri: fp,
        mountId: fm.id,
        domain,
        entityId,
        category: fm.category,
        mtime: Math.floor(st.mtimeMs),
        bytes: st.size,
        ext: extname(fp).toLowerCase(),
      });
    }
  }
}
