# `@ut/kb` — UnTread Local-First 5-Primitive Knowledge Base

Zero-dependency TypeScript workspace (Node ≥ 24 type stripping + `node:sqlite`) providing a local-first federated knowledge base for UnTread and local MCP clients (Antigravity, Claude Code, Codex).

## Architecture

- **5 Core Primitives**: `entities` (repos, projects, orgs, topics, people), `artifacts` (federated pointers + contentless FTS5 chunks), `events` (append-only timeline), `claims` (temporal `active` / `superseded` / `disputed` / `rejected` / `hypothesis`), and `views` (quarantined reference/review perspectives).
- **Privacy Boundaries (`DESIGN §读5.1`)**:
  - `owner` — full local access (console & owner DM).
  - `non_sensitive` — excludes `private_self` rows (including all `feishu_dm` and `study:personal`).
  - `work_only` — restricts strictly to `work:*` domains and excludes `private_self`.
  - `dispatchKbTool()` enforces the caller's scope as a hard ceiling; tool arguments may only narrow, never widen.
- **Anti-Memory-Laundering**: `feishu_chat`, `feishu_dm`, `feishu_mail`, `session_digest`, `ref:external`, and `archive:legacy` never auto-mint primary claims.
- **Readable Git Wiki View**: Compiles non-private ontology pages (`domains/`, `entities/`, `people/`, `claims/`, `views/`) into `wikiViewDir` outside this repository; `private_self` details are never written to plain Git Markdown.

## Configuration

Instance configuration lives **outside** the public repository. Resolution order:

1. `--config <path>` (CLI) or explicit argument to `openKb(path)` / `loadKbConfig(path)`
2. `process.env.UNTREAD_KB_CONFIG`
3. `$SBOT_HOME/kb.json`
4. `~/.config/sbot/kb.json`
5. CLI only: falls back to `kb/config.example.json`

Copy `kb/config.example.json` to `~/.config/sbot/kb.json` and point `dbPath`, `wikiViewDir`, `snapshotHtmlPath`, `mcpLogPath`, and your mount directories at local paths.

### Entity routing knobs (all optional)

- `repoRoots[].maxDepth` (default `1`): folders that are neither git repos nor have docs (`README.md`/`AGENTS.md`/`CLAUDE.md`/`docs/`) are treated as grouping folders and searched for repos, down to this depth. A nested repo keeps its bare-name id (`ent:repo:<name>`) unless the name clashes with another repo, then it becomes `ent:repo:<group>-<name>`. `repoOverrides` can be keyed by `<group>/<name>`. Repo entities carry `meta.canonicalRemote` (`host/owner/repo`, no credentials).
- `projectHubMounts[].dirBindings`: `{ "<folder>": "<entity id>" }` puts that folder's files on an existing entity (created if missing).
- Unbound folders drop a leading `YYYY-MM-DD-`, then fold into an entity whose id suffix, name or alias equals the rest. Only seeds, human-edited entities and entities registered in the current run are candidates; repos and people never are. Otherwise a new entity is created without the date (`meta.workPackages` lists the folders, `meta.legacyIds` the old dated ids so leftovers can be merged).
- `projectHubMounts[].entityKind` (default `project`): the kind for entities that mount creates, e.g. `topic` for capability or method folders (`ent:topic:<slug>`). `owns_project` edges only go to projects.
- `routingRules.sessionRules[].priority`: `"high"` (default) runs before matching discovered repos, and `"fallback"` runs after it. Mark broad parent-folder rules `"fallback"` so they don't capture every repo beneath them.
- Online items that arrive on `routingRules.defaultWorkEntityId` (or with no entity) in a `work:*` domain are re-routed: first by a `PRJ…`/`BO…` code that some entity carries as an alias, then by entity aliases in the title and summary. Only `work:*` entities are accepted. `parse_note` records `routed=strong_key|alias`.

## Usage

```bash
# Ingest configured mounts & online plugins
node kb/src/cli.ts ingest --export-ui

# Run benchmark & 6-point data hygiene gate
node kb/src/cli.ts bench

# Start local inspector console + FSEvents watcher
node kb/src/cli.ts serve 7842

# Start stdio MCP server (10 read-only tools)
node kb/src/cli.ts mcp

# Run unit tests
node --test kb/test/*.test.ts
```

## Programmatic Entrypoint

`kb/src/index.ts` exports `resolveKbConfigPath`, `loadKbConfig`, `openKb`, `dispatchKbTool`, `getKbStatus`, `startLocalWatchers`, `KB_TOOLS`, and `KB_VERSION` for direct in-process integration by `node/`.
