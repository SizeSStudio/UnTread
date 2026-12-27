# UnTread v0.30 采集插件与事件吐出口（Wave 3A / 5A / 6）

本目录提供 6 个零第三方依赖（仅 Python 3 标准库）的只读采集与适配脚本，配合 `ut-hub` 的 `event_sink`（Single Capture, Dual Consumers）实现统一入库与事件吐出：

| 脚本 | 运行方式 | 用途 | 默认敏感度 / 隔离保证 |
|---|---|---|---|
| `feishu-user-im.py` | `ut sources sync --only plugins` | 只读调用 `lark-cli --as user` 增量拉取 1:1 私聊与白名单/活跃非 Bot 工作群 | 1:1 私聊**硬编码 `private_self`**（`AccessScope::WorkOnly` 物理不可见）；工作群 `standard` |
| `feishu-minutes-docs.py` | `ut sources sync --only plugins` | 0-token 只读增量拉取飞书妙记（摘要/待办/章节/逐字稿）与群聊/邮件引用的飞书云文档/Wiki | 妙记 `standard`；**仅在私聊/`private_self` 出现的云文档强制 `private_self` + `personal`（fail-closed）** |
| `feishu-user-events.py` | 独立 `launchd` 长连接进程 | 订阅 4 类 `auth=user` 飞书实时事件并按统一 schema 追加到 `event_sink` NDJSON（可选双写本地收件箱） | 默认 `standard`，按 `event_id` 内存有界去重 |
| `local-sessions.py` | `ut sources sync --only plugins` | 只读增量扫描 Orca / Antigravity / Claude Code / Codex 本地会话日志 | 默认 `private_self`；仅明确配置为工作项目时可设为 `standard` |
| `wechat-local.py` | `ut sources sync --only plugins` | 0-token 只读调用本机 macOS `wx` CLI，按白名单三层（工作群/行业干货群/生活群）按天聚合微信会话并抓取 `mp.weixin.qq.com` 公众号文章 | **白名单分层 + 双保险 fail-closed**：`life_groups`/`personal_groups`、默认 `intel_groups`（`personal:wechat_intel`）与所有 1:1 私聊强制 `private_self` + `personal:*` + `entity_id=NULL`（`WorkOnly` 0 可读） |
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
      # 分页拉取近期活跃群，重点群即使不在 chat-list 返回页中也会直接轮询
      FEISHU_USER_IM_CHAT_PAGE_SIZE: "50"
      FEISHU_USER_IM_MAX_GROUP_PAGES: "4"
      FEISHU_USER_IM_MAX_GROUPS: "100"
      FEISHU_USER_IM_MAX_MESSAGE_PAGES: "5"
      FEISHU_USER_IM_SYNC_TIMEOUT_SECS: "105"
      # 留空自动拉取分页内的活跃非静音群；指定后额外保证白名单工作群
      # FEISHU_USER_IM_GROUP_WHITELIST: "oc_group_a,oc_group_b"
      # 重点群始终加入采集目标，真实 ID 只应放在本机 sources.yaml
      # FEISHU_USER_IM_PRIORITY_CHAT_IDS: "oc_priority_group"
      # 排除群优先级高于白名单和重点群
      # FEISHU_USER_IM_EXCLUDE_CHAT_IDS: "oc_bot_group_1"
      # 已由 Bot 采集的群填在这里避免重复
      # FEISHU_USER_IM_BOT_CHATS: "oc_bot_group_1"

  # 2) 飞书妙记 + 群/邮引用云文档/Wiki（0-token 只读增量采集，私聊文档强制 private_self）
  - id: feishu-minutes-docs
    enabled: true
    command: [python3, /path/to/SStudioBot/deploy/v030/plugins/feishu-minutes-docs.py]
    domain: work
    interval_secs: 1800
    timeout_secs: 180
    env:
      LARK_CLI_BIN: /opt/homebrew/bin/lark-cli
      # LARK_CLI_HOME: /Users/<you>/.local/share/ut-rs/home/lark
      FEISHU_MINUTES_ENABLED: "1"
      FEISHU_DOCS_ENABLED: "1"
      FEISHU_MINUTES_LOOKBACK_DAYS: "14"
      FEISHU_DOCS_LOOKBACK_DAYS: "14"
      FEISHU_DOCS_MAX_PER_RUN: "15"
      FEISHU_MINUTES_TZ: "Asia/Shanghai"

  # 3) 本机 AI 会话增量采集（Orca / Antigravity / Claude Code / Codex）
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

  # 4) 本机 macOS 微信 0-token 采集（白名单三层分桶 + 公众号文章，私聊/生活群/默认干货群强制 private_self）
  - id: wechat-local
    enabled: true
    command: [python3, /path/to/SStudioBot/deploy/v030/plugins/wechat-local.py]
    domain: work
    interval_secs: 900
    timeout_secs: 120
    env:
      WX_BIN: /Users/<you>/.local/bin/wx
      WECHAT_LOCAL_TZ: "Asia/Shanghai"
      # 默认读取 $UT_HOME/config/wechat-sources.yaml（模板见 docs/tech/v030/wechat-sources.example.yaml）
      # WECHAT_SOURCES_CONFIG: /Users/<you>/.local/share/ut-rs/home/config/wechat-sources.yaml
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

## 4. `feishu-minutes-docs.py` 排障要点

- **本地只读干跑（不写游标、不触碰生产库写入）**：
  ```bash
  UT_HOME="$HOME/.local/share/ut-rs/home" \
    python3 deploy/v030/plugins/feishu-minutes-docs.py --dry-run
  ```
- **时区与零 `+8h` 校验**：飞书妙记 `meta_data.description` 返回无偏移本地时间（如 `2026.12.21 11:00:06`），默认按 `FEISHU_MINUTES_TZ=Asia/Shanghai` 转换为 UTC `Z`；若部署在其他时区可覆盖 `FEISHU_MINUTES_TZ`。
- **临时逐字稿目录限制**：`lark-cli minutes +detail --output-dir` 内置允许目录白名单仅含当前目录、`/tmp` 与 `~/files`（macOS 默认 `/var/folders/...` 会被拒绝），插件默认在 `/tmp/ut-minutes-*` 下创建临时目录并在单条读取后立即清理，也可通过 `FEISHU_MINUTES_TMP_DIR` 指定。
- **单条权限/限流隔离**：某条妙记或云文档无权限、已删除或单条超时时，仅向 `stderr` 打印 `WARN` 并跳过，不会中断整批采集；未达到上限前剩余云文档会在下一次同步继续补采。
- **私聊文档隔离红线**：云文档发现阶段以 `mode=ro` + `PRAGMA query_only=ON` 只读扫描 `$UT_HOME/ut-kb.sqlite` 的 `source:feishu_chat` / `source:feishu_mail` / `source:feishu_dm`。凡**仅出现在私聊或 `private_self`** 中的云文档，插件同时输出 `sensitivity="private_self"`、`domain="personal"`、`is_private=true`，`ut-hub` `plugin.rs` 与 `kb_writer.rs` 双重 fail-closed 拦截，确保 `WorkOnly` / `NonSensitive` 不可见。

---

## 5. `wechat-local.py` 配置与隐私隔离要点

- **外挂白名单配置（绝不把真实群名/联系人提交进仓库）**：
  复制 `docs/tech/v030/wechat-sources.example.yaml` 到 `$UT_HOME/config/wechat-sources.yaml`（权限 `0600`），按需配置三层群分桶：
  1. `work_groups`：`kind=wechat_group`、`domain=work`、`sensitivity=standard`，可配 `project_hint`（支持 `ent:proj:<slug>` / slug / 别名）路由至工作项目；
  2. `intel_groups`（行业/AI/兴趣高流量干货群）：`kind=wechat_intel`（独立 `mount_id=source:wechat_intel`），默认 `domain=personal:wechat_intel` + `sensitivity=private_self`，不混入工作 P0 项目，便于后续每日去水提纯（单群可按需显式设置 `domain: "work:intel:wechat"`）；
  3. `life_groups` / `personal_groups` 与 1:1 私聊（`include_dms` / `dm_whitelist`）：强制 `domain=personal:wechat` + `sensitivity=private_self` + `is_private=true`，`ut-hub` Rust 侧（`plugin.rs` + `kb_writer.rs`）双保险拦截并置 `entity_id=NULL`，确保 `AccessScope::WorkOnly` 物理不可见；
  4. `exclude_groups` 优先级最高（`exclude_groups > life_groups/personal_groups > intel_groups > work_groups`），未命中白名单的群聊一律丢弃。
- **按群 + 本地日聚合与链接/附件保留**：
  每个会话按本地日（默认 `Asia/Shanghai`）聚合为单条结构化 Markdown（`wechat_group:<chat_hash>:<YYYY-MM-DD>` / `wechat_intel:<chat_hash>:<YYYY-MM-DD>` / `wechat_dm:<chat_hash>:<YYYY-MM-DD>`），自动在正文前汇总 `## 当日分享与附件`（完整保留 URL、文章标题、文件名与视频号标题），当日新增消息时全天无损重聚合，避免碎片轰炸与半天覆盖。
- **公众号文章增量采集**：
  通过 `wx articles list` + `wx articles fetch` 增量拉取 `mp.weixin.qq.com` 正文（自动跳过支付/服务通知链接，单篇抓取失败仅告警跳过不中断整批），`external_id` 为 `wechat_article:<biz_mid_idx>`。
- **本机只读干跑（不写游标、不建锁、不触碰生产库）**：
  ```bash
  python3 deploy/v030/plugins/wechat-local.py --config /tmp/wechat-sources.yaml --dry-run
  ```
- **容错与并发保护**：
  非 `--dry-run` 模式通过 `$UT_HOME/state/wechat-local.lock` 非阻塞文件锁防止重入；配置缺失或 `wx` 不可用/未初始化时仅输出结构化 JSON 告警到 `stderr` 并安全退出，不拖垮其他 `ut sources sync` 源。

---

## 6. 本地单测

```bash
python3 -m unittest discover -s deploy/v030/plugins/tests -v
```
