# UnTread

UnTread is a self-hosted personal agent for one user. It combines practical work, local-first federated knowledge, reflection, and optional lenses into a single-user system: it can help with work, learn from that work and daily life, cross-check different views, and support deliberate change. It supports both official Antigravity (`agy acp`) subscription harnesses and embedded Pi API-key models.

UnTread 是一个面向单个使用者的自托管个人 agent：把办事、联邦知识库、回看和可选的镜头放在一起，帮助整理信息、完成工作、互相参照不同视角，再由使用者决定是否行动。主 Agent 支持直接选择本机 Antigravity (`agy acp`) 订阅引擎或内置 Pi API 引擎（原开发代号 `SStudioBot` 已统一废弃并更名为 `UnTread`）。

> **Status — v0.30 Rust Mainline:** The full-stack pure-Rust workspace (`crates/ut-*` + `deploy/v030/`) is active on `main`. Legacy TypeScript directories and CI jobs were retired and removed in Wave 2B (archived at tag `archive/ts-final-20261221` and branch `docs/ts-freeze`).

## Current architecture

The repository is a Rust workspace (`Cargo.toml`, `edition = "2024"`) organized into seven product crates plus the server deployment package:

| Area | Role |
|---|---|
| [`crates/ut-protocol/`](crates/ut-protocol/) | Shared wire protocol: Noise NK framing, `/api/v1` and `/node/v1` types, and schema widening snapshots (`snapshot.json`). Zero workspace dependencies. |
| [`crates/ut-hub/`](crates/ut-hub/) | Single-user Hub control plane (`ut-hub` and `ut` CLI): SQLite (`ut.db`) storage, runs, triage, approvals, channels, outbox, MCP, and API over encrypted links. |
| [`crates/ut-kb/`](crates/ut-kb/) | Local-first federated knowledge base engine, SQLite FTS5 indexing/ingest, and standalone read-only `ut kb mcp` stdio server. |
| [`crates/ut-node/`](crates/ut-node/) | Execution node daemon (`ut-node`) that connects to the hub and runs official external agents (`agy acp`, Claude Code, Codex) with worktrees, permissions, and MCP bridge. |
| [`crates/ut-relay/`](crates/ut-relay/) | Optional ciphertext-only WebSocket relay (`ut-relay`). Forwards Noise-encrypted traffic and logs metadata only; it is not a trust boundary. |
| [`crates/ut-client/`](crates/ut-client/) | Shared client runtime: encrypted hub connection, state store, device keys, local updater, and terminal helpers. |
| [`crates/ut-app/`](crates/ut-app/) | Native pure-Rust desktop & Android client built on `longbridge/nsh`. |
| [`deploy/v030/`](deploy/v030/) | Signed release installer (`install.sh`), `ut-deploy` atomic binary updater with rollback, systemd units, nginx relay example, and macOS node LaunchAgent template. |

The hub is the single-user control plane. Nodes are execution endpoints, not additional users. The relay is optional, and clients connect through the paired, end-to-end Noise-encrypted protocol. For architectural details, see [`docs/tech/12-rust-migration.md`](docs/tech/12-rust-migration.md).

## Safety defaults

The initial configuration is intentionally conservative:

- Feishu starts in **shadow** mode; it does not send live messages.
- `relay.enabled`, `fcm.enabled`, and `mcp_open` are **off** by default.
- Secrets are write-only from configuration flows: their values are not returned, logged, committed, or put into event data.
- The public repository contains no live instance data, deployment identifiers, hostnames, keys, email addresses, or personal records.
- Every external outbound action, including actions on behalf of the user, requires approval before delivery.
- Client-rendered agent output, messages, mail, diffs, and tool results are treated as untrusted content: raw HTML is not rendered and remote resources are not loaded.

### Model tiers

The optional `bulk` tier is intended for import and other cost-sensitive batch work. W6 measured a low-cost route using **Qwen 3.8 Flash Next** and `thinking_budget`; gateway Qwen pricing remains uncertain (※). This is a measured design option, not a claim about a live setup: the cleared instance has not been initialized with it.

## Planned setup flow

The Mac SSH bootstrap is **planned/in progress**, not a shipped one-command installer. The intended flow starts from the Mac client:

1. The client uses the Mac user's existing SSH agent/key through the system SSH client to reach the VPS. It does not collect passwords or private keys, and it does not enable insecure SSH options.
2. It performs a read-only preflight: connectivity, platform and Node requirements, expected directories, service prerequisites, and whether the target instance is empty.
3. Only after an explicit confirmation does it initialize an empty instance and install the selected hub/node/relay pieces.
4. The Mac client is paired using the normal one-time pairing flow; the device private key stays in the device's system storage.
5. Configuration is then completed through the existing client UI. Optional Feishu, relay, FCM, and MCP capabilities remain disabled until explicitly enabled.

This flow is preparation for W7, not a description of a completed deployment. Deployment scripts in [`deploy/`](deploy/) are implementation pieces and are not a substitute for the planned preflight-and-confirmation flow.

## Development

Requirements:

- Rust toolchain (`rust-toolchain.toml`, `edition = "2024"`, MSRV `1.97`).
- On Linux desktop builds: `libgtk-4-dev`, `libdbus-1-dev`, `pkg-config`.

Check and test the full workspace from the repository root:

```sh
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash scripts/leak-guard.sh
```

Local macOS development and installation scripts live under `scripts/`:

- `scripts/run-ut-app-local.sh` — build and launch the native Rust desktop client with a stable signing identity.
- `scripts/install-local-v030.sh` — install locally built v0.30 binaries with per-binary hash skip-restart and rollback.
- `scripts/local-main-updater.sh` — incremental `main` tracker and background updater.
- `scripts/build-android-v030.sh` — build the v0.30 Android APK via `longbridge/nsh`.

### Releases & Deployment

Server release binaries (`ut`, `ut-hub`, `ut-relay`, `ut-node`, `ut-deploy`) for Linux `x86_64` and `aarch64` are built and Ed25519-signed via [`.github/workflows/release-v030.yml`](.github/workflows/release-v030.yml) on `ut-v*` tags. See [`deploy/v030/README.md`](deploy/v030/README.md) and [`deploy/v030/RELEASE.md`](deploy/v030/RELEASE.md) for installation, verification, and rollback procedures.

All changes go through a branch and pull request. Use fictional data in tests and documentation; keep instance configuration and secrets outside the repository.

## Status and roadmap

| Wave | Status | Scope |
|---|---|---|
| W0 | Done | Foundations, probes, protocol and deployment checks. |
| W1 | Done | Hub foundation, storage, runs, tools, approvals, channels, and Feishu shadow mode. |
| W2 | Done | Relay, pairing and devices, encrypted connections, read API, and the first client. |
| W3 | Done | Writes, approvals and questions, threads, push/read state, FCM integration, and client writes. |
| W4 | Done | Nodes, agent adapters, task dispatch, permissions, worktrees, CI, upgrades, and task UI. |
| W5 | Done | Reading, cross-checking, reflection/change surfaces, and the self-improvement path. |
| W6 | Done | Import and rebuild rehearsal, including cost measurement and verification. |
| W7 | Preparation | Explicitly confirmed cutover of the intentionally empty VPS instance, Mac SSH bootstrap, pairing, configuration, and post-cutover stability period. No cutover has occurred. |

The wave plan, migration rules, and cutover procedure are in [`docs/tech/09-waves.md`](docs/tech/09-waves.md). For the rationale, terminology, and product design, start with [`docs/DESIGN.md`](docs/DESIGN.md); for implementation contracts and package boundaries, use [`docs/tech/README.md`](docs/tech/README.md).

## License

[MIT](LICENSE)
