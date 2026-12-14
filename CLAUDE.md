# UnTread：给在这个仓库里干活的 agent

设计在 `docs/DESIGN.md`（索引和术语表；版本变更在 `docs/design/changelog.md`），正文按骨架分层拆在 `docs/design/`，进度和里程碑在 `docs/progress.md`；编号带层前缀（`DESIGN §触6.6` 这类，层见索引），旧的纯数字号（v0.26 之前）查 `docs/design/renumber-v026.md`。改行为之前先读对应章节；设计变了，在同一个 PR 里把对应文件、索引和变更记录一起改。

> **v0.30 全栈 Rust 重来（分支 `refactor/rust-v030`）**：动手前先读 [`docs/tech/12-rust-migration.md`](docs/tech/12-rust-migration.md)（§0 是我定的事，冲突时以它为准）和 [`docs/tech/log.md`](docs/tech/log.md) 顶部断点。所有 v0.30 PR 提向 `--base refactor/rust-v030`；S1 切换前不进 `main`（`main` 连着线上自动部署）。

## 代码

- **Rust 主栈**：根 `Cargo.toml` + `crates/ut-*`（6 个，见 12 §7），`edition = "2024"`。跨 crate 只经 `ut-protocol`；`/api/v1`、`/node/v1` 只加不减，快照从 Rust 首版起算。
- **复用优先，我们写胶水**（12 §0 D2、§7.1）：先用维护中的开源件；自写要在 PR 里说一句为什么没复用。「零 Node/Python」只管我们自己的代码，外部 CLI 自带运行时可以。
- **UT 不跑模型循环**：每个角色指定一个 agent（`roles.yaml`），UT 只做注入、`untread` MCP、监工和卡片；不做模型网关、不做多 Key 轮转（12 §0 D5、§2）。agy 只经官方 `agy acp --stdio`，不碰它的凭证（12 §2.2）。
- **存储**：`rusqlite`（`bundled` + FTS5），`ut.db` 新表结构空库起步，不兼容旧 `sbot.db`；1 个写线程 Actor（`BEGIN IMMEDIATE`）+ N 个只读连接（12 §7.2 G2）。
- **客户端**：`longbridge/nsh` 纯 Rust 模式，锁 SHA，组件包在 `ut-app/src/ui/`；主壳正常渲染富文本和远程图片，外链直接打开（只拦 `javascript:` 和未授权 `file:`），HTML 交系统浏览器打开（12 §5）。
- **命名**：不再用 `sbot`，新写的代码、文档、`deploy/` 一律用 `ut`（12 §9.2）。
- **旧 TS 目录（`protocol/ hub/ node/ relay/ kb/ clients/ executors/`）与 `core/`**：冻结，不加功能，只修线上故障；只当踩坑参考，不逐行翻译；切换后删除。维护 TS 时仍遵守 Node ≥ 24 可擦除 TypeScript 与 `scripts/import-check.ts`。
- 注释写“为什么”，简短。
- **施工 agent 也走最宽模式**（12 D21）：派 Claude 用 full-access / 跳过权限确认，派 Antigravity 用 turbo；不为操作和权限停下来问用户，真要拍板的事攒在一起问。

## 流程

- 每个改动一个分支、一个 PR，squash 合并；不直接推集成分支或受保护的 `main`。
- PR 描述写清动了什么、对应 12 的哪一节/哪一波、怎么验证的。动到闸门、审批、鉴权、设备配对和权限、控制台入口、`deploy/`、`.github/workflows/` 或规则文件的，在描述开头单独标出来并等用户合并。
- **v0.30 敏捷迭代闭环**（2026-12-14 用户拍板）：面向 `refactor/rust-v030` 的非上述敏感类 PR，提完 PR 后立即运行 `bash scripts/v030-pr-autopilot.sh --watch <PR>`——CI 红了自动拉失败日志就地修推（单条 PR 最多自动修 2 轮），门禁全绿且通过敏感路径硬门禁后自动 squash 合入 `refactor/rust-v030`。敏感类 PR、S1 切换和合回 `main` 的 PR 一律拦下等用户合并。
- 门禁：
  - Rust：推送前先对改动 crate 跑 `cargo clippy --workspace --all-targets -- -D warnings` 与对应 `cargo test`，避免低级 lint 打红 CI；全量门禁为 `cargo check --workspace --all-targets`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`；
  - `bash scripts/leak-guard.sh`；动到 TS 时同跑 `npm test`、`npm run import-check`、`npm run protocol-check`；
  - 冒烟：在服务器上跑，每次用一个新的一次性 home（`core/test/vps-test-home.sh` 顶部有用法）；端口 7829–7831 可以并行；不要删 testhomes。
- 上线：服务器上不编译 Rust（12 §7.2 G1），CI 产出签名单二进制，`ut-deploy` 验签、原子切换、15 秒不健康自动回滚。切换前线上照旧：合到 `main` 后旧的自动部署只在 `core/` 变了时上线。`deploy/` 下的东西合并后要手动在服务器上跑对应的 `install.sh`，PR 描述里写明。客户端单独发布，不随主上线。
- 加工作相关的能力时，客户端必须够得着；飞书是信息来源和推送、批卡出口（12 §6）。生活、`self/`、命盘这类只进客户端和用户的飞书私聊，不进群和工作台（DESIGN §读5.1）。

## 底线

- 仓库是公开的：不放任何实例数据，包括飞书 ID、主机名、tailnet 名、密钥、邮箱、个人资料。实例配置在服务器的 `/srv/sbot/config` 和 `secrets.env`，作者 Mac 上的在 `~/.config/sbot/`（S1 切换时改为 `UT_HOME` 即 `/srv/ut` 下的 `config/` 和 `secrets.env`、`~/.config/ut/`）。
- 不自行放宽权限。权限、预算、auto 规则和改进机制本身（DESIGN §进2 的 D 级）不由 agent 提改动。用户亲自决定的放宽按他的话做，写进 DESIGN，PR 开头标出来，等他合并。
- 密钥只写不读：不打印、不进日志、不进 agent 的上下文或环境变量，也不进事件流和工具调用记录。
- 设备私钥不离开设备，服务器只存公钥。新入口、公网能力、设备权限默认关，由用户确认后才开。
- 出生信息、`self/`、命盘只给用户看：控制台和他的飞书私聊可以整份给，工作台和管理群只提一两句，他人会话一点都看不到。定时任务、审批、任务、系统事件触发的 run 不能用工具整份读或改这些（DESIGN §读5.1）。
- 实例的出生信息只在服务器的 `self.yaml`；代码、测试、提交、PR 一律用虚构数据。
- 以用户名义发给别人的消息一律走审批卡片。
