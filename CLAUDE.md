# SStudioBot / UnTread：给在这个仓库里干活的 agent

设计在 `docs/DESIGN.md`（索引和术语表；版本变更在 `docs/design/changelog.md`），正文按骨架分层拆在 `docs/design/`，进度和里程碑在 `docs/progress.md`；编号带层前缀（`DESIGN §触6.6` 这类，层见索引），旧的纯数字号（v0.26 之前）查 `docs/design/renumber-v026.md`。改行为之前先读对应章节；设计变了，在同一个 PR 里把对应文件、索引和变更记录一起改。

> **当前活跃重构主线（v0.30 全栈纯 Rust + `longbridge/nsh`，分支 `refactor/rust-v030`）**：
> - **必读施工圣经**：动手写任何 Rust 代码前，**必须先读 [`docs/tech/12-rust-migration.md`](docs/tech/12-rust-migration.md)**（含 13-Crate 职责、否决 `herdr-core` 硬绑定而采用内置 `ut-pty` + 结构化适配器双通道、Alma 吸收项、**十大强制工程护栏 `G1`–`G10`**、TLA+ 不变量映射与多 Agent 并行波次矩阵）以及 [`docs/tech/log.md`](docs/tech/log.md) 顶部断点。
> - **分支隔离铁律**：R0–R6 施工期间，所有子波次 / Issue 分支一律基于 **`refactor/rust-v030`** 拉取，PR 目标分支一律指定 **`--base refactor/rust-v030`**，**严禁在 R7 切换前把未完波次直接合进 `main`**（`main` 连着线上 `sbot-deploy.timer`）。

## 代码

- **v0.30 纯 Rust 主栈（根 `Cargo.toml` + `crates/ut-*` 13 个 Crate，Rust `edition = "2024"`）**：
  - 存储：`rusqlite`（强制 `bundled` + FTS5），原地兼容现网 `sbot.db`（`PRAGMA user_version = 9`，直接 `include_str!` `hub/src/db/v1.sql`–`v9.sql`，不复制第二份 SQL）与 `kb.db`；必须遵循 **1 写线程 Actor（`BEGIN IMMEDIATE`）+ N 只读池（`query_only = ON`）** 防多线程 `SQLITE_BUSY`（护栏 `G3`）。
  - 客户端：基于 [`longbridge/nsh`](https://github.com/longbridge/nsh) **纯 Rust 模式（`--template rust`，零 QuickJS VM）** 构建 `crates/{ut-client-core,ut-platform,ut-app}`，锁死经验证的 `nsh` 版本/SHA；桌面选目录走 `ut-platform` 的 `rfd`，Android 走官方 `embed-android` 薄壳保同 `applicationId` 与硬件 Keystore 无缝升级（护栏 `G5`–`G8`）。
  - 编译期依赖边界：`ut-protocol` 零本仓依赖；`ut-relay`、`ut-kb`、`ut-hub-{db,runner,feishu,lens}`、`ut-client-core` 只依赖 `ut-protocol`；`ut-hub` 仅通过 `readonly` feature 依赖 `ut-kb`；`ut-node` 依赖 `ut-protocol` 与 `ut-kb`；`ut-app` 只依赖 `ut-protocol`、`ut-client-core`、`ut-platform`。`/api/v1`、`/node/v1` 协议只做加法（快照从 Rust 首版起算，`cargo test -p ut-protocol` 查）。
  - 客户端内容与制品（2026-12-08 我拍板精炼，DESIGN §触6.3 D14 / §触6.8）：纯 Rust NSH 主壳无 HTML DOM 与 JS 引擎，主壳 `<TextView>` 正常渲染富文本与图片；HTML/Widget/Mermaid/PDF 制品统一在**不挂任何密钥签名桥与宿主 FS 桥**的原生 `<WebView>` 中预览（默认联网）；常规 `https://` 外链直接打开（仅拦截 `javascript:`/非授权 `file:` 等危险伪协议）；主壳远程图片照常加载，外带风险我知情接受（2026-12-08 再次确认，`12-rust-migration.md` §0.3）。
- **复用优先，我们写胶水**（2026-12-08 我定，`12-rust-migration.md` §0.2）：先用维护中的开源件，选型表在 §0.2；自写要在 PR 里说一句为什么没复用。「零 Node/Python」只管我们自己的代码，外部工具自带运行时可以。
- **旧 TS 目录（`protocol/`、`hub/`、`node/`、`relay/`、`kb/`、`clients/`）与 `core/`**：2026-12-08 起冻结，不加功能，只修线上故障；Rust 侧按设计重写、不逐行移植，只保数据兼容（§0.1）；R7 删除前保持可跑绿；如维护 TS 文件，仍遵守 Node ≥ 24 可擦除 TypeScript（无 `enum`、相对 import 带 `.ts`）与 `scripts/import-check.ts`。
- 注释写“为什么”，简短。

## 流程

- 每个改动一个分支（独立 `.ut-work/issue-<N>` worktree）、一个 PR；v0.30 重构波次 PR 一律提向 **`--base refactor/rust-v030`**，squash 合并；不直接裸推集成分支或受保护的 `main`。
- PR 描述写清楚动了什么、对应 `12-rust-migration.md` 哪一波/哪条护栏、怎么验证的。动到闸门、审批、鉴权、设备配对和权限、控制台入口、LLM 代理、worker 沙箱或 `deploy/` 的，在描述开头单独标出来并等用户合并。
- Claude / 本地调度官审合的 PR：非 D 级且门禁全绿可按波次合入 `refactor/rust-v030`。SStudioBot 自己开的 PR 及涉及 D 级或最终合回 `main`（R7）的 PR 一律等用户合并。
- 检查门禁：
  - Rust：`cargo check --workspace --all-targets`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`；
  - 仓库铁律：`bash scripts/leak-guard.sh`、`bash scripts/check-migrations-frozen.sh`；若触碰协议或 TS 共存代码，同跑 `npm run protocol-check`、`npm run import-check`、`npm test`；
  - 冒烟：在服务器上跑，每次用一个新的一次性 home（`core/test/vps-test-home.sh` 顶部有用法）；端口 7829–7831 可以并行；不要删 testhomes。
- 上线：**线上 VPS 严禁现场跑 `cargo build`（护栏 `G1`）**。R7 切换后由 GitHub Actions 产出带 `SHA256SUMS` 与 Ed25519 签名的预编译单二进制，`ut-deploy` 下载验签、1s 原子切换软链、15s 健康不过秒级回滚。`clients/`（`ut-app`）单独打原生包发布，不随核心自动上线。R7 前线上照旧：合到 `main` 后 `sbot-deploy.timer` 只在 `core/` 变了时上线。`deploy/` 下的东西（unit、沙箱、`sbot-deploy`/`ut-deploy` 本身）合并后要手动在服务器上跑对应的 `install.sh`，PR 描述里写明。
- 加工作相关的能力时，客户端必须够得着；飞书是渠道，按它能接的接（DESIGN §触6.6）。生活、`self/`、命盘这类进客户端和用户的飞书私聊，不进群、作战室和工作台（DESIGN §读5.1）。

## 底线

- 仓库是公开的：不放任何实例数据，包括飞书 ID、主机名、tailnet 名、密钥、邮箱、个人资料。实例配置在服务器的 `/srv/sbot/config` 和 `secrets.env`，作者 Mac 上的在 `~/.config/sbot/`。
- 不自行放宽权限。权限、预算、auto 规则和改进机制本身（DESIGN §进2 的 D 级）不由 agent 提改动。用户亲自决定的放宽按他的话做，写进 DESIGN，PR 开头标出来，等他合并。
- 密钥只写不读：不打印、不进日志、不进 agent 的上下文或环境变量，也不进事件流和工具调用记录。
- 设备私钥不离开设备，服务器只存公钥。新入口、公网能力、设备权限默认关，由用户确认后才开。
- 出生信息、`self/`、命盘只给用户看：控制台和他的飞书私聊可以整份给，工作台和管理群只提一两句，他人会话一点都看不到。定时任务、审批、任务、系统事件触发的 run 不能用工具整份读或改这些（DESIGN §读5.1）。
- 实例的出生信息只在服务器的 `self.yaml`；代码、测试、提交、PR 一律用虚构数据。
- 以用户名义发给别人的消息一律走审批卡片。
