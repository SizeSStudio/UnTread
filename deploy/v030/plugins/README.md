# UnTread v0.30 采集插件与事件吐出口（Wave 3A）

本目录提供 3 个零第三方依赖（仅 Python 3 标准库）的只读采集脚本，配合 `ut-hub` 的 `event_sink`（Single Capture, Dual Consumers）实现统一入库与事件吐出：

| 脚本 | 运行方式 | 用途 | 默认敏感度 / 隔离保证 |
|---|---|---|---|
| `feishu-user-im.py` | `ut sources sync --only plugins` | 只读调用 `lark-cli --as user` 增量拉取 1:1 私聊与白名单/活跃非 Bot 工作群 | 1:1 私聊**硬编码 `private_self`**（`AccessScope::WorkOnly` 物理不可见）；工作群 `standard` |
| `feishu-user-events.py` | 独立 `launchd` 长连接进程 | 订阅 4 类 `auth=user` 飞书实时事件并按统一 schema 追加到 `event_sink` NDJSON（可选双写本地收件箱） | 默认 `standard`，按 `event_id` 内存有界去重 |
| `local-sessions.py` | `ut sources sync --only plugins` | 只读增量扫描 Orca / Antigravity / Claude Code / Codex 本地会话日志 | 默认 `private_self`；仅明确配置为工作项目时可设为 `standard` |
| `l3-runner.py` | `ut kb ontology --l3 --l3-cmd` | 非交互本地 L3 语义本体抽取适配器（`claude -p` / `codex exec`，禁工具、剥离 Markdown JSON fence） | 仅从 stdin 读入脱敏非私密 L3 pack，输出严格校验后的单对象 JSON |

---

## 1. 统一事件吐出 Schema（`event_sink` NDJSON）

`ut-hub`（`crates/ut-hub/src/sources/event_sink.rs`）仅对真正 `added` 或实质 `updated` 的记录吐出事件（`unchanged` / `skipped` 绝不吐出）；`feishu-user-events.py` 输出完全一致的 14 字段单行 JSON：

```json
{
  "source_kind": "feishu_chat",
  "chat_id": "oc_example_group",
  "chat_type": "group",
  "sender_id": "ou_example_user",
  "sender_name": "张三",
  "message_id": "om_example_msg",
  "title": "[PoF 交付群] 张三: 码头联调已确认",
  "text": "截断上限 4KB（UTF-8 安全边界）的正文/摘要",
  "ts": "2026-12-21T08:00:00Z",
  "sensitivity": "standard",
  "domain": "work:project:pof-uk",
  "entity_id": "ent:proj:pof-uk",
  "artifact_id": "plugin:feishu-user-im:oc_example_group:om_example_msg",
  "op": "added"
}
```

容错保证：若 `ndjson_path` 写入失败或 `hook_cmd` 超时/返回非零，`ut-hub` 会输出 `tracing::warn!`（绝不静默吞错），且绝不回滚或拖垮主 `ut-kb` 入库。

---

## 2. `$UT_HOME/sources.yaml` 配置片段

> 请勿直接修改仓库示例；在目标机器的 `$UT_HOME/sources.yaml`（权限 `0600`）按需启用：

```yaml
# 可选事件吐出口（Single Capture, Dual Consumers）
event_sink:
  ndjson_path: /Users/<you>/.local/share/ut-rs/home/events/source-events.ndjson
  # 可选本地 0-token 路由器脚本（批量 NDJSON 通过 stdin 传入）
  # hook_cmd: /usr/local/bin/ut-zero-token-router
  # hook_args: [--route]
  # hook_timeout_secs: 15

plugins:
  # 1) 飞书 auth=user 增量 IM 拉取（只读，私聊强制 private_self）
  - id: feishu-user-im
    enabled: true
    command: [python3, /path/to/SStudioBot/deploy/v030/plugins/feishu-user-im.py]
    domain: work
    interval_secs: 300
    timeout_secs: 45
    env:
      LARK_CLI_BIN: /opt/homebrew/bin/lark-cli
      # LARK_CLI_HOME: /Users/<you>/.local/share/ut-rs/home/lark
      FEISHU_USER_IM_INCLUDE_P2P: "1"
      FEISHU_USER_IM_INCLUDE_GROUPS: "1"
      # 留空自动拉取近期活跃非静音群；指定后仅拉白名单工作群
      # FEISHU_USER_IM_GROUP_WHITELIST: "oc_group_a,oc_group_b"
      # 已由 Bot 采集的群填在这里避免重复
      # FEISHU_USER_IM_BOT_CHATS: "oc_bot_group_1"

  # 2) 本机 AI 会话增量采集（Orca / Antigravity / Claude Code / Codex）
  - id: local-sessions
    enabled: true
    command: [python3, /path/to/SStudioBot/deploy/v030/plugins/local-sessions.py]
    domain: work
    interval_secs: 900
    timeout_secs: 30
    env:
      LOCAL_SESSIONS_MAX_AGE_DAYS: "14"
      # 默认所有会话均为 private_self；只有明确列出的项目才会标 standard
      # LOCAL_SESSIONS_WORK_PROJECTS: "PoF,PNC"
      # 可选自定义路径映射与敏感度规则 JSON：
      # LOCAL_SESSIONS_CONFIG: /Users/<you>/.local/share/ut-rs/home/local-sessions.json
```

---

## 3. `feishu-user-events.py` 独立 `launchd` 运行要点

`feishu-user-events.py` 默认并发订阅以下 4 类 `auth=user` 事件（共 5 个 `lark-cli` EventKey，共享同一 `lark-cli` 本地 bus daemon）：

- 审批：`approval.instance.status_changed_v4`、`approval.task.status_changed_v4`
- 云文档评论提醒：`drive.notice.comment_add_v1`
- 飞书妙记生成：`minutes.minute.generated_v1`
- 飞书任务变更：`task.task.update_user_access_v2`

运行示例：

```bash
python3 /path/to/SStudioBot/deploy/v030/plugins/feishu-user-events.py \
  --sink-path "$HOME/.local/share/ut-rs/home/events/source-events.ndjson" \
  --inbox-dir "$HOME/.local/share/ut-rs/home/state/feishu-events-inbox" \
  --lark-cli-bin /opt/homebrew/bin/lark-cli
```

`launchd` plist 要点：
- `KeepAlive = true`、`RunAtLoad = true`、`ExitTimeOut = 15`（收到 `SIGTERM` 时优雅关闭子进程 stdin 并转发 `SIGTERM`，确保 `minutes.minute.generated_v1` 正常退订、避免 `kill -9` 泄漏服务端订阅）。
- 环境变量需传入 `PATH`（含 `lark-cli` 所在目录）与 `LARK_CLI_HOME`（若登录态不在默认 `$HOME`）。

---

## 4. 本地单测

```bash
python3 -m unittest discover -s deploy/v030/plugins/tests -v
```
