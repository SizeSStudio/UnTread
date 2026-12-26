# UnTread：给在这个仓库里干活的 agent

设计在 `docs/DESIGN.md`（索引和术语表；版本变更在 `docs/design/changelog.md`），正文按骨架分层拆在 `docs/design/`，进度和里程碑在 `docs/progress.md`。所有 PR 均提向 `--base main`。

> **当前仓库形态（Wave 3C 瘦身后）**：本仓库已聚焦为纯粹的 **本地知识库底座（`ut-kb`）+ 多源只读采集器（`sources` + `deploy/v030/plugins/`）+ `ut` CLI / 只读 MCP（`ut kb ...` / `ut sources ...`）**。
> - 旧 TypeScript 目录已于 Wave 2B 归档至 tag `archive/ts-final-20261221`（及 `docs/ts-freeze` 分支）。
> - 旧 Rust 执行侧 crates（`ut-protocol` / `ut-relay` / `ut-node` / `ut-client` / `ut-app` / `ut-hub` daemon / `ut-deploy` 及对应部署模板）已于 Wave 3C 归档至 tag `archive/rs-exec-final-20261221`，随时可 `git checkout archive/rs-exec-final-20261221` 完整回溯。

## 代码拓扑

- **Rust Workspace**（根 `Cargo.toml`，`edition = "2024"`，MSRV `1.97`）：
  - `crates/ut-kb`：核心知识库引擎——Schema v5、WAL + OS 只读连接池（`ReadPool`）、FTS5 全文检索、Vault、Importer、Ingest、Curation、L2/L3 本体图谱、工作态 People/Staffing 负载层（`work_*` 专表）、决策旁路库与 `ut_context_pack`、Scope 隔离（`Owner` / `NonSensitive` / `WorkOnly`）。
  - `crates/ut-hub`：轻量库 + 唯一二进制 `ut`，封装：
    - `ut kb status|import|ingest|parity|ontology [--build|--l3]|people|staffing|view|context-pack|decision|mcp`（含独立只读 `rmcp` stdio MCP 服务 `ut kb mcp`、离线只读 HTML 视图生成 `ut kb view` 与独立无锁 L3 抽取器 `L3Runner`）；
    - `ut sources status|sync [--only mail|git|plugins]`（含 `event_sink` 事件吐出口、飞书邮箱 `feishu_mail`、`git`、外部 NDJSON `plugin` 采集）；
    - `ut status`（只读查看 `UT_HOME`、`ut-kb`、`sources` 与可选 `ut.db` 状态）；
    - 基础工具模块：`home`、`boot`（`private_file` fd 权限校验与 `secrets.env` 只写不漏加载）、`redact`、`internal_id`、`config/project`、`store`（可选 `ut.db` 兼容层）、`chart`（仅用于 Owner 私有 `self/people.yaml` 人物画像）。
- **外部采集插件**（`deploy/v030/plugins/`，纯 Python 3 标准库，零三方依赖）：
  - `feishu-user-im.py`：只读增量拉取飞书 `auth=user` 1:1 私聊（强制 `private_self`）与工作群；
  - `feishu-user-events.py`：订阅 4 类 `auth=user` 实时事件并写入统一 `event_sink` NDJSON；
  - `local-sessions.py`：只读增量采集本机 Alma / Orca / Antigravity / Claude Code / Codex 会话；
  - `staffing-collector.py`：严格只读 Staffing 排期/负载采集插件（支持 REST/JSON、SQLite 只读导入与可选 Streamlit 看板协议，fail-closed 快照留痕）。
- **存储与隔离**：`rusqlite`（`bundled` + FTS5）；只读查询严格使用 OS 级只读打开；私聊与 `self/` 强制 `private_self`，在 `WorkOnly` Scope 下物理不可见。
- **命名**：新写代码、文档一律用 `ut`，不再用 `sbot`。注释写“为什么”，简短。

## 流程与门禁

- 每个改动一个分支、一个 PR，squash 合并；不直接推受保护的 `main`。
- 推送前必须本地跑绿：
  - `cargo check --workspace --all-targets`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --release --bin ut`
  - `python3 -m unittest discover -s deploy/v030/plugins/tests`
  - `bash scripts/leak-guard.sh`
  - shell 脚本变更需通过 `bash -n` 与 `bash scripts/test/v030-pr-autopilot.test.sh`
- 本机替换 `~/.local/bin/ut` 一律走 `scripts/install-local-ut.sh --bin target/release/ut`（原子替换 + 重载引用它的 LaunchAgents，防 launchd exit 78）；出问题 `--rollback`。不要手动 `cp` 覆盖。
- CI（`.github/workflows/check.yml`）保留分支保护所需的 4 个 job：`check`、`rust`、`rust-windows`、`release-toolchain`。

## 底线

- 仓库是公开的：不放任何实例数据，包括飞书 ID、主机名、tailnet 名、密钥、邮箱、个人资料。
- 密钥只写不读：不打印、不进日志、不进事件流或错误摘要；`secrets.env` 严格要求 `0600` 普通文件（拒绝软链）。
- 出生信息、`self/`、私聊内容仅在 `KbScope::Owner` 可见，绝不进入 `WorkOnly` 或对外通道。
- 代码、测试、提交、PR 一律使用虚构数据。
