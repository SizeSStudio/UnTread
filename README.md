# UnTread

UnTread is a self-hosted personal agent for one user. It combines practical work, local-first federated knowledge, reflection, and optional lenses into a single-user system: it can help with work, learn from that work and daily life, cross-check different views, and support deliberate change. It supports both official Antigravity (`agy acp`) subscription harnesses and embedded Pi API-key models.

UnTread 是一个面向单个使用者的自托管个人 agent：把办事、联邦知识库、回看和可选的镜头放在一起，帮助整理信息、完成工作、互相参照不同视角，再由使用者决定是否行动。主 Agent 支持直接选择本机 Antigravity (`agy acp`) 订阅引擎或内置 Pi API 引擎（原开发代号 `SStudioBot` 已统一废弃并更名为 `UnTread`）。

> **Status — 2026-11-30:** W0–W6 are merged. W7 cutover has not happened. The previous live VPS instance was intentionally cleared and is awaiting a new setup; this repository makes no claim that an instance is running.

## Current architecture

The post-rebuild system is split into five new top-level areas:

| Area | Role |
|---|---|
| [`protocol/`](protocol/) | Shared erasable TypeScript: schemas, versions, frames, Noise-related protocol pieces, and envelopes. It has no runtime state. |
| [`hub/`](hub/) | The single hub process: storage, runs, model proxy, tools and gates, approvals, channels, outbox, tasks, configuration, and the API inside the encrypted connection. |
| [`node/`](node/) | A node daemon that connects to the hub and runs existing agents such as Claude Code, Codex, pi, or ACP through adapters. It also handles task sessions, permissions, worktrees, CI, and local execution where enabled. |
| [`relay/`](relay/) | An optional ciphertext-only WebSocket relay. It forwards encrypted traffic and records metadata only; it is not the trust boundary. |
| [`clients/`](clients/) | Two UIs over one shared layer: the Electron desktop client runs `clients/web` (React + Vite); the Android app in `clients/app` is a three-screen Expo companion (main chat, waiting for you, task progress). Both use `clients/shared` (connection, store, writes, rendering logic, device-key interface) and paired device keys. |

`core/` is frozen legacy code during migration. It is retained for the W7 transition and historical reference, is not the setup path, and is planned for removal only after the cutover and its stability period. The canonical dependency direction is that `hub/`, `node/`, `relay/`, and `clients/` depend on `protocol/`, not on one another; see [`docs/tech/README.md`](docs/tech/README.md).

The hub is the single-user control plane. Nodes are execution endpoints, not additional users. The relay is optional, and the client connects through the paired, end-to-end encrypted protocol rather than through the old console or a required Tailscale setup.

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

- Node.js **>= 24**; the clients CI uses Node 24 (the clients workspace currently declares `>=24 <25`).
- Node's type stripping: TypeScript is written in erasable syntax only; there is no server build step.
- SQLite through Node's built-in `node:sqlite`.

Install and check the server-side workspaces from the repository root:

```sh
npm ci --ignore-scripts
npm run typecheck
npm test
npm run import-check
npm run protocol-check
bash scripts/leak-guard.sh
```

The CI syntax check also runs `node --check` over tracked TypeScript and JavaScript files, and `bash -n` over shell scripts. For client changes, run the commands defined by [`clients/package.json`](clients/package.json):

```sh
cd clients
npm ci --ignore-scripts
npm run lock-check
npm run typecheck
npm test
npm run web
npm run bundle-report app/dist
bash ../scripts/leak-guard.sh --dir app/dist
npm run desktop:web
npm run selftest
```

The desktop self-test needs a graphical test environment; CI runs it under `xvfb-run`. Build client artifacts only on a development machine or in CI, not on the server.

### 下载客户端 / Releases

Test-client builds are published on the repository's [GitHub Releases](https://github.com/SizeSStudio/UnTread/releases) page when the `release clients` workflow runs. A release can be made from a `client-v<version>` tag, or manually with a version such as `0.1.0`; the workflow uses that same convention for the release tag and filenames.

- **macOS:** download the `unsigned.dmg` file. It is not signed or notarized, so Gatekeeper may warn that it cannot verify the developer; only open it if you trust the checkout and build.
- **Android:** download the `debug.apk` file and sideload it after allowing installation from the source you used. This is a debug/test APK, not a store package.

These are direct-download test clients, not production releases. Production signing/notarization and FCM configuration are not yet configured; the Android release build deliberately omits instance `google-services.json` and has FCM disabled.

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
