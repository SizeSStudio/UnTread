# 当前进度

> 本页是当前仓库形态的短页；旧进度全文见 [`archive/progress-pre-kb.md`](archive/progress-pre-kb.md)。历史内容描述的是已归档的旧架构，不要据此开工。

## 当前形态

- 仓库当前聚焦为本地知识库底座（`ut-kb`）、多源只读采集器（`sources` 与 `deploy/v030/plugins/`）、`ut` CLI 和只读 MCP。
- Rust workspace 当前包含 `crates/ut-kb` 与 `crates/ut-hub`；`ut-hub` 提供 `ut kb ...`、`ut sources ...` 和 `ut status` 等命令。
- 数据访问强调只读查询和 `Owner` / `NonSensitive` / `WorkOnly` 隔离；私聊与 `self/` 不进入 `WorkOnly`。

## 已完成

- 旧 TypeScript 目录已在 Wave 2B 归档，保留 tag `archive/ts-final-20261221`。
- 旧 Rust 执行侧 crates 已在 Wave 3C 归档，保留 tag `archive/rs-exec-final-20261221`。
- 当前代码已包含 Schema v5 知识库、FTS5 检索、决策旁路库、上下文打包、本体与工作态 People/Staffing 层，以及 `ut kb mcp` 只读 MCP 服务。
- 多源插件目录已包含飞书、会话、Staffing、微信本地数据和语义抽取等采集器；插件使用 Python 标准库实现。

## 已知问题

- 决策召回会漏掉项目自己的决策、返回无关决策，群聊闲话会混进近期事实和待回复列表；修复进行中。
- 部分本机插件尚未入库。
- 决策校准尚未形成闭环。

## 下一步

- 合入决策召回与聊天降噪修复，之后改召回逻辑都先用固定问题集比较前后结果。
- 补齐尚未入库的本机插件。
- 建立决策校准闭环，并以代码和测试结果更新本页。
