# Installing & Running UnTread (`ut` CLI / MCP & Collectors)

> **Archive Notice:**
> - The legacy Node/TypeScript runtime was retired in Wave 2B (`archive/ts-final-20261221` / `docs/ts-freeze`).
> - The Rust execution-side daemon/desktop/mobile stack (`ut-hub` daemon, `ut-node`, `ut-relay`, `ut-client`, `ut-app`, `ut-deploy`) was archived in Wave 3C (`archive/rs-exec-final-20261221`).
> - `main` now ships the slim **local knowledge base (`ut-kb`) + multi-source collectors + `ut` CLI / read-only MCP stdio server**.

---

## 1. Prerequisites

- **Rust toolchain** (`edition = "2024"`, MSRV `1.97`; `rust-toolchain.toml` tracks `stable`).
- **Python 3** (standard library only) if using the read-only collector plugins in [`deploy/v030/plugins/`](deploy/v030/plugins/).
- Optional external CLIs for specific collectors:
  - `lark-cli` (for Feishu mail and `feishu-user-im.py` / `feishu-user-events.py`)
  - `gh` / `glab` / `git` (for GitHub / GitLab / local repo sync)

---

## 2. Build & Install `ut`

```sh
git clone https://github.com/SizeSStudio/UnTread.git
cd UnTread
cargo build --release --bin ut
```

Install the binary wherever your `PATH` points (for example `~/.local/bin/ut`):

```sh
install -m 0755 target/release/ut ~/.local/bin/ut
ut --version
```

Verify basic CLI help:

```sh
ut kb --help
ut sources --help
```

---

## 3. Configure `$UT_HOME`

Default `$UT_HOME` is `~/.config/ut` (override via `UT_HOME=/path/to/home` or `--home <dir>`).

Key files inside `$UT_HOME`:

| Path | Permission | Purpose |
|---|---|---|
| `ut-kb.sqlite` | `0600` | Native Rust `ut-kb` SQLite database (Schema v5, WAL + FTS5 + L2/L3 ontology). |
| `sources.yaml` | `0600` / `0644` (not group/other writable) | External collector configuration (`mail`, `git`, `plugins`, optional `event_sink`). See [`docs/tech/v030/sources.example.yaml`](docs/tech/v030/sources.example.yaml) and [`deploy/v030/plugins/README.md`](deploy/v030/plugins/README.md). |
| `secrets.env` | `0600` (regular file, no symlink) | Optional API credentials for standalone L3 extraction (`UT_KB_L3_API_BASE`, `UT_KB_L3_API_KEY`, `UT_KB_L3_MODEL`). Never printed or logged. |

---

## 4. Connect `ut kb mcp` (Read-Only Stdio MCP Server)

Configure any MCP-capable client (Antigravity, Claude Code, Codex, Orca) to launch `ut kb mcp` over stdio:

```json
{
  "mcpServers": {
    "untread-kb": {
      "command": "/path/to/ut",
      "args": ["kb", "mcp", "--home", "/path/to/ut-home", "--scope", "owner"]
    }
  }
}
```

Use `--scope work_only` (or `non_sensitive`) for shared or work-scoped agents so `private_self` records remain physically unreachable.

---

## 5. Run Collectors & Ontology Refresh

```sh
# Check configured sources and last run status
ut sources status --home "$UT_HOME"

# Run one full sync pass (mail + git + plugins + event_sink)
ut sources sync --home "$UT_HOME"

# Ingest a local directory into ut-kb
ut kb ingest --home "$UT_HOME" --dir /path/to/docs --domain work:docs

# Refresh L2 ontology skeleton
ut kb ontology --home "$UT_HOME" --build

# Preview L3 semantic extraction packs without modifying the DB
ut kb ontology --home "$UT_HOME" --l3 --dry-run --json

# Run L3 semantic extraction via OpenAI-compatible HTTP endpoint or external command
ut kb ontology --home "$UT_HOME" --l3 --max-packs 2
```

For `feishu-user-im.py`, `feishu-user-events.py`, and `local-sessions.py` setup details, see [`deploy/v030/plugins/README.md`](deploy/v030/plugins/README.md).

---

## 6. Local Verification

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 -m unittest discover -s deploy/v030/plugins/tests -v
bash scripts/leak-guard.sh
```
