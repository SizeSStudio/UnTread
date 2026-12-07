// Config-driven routing: owner identity, personal/tradition/session/wiki rules, and alias + session resolvers.
import type { DatabaseSync } from "node:sqlite";
import { safeJsonStringArray } from "../query.ts";
import type { KbConfig } from "../types.ts";
import type { Route } from "./types.ts";
import {
  ASCII_ALIAS_RE,
  compileOptionalRegex,
  DEFAULT_PERSONAL_TOOLING_RE,
  escapeRegExp,
  GENERIC_ALIAS_STOP,
  matchesAlias,
} from "./util.ts";

export type Routing = ReturnType<typeof compileRouting>;

export function compileRouting(cfg: KbConfig) {
  const excludeRes = cfg.excludePatterns.map((p) => new RegExp(p, "i"));
  const isExcluded = (s: string) => excludeRes.some((re) => re.test(s.replace(/\\/g, "/")));

  const defaultWorkDomain = cfg.routingRules?.defaultWorkDomain || cfg.owner?.defaultWorkDomain || "work:main";
  const defaultWorkEntityId = cfg.routingRules?.defaultWorkEntityId || null;

  // Owner identity configuration (100% config-driven)
  const ownerEntityId = cfg.owner?.entityId || "ent:person:owner";
  const ownerDisplayName = cfg.owner?.name?.trim() || "";
  const ownerAliases = [...new Set([ownerDisplayName, ...(cfg.owner?.aliases ?? [])].filter(Boolean))];
  const ownerAliasesLower = new Set(ownerAliases.map((a) => a.toLowerCase()));
  const ownerEmails = (cfg.owner?.emails ?? []).map((e) => e.toLowerCase()).filter(Boolean);
  const workEmailDomains = (cfg.owner?.workEmailDomains ?? []).map((d) => d.toLowerCase()).filter(Boolean);
  const ownerDomain = cfg.owner?.defaultWorkDomain || defaultWorkDomain;
  const ownerLegacyIds = new Set<string>(cfg.owner?.legacyIds ?? []);
  for (const al of ownerAliases) {
    const slug = al.toLowerCase().replace(/[^a-z0-9\u4e00-\u9fff]+/g, "-").replace(/^-|-$/g, "");
    if (slug && `ent:person:${slug}` !== ownerEntityId) ownerLegacyIds.add(`ent:person:${slug}`);
  }
  const isOwnerIdentity = (cleanName: string, rawEmail = ""): boolean => {
    if (!ownerDisplayName) return false;
    const nl = cleanName.trim().toLowerCase();
    if (ownerAliasesLower.has(nl)) return true;
    const el = rawEmail.trim().toLowerCase();
    if (el && ownerEmails.some((p) => el.includes(p))) return true;
    return false;
  };
  const isWorkColleagueEmail = (rawEmail: string): boolean => {
    if (!rawEmail || !workEmailDomains.length) return false;
    const el = rawEmail.toLowerCase();
    return workEmailDomains.some((d) => el.includes(`@${d}`) || el.includes(`.${d}`));
  };

  // Config-driven remote ownership & routing patterns
  const ownedRemoteRes = (cfg.ownedRemotePatterns ?? []).map((p) => compileOptionalRegex(p)).filter((r): r is RegExp => r !== null);
  const nonWorkBrandGuardRe = compileOptionalRegex(cfg.routingRules?.nonWorkBrandGuardPattern);
  const extraPersonalToolingRe = compileOptionalRegex(cfg.routingRules?.personalToolingPattern);
  const isPersonalTooling = (text: string): boolean => {
    if (nonWorkBrandGuardRe?.test(text)) return false;
    return DEFAULT_PERSONAL_TOOLING_RE.test(text) || Boolean(extraPersonalToolingRe?.test(text));
  };
  const traditionHintRe = compileOptionalRegex(cfg.routingRules?.traditionHintPattern);
  const traditionRules = (cfg.routingRules?.traditionRules ?? [])
    .map((r) => ({ re: compileOptionalRegex(r.pattern), domain: r.domain, entityId: r.entityId ?? null }))
    .filter((r): r is { re: RegExp; domain: string; entityId: string | null } => r.re !== null);
  const sessionRules = (cfg.routingRules?.sessionRules ?? [])
    .map((r) => ({
      re: compileOptionalRegex(r.pattern),
      domain: r.domain,
      entityId: r.entityId ?? null,
      matchWorkspace: Boolean(r.matchWorkspace),
      resolveByAlias: Boolean(r.resolveByAlias),
      fallback: r.priority === "fallback",
    }))
    .filter(
      (
        r,
      ): r is {
        re: RegExp;
        domain: string;
        entityId: string | null;
        matchWorkspace: boolean;
        resolveByAlias: boolean;
        fallback: boolean;
      } => r.re !== null,
    );
  const wikiSubdirRules = (cfg.routingRules?.wikiSubdirRules ?? [])
    .map((r) => ({
      re: compileOptionalRegex(r.pattern),
      domain: r.domain,
      entityId: r.entityId ?? null,
      mountIds: r.mountIds ? new Set(r.mountIds) : null,
    }))
    .filter(
      (r): r is { re: RegExp; domain: string; entityId: string | null; mountIds: Set<string> | null } => r.re !== null,
    );

  return {
    excludeRes,
    isExcluded,
    defaultWorkDomain,
    defaultWorkEntityId,
    ownerEntityId,
    ownerDisplayName,
    ownerAliases,
    ownerDomain,
    ownerLegacyIds,
    isOwnerIdentity,
    isWorkColleagueEmail,
    ownedRemoteRes,
    isPersonalTooling,
    traditionHintRe,
    traditionRules,
    sessionRules,
    wikiSubdirRules,
  };
}

export interface AliasMatcher {
  id: string;
  domain: string;
  alias: string;
  asciiRe: RegExp | null;
}

export function loadAliasMatchers(
  db: DatabaseSync,
  currentRunIso?: string,
  canonicalEntity?: (id: string) => string,
): AliasMatcher[] {
  const out: { id: string; domain: string; alias: string; asciiRe: RegExp | null }[] = [];
  const rows = (
    currentRunIso
      ? db
          .prepare(
            `SELECT id, domain, name, aliases_json FROM entities
             WHERE kind != 'person' AND domain NOT IN ('archive:legacy', 'ref:external')
               AND (source = 'human' OR updated_at = ?)`,
          )
          .all(currentRunIso)
      : db
          .prepare(
            "SELECT id, domain, name, aliases_json FROM entities WHERE kind != 'person' AND domain NOT IN ('archive:legacy', 'ref:external')",
          )
          .all()
  ) as unknown as { id: string; domain: string; name: string; aliases_json: string }[];
  for (const r of rows) {
    // Skip merged/redirected entity rows so superseded aliases never hijack routing.
    if (canonicalEntity && canonicalEntity(r.id) !== r.id) continue;
    const aliases = safeJsonStringArray(r.aliases_json);
    const seen = new Set<string>();
    for (const al of [r.name, ...aliases]) {
      const clean = String(al || "").trim().toLowerCase();
      if (clean.length < 2 || GENERIC_ALIAS_STOP.has(clean) || seen.has(clean)) continue;
      seen.add(clean);
      const asciiRe = ASCII_ALIAS_RE.test(clean)
        ? new RegExp(`(?:^|[^a-z0-9])${escapeRegExp(clean)}(?:$|[^a-z0-9])`, "i")
        : null;
      out.push({ id: r.id, domain: r.domain, alias: clean, asciiRe });
    }
  }
  return out.sort((a, b) => b.alias.length - a.alias.length);
}

export interface AliasResolver {
  matchTraditionRule: (text: string) => Route | null;
  resolveByAliases: (hintText: string, defaultDomain: string, defaultEnt: string | null) => Route;
  /** First project/opportunity code (PRJ…/BO…) in the text that some entity carries as an alias; else null. */
  resolveByStrongKey: (text: string) => Route | null;
}

const STRONG_KEY_ALIAS_RE = /^(?:prj|bo)\d{3,}$/i;
const STRONG_KEY_IN_TEXT_RE = /(?:^|[^a-z0-9])((?:prj|bo)\d{3,})(?=$|[^a-z0-9])/gi;

export function makeAliasResolver(r: Routing, aliasMatchers: AliasMatcher[]): AliasResolver {
  const { traditionRules, traditionHintRe, isPersonalTooling } = r;
  // Codes are unambiguous ids, so they win over name aliases (first entity to claim a code keeps it).
  const strongKeys = new Map<string, Route>();
  for (const m of aliasMatchers) {
    if (STRONG_KEY_ALIAS_RE.test(m.alias) && !strongKeys.has(m.alias)) {
      strongKeys.set(m.alias, { domain: m.domain, entityId: m.id });
    }
  }
  const resolveByStrongKey = (text: string): Route | null => {
    if (!strongKeys.size) return null;
    for (const hit of text.matchAll(STRONG_KEY_IN_TEXT_RE)) {
      const route = strongKeys.get(String(hit[1]).toLowerCase());
      if (route) return route;
    }
    return null;
  };
  const matchTraditionRule = (text: string): { domain: string; entityId: string | null } | null => {
    for (const tr of traditionRules) {
      if (tr.re.test(text)) return { domain: tr.domain, entityId: tr.entityId };
    }
    if (traditionHintRe?.test(text)) return { domain: "study:tradition", entityId: null };
    return null;
  };

  const resolveByAliases = (
    hintText: string,
    defaultDomain: string,
    defaultEnt: string | null,
  ): { domain: string; entityId: string | null } => {
    if (defaultDomain === "archive:legacy") return { domain: "archive:legacy", entityId: defaultEnt };
    const isLockedNonWork = defaultDomain === "study:tradition" || defaultDomain === "study:personal";
    const low = hintText.toLowerCase();
    for (const m of aliasMatchers) {
      if (isLockedNonWork && m.domain.startsWith("work:")) continue;
      if (matchesAlias(hintText, low, m.alias, m.asciiRe)) return { domain: m.domain, entityId: m.id };
    }
    if (!isLockedNonWork && isPersonalTooling(hintText)) return { domain: "study:personal", entityId: null };
    const trad = matchTraditionRule(hintText);
    if (trad) return trad;
    return { domain: defaultDomain, entityId: defaultEnt };
  };
  return { matchTraditionRule, resolveByAliases, resolveByStrongKey };
}

export type SessionRouter = (wsOrCwd: string, titleOrIntent: string) => Route & { isWorktree: boolean };

export function makeSessionRouter(
  r: Routing,
  repoCanonicalByName: Map<string, { entityId: string; domain: string }>,
  { matchTraditionRule, resolveByAliases }: AliasResolver,
): SessionRouter {
  const { sessionRules, isPersonalTooling } = r;
  const wsHigh = sessionRules.filter((rule) => rule.matchWorkspace && !rule.fallback);
  const wsFallback = sessionRules.filter((rule) => rule.matchWorkspace && rule.fallback);
  const titleHigh = sessionRules.filter((rule) => !rule.matchWorkspace && !rule.fallback);
  const titleFallback = sessionRules.filter((rule) => !rule.matchWorkspace && rule.fallback);
  const repoMatchersSorted = [...repoCanonicalByName.entries()]
    .sort((a, b) => b[0].length - a[0].length)
    .map(([name, info]) => ({
      name,
      info,
      pathRe: new RegExp(`(?:^|[^a-z0-9])${escapeRegExp(name)}(?:$|[^a-z0-9])`, "i"),
      strictPathSegRe: new RegExp(`(?:^|[/\\\\])${escapeRegExp(name)}(?:$|[/\\\\"'\\]])`, "i"),
    }));

  const matchSessionRoute = (
    wsOrCwd: string,
    titleOrIntent: string,
  ): { domain: string; entityId: string | null; isWorktree: boolean } => {
    const wsLow = wsOrCwd.toLowerCase();
    const isWorktree = wsLow.includes("worktree");

    // 1) Workspace: high-priority rules → discovered repos → fallback rules. A broad parent-dir rule
    //    (e.g. the company folder) must be "fallback", or it swallows every repo beneath it.
    for (const rule of wsHigh) {
      if (rule.re.test(wsOrCwd)) return { domain: rule.domain, entityId: rule.entityId, isWorktree };
    }
    for (const m of repoMatchersSorted) {
      const isShortOrExternal =
        m.name.length <= 5 || m.info.domain === "ref:external" || m.info.domain === "archive:legacy";
      const matched = isShortOrExternal ? m.strictPathSegRe.test(wsOrCwd) : m.pathRe.test(wsOrCwd);
      if (matched) return { domain: m.info.domain, entityId: m.info.entityId, isWorktree };
    }
    for (const rule of wsFallback) {
      if (rule.re.test(wsOrCwd)) return { domain: rule.domain, entityId: rule.entityId, isWorktree };
    }

    // 2) Inspect title / intent when workspace is unattached or generic
    const combined = `${wsOrCwd} ${titleOrIntent}`;
    if (isPersonalTooling(titleOrIntent)) {
      for (const rule of sessionRules) {
        if (!rule.matchWorkspace && rule.domain === "study:personal" && rule.re.test(titleOrIntent)) {
          return { domain: rule.domain, entityId: rule.entityId, isWorktree };
        }
      }
      return { domain: "study:personal", entityId: null, isWorktree };
    }
    const trad = matchTraditionRule(titleOrIntent);
    if (trad) return { ...trad, isWorktree };

    const matchTitleRules = (rules: typeof sessionRules) => {
      for (const rule of rules) {
        const target = rule.resolveByAlias ? combined : titleOrIntent;
        if (!rule.re.test(target)) continue;
        if (rule.resolveByAlias) {
          const byAlias = resolveByAliases(titleOrIntent, rule.domain, rule.entityId);
          return {
            domain: byAlias.domain.startsWith("work:") ? byAlias.domain : rule.domain,
            entityId: byAlias.entityId ?? rule.entityId,
            isWorktree,
          };
        }
        return { domain: rule.domain, entityId: rule.entityId, isWorktree };
      }
      return null;
    };
    const byHighTitle = matchTitleRules(titleHigh);
    if (byHighTitle) return byHighTitle;
    for (const m of repoMatchersSorted) {
      if (m.info.domain === "ref:external" || m.info.domain === "archive:legacy" || m.name.length <= 5) continue;
      if (m.pathRe.test(titleOrIntent)) return { domain: m.info.domain, entityId: m.info.entityId, isWorktree };
    }
    const byFallbackTitle = matchTitleRules(titleFallback);
    if (byFallbackTitle) return byFallbackTitle;
    // Default fallback for unattached general/personal/tooling sessions: NEVER public_work
    return { domain: "study:personal", entityId: null, isWorktree };
  };
  return matchSessionRoute;
}
