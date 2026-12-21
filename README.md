# UnTread

UnTread is a local-first personal knowledge base (`ut-kb`), multi-source read-only collector suite, and standalone CLI / read-only MCP stdio server (`ut`).

UnTread 是一个本地优先的个人知识库底座（`ut-kb`）、多源只读采集器与 `ut` CLI / 只读 MCP 服务（原开发代号 `SStudioBot` 已统一更名为 `UnTread`）。

> **Archive Notice:**
> - **Wave 3C (Rust execution-side archive):** Execution-side crates (`ut-protocol`, `ut-relay`, `ut-node`, `ut-client`, `ut-app`, `ut-hub` daemon, `ut-deploy`) and server/desktop deployment templates were archived at tag `archive/rs-exec-final-20261221` (`git checkout archive/rs-exec-final-20261221` to restore).
> - **Wave 2B (Legacy TypeScript archive):** Legacy TypeScript directories and CI jobs were archived at tag `archive/ts-final-20261221` and branch `docs/ts-freeze`.

## Current Architecture

The repository is a slim Rust workspace (`Cargo.toml`, `edition = "2024"`, MSRV `1.97`) with two crates plus zero-dependency Python 3 collector plugins:

| Area | Role |
|---|---|
| [`crates/ut-kb/`](crates/ut-kb/) | Local-first knowledge base engine: Schema v5, SQLite WAL + OS read-only `ReadPool`, FTS5 search, Vault, Importer, Ingest, Curation, L2/L3 semantic ontology graph, and strict scope isolation (`Owner` / `NonSensitive` / `WorkOnly`). |
| [`crates/ut-hub/`](crates/ut-hub/) | Library and single `ut` CLI/MCP binary: `ut kb status\|import\|ingest\|parity\|ontology [--build\|--l3]\|mcp`, `ut sources status\|sync` (Feishu mail, Git/GitHub/GitLab, NDJSON plugins, `event_sink`), standalone lock-free `L3Runner` (OpenAI-compatible HTTP or external command), and `secrets.env` / project config helpers. |
| [`deploy/v030/plugins/`](deploy/v030/plugins/) | Zero-dependency Python 3 read-only collector plugins (`feishu-user-im.py`, `feishu-user-events.py`, `local-sessions.py`) with unit tests and setup guide. |

## CLI & MCP Capabilities

```sh
# Knowledge base status, ingest, parity, L2/L3 ontology, and read-only MCP stdio server
ut kb status [--home DIR] [--json]
ut kb import --legacy-db <path> [--out <path>] [--capture-db <path>] [--vault-dir <path>]
ut kb ingest [--home DIR] [--kb-db <path>] [--dir <path> [--domain <domain>]] [--projects] [--drain-capture] [--sync-events] [--json]
ut kb parity --legacy-db <path> [--kb-db <path>] [--vault-dir <path>] [--json]
ut kb ontology [--home DIR | --kb-db <path>] [--build] [--l3 [--dry-run] [--max-packs N] ...] [--stats] [--entity <name>] [--people] [--json]
ut kb mcp [--home DIR | --kb-db <path>] [--vault-dir <path>] [--scope owner|non_sensitive|work_only]

# Multi-source collectors (mail, git, plugins) + optional event_sink
ut sources status [--home DIR]
ut sources sync [--only mail|git|plugins] [--home DIR] [--json]

# Quick read-only overview of UT_HOME, ut-kb, and sources
ut status
```

`ut kb mcp` exposes 13 read-only MCP tools over stdio (`kb_overview`, `kb_recent`, `kb_timeline`, `kb_browse`, `kb_search`, `kb_outline`, `kb_read_chunk`, `kb_claims`, `kb_people`, `kb_views`, `kb_evidence_bundle`, `kb_entity`, `kb_graph`) with strict ceiling scope narrowing.

## Safety Defaults

- Secrets (`$UT_HOME/secrets.env`, `0600` regular file, symlinks refused) are write-only and redacted before reaching logs, errors, or event sinks.
- Private sources (1:1 Feishu DMs, `self/`, personal mail, local AI sessions by default) are tagged `private_self` and are physically hidden under `WorkOnly` scope.
- `ut kb mcp` and `ut kb ontology --l3 --dry-run` open SQLite strictly read-only.
- The public repository contains no live instance data, internal IDs, hostnames, keys, email addresses, or personal records (`bash scripts/leak-guard.sh`).

## Development

Requirements:

- Rust toolchain (`rust-toolchain.toml`, `edition = "2024"`, MSRV `1.97`).
- Python 3 (standard library only) for `deploy/v030/plugins/` tests.

Build and verify locally:

```sh
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin ut
python3 -m unittest discover -s deploy/v030/plugins/tests -v
bash scripts/leak-guard.sh
```

All changes go through a branch and pull request against `main`. Use fictional data in tests and documentation; keep instance configuration and secrets outside the repository.

## License

[MIT](LICENSE)
