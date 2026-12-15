# `UT_HOME` 布局与密钥名（hub-boot，12 §9.3「放哪、什么格式由 `ut-hub` 定」）

`UT_HOME` = 主的数据目录：VPS 上 `/srv/ut`（属主 `ut`，0700），作者 Mac 上默认 `~/.config/ut`。`ut-hub` 只认下面这些路径；切换时（12 §9.3.2）照这张表拷。

| 路径 | 谁写 | 格式 / 权限 | 说明 |
|---|---|---|---|
| `secrets.env` | owner | `KEY=VALUE`，0600（或更严），属主 = 跑 `ut-hub` 的账号，不能是符号链接 | 不符就**拒绝启动**（打开一次、对 fd 查，不留查后换文件的空当）；缺文件 = 空（飞书等全关）。格式同 TS `hub/src/secrets.ts`：`#` 注释、可带 `export `、可带成对引号；开头的 BOM 去掉；引号没在本行闭合的值（多行 PEM）整段跳过、只拿去打码；原样拷过来即可 |
| `config/` | owner | YAML | 见下表；TS 的其它文件和键原样放着，主不读也不报错。主读的 `people.yaml`、`channels.yaml`、`hub.yaml` 须是普通文件、属主 = 跑 `ut-hub` 的账号、组和其他人不可写 ※，否则拒绝启动；`config/` 本身是符号链接只告警 |
| `agent-home/` | 主 | git 仓库 | 记忆 git，含 `self/`；只经 `untread` MCP 读写（12 §3.1）。TS 的 `agent-home/` 整个拷过来。每个进程只开一次、持跨进程写锁（`ut.db` 打开后、席位和调度器起来前），第二个主在这里就被拒 |
| `agent-home/self.yaml` | 主 | YAML | 出生信息与镜头设置的唯一位置。首次启动时若库里既没有它也没有 `self/profile.yaml`、而 `UT_HOME/self.yaml` 或 `config/self.yaml` 在，主把那份**提交进** `agent-home`（日志只记「已导入」，不记内容），原件改名为 `self.yaml.imported` ※（核对后删掉）；之后 owner 在库里删掉它不会被再导回。原件是符号链接、读不了或组/其他人可读时告警；导入失败只告警，主照常起 |
| `ut.db` | 主 | SQLite，0600（`-wal`/`-shm` 同） | 空库起步（D12）；主启动时把 `UT_HOME` 收成 0700 |
| `hub.key` | 主 | 0600 | Noise 静态密钥（G5） |
| `config/relay.token` | owner | 一行，0600 | 设了 `UT_RELAY_URL` 才读 |
| `blobs/` | 主 | `blob:<sha256>` | 大载荷 |
| `lark/` | owner | `lark-cli` 的 `HOME` | owner 身份外发的登录（默认位置，`config/hub.yaml` 可改） |
| `sources.yaml` | owner | YAML，组和其他人不可写、属主 = 跑 `ut-hub` 的账号 | 外部源（Wave 6）：邮箱（`lark-cli`）、GitHub/GitLab（`gh`/`glab`）、项目本地仓库 `git log`、只读 NDJSON 插件；样例 `sources.example.yaml`。缺文件 = 全关、不告警；读坏只告警、外部源关，主照常起。运行状态在 `ut.db` 的 `kv`（`source.*`），`ut sources status|sync` 看/跑。条目只进 `ut-kb.sqlite` 的 artifacts/chunks/events，**从不写 `claims`**；`domain: personal` 的一律 `personal:*` + `private_self`，不归项目、不上时间线 |
| `run/status.json` | 主 | JSON，0600 | `ut status` 读的运行状态（飞书、中继、节点、席位、发件箱），不含任何密钥 |
| `pair-link`、`pair-link.request` | 主 / `ut` | 0600 | 配对链接，不打印 |

## `secrets.env` 的键（与 TS 同名）

| 键 | 用途 | 缺了怎样 |
|---|---|---|
| `FEISHU_APP_ID`、`FEISHU_APP_SECRET` | 飞书自建应用：长连接、bot OpenAPI、审批卡、CardKit | 两个都在才起飞书；缺一个就跳过并记一行日志 |
| `FCM_PROJECT_ID`、`FCM_CLIENT_EMAIL`、`FCM_PRIVATE_KEY` | 安卓推送（S2） | 现在只加载、打码 |
| `RELAY_TOKEN`、`RELAY_REMOTE_TOKEN`、`RUSTFS_*`、`UT_S3_*`、`UT_VAULT_PERSONAL_KEY` | TS 用过 | 只加载、打码；v0.30 中继令牌在 `config/relay.token` |

文件里的其它键也加载、也打码，只是不用；日志只列上表里的键名，其它键只报个数（一个“键”可能是被拆行的值的一段）。所有值进 `SecretString`（`Debug`/`Display` 打码，drop 时清零），注册到进程唯一的 MCP `SecretRegistry`（`config/relay.token` 也在里面，`UntreadMcp` 用的就是这一份）和飞书 `Redactor`（门槛同为 8 字节）；主从不写进 `std::env`，`lark-cli` 和节点上的 agent 子进程都是清空环境后按白名单起（`outbox/lark_cli.rs`、`ut-node/src/acp/mod.rs`），日志、事件流、MCP 输出、`ut status` 里都没有值。报错只写文件名、行号或键名。

## `config/` 里主读的键

| 文件 | 键 | 说明 |
|---|---|---|
| `roles.yaml` | 全部 | 12 §2.1 |
| `people.yaml` | `owner.ids.feishu` | owner 在本应用下的 `open_id`（TS 同名）。不设：飞书消息只进分拣、不进任何 lane，卡片点击都不算 owner 的 |
| `channels.yaml` | `feishu.mode` | `live`（默认）/ `shadow`：不连长连接、不收卡片回调、不发任何东西（切换演练用，12 §9.3.1） |
| `jobs.yaml` | 每项 `every`/`at`/`weekday`/`day`/`do`/`lane`/`text`/`enabled` | TS 格式；每项变成一个 `job:<名>` 定时，按时区（`UT_TZ` > `hub.yaml` 的 `tz` > 系统时区；VPS 的系统时区多半是 UTC，切换前在 `hub.yaml` 写上 `tz`）到点向 `lane`（默认主对话）投一条 `timer` 输入 |
| `hub.yaml` ※ | 见下 | v0.30 新增，只放 Rust 主自己的旋钮；全部可省；**未知键拒绝启动**（防拼错）；`feishu.domain` 只许 `https://`（回环地址可 `http://`，给本地假网关），不许带用户信息、查询串、片段 |

```yaml
# config/hub.yaml（虚构样例；全部可省）
tz: Asia/Shanghai                # 定时与分拣用的时区；UT_TZ 优先；都没有用系统时区（启动日志会告警）
feishu:
  domain: https://open.feishu.cn   # 测试指向本地假网关
  owner_dm_chat: oc_fake           # 知道时设：只有这个私聊进主对话
  backfill_max_lookback_s: 86400   # 启动补拉最多回看
  backfill_slack_s: 30             # 断线前多补这么久
  stream_replies: true             # 主对话回复 owner 私聊时用 CardKit 流式卡
  ack_reaction: { enabled: true, emoji: OnIt }  # run 接手 owner 私聊时在原消息上点的表情，处理完摘掉；done_emoji 设了就换成它
  cardkit: { min_interval_ms: 100, max_interval_ms: 2000, max_retries: 3, final_deadline_ms: 10000 }
  observe: true                    # 用本人 UAT（lark-cli）观察机器人不在的群（默认开；需配置飞书且安装 lark-cli）
  dm: false                        # 用本人 UAT 观察同事 1v1 飞书私聊（默认关，按 DESIGN §读2.2 显式开启；本人↔机器人私聊永远排除）
  mute_chats: []                   # 观察者静音的群 ID 或群名列表（可与 channels.yaml 合并）
  observer_interval_s: 120         # 本人观察者增量轮询周期（秒，最小 10）
  observer_lookback_s: 3600        # 首次启动无游标时的回看窗口（秒，最小 60）
outbox:
  tick_ms: 30000                   # 发送兜底周期（批准时立即跑）
  card_tick_ms: 30000              # 审批卡同步兜底周期
  max_attempts: 5
  backoff_ms: 30000
  max_backoff_ms: 1800000
  auth_recheck_ms: 600000
  max_auth_waits: 5
  batch: 20
triage:
  enabled: true
  interval_s: 60
  batch: 50
  tz_offset_min: 480              # 省略 = 跟上面的 tz 走
  agent_timeout_s: 180
lark_cli:
  bin: lark-cli
  home: /srv/ut/lark
  timeout_s: 60
tailscale:
  direct: auto                     # auto（默认，自动检测本机 Tailscale 接口并同端口监听）/ off / 显式 Tailscale IP[:port]（D28）
```

## `install.sh --replace-ts` 的数据检查

停 TS 之前和 `--sync-cmd` 之后各查一次，和主启动时的检查一致：`config/` 是目录；`secrets.env` 在、0600（或更严）、属 `ut`、含 `FEISHU_APP_ID` 和 `FEISHU_APP_SECRET` 两个键且值非空（空值或只有一对引号按没有算，同主；值不打印）；`config/*.yaml` 不是符号链接、组和其他人不可写；`agent-home/` 在且是目录；`config/`、`agent-home/` 里没有不属 `ut` 的文件。第二次查失败时 TS 已停，报错写「TS 会被放回」，随后回滚。新装（不带 `--replace-ts`）缺这些只提示。
