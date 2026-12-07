// Dependency direction (docs/tech/01): relay, clients, kb import only protocol/ (never each other);
// executors imports only protocol/ (shared server-side wire/env helpers for hub/ and node/);
// hub imports protocol/, executors/, and read-only kb/ modules (config, dispatch, query, tokenize, types, vault/read, vault/types);
// node imports protocol/, executors/, and kb/; relay imports only protocol/envelope.ts; protocol/ imports nothing of ours;
// core/ and the new dirs never import each other;
// inside clients/: shared is zero-framework, web/app/desktop may import shared, web/desktop/scripts must not import app.
// Server-side relative imports end in .ts (type stripping). Usage: node scripts/import-check.ts [root]
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve, dirname, sep } from "node:path";

const UNITS = ["protocol", "executors", "hub", "node", "relay", "clients", "core", "kb", "scripts"] as const;
type Unit = (typeof UNITS)[number];
const CLIENT_SUBS = ["shared", "app", "web", "desktop", "scripts", "e2e"] as const;
type ClientSub = (typeof CLIENT_SUBS)[number];
const SKIP = new Set(["node_modules", ".expo", "dist", "build", "out", ".git", "android", "ios", "stage", "release"]);
const EXT = /\.(m?[jt]sx?)$/;

export type Problem = { file: string; spec: string; why: string };

const toPosix = (p: string): string => p.split(sep).join("/");

const unitOf = (rel: string): Unit | null => {
  const top = toPosix(rel).split("/")[0];
  return (UNITS as readonly string[]).includes(top!) ? (top as Unit) : null;
};

const clientSubOf = (rel: string): ClientSub | null => {
  const parts = toPosix(rel).split("/");
  if (parts[0] !== "clients") return null;
  const sub = parts[1];
  return sub && (CLIENT_SUBS as readonly string[]).includes(sub) ? (sub as ClientSub) : null;
};

// which units a unit may reach with a relative path or our own package name
const ALLOWED: Record<Unit, readonly Unit[]> = {
  protocol: ["protocol"],
  executors: ["executors", "protocol"],
  hub: ["hub", "protocol", "executors", "kb"],  // narrowed to read-only kb modules below
  node: ["node", "protocol", "executors", "kb"],
  relay: ["relay", "protocol"],  // narrowed to envelope.ts below
  clients: ["clients", "protocol"],
  core: ["core"],
  kb: ["kb", "protocol"],
  scripts: ["scripts", "protocol", "executors", "hub", "node", "relay", "kb"],  // tooling may look at everything server-side
};
const CLIENT_ALLOWED: Record<ClientSub, readonly ClientSub[]> = {
  shared: ["shared"],
  app: ["app", "shared"],
  web: ["web", "shared"],
  desktop: ["desktop", "shared"],  // clients/desktop/test/** may also import scripts (packaging tests)
  scripts: ["scripts", "shared", "desktop"],
  e2e: ["e2e", "shared", "desktop"],  // e2e harness drives desktop/shared helpers and spawns hub/web as processes
};
const HUB_KB_READONLY = new Set([
  "kb/src/config.ts",
  "kb/src/dispatch.ts",
  "kb/src/query.ts",
  "kb/src/tokenize.ts",
  "kb/src/types.ts",
  "kb/src/vault/read.ts",
  "kb/src/vault/types.ts",
]);
const PKG: Record<string, Unit> = {
  "@ut/protocol": "protocol",
  "@ut/executors": "executors",
  "@ut/hub": "hub",
  "@ut/node": "node",
  "@ut/relay": "relay",
  "@ut/kb": "kb",
  "@sbot/protocol": "protocol",
  "@sbot/hub": "hub",
  "@sbot/node": "node",
  "@sbot/relay": "relay",
  "@sbot/kb": "kb",
  "@ut-clients/shared": "clients",
  "@ut-clients/app": "clients",
  "@ut-clients/web": "clients",
  "@ut-clients/desktop": "clients",
};
const CLIENT_PKG: Record<string, ClientSub> = {
  "@ut-clients/shared": "shared",
  "@ut-clients/app": "app",
  "@ut-clients/web": "web",
  "@ut-clients/desktop": "desktop",
};
const SHARED_FORBIDDEN_PKG = /^(?:react(?:-dom|-native(?:-[^/]+)?)?|expo(?:-[^/]+)?|@expo\/[^/]+|electron|@electron\/[^/]+|uniwind)(?:\/|$)/;

export function specifiers(src: string): string[] {
  const out: string[] = [];
  // strip template literals and comments: imports never live there (test fixtures and commented-out code do)
  const code = src.replace(/`(?:\\[\s\S]|[^`\\])*`/g, "``").replace(/\/\*[\s\S]*?\*\//g, "").replace(/(^|[^:"'`\\])\/\/.*$/gm, "$1");
  const re = /\b(?:import|export)\s+(?:type\s+)?(?:[\w*{}\s,$]+\s+from\s+)?["']([^"']+)["']|\bimport\s*\(\s*["']([^"']+)["']\s*\)|\brequire\s*\(\s*["']([^"']+)["']\s*\)/g;
  for (let m; (m = re.exec(code)); ) out.push((m[1] ?? m[2] ?? m[3])!);
  return out;
}

export function checkFile(root: string, file: string, src: string): Problem[] {
  const rel = relative(root, file);
  const normRel = toPosix(rel);
  const from = unitOf(rel);
  if (!from) return [];
  const fromSub = from === "clients" ? clientSubOf(rel) : null;
  const probs: Problem[] = [];
  for (const spec of specifiers(src)) {
    let target: Unit | null = null, targetRel = "", targetSub: ClientSub | null = null;
    if (spec.startsWith(".")) {
      targetRel = relative(root, resolve(dirname(file), spec));
      if (targetRel.startsWith("..")) { probs.push({ file: rel, spec, why: "leaves the repo" }); continue; }
      target = unitOf(targetRel);
      if (target === "clients") targetSub = clientSubOf(targetRel);
      if (from !== "clients" && from !== "core" && !/\.ts$/.test(spec) && !/\.json$/.test(spec))
        probs.push({ file: rel, spec, why: "relative import must end in .ts" });
      if (fromSub === "shared" && !/\.(?:ts|js|json)$/.test(spec))
        probs.push({ file: rel, spec, why: "clients/shared/ relative import must end in .ts, .js, or .json" });
    } else {
      if (fromSub === "shared" && SHARED_FORBIDDEN_PKG.test(spec)) {
        probs.push({ file: rel, spec, why: `clients/shared/ must remain zero-framework (must not import ${spec})` });
        continue;
      }
      const pkg = Object.keys(PKG).find((p) => spec === p || spec.startsWith(p + "/"));
      if (!pkg) continue;  // node:, npm packages
      target = PKG[pkg]!;
      const rest = spec.slice(pkg.length + 1);
      if (pkg in CLIENT_PKG) {
        targetSub = CLIENT_PKG[pkg]!;
        targetRel = join("clients", targetSub, rest);
      } else {
        targetRel = join(target, rest);
      }
    }
    if (!target) continue;
    if (!ALLOWED[from].includes(target)) { probs.push({ file: rel, spec, why: `${from}/ must not import ${target}/` }); continue; }
    if (from === "clients" && target === "clients" && fromSub && targetSub) {
      const allowed = CLIENT_ALLOWED[fromSub].includes(targetSub)
        || (fromSub === "desktop" && targetSub === "scripts" && normRel.startsWith("clients/desktop/test/"));
      if (!allowed) {
        probs.push({ file: rel, spec, why: `clients/${fromSub}/ must not import clients/${targetSub}/` });
        continue;
      }
    }
    if (from === "relay" && target === "protocol" && toPosix(targetRel) !== "protocol/envelope.ts")
      probs.push({ file: rel, spec, why: "relay/ may only import protocol/envelope.ts" });
    if (from === "hub" && target === "kb") {
      const norm = toPosix(targetRel);
      if (!HUB_KB_READONLY.has(norm))
        probs.push({ file: rel, spec, why: "hub/ may only import read-only kb modules (config, dispatch, query, tokenize, types, vault/read, vault/types)" });
    }
  }
  return probs;
}

function* walk(dir: string, root: string, optionalTop = false): Generator<string> {
  let names: string[];
  try {
    names = readdirSync(dir);
  } catch (e) {
    if (optionalTop && (e as NodeJS.ErrnoException)?.code === "ENOENT") return;
    throw new Error(`import-check: cannot read directory ${dir}: ${(e as Error).message}`);
  }
  for (const n of names) {
    if (SKIP.has(n)) continue;
    const p = join(dir, n);
    if (toPosix(relative(root, p)) === "clients/desktop/web") continue;
    const st = statSync(p);
    if (st.isDirectory()) yield* walk(p, root, false);
    else if (EXT.test(n)) yield p;
  }
}

export function checkTree(root: string): Problem[] {
  try {
    readdirSync(root);
  } catch (e) {
    throw new Error(`import-check: cannot read root ${root}: ${(e as Error).message}`);
  }
  const probs: Problem[] = [];
  let scanned = 0;
  for (const u of UNITS) {
    for (const f of walk(join(root, u), root, true)) {
      scanned++;
      probs.push(...checkFile(root, f, readFileSync(f, "utf8")));
    }
  }
  if (scanned === 0) {
    throw new Error(`import-check: 0 source files scanned under ${root}`);
  }
  return probs;
}

if (import.meta.main) {
  const root = resolve(process.argv[2] ?? ".");
  try {
    const probs = checkTree(root);
    for (const p of probs) console.log(`::error file=${p.file}::${p.spec}: ${p.why}`);
    console.log(probs.length ? `import-check: ${probs.length} problem(s)` : "import-check: clean");
    process.exit(probs.length ? 1 : 0);
  } catch (e) {
    console.log(`::error::${(e as Error).message}`);
    process.exit(1);
  }
}
