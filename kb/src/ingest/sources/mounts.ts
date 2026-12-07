// Sources: folder-like mounts (project hubs, loose root files, topic wikis, AI artifacts, general folders) into the file queue.
import { existsSync, lstatSync, readdirSync, readFileSync, statSync } from "node:fs";
import { extname, join, relative } from "node:path";
import { expandHome } from "../../config.ts";
import { safeJsonStringArray } from "../../query.ts";
import type { DocCategory, EntityKind, KbConfig } from "../../types.ts";
import type { IngestContext } from "../context.ts";
import type { AliasResolver, Routing } from "../routing.ts";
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
  domain: string;
}

export interface DiscoveredFileStat {
  id: string;
  uri: string;
  rel: string;
  mtime: number;
  bytes: number;
  ext: string;
  category: DocCategory;
  sample?: string;
  parseNoteExtra?: string;
}

export interface DiscoveredProjectHubSubdir {
  dir: string;
  projPath: string;
  files: DiscoveredFileStat[];
}

export interface DiscoveredProjectHub {
  ph: NonNullable<KbConfig["projectHubMounts"]>[number];
  healthy: boolean;
  flatFiles: DiscoveredFileStat[];
  subdirs: DiscoveredProjectHubSubdir[];
}

export interface DiscoveredExtraRootFiles {
  erf: NonNullable<NonNullable<KbConfig["routingRules"]>["extraRootFiles"]>[number];
  healthy: boolean;
  files: DiscoveredFileStat[];
}

export interface DiscoveredWikiMount {
  wm: KbConfig["wikiMounts"][number];
  healthy: boolean;
  files: DiscoveredFileStat[];
}

export interface DiscoveredAiArtifactMount {
  am: NonNullable<KbConfig["aiArtifactMounts"]>[number];
  healthy: boolean;
  files: DiscoveredFileStat[];
}

export interface DiscoveredFolderMount {
  fm: NonNullable<KbConfig["folderMounts"]>[number];
  healthy: boolean;
  files: DiscoveredFileStat[];
}

export interface DiscoveredMountsResult {
  projectHubs: DiscoveredProjectHub[];
  extraRootFiles: DiscoveredExtraRootFiles[];
  wikiMounts: DiscoveredWikiMount[];
  aiArtifacts: DiscoveredAiArtifactMount[];
  folderMounts: DiscoveredFolderMount[];
}

function statFile(
  id: string,
  uri: string,
  rel: string,
  category: DocCategory,
  extra?: { sample?: string; parseNoteExtra?: string },
): DiscoveredFileStat | null {
  try {
    const st = statSync(uri);
    return {
      id,
      uri,
      rel,
      mtime: Math.floor(st.mtimeMs),
      bytes: st.size,
      ext: extname(uri).toLowerCase(),
      category,
      ...(extra?.sample !== undefined ? { sample: extra.sample } : {}),
      ...(extra?.parseNoteExtra !== undefined ? { parseNoteExtra: extra.parseNoteExtra } : {}),
    };
  } catch {
    return null;
  }
}

/** Phase 1 (lock-free): walk all configured folder/wiki/hub/AI mounts without touching SQLite. */
export function discoverMounts(cfg: KbConfig, routing: Routing): DiscoveredMountsResult {
  const { excludeRes, isExcluded } = routing;

  const projectHubs: DiscoveredProjectHub[] = [];
  for (const ph of cfg.projectHubMounts ?? []) {
    const base = expandHome(ph.path);
    if (!existsSync(base)) {
      projectHubs.push({ ph, healthy: false, flatFiles: [], subdirs: [] });
      continue;
    }
    let rootEntries;
    try {
      rootEntries = readdirSync(base, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
    } catch {
      projectHubs.push({ ph, healthy: false, flatFiles: [], subdirs: [] });
      continue;
    }
    if (ph.flatEntityId) {
      const flatFiles: DiscoveredFileStat[] = [];
      for (const fp of walkFiles(base, excludeRes, 5, DOC_ALL_EXTS)) {
        const rel = relative(base, fp).replace(/\\/g, "/");
        const entry = statFile(`art:${ph.id}:${rel}`, fp, rel, ph.category);
        if (entry) flatFiles.push(entry);
      }
      projectHubs.push({ ph, healthy: true, flatFiles, subdirs: [] });
      continue;
    }
    const subdirs: DiscoveredProjectHubSubdir[] = [];
    for (const entry of rootEntries) {
      if (!entry.isDirectory() || entry.name.startsWith(".")) continue;
      const projPath = join(base, entry.name);
      try {
        if (lstatSync(projPath).isSymbolicLink()) continue;
      } catch {
        continue;
      }
      const walked = walkFiles(projPath, excludeRes, 5, DOC_ALL_EXTS);
      if (!walked.length) continue;
      const files: DiscoveredFileStat[] = [];
      for (const fp of walked) {
        const rel = `${entry.name}/${relative(projPath, fp).replace(/\\/g, "/")}`;
        const st = statFile(`art:${ph.id}:${rel}`, fp, rel, ph.category);
        if (st) files.push(st);
      }
      if (files.length) subdirs.push({ dir: entry.name, projPath, files });
    }
    projectHubs.push({ ph, healthy: true, flatFiles: [], subdirs });
  }

  const extraRootFiles: DiscoveredExtraRootFiles[] = [];
  for (const erf of cfg.routingRules?.extraRootFiles ?? []) {
    const rootFolder = expandHome(erf.path);
    if (!existsSync(rootFolder)) {
      extraRootFiles.push({ erf, healthy: false, files: [] });
      continue;
    }
    let names: string[];
    try {
      names = readdirSync(rootFolder).sort((a, b) => a.localeCompare(b));
    } catch {
      extraRootFiles.push({ erf, healthy: false, files: [] });
      continue;
    }
    const allowedExts = new Set((erf.extensions ?? [".md"]).map((e) => e.toLowerCase()));
    const files: DiscoveredFileStat[] = [];
    for (const fn of names) {
      const ext = extname(fn).toLowerCase();
      if (!allowedExts.has(ext)) continue;
      const fp = join(rootFolder, fn);
      try {
        if (lstatSync(fp).isSymbolicLink()) continue;
        const st = statSync(fp);
        if (!st.isFile()) continue;
        files.push({
          id: `art:${erf.id}:${fn}`,
          uri: fp,
          rel: fn,
          mtime: Math.floor(st.mtimeMs),
          bytes: st.size,
          ext,
          category: erf.category ?? "repo_doc",
        });
      } catch {
        // ignore unreadable files
      }
    }
    extraRootFiles.push({ erf, healthy: true, files });
  }

  const wikiMounts: DiscoveredWikiMount[] = [];
  for (const wm of cfg.wikiMounts) {
    const base = expandHome(wm.path);
    if (!existsSync(base)) {
      wikiMounts.push({ wm, healthy: false, files: [] });
      continue;
    }
    try {
      readdirSync(base);
    } catch {
      wikiMounts.push({ wm, healthy: false, files: [] });
      continue;
    }
    const category: DocCategory = wm.category ?? "wiki_note";
    const files: DiscoveredFileStat[] = [];
    for (const fp of walkFiles(base, excludeRes, 6, new Set([".md", ".html", ".txt"]))) {
      const rel = relative(base, fp).replace(/\\/g, "/");
      const entry = statFile(`art:${wm.id}:${rel}`, fp, rel, category);
      if (entry) files.push(entry);
    }
    wikiMounts.push({ wm, healthy: true, files });
  }

  const aiArtifacts: DiscoveredAiArtifactMount[] = [];
  for (const am of cfg.aiArtifactMounts ?? []) {
    const base = expandHome(am.path);
    if (!existsSync(base)) {
      aiArtifacts.push({ am, healthy: false, files: [] });
      continue;
    }
    let convs;
    try {
      convs = readdirSync(base, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
    } catch {
      aiArtifacts.push({ am, healthy: false, files: [] });
      continue;
    }
    const files: DiscoveredFileStat[] = [];
    for (const conv of convs) {
      if (!conv.isDirectory() || conv.name.startsWith(".")) continue;
      const convDir = join(base, conv.name);
      let convFiles;
      try {
        convFiles = readdirSync(convDir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
      } catch {
        continue;
      }
      for (const f of convFiles) {
        if (!f.isFile() || f.name.endsWith(".resolved")) continue;
        const ext = extname(f.name).toLowerCase();
        if (![".md", ".html", ".docx", ".xlsx"].includes(ext)) continue;
        const fp = join(convDir, f.name);
        if (isExcluded(fp)) continue;
        try {
          const st = statSync(fp);
          if (st.size < 100) continue;
          const sample = ext === ".md" ? `${f.name} ${readFileSync(fp, "utf8").slice(0, 600)}` : f.name;
          files.push({
            id: `art:${am.id}:${conv.name.slice(0, 8)}:${f.name}`,
            uri: fp,
            rel: `${conv.name}/${f.name}`,
            mtime: Math.floor(st.mtimeMs),
            bytes: st.size,
            ext,
            category: "ai_output",
            sample,
            parseNoteExtra: `conv=${conv.name.slice(0, 8)}`,
          });
        } catch {
          // ignore unreadable artifact
        }
      }
    }
    aiArtifacts.push({ am, healthy: true, files });
  }

  const folderMounts: DiscoveredFolderMount[] = [];
  for (const fm of cfg.folderMounts ?? []) {
    const base = expandHome(fm.path);
    if (!existsSync(base)) {
      folderMounts.push({ fm, healthy: false, files: [] });
      continue;
    }
    try {
      readdirSync(base);
    } catch {
      folderMounts.push({ fm, healthy: false, files: [] });
      continue;
    }
    const files: DiscoveredFileStat[] = [];
    for (const fp of walkFiles(base, excludeRes, fm.maxDepth, new Set(fm.extensions), new Set(fm.excludeDirs ?? []))) {
      const rel = relative(base, fp).replace(/\\/g, "/");
      const entry = statFile(`art:${fm.id}:${rel}`, fp, rel, fm.category);
      if (entry) files.push(entry);
    }
    folderMounts.push({ fm, healthy: true, files });
  }

  return { projectHubs, extraRootFiles, wikiMounts, aiArtifacts, folderMounts };
}

/**
 * Entities a project-hub folder may fold into: seeds, human-made ones, and whatever this run already registered
 * within the exact same domain (preventing work:* <-> study:* or study:ai <-> study:personal cross-domain folds).
 * Auto entities left over from earlier runs (e.g. dated `ent:proj:2026-…` ids) are excluded.
 */
function loadFoldTargets(ctx: IngestContext, targetDomain: string): Map<string, KnownEntity> {
  const rows = ctx.db
    .prepare(
      `SELECT id, kind, domain, name, aliases_json FROM entities
       WHERE kind NOT IN ('person', 'repo', 'domain')
         AND domain = ?
         AND domain NOT IN ('archive:legacy', 'ref:external')
         AND (source = 'human' OR updated_at = ?)`,
    )
    .all(targetDomain, ctx.nowIso) as unknown as {
    id: string;
    kind: string;
    domain: string;
    name: string;
    aliases_json: string;
  }[];
  const out = new Map<string, KnownEntity>();
  const add = (k: string, e: KnownEntity) => {
    const key = k.trim().toLowerCase();
    if (key.length >= 2 && !out.has(key)) out.set(key, e);
  };
  for (const r of rows) {
    const id = ctx.canonicalEntity(r.id);
    const e: KnownEntity = { id, kind: r.kind, domain: r.domain };
    out.set(r.id, e);
    if (id !== r.id) continue;
    add(r.id.split(":").pop() ?? "", e);
    add(r.name, e);
    for (const al of safeJsonStringArray(r.aliases_json)) add(al, e);
  }
  return out;
}

export function applyDiscoveredProjectHubs(ctx: IngestContext, discovered: DiscoveredProjectHub[]): void {
  const { n } = ctx;
  const { insertEdge, getEntityInfo } = ctx.st;

  for (const hub of discovered) {
    const { ph, healthy, flatFiles, subdirs } = hub;
    if (!healthy) continue;
    ctx.completedScopes.add(ph.id);

    if (ph.flatEntityId) {
      for (const f of flatFiles) {
        enqueueFile(ctx, {
          id: f.id,
          uri: f.uri,
          mountId: ph.id,
          domain: ph.domain,
          entityId: ph.flatEntityId,
          category: ph.category,
          mtime: f.mtime,
          bytes: f.bytes,
          ext: f.ext,
        });
      }
      continue;
    }

    // Domain-scoped fold targets so folders in one domain never fold into entities from another domain.
    const known = loadFoldTargets(ctx, ph.domain);
    const kind: EntityKind = ph.entityKind ?? "project";
    const bindings = ph.dirBindings ?? {};

    const created = new Map<
      string,
      { name: string; kind: EntityKind; dirs: string[]; paths: string[]; legacyIds: string[]; files: number }
    >();
    const addCreated = (
      entityId: string,
      name: string,
      dir: string,
      path: string,
      files: number,
      legacyId: string | undefined,
      entKind: EntityKind,
    ) => {
      const rec = created.get(entityId) ?? { name, kind: entKind, dirs: [], paths: [], legacyIds: [], files: 0 };
      rec.dirs.push(dir);
      rec.paths.push(path);
      rec.files += files;
      if (legacyId && legacyId !== entityId) rec.legacyIds.push(legacyId);
      created.set(entityId, rec);
    };

    const targets: { dir: string; files: DiscoveredFileStat[]; entityId: string }[] = [];
    for (const entry of subdirs) {
      n.projectsDiscovered++;
      // 1) explicit binding
      const bound = bindings[entry.dir];
      if (bound) {
        const entityId = ctx.canonicalEntity(bound);
        const existingEnt = getEntityInfo.get(entityId) as
          | { kind: string; domain: string; source: string; updated_at: string }
          | undefined;
        const alreadyFresh = existingEnt?.updated_at === ctx.nowIso;
        const isHuman = existingEnt?.source === "human";
        // Create missing bound entity OR refresh auto-owned bound entity from an earlier run so Run 2+ stays fresh in loadAliasMatchers.
        if (!existingEnt || (existingEnt.source === "auto" && !alreadyFresh && !isHuman)) {
          const boundKind = (existingEnt?.kind as EntityKind | undefined) ?? kind;
          addCreated(
            entityId,
            entityId.split(":").pop() || entry.dir,
            entry.dir,
            entry.projPath,
            entry.files.length,
            undefined,
            boundKind,
          );
        }
        targets.push({ dir: entry.dir, files: entry.files, entityId });
        continue;
      }

      // 2) date-stripped name matches an existing entity in the same domain
      const stripped = stripDatePrefix(entry.dir);
      const matched = known.get(stripped.toLowerCase());
      if (matched) {
        targets.push({ dir: entry.dir, files: entry.files, entityId: matched.id });
        continue;
      }

      // 3) new entity, never with a date in its id; canonicalize through merge overrides if present
      let rawEntityId = `ent:${ENTITY_ID_PREFIX[kind] ?? kind}:${entitySlug(stripped)}`;
      let entityId = ctx.canonicalEntity(rawEntityId);
      // Never clobber an active or human entity in a different domain that happens to share the same slug.
      if (entityId === rawEntityId) {
        const collision = getEntityInfo.get(rawEntityId) as
          | { kind: string; domain: string; source: string; updated_at: string }
          | undefined;
        if (
          collision &&
          collision.domain !== ph.domain &&
          (collision.source === "human" || collision.updated_at === ctx.nowIso)
        ) {
          rawEntityId = `ent:${ENTITY_ID_PREFIX[kind] ?? kind}:${entitySlug(ph.id)}-${entitySlug(stripped)}`;
          entityId = ctx.canonicalEntity(rawEntityId);
        }
      }
      const legacyId = `ent:proj:${entitySlug(entry.dir)}`;
      if (entityId === rawEntityId) {
        addCreated(entityId, stripped, entry.dir, entry.projPath, entry.files.length, legacyId, kind);
      } else {
        const existingTarget = getEntityInfo.get(entityId) as
          | { kind: string; domain: string; source: string; updated_at: string }
          | undefined;
        if (!existingTarget) {
          addCreated(entityId, stripped, entry.dir, entry.projPath, entry.files.length, legacyId, kind);
        }
      }
      targets.push({ dir: entry.dir, files: entry.files, entityId });
    }

    for (const [entityId, rec] of created) {
      const aliases = [...new Set([rec.name, ...rec.dirs])];
      registerEntity(ctx, entityId, rec.kind, ph.domain, rec.name, `${ph.org} · ${rec.files} 份本地文档`, aliases, {
        path: rec.paths[0],
        ...(rec.paths.length > 1 ? { paths: rec.paths } : {}),
        ...(rec.dirs.length > 1 || rec.dirs[0] !== rec.name ? { workPackages: rec.dirs } : {}),
        ...(rec.legacyIds.length ? { legacyIds: rec.legacyIds } : {}),
      });
      const e: KnownEntity = { id: entityId, kind: rec.kind, domain: ph.domain };
      known.set(entityId, e);
      if (!known.has(rec.name.toLowerCase())) known.set(rec.name.toLowerCase(), e);
    }

    for (const { files, entityId } of targets) {
      // Gate owns_project strictly on the entity's real DB kind (never fall back to mount kind for repos/topics).
      const realKind =
        known.get(entityId)?.kind ??
        (getEntityInfo.get(entityId) as { kind?: string } | undefined)?.kind;
      if (ph.parentEntityId && realKind === "project") {
        insertEdge.run(ph.parentEntityId, entityId, "owns_project", 1.0);
      }
      for (const f of files) {
        enqueueFile(ctx, {
          id: f.id,
          uri: f.uri,
          mountId: ph.id,
          domain: ph.domain,
          entityId,
          category: ph.category,
          mtime: f.mtime,
          bytes: f.bytes,
          ext: f.ext,
        });
      }
    }
  }
}

export function applyDiscoveredExtraRootFiles(ctx: IngestContext, discovered: DiscoveredExtraRootFiles[]): void {
  for (const { erf, healthy, files } of discovered) {
    if (!healthy) continue;
    ctx.completedScopes.add(erf.id);
    for (const f of files) {
      enqueueFile(ctx, {
        id: f.id,
        uri: f.uri,
        mountId: erf.id,
        domain: erf.domain,
        entityId: erf.entityId ?? null,
        category: f.category,
        mtime: f.mtime,
        bytes: f.bytes,
        ext: f.ext,
      });
    }
  }
}

export function applyDiscoveredWikiMounts(ctx: IngestContext, discovered: DiscoveredWikiMount[]): void {
  const { wikiSubdirRules } = ctx.routing;
  for (const { wm, healthy, files } of discovered) {
    if (!healthy) continue;
    ctx.completedScopes.add(wm.id);
    for (const f of files) {
      let domain = wm.defaultDomain;
      let entityId: string | null = wm.defaultEntityId ?? null;
      for (const rule of wikiSubdirRules) {
        if (rule.mountIds && !rule.mountIds.has(wm.id)) continue;
        if (rule.re.test(f.rel)) {
          domain = rule.domain;
          entityId = rule.entityId;
          break;
        }
      }
      enqueueFile(ctx, {
        id: f.id,
        uri: f.uri,
        mountId: wm.id,
        domain,
        entityId,
        category: f.category,
        mtime: f.mtime,
        bytes: f.bytes,
        ext: f.ext,
      });
    }
  }
}

export function applyDiscoveredAiArtifacts(
  ctx: IngestContext,
  discovered: DiscoveredAiArtifactMount[],
  { resolveByAliases }: AliasResolver,
): void {
  const { n } = ctx;
  for (const { am, healthy, files } of discovered) {
    if (!healthy) continue;
    ctx.completedScopes.add(am.id);
    for (const f of files) {
      const { domain, entityId } = resolveByAliases(
        f.sample ?? f.rel,
        am.defaultDomain ?? "study:ai",
        am.defaultEntityId ?? null,
      );
      n.aiArtifactsIndexed++;
      enqueueFile(ctx, {
        id: f.id,
        uri: f.uri,
        mountId: am.id,
        domain,
        entityId,
        category: f.category,
        mtime: f.mtime,
        bytes: f.bytes,
        ext: f.ext,
        parseNoteExtra: f.parseNoteExtra,
      });
    }
  }
}

export function applyDiscoveredFolderMounts(
  ctx: IngestContext,
  discovered: DiscoveredFolderMount[],
  { resolveByAliases }: AliasResolver,
): void {
  const { defaultWorkDomain, defaultWorkEntityId } = ctx.routing;
  for (const { fm, healthy, files } of discovered) {
    if (!healthy) continue;
    ctx.completedScopes.add(fm.id);
    const defaultEnt = fm.defaultEntityId ?? (fm.domain === defaultWorkDomain ? defaultWorkEntityId : null);
    for (const f of files) {
      const { domain, entityId } = resolveByAliases(f.rel, fm.domain, defaultEnt);
      enqueueFile(ctx, {
        id: f.id,
        uri: f.uri,
        mountId: fm.id,
        domain,
        entityId,
        category: f.category,
        mtime: f.mtime,
        bytes: f.bytes,
        ext: f.ext,
      });
    }
  }
}
